//! The model response cache (plan §5.4): `ocr_models::scheduler::ResponseCache`
//! keyed by the engine's cache key (model, prompt version, request bytes),
//! stored as the `model` stage checkpoint of the page that made the call.
//!
//! The engine holds one cache for every job, but a cached response holds
//! document text, so it must belong to one person and go with their job's
//! retention. The worker therefore runs each page inside [`scoped`]; the
//! cache reads the running job and page from that task-local scope. A call
//! made outside any scope (a shadow model, a test) is neither read from nor
//! written to the cache.

use std::sync::Arc;

use async_trait::async_trait;
use ocr_models::ModelResult;
use ocr_models::scheduler::{CacheKey, ResponseCache};

use crate::checkpoint::{CheckpointStore, JobScope, StageKey};

/// The stage name cached responses are stored under.
pub const STAGE: &str = "model";

/// The job and page a model call is made for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheScope {
    pub job: JobScope,
    pub page_no: u32,
}

tokio::task_local! {
    static SCOPE: CacheScope;
}

/// Runs `future` with model calls cached for `scope`.
pub async fn scoped<F: std::future::Future>(scope: CacheScope, future: F) -> F::Output {
    SCOPE.scope(scope, future).await
}

/// The scope of the running task, if any.
pub fn current_scope() -> Option<CacheScope> {
    SCOPE.try_with(Clone::clone).ok()
}

/// Cached model responses as stage checkpoints.
#[derive(Clone)]
pub struct CheckpointResponseCache {
    store: Arc<dyn CheckpointStore>,
}

impl CheckpointResponseCache {
    pub fn new(store: Arc<dyn CheckpointStore>) -> Self {
        CheckpointResponseCache { store }
    }
}

#[async_trait]
impl ResponseCache for CheckpointResponseCache {
    async fn get(&self, key: &CacheKey) -> Option<ModelResult> {
        let scope = current_scope()?;
        let stage = StageKey::new(scope.page_no, STAGE, key.0.clone());
        match self.store.get(&scope.job, &stage).await {
            Ok(Some(bytes)) => serde_json::from_slice(&bytes).ok(),
            Ok(None) => None,
            Err(error) => {
                tracing::warn!(%error, page = scope.page_no, "response cache read failed");
                None
            }
        }
    }

    async fn put(&self, key: &CacheKey, value: &ModelResult) {
        let Some(scope) = current_scope() else {
            return;
        };
        let Ok(bytes) = serde_json::to_vec(value) else {
            return;
        };
        let stage = StageKey::new(scope.page_no, STAGE, key.0.clone());
        if let Err(error) = self
            .store
            .put(&scope.job, &stage, bytes, "application/json")
            .await
        {
            tracing::warn!(%error, page = scope.page_no, "response cache write failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checkpoint::MemoryCheckpointStore;
    use ocr_models::{ModelKey, ModelOutput, StopKind, TokenUsage};

    fn result() -> ModelResult {
        ModelResult {
            output: ModelOutput::Text("hello".into()),
            stop: StopKind::Complete,
            usage: TokenUsage::default(),
            cost_micro_usd: 12,
            latency_ms: 3,
            model_key: ModelKey::new("mock/haiku"),
            refusal_category: None,
            attempts: 1,
            cached: false,
            rate_limit: None,
        }
    }

    #[tokio::test]
    async fn responses_are_cached_per_job_page_and_never_outside_a_scope() {
        let store = Arc::new(MemoryCheckpointStore::new());
        let cache = CheckpointResponseCache::new(store.clone());
        let key = CacheKey::new(&ModelKey::new("mock/haiku"), "transcribe-v1", b"request");
        cache.put(&key, &result()).await;
        assert_eq!(store.puts(), 0, "no scope, no write");
        assert!(cache.get(&key).await.is_none());

        let scope = CacheScope {
            job: JobScope::new("u1", "ocrjob_a"),
            page_no: 2,
        };
        scoped(scope.clone(), cache.put(&key, &result())).await;
        assert_eq!(store.puts(), 1);
        assert_eq!(scoped(scope.clone(), cache.get(&key)).await, Some(result()));
        assert!(store.keys()[0].starts_with("ocr/u1/ocrjob_a/stages/2/model-"));
        let other = CacheScope {
            job: JobScope::new("u2", "ocrjob_b"),
            page_no: 2,
        };
        assert!(
            scoped(other, cache.get(&key)).await.is_none(),
            "another person's job never sees it"
        );
    }
}
