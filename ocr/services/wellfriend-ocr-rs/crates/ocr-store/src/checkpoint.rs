//! Stage checkpoints (plan §2.6 "deterministic and replayable"): a stage's
//! output is stored under a hash of everything it read, so a page re-run
//! after a crash, a retry or a re-render finds each finished stage instead of
//! paying for it again.
//!
//! | Where | What |
//! |---|---|
//! | object storage `ocr/{userId}/{jobId}/stages/{page}/{stage}-{inputHash}` | the stage output bytes |
//! | `OcrStageCheckpoint` (`jobId`, `pageNo`, `stage`, `inputHash` unique) | where the bytes are and their SHA-256 |
//!
//! A row whose object is gone (retention, deletion) or whose bytes no longer
//! match their SHA-256 reads as a miss, never as data.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use wf_foundation::storage::{PutObject, SharedStorage, StorageError};

/// Whose job a checkpoint belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct JobScope {
    pub user_id: String,
    pub job_id: String,
}

impl JobScope {
    pub fn new(user_id: impl Into<String>, job_id: impl Into<String>) -> Self {
        JobScope {
            user_id: user_id.into(),
            job_id: job_id.into(),
        }
    }
}

/// One stage output of one page: the stage name (`[a-z0-9_]`, ≤ 32) and the
/// lowercase hex hash of its inputs.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StageKey {
    pub page_no: u32,
    pub stage: String,
    pub input_hash: String,
}

impl StageKey {
    pub fn new(page_no: u32, stage: impl Into<String>, input_hash: impl Into<String>) -> Self {
        StageKey {
            page_no,
            stage: stage.into(),
            input_hash: input_hash.into(),
        }
    }

    /// A key whose hash covers the stage name and every input part,
    /// length-prefixed so parts never run together.
    pub fn hashed(page_no: u32, stage: &str, parts: &[&[u8]]) -> Self {
        let mut h = Sha256::new();
        for part in std::iter::once(stage.as_bytes()).chain(parts.iter().copied()) {
            h.update((part.len() as u64).to_be_bytes());
            h.update(part);
        }
        StageKey::new(page_no, stage, hex::encode(h.finalize()))
    }
}

