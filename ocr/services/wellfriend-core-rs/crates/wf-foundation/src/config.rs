//! Process configuration. Every value is read once at start-up and validated;
//! an invalid value stops the process instead of selecting a default silently.

use std::net::SocketAddr;

use crate::session::SessionCredentials;

/// QF-4757 (security assessment 2026-11-10 WF-111): the single core process
/// serves almost every /api route; 8 connections let a handful of slow
/// requests exhaust it. PgBouncer's runtime-role pool (default_pool_size 32 in
/// infra/single-vps-scale/pgbouncer/pgbouncer.ini.template) has room for it.
pub const DEFAULT_DATABASE_CONNECTIONS: u32 = 16;

#[derive(Debug, Clone)]
pub struct Config {
    pub listen: SocketAddr,
    pub database_url: String,
    pub database_max_connections: u32,
    pub redis_url: Option<String>,
    pub credentials: SessionCredentials,
    pub transport_key: crate::transport::TransportKey,
    pub test_mode: bool,
}

#[derive(Debug, thiserror::Error)]
#[error("invalid configuration: {0}")]
pub struct ConfigError(pub String);

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

impl Config {
    pub fn from_env() -> Result<Self, ConfigError> {
        let test_mode = env("WELLFRIEND_CORE_RS_TEST_MODE").as_deref() == Some("true");
        let listen: SocketAddr = env("WELLFRIEND_CORE_RS_LISTEN")
            .unwrap_or_else(|| "127.0.0.1:3210".to_owned())
            .parse()
            .map_err(|_| {
                ConfigError("WELLFRIEND_CORE_RS_LISTEN must be a socket address".into())
            })?;
        if !listen.ip().is_loopback() {
            return Err(ConfigError(
                "WELLFRIEND_CORE_RS_LISTEN must be a loopback address".into(),
            ));
        }
        let database_url =
            env("DATABASE_URL").ok_or_else(|| ConfigError("DATABASE_URL is required".into()))?;
        let database_max_connections = env("WELLFRIEND_CORE_RS_DATABASE_CONNECTIONS")
            .map(|value| value.parse::<u32>())
            .transpose()
            .map_err(|_| {
                ConfigError("WELLFRIEND_CORE_RS_DATABASE_CONNECTIONS must be an integer".into())
            })?
            .unwrap_or(DEFAULT_DATABASE_CONNECTIONS);
        if !(1..=64).contains(&database_max_connections) {
            return Err(ConfigError(
                "WELLFRIEND_CORE_RS_DATABASE_CONNECTIONS must be 1-64".into(),
            ));
        }
        let secret = env("BETTER_AUTH_SECRET")
            .or_else(|| env("NEXTAUTH_SECRET"))
            .ok_or_else(|| ConfigError("BETTER_AUTH_SECRET is required".into()))?;
        // Better Auth uses `__Secure-` cookies whenever its base URL is HTTPS.
        let base_url = env("BETTER_AUTH_URL")
            .or_else(|| env("NEXTAUTH_URL"))
            .unwrap_or_else(|| "https://wellfriend.dev".to_owned());
        let secure_cookie = base_url.starts_with("https://");
        if !secure_cookie && !test_mode {
            return Err(ConfigError(
                "production requires the secure session cookie".into(),
            ));
        }
        let credentials = SessionCredentials::new(secure_cookie, secret.as_bytes())
            .map_err(|e| ConfigError(e.into()))?;
        let transport_secret = env("WELLFRIEND_CORE_RS_INTERNAL_SECRET")
            .ok_or_else(|| ConfigError("WELLFRIEND_CORE_RS_INTERNAL_SECRET is required".into()))?;
        let transport_key = crate::transport::TransportKey::new(transport_secret.as_bytes())
            .map_err(|e| ConfigError(e.into()))?;
        Ok(Self {
            listen,
            transport_key,
            database_url,
            database_max_connections,
            // `src/lib/redis.ts`: `process.env.REDIS_URL || "redis://localhost:6379"`.
            redis_url: Some(
                env("REDIS_URL").unwrap_or_else(|| "redis://localhost:6379".to_owned()),
            ),
            credentials,
            test_mode,
        })
    }
}
