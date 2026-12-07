//! The batch path in the worker (architecture §7.2; `ocr_models::deferral`).
//!
//! A task of a job submitted with `batch` runs its page (or, at finalize,
//! Extract's document step) with every model call deferred to a
//! [`Collector`]:
//!
//! ```text
//! lease ─► run (calls answered from stored batch results, the rest deferred)
//!            │ nothing deferred ──► the page is done (settled as usual)
//!            │ some deferred ─────► submit them as provider batches, keep the
//!            ▼                      handles in the task payload, wait (no attempt spent)
//! lease ─► poll: in progress ─► wait again
//!                ended ───────► store each result by its cache key ─► run again
//! ```
//!
//! Results come back in any order and are matched by the engine's cache key
//! (custom ids map to keys in the payload), never by position. Stored
//! results are stage checkpoints (`batch`) under the job's prefix, so they
//! survive a crash and go with the job's retention. A run that deferred
//! anything keeps none of its pipeline stage checkpoints ([`HeldStages`]): a
//! stage computed while one of its calls was still outstanding must not be
//! replayed. After [`MAX_ROUNDS`] rounds, or when the engine has no batch
//! path, the task runs live.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use ocr_models::deferral::BatchCalls;
use ocr_models::scheduler::CacheKey;
use ocr_models::{BatchHandle, CustomId, ModelError, ModelRequest, ModelResult, RouteStep};
use ocr_store::{CheckpointStore, JobScope, StageKey, StoreError};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::engine::StageCheckpoints;

/// The stage batch results are stored under.
pub const STAGE: &str = "batch";
/// Rounds of submit → poll before a task gives up on batching and runs live.
pub const MAX_ROUNDS: u32 = 6;

/// What a waiting task keeps in its payload (`payload.batch`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BatchState {
    /// Batches submitted so far for this task.
    pub round: u32,
    /// Batches submitted and not yet collected.
    #[serde(default)]
    pub handles: Vec<BatchHandle>,
    /// Custom id → the engine's cache key of the request.
    #[serde(default)]
    pub keys: BTreeMap<CustomId, String>,
    /// The engine has no batch path: run live.
    #[serde(default)]
    pub live: bool,
}

impl BatchState {
    pub fn from_payload(payload: &Value) -> BatchState {
        payload
            .get("batch")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default()
    }

    /// `payload` with this state (other payload fields kept).
    pub fn to_payload(&self, payload: &Value) -> Value {
        let mut out = match payload {
            Value::Object(map) => Value::Object(map.clone()),
            _ => Value::Object(Default::default()),
        };
        out["batch"] = serde_json::to_value(self).unwrap_or(Value::Null);
        out
    }

    /// Whether this task should still defer its calls.
    pub fn batching(&self) -> bool {
        !self.live && self.round < MAX_ROUNDS
    }
}

/// A request's custom id: page, round and the start of its cache key (a
/// provider id: `[A-Za-z0-9_-]`, ≤ 64).
pub fn custom_id(page_no: u32, round: u32, key: &CacheKey) -> CustomId {
    format!("p{page_no}-r{round}-{}", &key.0[..key.0.len().min(32)])
}

/// One deferred call.
pub struct Deferred {
    pub step: RouteStep,
    pub key: CacheKey,
    pub request: ModelRequest,
}

/// The deferred calls of one run and the batch results of earlier rounds.
pub struct Collector {
    store: Arc<dyn CheckpointStore>,
    scope: JobScope,
    page_no: u32,
    deferred: Mutex<Vec<Deferred>>,
}

impl Collector {
    pub fn new(store: Arc<dyn CheckpointStore>, scope: JobScope, page_no: u32) -> Self {
        Collector {
            store,
            scope,
            page_no,
            deferred: Mutex::new(Vec::new()),
        }
    }

    /// The calls deferred by the run, once each.
    pub fn take(&self) -> Vec<Deferred> {
        std::mem::take(&mut *self.deferred.lock().unwrap())
    }
}

