//! Live monitoring from the worker (architecture §7.1, §15.4, §17.4): every
//! model call a task makes, recorded as `OcrModelCall` rows
//! (`wf_ocr::monitoring::record_calls`), with each extracted document's
//! outcome on its extract call, and the engine status behind the
//! `degraded` flag of `GET /health` (`wf_ocr::monitoring::report_engine_status`).
//! Monitoring never fails the work it describes: a write that fails is
//! logged and dropped.

use ocr_core::OcrDocument;
use ocr_models::Role;
use ocr_models::call_log::{CallLog, CallRecord};
use serde_json::Value;
use wf_ocr::monitoring::{self, DocumentOutcome, ModelCall};

use crate::service::worker::Worker;

/// The confidences of a slot and every value nested in it.
fn confidences(slot: &Value, out: &mut Vec<f64>) {
    match slot {
        Value::Object(object) => {
            if let Some(c) = object.get("confidence").and_then(Value::as_f64) {
                out.push(c);
            }
            for (key, value) in object {
                if key != "confidence" && (value.is_object() || value.is_array()) {
                    confidences(value, out);
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|item| confidences(item, out)),
        _ => {}
    }
}

fn repaired(slot: &Value) -> bool {
    match slot {
        Value::Object(object) => {
            object
                .get("flags")
                .and_then(Value::as_array)
                .is_some_and(|flags| flags.iter().any(|f| f == "repaired"))
                || object.values().any(repaired)
        }
        Value::Array(items) => items.iter().any(repaired),
        _ => false,
    }
}

/// What became of extracted document `index` of `document`.
pub fn document_outcome(document: &OcrDocument, index: usize) -> Option<DocumentOutcome> {
    let extracted = document.documents.get(index)?;
    let slots = extracted
        .fields
        .values()
        .chain(extracted.line_items.iter().flat_map(|item| item.values()));
    let mut found = Vec::new();
    let mut any_repaired = false;
    for slot in slots {
        confidences(slot, &mut found);
        any_repaired |= repaired(slot);
    }
    Some(DocumentOutcome {
        pages: i32::try_from(extracted.pages.len()).unwrap_or(i32::MAX),
        checks_passed: extracted.checks.iter().all(|check| check.passed)
            && !extracted.document_inconsistent,
        repaired: any_repaired,
        confidence: (!found.is_empty()).then(|| found.iter().sum::<f64>() / found.len() as f64),
    })
}

fn clamp(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// The rows for `records` (one page's calls, or a job's document step with
/// its finished `document`): the last extract call of each extracted
/// document carries that document's outcome.
pub fn model_calls(
    records: Vec<CallRecord>,
    page_no: Option<i32>,
    document: Option<&OcrDocument>,
) -> Vec<ModelCall> {
    let mut calls: Vec<ModelCall> = records
        .into_iter()
        .map(|record| ModelCall {
            page_no,
            role: record.role.as_str().to_owned(),
            model_key: record.model_key,
            escalation: i32::try_from(record.escalation).unwrap_or(i32::MAX),
            outcome: record.outcome,
            attempts: i32::try_from(record.attempts).unwrap_or(i32::MAX),
            cached: record.cached,
            input_tokens: clamp(record.input_tokens),
            output_tokens: clamp(record.output_tokens),
            cached_tokens: clamp(record.cached_tokens),
            cost_micro_usd: clamp(record.cost_micro_usd),
            latency_ms: clamp(record.latency_ms),
            doc_type: record.document.as_ref().map(|(_, t)| t.clone()),
            document_no: record
                .document
                .as_ref()
                .and_then(|(i, _)| i32::try_from(*i).ok()),
            document: None,
        })
        .collect();
    if let Some(document) = document {
        for index in 0..document.documents.len() {
            let Ok(no) = i32::try_from(index) else { break };
            let last = calls
                .iter_mut()
                .rev()
                .find(|c| c.role == Role::Extract.as_str() && c.document_no == Some(no));
            if let Some(call) = last {
                call.document = document_outcome(document, index);
            }
        }
    }
    calls
}

impl Worker {
    /// Writes the calls `log` holds for `user_id` (and `job_id`'s page
    /// `page_no`, or its document step), then empties it.
    pub(crate) async fn record_calls(
        &self,
        user_id: &str,
        job_id: Option<&str>,
        page_no: Option<i32>,
        log: &CallLog,
        document: Option<&OcrDocument>,
    ) {
        let calls = model_calls(log.take(), page_no, document);
        if calls.is_empty() {
            return;
        }
        if let Err(error) = monitoring::record_calls(self.pool(), user_id, job_id, &calls).await {
            tracing::error!(target: "ocr_worker", job = job_id.unwrap_or(""), error = %error, "model calls not recorded");
        }
    }

    /// Reports this worker's engine status (degraded while a model's circuit
    /// breaker is open or leasing is paused after an outage).
    pub async fn report_status(&self) -> bool {
        let open = self.engine.open_circuits();
        let paused = self.paused();
        match monitoring::report_engine_status(self.pool(), &self.settings.worker_id, open, paused)
            .await
        {
            Ok(()) => open > 0 || paused,
            Err(error) => {
                tracing::error!(target: "ocr_worker", error = %error, "engine status not reported");
                open > 0 || paused
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn record(
        role: Role,
        document: Option<(usize, &str)>,
        outcome: &str,
        escalation: usize,
    ) -> CallRecord {
        CallRecord {
            role,
            model_key: "m/a".into(),
            escalation,
            outcome: outcome.into(),
            attempts: 1,
            cached: false,
            input_tokens: 10,
            output_tokens: 5,
            cached_tokens: 0,
            cost_micro_usd: 70,
            latency_ms: 300,
            document: document.map(|(i, t)| (i, t.to_owned())),
        }
    }

    #[test]
    fn each_documents_last_extract_call_carries_its_outcome() {
        let document: OcrDocument = serde_json::from_value(json!({
            "job_id": "ocrjob_1", "engine": "extract-v1", "pages": [],
            "documents": [
                { "type": "invoice", "type_confidence": 0.9, "pages": [1, 2], "document_inconsistent": false,
                  "fields": { "total": { "value": "10", "confidence": 0.6, "flags": ["repaired"] }, "number": { "value": "A", "confidence": 1.0 } },
                  "line_items": [{ "amount": { "value": "10", "confidence": 0.8 } }],
                  "checks": [{ "name": "total", "passed": true }] },
                { "type": "receipt", "type_confidence": 0.9, "pages": [3], "document_inconsistent": false,
                  "fields": { "total": { "value": "5" } }, "line_items": [],
                  "checks": [{ "name": "total", "passed": false }] }
            ],
            "usage": { "pages_charged": 0, "pages_free": 0 }
        }))
        .unwrap();
        let calls = model_calls(
            vec![
                record(Role::Classify, None, "ok", 0),
                record(Role::Extract, Some((0, "invoice")), "refused", 0),
                record(Role::Extract, Some((0, "invoice")), "ok", 1),
                record(Role::Repair, Some((0, "invoice")), "ok", 0),
                record(Role::Extract, Some((1, "receipt")), "ok", 0),
            ],
            None,
            Some(&document),
        );
        assert_eq!(calls.len(), 5);
        assert_eq!(
            (calls[0].role.as_str(), calls[0].doc_type.as_deref()),
            ("classify", None)
        );
        assert_eq!(
            calls[1].document, None,
            "only the last extract call of a document"
        );
        let invoice = calls[2].document.clone().unwrap();
        assert_eq!(
            (invoice.pages, invoice.checks_passed, invoice.repaired),
            (2, true, true)
        );
        assert!((invoice.confidence.unwrap() - 0.8).abs() < 1e-9);
        assert_eq!((calls[2].escalation, calls[2].document_no), (1, Some(0)));
        assert_eq!(calls[3].document, None);
        let receipt = calls[4].document.clone().unwrap();
        assert_eq!(
            (
                receipt.pages,
                receipt.checks_passed,
                receipt.repaired,
                receipt.confidence
            ),
            (1, false, false, None)
        );
        assert_eq!(calls[4].doc_type.as_deref(), Some("receipt"));
        // A page's calls carry its number and no document outcome.
        let page = model_calls(vec![record(Role::Transcribe, None, "ok", 0)], Some(4), None);
        assert_eq!(
            (
                page[0].page_no,
                page[0].cost_micro_usd,
                page[0].input_tokens
            ),
            (Some(4), 70, 10)
        );
    }
}
