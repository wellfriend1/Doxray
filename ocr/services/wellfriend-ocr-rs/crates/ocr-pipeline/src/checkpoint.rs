//! Stage checkpoints by content hash (plan §2.6, §6): every stage's output is
//! stored under a key derived from the stage name, the stage version and the
//! hash of everything the stage read. Re-running a page with the same inputs
//! (same unit, options, routes, prompt versions and model responses) finds
//! each stage's output and reproduces identical bytes; deleting the keys from
//! one stage onwards re-runs the page from that stage.
//!
//! The in-memory store serves tests and single-process runs; the worker phase
//! adds the Postgres / object-store implementation behind the same trait.

use std::collections::BTreeMap;
use std::sync::Mutex;

use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

/// Bumped when any stage changes what it writes for the same input, so old
/// checkpoints are never read by new code.
pub const PIPELINE_VERSION: u32 = 1;

/// One stage's checkpoint key.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CheckpointKey {
    pub stage: &'static str,
    /// Lowercase hex SHA-256 over the stage, the pipeline version and the inputs.
    pub hash: String,
}

impl CheckpointKey {
    /// Hashes the stage name, [`PIPELINE_VERSION`] and every input part
    /// (length-prefixed, so parts never run together).
    pub fn new(stage: &'static str, parts: &[&[u8]]) -> CheckpointKey {
        let mut h = Sha256::new();
        h.update(stage.as_bytes());
        h.update(PIPELINE_VERSION.to_be_bytes());
        for p in parts {
            h.update((p.len() as u64).to_be_bytes());
            h.update(p);
        }
        CheckpointKey {
            stage,
            hash: hex::encode(h.finalize()),
        }
    }

    /// `stage/hash`, the storage key.
    pub fn path(&self) -> String {
        format!("{}/{}", self.stage, self.hash)
    }
}

/// Where stage outputs live. Values are opaque bytes (JSON for every stage
/// in this crate). Implementations must be safe to share across pages.
pub trait CheckpointStore: Send + Sync {
    fn get(&self, key: &CheckpointKey) -> Option<Vec<u8>>;
    fn put(&self, key: &CheckpointKey, value: Vec<u8>);
    /// Removes every checkpoint of `stage` (used to re-run from a stage).
    fn remove_stage(&self, stage: &str);
}

/// A process-local store.
#[derive(Default)]
pub struct MemoryCheckpointStore {
    entries: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl MemoryCheckpointStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Stored keys (`stage/hash`), sorted.
    pub fn keys(&self) -> Vec<String> {
        self.entries.lock().unwrap().keys().cloned().collect()
    }
}

impl CheckpointStore for MemoryCheckpointStore {
    fn get(&self, key: &CheckpointKey) -> Option<Vec<u8>> {
        self.entries.lock().unwrap().get(&key.path()).cloned()
    }

    fn put(&self, key: &CheckpointKey, value: Vec<u8>) {
        self.entries.lock().unwrap().insert(key.path(), value);
    }

    fn remove_stage(&self, stage: &str) {
        let prefix = format!("{stage}/");
        self.entries
            .lock()
            .unwrap()
            .retain(|k, _| !k.starts_with(&prefix));
    }
}

/// One stage of a page: whether it was served from a checkpoint, and its
/// wall time.
#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct StageRecord {
    pub stage: String,
    pub key: String,
    pub hit: bool,
    /// Wall time of the stage in milliseconds (including the checkpoint
    /// lookup, and the model calls the stage made).
    #[serde(default)]
    pub millis: f64,
}

/// Typed helpers over a store, recording a trace of every stage.
pub(crate) struct Checkpoints<'a> {
    pub store: Option<&'a dyn CheckpointStore>,
    pub trace: Vec<StageRecord>,
}

impl<'a> Checkpoints<'a> {
    pub fn new(store: Option<&'a dyn CheckpointStore>) -> Self {
        Checkpoints {
            store,
            trace: Vec::new(),
        }
    }

    pub fn get<T: DeserializeOwned>(&mut self, key: &CheckpointKey) -> Option<T> {
        let value = self
            .store
            .and_then(|s| s.get(key))
            .and_then(|b| serde_json::from_slice(&b).ok());
        self.trace.push(StageRecord {
            stage: key.stage.to_owned(),
            key: key.hash.clone(),
            hit: value.is_some(),
            millis: 0.0,
        });
        value
    }

    pub fn put<T: Serialize>(&mut self, key: &CheckpointKey, value: &T) {
        if let Some(store) = self.store
            && let Ok(bytes) = serde_json::to_vec(value)
        {
            store.put(key, bytes);
        }
    }

    /// Records a stage that always runs (deterministic CPU work) and whose
    /// output hash keys the stages after it.
    pub fn computed(&mut self, stage: &'static str, output_hash: &str) {
        self.trace.push(StageRecord {
            stage: stage.to_owned(),
            key: output_hash.to_owned(),
            hit: false,
            millis: 0.0,
        });
    }

    /// Sets the wall time of the latest record of `stage` to the time since
    /// `started`.
    pub fn time(&mut self, stage: &str, started: std::time::Instant) {
        if let Some(r) = self.trace.iter_mut().rev().find(|r| r.stage == stage) {
            r.millis = started.elapsed().as_secs_f64() * 1000.0;
        }
    }
}

/// SHA-256 of a value's JSON bytes.
pub(crate) fn json_hash<T: Serialize>(value: &T) -> String {
    ocr_core::sha256_hex(&serde_json::to_vec(value).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_depend_on_every_part_and_the_stage() {
        let a = CheckpointKey::new("read", &[b"ab", b"c"]);
        let b = CheckpointKey::new("read", &[b"a", b"bc"]);
        let c = CheckpointKey::new("verify", &[b"ab", b"c"]);
        assert_ne!(a, b, "parts are length-prefixed");
        assert_ne!(a.hash, c.hash);
        assert_eq!(a, CheckpointKey::new("read", &[b"ab", b"c"]));
    }

    #[test]
    fn memory_store_round_trips_and_removes_a_stage() {
        let store = MemoryCheckpointStore::new();
        let mut cp = Checkpoints::new(Some(&store));
        let k = CheckpointKey::new("read", &[b"x"]);
        assert_eq!(cp.get::<Vec<u32>>(&k), None);
        cp.put(&k, &vec![1u32, 2, 3]);
        assert_eq!(cp.get::<Vec<u32>>(&k), Some(vec![1, 2, 3]));
        assert_eq!(
            cp.trace.iter().map(|r| r.hit).collect::<Vec<_>>(),
            vec![false, true]
        );
        store.put(&CheckpointKey::new("page", &[b"x"]), b"1".to_vec());
        store.remove_stage("read");
        assert_eq!(store.keys().len(), 1);
        assert!(store.keys()[0].starts_with("page/"));
    }
}
