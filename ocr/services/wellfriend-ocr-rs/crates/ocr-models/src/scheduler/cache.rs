//! Response cache (plan §5.4): keyed by
//! `sha256(model key, prompt version, canonical request bytes)`, so re-runs
//! and re-renders cost nothing. The in-memory LRU serves one worker; a
//! Postgres implementation of the same trait comes with `ocr-store`.

use std::num::NonZeroUsize;
use std::sync::Mutex;

use async_trait::async_trait;
use sha2::{Digest, Sha256};

use crate::types::{ModelKey, ModelResult};

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CacheKey(pub String);

impl CacheKey {
    /// Length-prefixed fields, so no two different triples share bytes.
    pub fn new(model: &ModelKey, prompt_version: &str, canonical_request: &[u8]) -> Self {
        let mut h = Sha256::new();
        for part in [
            model.as_str().as_bytes(),
            prompt_version.as_bytes(),
            canonical_request,
        ] {
            h.update((part.len() as u64).to_be_bytes());
            h.update(part);
        }
        CacheKey(hex::encode(h.finalize()))
    }
}

#[async_trait]
pub trait ResponseCache: Send + Sync {
    async fn get(&self, key: &CacheKey) -> Option<ModelResult>;
    async fn put(&self, key: &CacheKey, value: &ModelResult);
}

pub struct LruResponseCache {
    inner: Mutex<lru::LruCache<CacheKey, ModelResult>>,
}

impl LruResponseCache {
    pub fn new(capacity: usize) -> Self {
        let cap = NonZeroUsize::new(capacity.max(1)).unwrap_or(NonZeroUsize::MIN);
        LruResponseCache {
            inner: Mutex::new(lru::LruCache::new(cap)),
        }
    }

    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[async_trait]
impl ResponseCache for LruResponseCache {
    async fn get(&self, key: &CacheKey) -> Option<ModelResult> {
        self.inner.lock().unwrap().get(key).cloned()
    }

    async fn put(&self, key: &CacheKey, value: &ModelResult) {
        let mut stored = value.clone();
        stored.rate_limit = None;
        self.inner.lock().unwrap().put(key.clone(), stored);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{ModelOutput, StopKind, TokenUsage};

    fn result(text: &str) -> ModelResult {
        ModelResult {
            output: ModelOutput::Text(text.into()),
            stop: StopKind::Complete,
            usage: TokenUsage::default(),
            cost_micro_usd: 5,
            latency_ms: 1,
            model_key: "m/x".into(),
            refusal_category: None,
            attempts: 1,
            cached: false,
            rate_limit: None,
        }
    }

    #[test]
    fn keys_separate_fields_and_lru_evicts_oldest() {
        let a = CacheKey::new(&"m/ab".into(), "c", b"x");
        let b = CacheKey::new(&"m/a".into(), "bc", b"x");
        assert_ne!(a, b);
        assert_eq!(a, CacheKey::new(&"m/ab".into(), "c", b"x"));
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        rt.block_on(async {
            let c = LruResponseCache::new(2);
            c.put(&CacheKey("1".into()), &result("one")).await;
            c.put(&CacheKey("2".into()), &result("two")).await;
            assert!(c.get(&CacheKey("1".into())).await.is_some());
            c.put(&CacheKey("3".into()), &result("three")).await;
            assert!(
                c.get(&CacheKey("2".into())).await.is_none(),
                "least recently used is evicted"
            );
            assert_eq!(c.len(), 2);
        });
    }
}
