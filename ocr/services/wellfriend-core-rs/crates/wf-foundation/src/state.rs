//! Shared process state handed to every router.

use std::sync::Arc;

use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;

use crate::cache::Cache;
use crate::config::Config;
use crate::storage::{SharedStorage, StorageError};

#[derive(Debug, Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub pool: PgPool,
    pub cache: Cache,
    /// `None` while `WELLFRIEND_OBJECT_STORAGE_PROVIDER` is `local`
    /// (canonical storage disabled), exactly where `createObjectStorage` throws.
    pub storage: Option<SharedStorage>,
}

impl AppState {
    /// Connects the database and cache and attaches the canonical object
    /// store selected by `WELLFRIEND_OBJECT_STORAGE_*`
    /// ([`crate::storage::config::storage_from_env`]). A storage
    /// misconfiguration stops start-up as `sqlx::Error::Configuration`, where
    /// TypeScript's `readObjectStorageConfig` throws; the `local` provider
    /// leaves `storage` unset.
    pub async fn connect(config: Config) -> Result<Self, sqlx::Error> {
        let storage = crate::storage::config::storage_from_env()
            .await
            .map_err(|error| sqlx::Error::Configuration(Box::new(error)))?;
        let pool = PgPoolOptions::new()
            .max_connections(config.database_max_connections)
            .acquire_timeout(std::time::Duration::from_secs(5))
            .connect_with(prisma_connect_options(&config.database_url)?)
            .await?;
        let cache = Cache::connect(config.redis_url.as_deref()).await;
        let state = Self::from_parts(config, pool, cache);
        Ok(match storage {
            Some(storage) => state.with_storage(storage),
            None => state,
        })
    }

    pub fn from_parts(config: Config, pool: PgPool, cache: Cache) -> Self {
        Self {
            config: Arc::new(config),
            pool,
            cache,
            storage: None,
        }
    }

    pub fn with_storage(mut self, storage: SharedStorage) -> Self {
        self.storage = Some(storage);
        self
    }

    /// `createObjectStorage()`: the configured canonical store, or the same
    /// refusal TypeScript raises when canonical storage is disabled.
    pub fn storage(&self) -> Result<&SharedStorage, StorageError> {
        self.storage.as_ref().ok_or(StorageError::NotEnabled)
    }
}

/// Prisma's `DATABASE_URL` may carry `?schema=<name>`, which Prisma applies as
/// the connection's `search_path`. sqlx ignores that parameter, so it is
/// translated here; every other parameter is passed through unchanged.
pub fn prisma_connect_options(
    database_url: &str,
) -> Result<sqlx::postgres::PgConnectOptions, sqlx::Error> {
    let mut url = url::Url::parse(database_url)
        .map_err(|error| sqlx::Error::Configuration(Box::new(error)))?;
    let schema = url
        .query_pairs()
        .find(|(key, _)| key == "schema")
        .map(|(_, value)| value.into_owned());
    let retained: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(key, _)| key != "schema")
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if retained.is_empty() {
        url.set_query(None);
    } else {
        url.query_pairs_mut().clear().extend_pairs(retained);
    }
    let options: sqlx::postgres::PgConnectOptions = url.as_str().parse()?;
    Ok(match schema.filter(|schema| !schema.is_empty()) {
        Some(schema) => options.options([("search_path", schema)]),
        None => options,
    })
}

#[cfg(test)]
mod tests {
    use super::prisma_connect_options;

    #[test]
    fn prisma_schema_becomes_the_search_path() {
        let options = prisma_connect_options(
            "postgresql://u:p@127.0.0.1:5432/db?schema=tenant_a&sslmode=disable",
        )
        .unwrap();
        assert_eq!(options.get_options(), Some("-c search_path=tenant_a"));
        assert_eq!(options.get_database(), Some("db"));
        let plain = prisma_connect_options("postgresql://u:p@127.0.0.1:5432/db").unwrap();
        assert_eq!(plain.get_options(), None);
    }
}