/// Where a stored checkpoint's bytes are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredCheckpoint {
    pub output_key: String,
    pub output_sha256: String,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("database: {0}")]
    Database(#[from] sqlx::Error),
    #[error("object storage: {0}")]
    Storage(#[from] StorageError),
    #[error("{0}")]
    Invalid(String),
}

pub type StoreResult<T> = Result<T, StoreError>;

/// Stage outputs by content hash. Implementations are shared by every page
/// a worker runs.
#[async_trait]
pub trait CheckpointStore: Send + Sync {
    /// The stored bytes, or `None` (never stored, expired, or corrupt).
    async fn get(&self, scope: &JobScope, key: &StageKey) -> StoreResult<Option<Vec<u8>>>;
    /// Stores (or replaces) a stage output.
    async fn put(
        &self,
        scope: &JobScope,
        key: &StageKey,
        value: Vec<u8>,
        content_type: &str,
    ) -> StoreResult<StoredCheckpoint>;
    /// Whether a usable output is stored.
    async fn contains(&self, scope: &JobScope, key: &StageKey) -> StoreResult<bool> {
        Ok(self.get(scope, key).await?.is_some())
    }
    /// Forgets every output of `stage` on a page (re-running from that stage).
    async fn remove_stage(&self, scope: &JobScope, page_no: u32, stage: &str)
    -> StoreResult<usize>;
}

fn object_key(scope: &JobScope, key: &StageKey) -> StoreResult<String> {
    wf_ocr::store::stage_key(
        &scope.user_id,
        &scope.job_id,
        key.page_no,
        &key.stage,
        &key.input_hash,
    )
    .map_err(|_| StoreError::Invalid(format!("unsafe checkpoint key for stage {:?}", key.stage)))
}

fn page_column(page_no: u32) -> i32 {
    i32::try_from(page_no).unwrap_or(i32::MAX)
}

/// The production store: rows in `OcrStageCheckpoint`, bytes in the
/// canonical object store.
#[derive(Clone, Debug)]
pub struct PgCheckpointStore {
    pool: PgPool,
    storage: SharedStorage,
}

impl PgCheckpointStore {
    pub fn new(pool: PgPool, storage: SharedStorage) -> Self {
        PgCheckpointStore { pool, storage }
    }
}

#[async_trait]
impl CheckpointStore for PgCheckpointStore {
    async fn get(&self, scope: &JobScope, key: &StageKey) -> StoreResult<Option<Vec<u8>>> {
        let row = sqlx::query(
            r#"SELECT "outputKey", "outputSha256" FROM "OcrStageCheckpoint"
               WHERE "jobId" = $1 AND "userId" = $2 AND "pageNo" = $3 AND stage = $4 AND "inputHash" = $5"#,
        )
        .bind(&scope.job_id)
        .bind(&scope.user_id)
        .bind(page_column(key.page_no))
        .bind(&key.stage)
        .bind(&key.input_hash)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let (output_key, sha): (String, Option<String>) =
            (row.get("outputKey"), row.get("outputSha256"));
        // One request: a deleted object (retention) is the GET's own miss.
        let Some(object) = self.storage.get_object_optional(&output_key).await? else {
            return Ok(None);
        };
        if sha.is_some_and(|sha| sha != ocr_core::sha256_hex(&object.body)) {
            tracing::warn!(stage = %key.stage, page = key.page_no, "a stage checkpoint failed its checksum; recomputing");
            return Ok(None);
        }
        Ok(Some(object.body.to_vec()))
    }

    async fn put(
        &self,
        scope: &JobScope,
        key: &StageKey,
        value: Vec<u8>,
        content_type: &str,
    ) -> StoreResult<StoredCheckpoint> {
        let output_key = object_key(scope, key)?;
        let output_sha256 = ocr_core::sha256_hex(&value);
        self.storage
            .put_object(PutObject {
                key: output_key.clone(),
                body: Bytes::from(value),
                content_type: content_type.to_owned(),
                cache_control: None,
            })
            .await?;
        sqlx::query(
            r#"INSERT INTO "OcrStageCheckpoint" (id, "jobId", "userId", "pageNo", stage, "inputHash", "outputKey", "outputSha256", "createdAt")
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
               ON CONFLICT ("jobId", "pageNo", stage, "inputHash")
               DO UPDATE SET "outputKey" = EXCLUDED."outputKey", "outputSha256" = EXCLUDED."outputSha256""#,
        )
        .bind(format!("ocrstage_{}", wf_foundation::ids::row_id()))
        .bind(&scope.job_id)
        .bind(&scope.user_id)
        .bind(page_column(key.page_no))
        .bind(&key.stage)
        .bind(&key.input_hash)
        .bind(&output_key)
        .bind(&output_sha256)
        .bind(wf_foundation::time::now())
        .execute(&self.pool)
        .await?;
        Ok(StoredCheckpoint {
            output_key,
            output_sha256,
        })
    }

    async fn remove_stage(
        &self,
        scope: &JobScope,
        page_no: u32,
        stage: &str,
    ) -> StoreResult<usize> {
        let keys: Vec<String> = sqlx::query_scalar(
            r#"DELETE FROM "OcrStageCheckpoint" WHERE "jobId" = $1 AND "userId" = $2 AND "pageNo" = $3 AND stage = $4
               RETURNING "outputKey""#,
        )
        .bind(&scope.job_id)
        .bind(&scope.user_id)
        .bind(page_column(page_no))
        .bind(stage)
        .fetch_all(&self.pool)
        .await?;
        let prefix = wf_ocr::store::job_prefix(&scope.user_id, &scope.job_id)
            .map_err(|_| StoreError::Invalid("unsafe job prefix".into()))?;
        for key in keys.iter().filter(|key| key.starts_with(&prefix)) {
            self.storage.delete_object(key).await?;
        }
        Ok(keys.len())
    }
}

/// An in-memory store for tests and single-process runs.
#[derive(Debug, Default)]
pub struct MemoryCheckpointStore {
    entries: Mutex<BTreeMap<(JobScope, StageKey), Vec<u8>>>,
    puts: Mutex<usize>,
}

impl MemoryCheckpointStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Stored keys as object keys would be, sorted.
    pub fn keys(&self) -> Vec<String> {
        self.entries
            .lock()
            .unwrap()
            .keys()
            .map(|(scope, key)| object_key(scope, key).unwrap_or_default())
            .collect()
    }

    /// How many writes the store took (replacements included).
    pub fn puts(&self) -> usize {
        *self.puts.lock().unwrap()
    }
}

#[async_trait]
impl CheckpointStore for MemoryCheckpointStore {
    async fn get(&self, scope: &JobScope, key: &StageKey) -> StoreResult<Option<Vec<u8>>> {
        Ok(self
            .entries
            .lock()
            .unwrap()
            .get(&(scope.clone(), key.clone()))
            .cloned())
    }

    async fn put(
        &self,
        scope: &JobScope,
        key: &StageKey,
        value: Vec<u8>,
        _content_type: &str,
    ) -> StoreResult<StoredCheckpoint> {
        let output_key = object_key(scope, key)?;
        let output_sha256 = ocr_core::sha256_hex(&value);
        self.entries
            .lock()
            .unwrap()
            .insert((scope.clone(), key.clone()), value);
        *self.puts.lock().unwrap() += 1;
        Ok(StoredCheckpoint {
            output_key,
            output_sha256,
        })
    }

    async fn remove_stage(
        &self,
        scope: &JobScope,
        page_no: u32,
        stage: &str,
    ) -> StoreResult<usize> {
        let mut entries = self.entries.lock().unwrap();
        let before = entries.len();
        entries.retain(|(s, k), _| !(s == scope && k.page_no == page_no && k.stage == stage));
        Ok(before - entries.len())
    }
}