#[async_trait]
impl BatchCalls for Collector {
    async fn result(&self, key: &CacheKey) -> Option<ModelResult> {
        let stage = StageKey::new(self.page_no, STAGE, key.0.clone());
        match self.store.get(&self.scope, &stage).await {
            Ok(Some(bytes)) => serde_json::from_slice(&bytes).ok(),
            _ => None,
        }
    }

    fn defer(&self, step: &RouteStep, key: &CacheKey, request: &ModelRequest) {
        let mut deferred = self.deferred.lock().unwrap();
        if !deferred.iter().any(|d| d.key == *key) {
            deferred.push(Deferred {
                step: step.clone(),
                key: key.clone(),
                request: request.clone(),
            });
        }
    }
}

/// Deferred calls grouped by model and prompt (one provider batch each: the
/// engine checks every request of a batch against its route step, so a run
/// that defers calls of two roles on one model, such as the orientation
/// check and the transcription, sends two batches), with custom ids recorded
/// in `state`.
pub fn group(
    deferred: Vec<Deferred>,
    page_no: u32,
    state: &mut BatchState,
) -> Vec<(RouteStep, Vec<(CustomId, ModelRequest)>)> {
    let mut groups: BTreeMap<String, (RouteStep, Vec<(CustomId, ModelRequest)>)> = BTreeMap::new();
    let mut seen = HashSet::new();
    for call in deferred {
        if !seen.insert(call.key.0.clone()) {
            continue;
        }
        let id = custom_id(page_no, state.round, &call.key);
        state.keys.insert(id.clone(), call.key.0.clone());
        groups
            .entry(format!(
                "{}\u{0}{}",
                call.step.model, call.step.prompt_version
            ))
            .or_insert_with(|| (call.step.clone(), Vec::new()))
            .1
            .push((id, call.request));
    }
    groups.into_values().collect()
}

/// Stores every successful result of an ended batch by its cache key, in
/// whatever order the provider returned them. Returns (stored, failed):
/// a failed item is deferred again by the next run.
pub async fn store_results(
    store: &dyn CheckpointStore,
    scope: &JobScope,
    page_no: u32,
    keys: &BTreeMap<CustomId, String>,
    results: BTreeMap<CustomId, Result<ModelResult, ModelError>>,
) -> Result<(usize, usize), StoreError> {
    let (mut stored, mut failed) = (0, 0);
    for (id, outcome) in results {
        let (Some(key), Ok(result)) = (keys.get(&id), outcome) else {
            failed += 1;
            continue;
        };
        let bytes = serde_json::to_vec(&result).map_err(|e| StoreError::Invalid(e.to_string()))?;
        store
            .put(
                scope,
                &StageKey::new(page_no, STAGE, key.clone()),
                bytes,
                "application/json",
            )
            .await?;
        stored += 1;
    }
    Ok((stored, failed))
}

/// Stage checkpoints held back until the run is known to have deferred
/// nothing ([`HeldStages::flush`]); reads see the held ones first.
pub struct HeldStages {
    inner: Arc<dyn StageCheckpoints>,
    held: Mutex<Vec<(String, String, Vec<u8>)>>,
    removed: Mutex<Vec<String>>,
}

impl HeldStages {
    pub fn new(inner: Arc<dyn StageCheckpoints>) -> Self {
        HeldStages {
            inner,
            held: Mutex::new(Vec::new()),
            removed: Mutex::new(Vec::new()),
        }
    }

    /// Writes what the run held back (blocking: call from the CPU pool or a
    /// blocking section).
    pub fn flush(&self) {
        for stage in self.removed.lock().unwrap().drain(..) {
            self.inner.remove_stage(&stage);
        }
        for (stage, hash, value) in self.held.lock().unwrap().drain(..) {
            self.inner.put(&stage, &hash, value);
        }
    }
}

