//! The internal record of every model call (architecture §7.1, §17.4): what
//! the OCR worker writes as `OcrModelCall` rows for the live-monitoring
//! dashboard.
//!
//! A caller runs a page (or a job's Extract step) inside [`logged`] with its
//! own [`CallLog`]; every call [`crate::Engine::run_role`] and
//! [`crate::Engine::run_ensemble`] make in that task (and every explicit
//! step a stage runs and passes to [`record`]) is then recorded with
//! its model, whether it ran on a fallback step, how it ended, its usage,
//! cost and latency. Extract notes which document it is working on
//! ([`note_document`]), so the calls for a document carry its type and
//! index. Outside [`logged`] nothing is recorded. Shadow calls are not
//! recorded here (they never serve a result), and neither are calls deferred
//! to a provider batch until a batch answers them.

use std::future::Future;
use std::sync::{Arc, Mutex};

use crate::error::{ModelError, ModelErrorKind};
use crate::routing::RouteStep;
use crate::types::{ModelResult, Role, StopKind};

/// One model call, as the dashboard counts it. Internal only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallRecord {
    pub role: Role,
    pub model_key: String,
    /// The cascade step: 0 is the primary, above it a fallback.
    pub escalation: usize,
    /// `ok`, `refused`, `truncated`, or the failure's kind (`timeout`,
    /// `schema_mismatch`, …).
    pub outcome: String,
    pub attempts: u32,
    pub cached: bool,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    pub cost_micro_usd: u64,
    pub latency_ms: u64,
    /// The extracted document the call was for (Extract only): its index in
    /// the result and its type.
    pub document: Option<(usize, String)>,
}

/// The calls of one task.
#[derive(Debug, Default)]
pub struct CallLog {
    records: Mutex<Vec<CallRecord>>,
    document: Mutex<Option<(usize, String)>>,
}

impl CallLog {
    pub fn new() -> Arc<Self> {
        Arc::new(CallLog::default())
    }

    /// Every call recorded so far, in order; the log is emptied.
    pub fn take(&self) -> Vec<CallRecord> {
        std::mem::take(&mut *self.records.lock().unwrap())
    }

    pub fn len(&self) -> usize {
        self.records.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn push(&self, mut record: CallRecord) {
        record.document = self.document.lock().unwrap().clone();
        self.records.lock().unwrap().push(record);
    }
}

tokio::task_local! {
    static LOG: Arc<CallLog>;
}

/// Runs `future` with every model call it makes recorded in `log`.
pub async fn logged<F: Future>(log: Arc<CallLog>, future: F) -> F::Output {
    LOG.scope(log, future).await
}

/// Extract: the calls from now on are for document `index` of type `doc_type`.
pub fn note_document(index: usize, doc_type: &str) {
    let _ = LOG.try_with(|log| *log.document.lock().unwrap() = Some((index, doc_type.to_owned())));
}

/// The snake-case name of a failure's kind (`SchemaMismatch` → `schema_mismatch`).
pub fn kind_name(kind: ModelErrorKind) -> String {
    let mut out = String::new();
    for (i, c) in format!("{kind:?}").chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// Records one call's outcome in the running task's log, if there is one.
/// The engine records the calls it routes; a stage that runs an explicit
/// step with [`crate::Engine::run_step`] records it with this.
pub fn record(
    role: Role,
    step: &RouteStep,
    escalation: usize,
    outcome: &Result<ModelResult, ModelError>,
) {
    let _ = LOG.try_with(|log| {
        let record = match outcome {
            Ok(result) => CallRecord {
                role,
                model_key: result.model_key.to_string(),
                escalation,
                outcome: match result.stop {
                    StopKind::Complete => "ok",
                    StopKind::Truncated => "truncated",
                    StopKind::Refused => "refused",
                }
                .to_owned(),
                attempts: result.attempts,
                cached: result.cached,
                input_tokens: result.usage.input_tokens,
                output_tokens: result.usage.output_tokens,
                cached_tokens: result.usage.cache_read_tokens,
                cost_micro_usd: result.cost_micro_usd,
                latency_ms: result.latency_ms,
                document: None,
            },
            // A deferred call is recorded when a batch answers it.
            Err(error) if error.kind == ModelErrorKind::Deferred => return,
            Err(error) => CallRecord {
                role,
                model_key: step.model.to_string(),
                escalation,
                outcome: kind_name(error.kind),
                attempts: 1,
                cached: false,
                input_tokens: error.usage.input_tokens,
                output_tokens: error.usage.output_tokens,
                cached_tokens: error.usage.cache_read_tokens,
                cost_micro_usd: error.cost_micro_usd,
                latency_ms: 0,
                document: None,
            },
        };
        log.push(record);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_names_are_snake_case() {
        assert_eq!(kind_name(ModelErrorKind::SchemaMismatch), "schema_mismatch");
        assert_eq!(kind_name(ModelErrorKind::Timeout), "timeout");
        assert_eq!(kind_name(ModelErrorKind::CircuitOpen), "circuit_open");
    }
}