/// One page's checkpoints with a blocking interface, for synchronous stage
/// code (the pipeline's `CheckpointStore` trait is synchronous and may be
/// called from CPU threads). Needs a multi-threaded tokio runtime; on a
/// current-thread runtime every read misses and every write is skipped, so a
/// page still runs, only without checkpoints.
#[derive(Clone)]
pub struct PageCheckpoints {
    store: Arc<dyn CheckpointStore>,
    scope: JobScope,
    page_no: u32,
    handle: tokio::runtime::Handle,
}

impl PageCheckpoints {
    /// Must be called inside the runtime that will serve the store.
    pub fn new(store: Arc<dyn CheckpointStore>, scope: JobScope, page_no: u32) -> Self {
        PageCheckpoints {
            store,
            scope,
            page_no,
            handle: tokio::runtime::Handle::current(),
        }
    }

    pub fn page_no(&self) -> u32 {
        self.page_no
    }

    fn block<T>(&self, fallback: T, f: impl std::future::Future<Output = T>) -> T {
        match tokio::runtime::Handle::try_current() {
            Err(_) => self.handle.block_on(f),
            Ok(current)
                if current.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread =>
            {
                tokio::task::block_in_place(|| self.handle.block_on(f))
            }
            Ok(_) => fallback,
        }
    }

    pub fn get_blocking(&self, stage: &str, input_hash: &str) -> Option<Vec<u8>> {
        let key = StageKey::new(self.page_no, stage, input_hash);
        self.block(None, async {
            match self.store.get(&self.scope, &key).await {
                Ok(value) => value,
                Err(error) => {
                    tracing::warn!(%error, stage, page = self.page_no, "stage checkpoint read failed; recomputing");
                    None
                }
            }
        })
    }

    pub fn put_blocking(&self, stage: &str, input_hash: &str, value: Vec<u8>) {
        let key = StageKey::new(self.page_no, stage, input_hash);
        self.block((), async {
            if let Err(error) = self
                .store
                .put(&self.scope, &key, value, "application/json")
                .await
            {
                tracing::warn!(%error, stage, page = self.page_no, "stage checkpoint write failed");
            }
        })
    }

    pub fn remove_stage_blocking(&self, stage: &str) {
        self.block((), async {
            if let Err(error) = self.store.remove_stage(&self.scope, self.page_no, stage).await {
                tracing::warn!(%error, stage, page = self.page_no, "stage checkpoint removal failed");
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashed_keys_cover_stage_and_every_part() {
        let a = StageKey::hashed(1, "page", &[b"ab", b"c"]);
        let b = StageKey::hashed(1, "page", &[b"a", b"bc"]);
        let c = StageKey::hashed(1, "read", &[b"ab", b"c"]);
        assert_ne!(a.input_hash, b.input_hash, "parts never run together");
        assert_ne!(a.input_hash, c.input_hash, "the stage is hashed");
        assert_eq!(a, StageKey::hashed(1, "page", &[b"ab", b"c"]));
        assert_eq!(a.input_hash.len(), 64);
    }

    #[tokio::test]
    async fn the_memory_store_round_trips_and_keys_follow_the_job_prefix() {
        let store = MemoryCheckpointStore::new();
        let scope = JobScope::new("usr1", "ocrjob_1");
        let key = StageKey::hashed(2, "intake", &[b"x"]);
        assert_eq!(store.get(&scope, &key).await.unwrap(), None);
        let stored = store
            .put(&scope, &key, b"unit".to_vec(), "application/json")
            .await
            .unwrap();
        assert_eq!(
            stored.output_key,
            format!("ocr/usr1/ocrjob_1/stages/2/intake-{}", key.input_hash)
        );
        assert_eq!(
            store.get(&scope, &key).await.unwrap().as_deref(),
            Some(&b"unit"[..])
        );
        assert!(store.contains(&scope, &key).await.unwrap());
        let other = JobScope::new("usr2", "ocrjob_1");
        assert_eq!(
            store.get(&other, &key).await.unwrap(),
            None,
            "another person's scope misses"
        );
        assert!(
            store
                .put(
                    &scope,
                    &StageKey::new(1, "../x", "ab".repeat(8)),
                    vec![],
                    "x"
                )
                .await
                .is_err()
        );
        assert_eq!(store.remove_stage(&scope, 2, "intake").await.unwrap(), 1);
        assert_eq!(store.get(&scope, &key).await.unwrap(), None);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn page_checkpoints_block_on_the_store_from_sync_code() {
        let store: Arc<dyn CheckpointStore> = Arc::new(MemoryCheckpointStore::new());
        let page = PageCheckpoints::new(store.clone(), JobScope::new("u", "j"), 4);
        let hash = "cd".repeat(32);
        page.put_blocking("read", &hash, b"{}".to_vec());
        assert_eq!(
            page.get_blocking("read", &hash).as_deref(),
            Some(&b"{}"[..])
        );
        let from_thread = page.clone();
        let hash2 = hash.clone();
        let got = std::thread::spawn(move || from_thread.get_blocking("read", &hash2))
            .join()
            .unwrap();
        assert_eq!(
            got.as_deref(),
            Some(&b"{}"[..]),
            "a CPU thread outside the runtime reads too"
        );
        page.remove_stage_blocking("read");
        assert_eq!(page.get_blocking("read", &hash), None);
    }
}