impl StageCheckpoints for HeldStages {
    fn get(&self, stage: &str, input_hash: &str) -> Option<Vec<u8>> {
        if let Some((_, _, value)) = self
            .held
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|(s, h, _)| s == stage && h == input_hash)
        {
            return Some(value.clone());
        }
        if self.removed.lock().unwrap().iter().any(|s| s == stage) {
            return None;
        }
        self.inner.get(stage, input_hash)
    }

    fn put(&self, stage: &str, input_hash: &str, value: Vec<u8>) {
        self.held
            .lock()
            .unwrap()
            .push((stage.to_owned(), input_hash.to_owned(), value));
    }

    fn remove_stage(&self, stage: &str) {
        self.held.lock().unwrap().retain(|(s, _, _)| s != stage);
        self.removed.lock().unwrap().push(stage.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocr_models::{ModelKey, ModelOutput, Role, StopKind, TokenUsage};
    use ocr_store::MemoryCheckpointStore;

    fn result(text: &str) -> ModelResult {
        ModelResult {
            output: ModelOutput::Text(text.into()),
            stop: StopKind::Complete,
            usage: TokenUsage::default(),
            cost_micro_usd: 5,
            latency_ms: 1,
            model_key: ModelKey::new("mock/haiku"),
            refusal_category: None,
            attempts: 1,
            cached: false,
            rate_limit: None,
        }
    }

    #[tokio::test]
    async fn results_out_of_order_land_on_their_own_request() {
        let store = Arc::new(MemoryCheckpointStore::new());
        let scope = JobScope::new("u1", "ocrjob_b");
        let collector = Collector::new(store.clone(), scope.clone(), 2);
        let step = ocr_models::RouteTable::default_for(&ModelKey::new("mock/haiku"))
            .plan(
                Role::Transcribe,
                ocr_models::QualityTier::Standard,
                None,
                "seed",
                0,
            )
            .unwrap()
            .primary[0]
            .clone();
        let keys: Vec<CacheKey> = (0..12)
            .map(|i| {
                CacheKey::new(
                    &ModelKey::new("mock/haiku"),
                    "v1",
                    format!("request {i}").as_bytes(),
                )
            })
            .collect();
        for key in keys.iter().chain(keys.iter().take(3)) {
            collector.defer(
                &step,
                key,
                &ModelRequest::new(Role::Transcribe, "sys", "v1"),
            );
        }
        let mut state = BatchState {
            round: 1,
            ..BatchState::default()
        };
        let groups = group(collector.take(), 2, &mut state);
        assert_eq!(groups.len(), 1, "one batch per model");
        let submitted: Vec<CustomId> = groups[0].1.iter().map(|(id, _)| id.clone()).collect();
        assert_eq!(submitted.len(), 12, "each request once");
        let mut sorted = submitted.clone();
        sorted.sort();
        assert_ne!(
            sorted, submitted,
            "the provider's (sorted) order differs from the submission order"
        );
        assert!(
            submitted
                .iter()
                .all(|id| id.len() <= 64
                    && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        );
        // The provider answers in its own order; one item failed.
        let mut results = BTreeMap::new();
        for (i, id) in submitted.iter().enumerate().rev() {
            results.insert(
                id.clone(),
                if i == 5 {
                    Err(ModelError::new(
                        ocr_models::ModelErrorKind::Server,
                        "item failed",
                    ))
                } else {
                    Ok(result(&format!("answer {}", state.keys[id])))
                },
            );
        }
        let (stored, failed) = store_results(store.as_ref(), &scope, 2, &state.keys, results)
            .await
            .unwrap();
        assert_eq!((stored, failed), (11, 1));
        for (i, key) in keys.iter().enumerate() {
            let found = collector.result(key).await;
            if i == 5 {
                assert!(found.is_none(), "a failed item is deferred again");
            } else {
                assert_eq!(
                    found.unwrap().output,
                    ModelOutput::Text(format!("answer {}", key.0))
                );
            }
        }
        // The state rides in the payload next to whatever else is there.
        let payload = state.to_payload(&serde_json::json!({"maxPages": 3}));
        assert_eq!(payload["maxPages"], 3);
        assert_eq!(BatchState::from_payload(&payload), state);
        assert!(state.batching());
        assert!(
            !BatchState {
                round: MAX_ROUNDS,
                ..BatchState::default()
            }
            .batching()
        );
        assert!(
            !BatchState {
                live: true,
                ..BatchState::default()
            }
            .batching()
        );
    }

    #[test]
    fn calls_of_two_roles_on_one_model_go_in_a_batch_per_route_step() {
        let routes = ocr_models::RouteTable::default_for(&ModelKey::new("mock/haiku"));
        let step = |role| {
            routes
                .plan(role, ocr_models::QualityTier::Standard, None, "seed", 0)
                .unwrap()
                .primary[0]
                .clone()
        };
        let (layout, transcribe) = (step(Role::LayoutHint), step(Role::Transcribe));
        assert_eq!(layout.model, transcribe.model);
        assert_ne!(layout.prompt_version, transcribe.prompt_version);
        let collector = Collector::new(
            Arc::new(MemoryCheckpointStore::new()),
            JobScope::new("u1", "ocrjob_r"),
            1,
        );
        for (i, (step, role)) in [
            (&layout, Role::LayoutHint),
            (&transcribe, Role::Transcribe),
            (&transcribe, Role::Transcribe),
        ]
        .into_iter()
        .enumerate()
        {
            let key = CacheKey::new(
                &ModelKey::new("mock/haiku"),
                "v1",
                format!("r{i}").as_bytes(),
            );
            collector.defer(
                step,
                &key,
                &ModelRequest::new(role, "sys", &step.prompt_version),
            );
        }
        let groups = group(collector.take(), 1, &mut BatchState::default());
        assert_eq!(
            groups.len(),
            2,
            "the engine checks each request against its step"
        );
        for (step, requests) in &groups {
            assert!(
                requests
                    .iter()
                    .all(|(_, request)| request.prompt_version == step.prompt_version),
                "{}",
                step.prompt_version
            );
        }
        assert_eq!(groups.iter().map(|(_, r)| r.len()).sum::<usize>(), 3);
    }

    struct Map(Mutex<BTreeMap<(String, String), Vec<u8>>>);

    impl StageCheckpoints for Map {
        fn get(&self, stage: &str, hash: &str) -> Option<Vec<u8>> {
            self.0
                .lock()
                .unwrap()
                .get(&(stage.into(), hash.into()))
                .cloned()
        }
        fn put(&self, stage: &str, hash: &str, value: Vec<u8>) {
            self.0
                .lock()
                .unwrap()
                .insert((stage.into(), hash.into()), value);
        }
        fn remove_stage(&self, stage: &str) {
            self.0.lock().unwrap().retain(|(s, _), _| s != stage);
        }
    }

    #[test]
    fn a_deferring_run_keeps_no_stage_checkpoint() {
        let inner = Arc::new(Map(Mutex::new(BTreeMap::new())));
        inner.put("read", "old", b"old".to_vec());
        let held = HeldStages::new(inner.clone());
        held.put("layout", "h1", b"layout".to_vec());
        held.remove_stage("read");
        assert_eq!(
            held.get("layout", "h1").as_deref(),
            Some(&b"layout"[..]),
            "the run sees its own stages"
        );
        assert_eq!(held.get("read", "old"), None);
        assert_eq!(inner.get("layout", "h1"), None, "nothing written yet");
        assert_eq!(inner.get("read", "old").as_deref(), Some(&b"old"[..]));
        held.flush();
        assert_eq!(inner.get("layout", "h1").as_deref(), Some(&b"layout"[..]));
        assert_eq!(inner.get("read", "old"), None);
    }
}
