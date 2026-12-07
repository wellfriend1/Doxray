//! Review-screen corrections (architecture §12.1, §14.2):
//! `PATCH /api/ocr/v1/jobs/{id}/documents/{n}/fields`.
//!
//! ```json
//! { "fields": { "invoice_number": "INV-2042", "total": null },
//!   "line_items": [{ "index": 0, "fields": { "amount": "10500.00" } }] }
//! ```
//!
//! `n` is the 0-based index into the result's `documents`. A value sets the
//! correction (`edited_value`, next to the original `value`, which is never
//! overwritten: `ocr_core::edits`); `null` removes it. All corrections of a
//! request apply or none does.
//!
//! Bulk corrections (a review screen saving many values, across documents)
//! send a list instead, applied atomically too — every edit is checked
//! against a copy of the result first, and the result is written only when
//! all of them apply:
//!
//! ```json
//! { "edits": [
//!     { "field": "invoice_number", "value": "INV-2042" },
//!     { "document": 1, "field": "total", "value": null },
//!     { "document": 1, "line_item": 0, "field": "amount", "value": "10500.00" } ] }
//! ```
//!
//! An edit without `document` corrects document `n` of the path. A refused
//! edit answers `400` (or `404` for a missing document) with its position in
//! the list as `edit`, and nothing is changed.
//!
//! **Column remap** (architecture §14.2, "fix a column mapping once"): an
//! entry of the list may instead move a line-item column's values to another
//! column in every document of the job:
//!
//! ```json
//! { "edits": [{ "remap": { "from": "unit", "to": "hsn_sac" }, "scope": "line_items" }] }
//! ```
//!
//! In every line item that has `from`, the value shown there (its correction,
//! or the value read) becomes the correction of `to` (the column is added to
//! a line item without it), and `from` is corrected to empty. Nothing read is
//! overwritten: each `value` stays, so `"undo": true` with the same columns
//! removes the corrections of both columns in every line item, back to the
//! values read (a column the remap added to a line item stays, empty). The job's template is
//! not changed; a later job maps its columns as before. Remaps apply before
//! the value edits of the same request, in list order; a remap naming a
//! column no line item has is refused like any other edit.
//!
//! The canonical document (`result/document.json`) is updated in place under
//! the job's row lock, so concurrent edits never lose one another; the JSON
//! result therefore carries the corrections at once. Every other format that
//! shows extracted values (DOCX, HTML, Markdown, XLSX, CSV) is re-rendered by
//! the OCR worker from the corrected values: the edit queues a `finalize`
//! task whose `pageNo` is the edit's version (`pageNo` 0 is the job's own
//! finalize), and until it has run those downloads answer `409
//! result_not_ready` ([`require_rendered`]) instead of a stale file.

use std::sync::Arc;

use axum::Extension;
use axum::body::Body;
use axum::extract::Path;
use axum::response::Response;
use ocr_core::OcrDocument;
use ocr_core::edits::{self, DocumentEdits, EditError};
use serde_json::{Value, json};
use sqlx::PgPool;
use wf_foundation::Ctx;
use wf_foundation::http::no_store_json;
use wf_foundation::storage::PutObject;
use wf_foundation::time::now;

use crate::config::OcrConfig;
use crate::error::{ApiCode, ApiResult, OcrApiError};
use crate::lifecycle::{self, JobStatus};
use crate::{api, idempotency};

/// Formats that show extracted values, re-rendered after an edit.
pub const RERENDERED: [&str; 5] = ["docx", "html", "markdown", "xlsx", "csv"];
const MAX_BODY: usize = 256 * 1024;
const MAX_EDITS: usize = 500;
/// The longest column key a remap names.
const MAX_COLUMN_CHARS: usize = 200;

fn bad(param: &str, message: impl Into<String>) -> OcrApiError {
    OcrApiError::invalid(message).with("param", param)
}

fn value_or_clear(value: &Value, param: &str) -> ApiResult<Option<Value>> {
    match value {
        Value::Null => Ok(None),
        Value::String(_) | Value::Bool(_) => Ok(Some(value.clone())),
        _ => Err(bad(
            param,
            "A corrected value is text (numbers as decimal strings), true, false, or null to undo.",
        )),
    }
}

/// A line-item column remap across every document (module docs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Remap {
    pub from: String,
    pub to: String,
    /// Remove the corrections of both columns instead (back to the values read).
    pub undo: bool,
    /// Its position in `edits`.
    pub position: usize,
}

/// The corrections of one request: per document (in the order they were
/// sent), and the position in the list of each document's first edit (a bulk
/// request), for the error of an edit that does not apply.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Request {
    /// Column remaps, applied first, in list order.
    pub remaps: Vec<Remap>,
    pub documents: Vec<(usize, DocumentEdits)>,
    /// Whether the body was the bulk `edits` list.
    pub bulk: bool,
    /// (document, line item or field, position in `edits`) of a bulk body.
    positions: Vec<(usize, Option<usize>, String, usize)>,
}

impl Request {
    fn total(&self) -> usize {
        self.remaps.len()
            + self
                .documents
                .iter()
                .map(|(_, e)| e.fields.len() + e.line_items.len())
                .sum::<usize>()
    }

    /// The position in `edits` of the edit an [`EditError`] names.
    fn position_of(&self, document: usize, error: &EditError) -> Option<usize> {
        let (row, name) = match error {
            EditError::UnknownField(name) => (None, Some(name.as_str())),
            EditError::UnknownColumn(row, name) => (Some(*row), Some(name.as_str())),
            EditError::NoLineItem(row) => (Some(*row), None),
            EditError::NoDocument(_) | EditError::BadValue => (None, None),
        };
        self.positions
            .iter()
            .find(|(d, r, n, _)| {
                *d == document
                    && (name.is_none() || name == Some(n.as_str()))
                    && (row.is_none() || *r == row)
            })
            .map(|(.., position)| *position)
    }
}

/// The body of the route: the per-document shape (`fields`, `line_items`)
/// for document `path_index`, or the bulk `edits` list.
pub fn parse_request(body: &Value, path_index: usize) -> ApiResult<Request> {
    let Some(list) = body.get("edits") else {
        return Ok(Request {
            documents: vec![(path_index, parse(body)?)],
            ..Request::default()
        });
    };
    let object = body
        .as_object()
        .ok_or_else(|| OcrApiError::invalid("The body must be a JSON object."))?;
    if let Some(other) = object.keys().find(|k| k.as_str() != "edits") {
        return Err(bad(
            other,
            "Send either edits, or fields and line_items, not both.",
        ));
    }
    let list = list
        .as_array()
        .ok_or_else(|| bad("edits", "edits must be an array of corrections."))?;
    if list.is_empty() {
        return Err(bad("edits", "Send at least one corrected value."));
    }
    if list.len() > MAX_EDITS {
        return Err(bad(
            "edits",
            format!("At most {MAX_EDITS} values per request."),
        ));
    }
    let mut request = Request {
        bulk: true,
        ..Request::default()
    };
    for (position, edit) in list.iter().enumerate() {
        let refuse = |message: &str| bad("edits", message).with("edit", position);
        let entry = edit
            .as_object()
            .ok_or_else(|| refuse("Each edit is an object with field and value."))?;
        if entry.contains_key("remap") {
            request.remaps.push(parse_remap(entry, position)?);
            continue;
        }
        if entry
            .keys()
            .any(|k| !matches!(k.as_str(), "document" | "line_item" | "field" | "value"))
        {
            return Err(refuse(
                "An edit has only document, line_item, field and value.",
            ));
        }
        let index = |key: &str, max: usize| -> ApiResult<Option<usize>> {
            match entry.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(value) => value
                    .as_u64()
                    .and_then(|i| usize::try_from(i).ok())
                    .filter(|i| *i < max)
                    .map(Some)
                    .ok_or_else(|| refuse(&format!("{key} must be a 0-based index."))),
            }
        };
        let document = index("document", 10_000)?.unwrap_or(path_index);
        let row = index("line_item", 100_000)?;
        let field = entry
            .get("field")
            .and_then(Value::as_str)
            .filter(|f| !f.is_empty())
            .ok_or_else(|| refuse("Each edit names its field."))?
            .to_owned();
        let value = entry
            .get("value")
            .ok_or_else(|| refuse("Each edit has a value (null to undo)."))?;
        let value = value_or_clear(value, "edits").map_err(|e| e.with("edit", position))?;
        let slot = match request.documents.iter().position(|(d, _)| *d == document) {
            Some(slot) => slot,
            None => {
                request.documents.push((document, DocumentEdits::default()));
                request.documents.len() - 1
            }
        };
        let edits = &mut request.documents[slot].1;
        match row {
            Some(row) => edits.line_items.push((row, field.clone(), value)),
            None => edits.fields.push((field.clone(), value)),
        }
        request.positions.push((document, row, field, position));
    }
    Ok(request)
}

/// One `{ "remap": { "from", "to" }, "scope": "line_items", "undo"? }` entry.
fn parse_remap(entry: &serde_json::Map<String, Value>, position: usize) -> ApiResult<Remap> {
    let refuse = |message: &str| bad("edits", message).with("edit", position);
    if entry
        .keys()
        .any(|k| !matches!(k.as_str(), "remap" | "scope" | "undo"))
    {
        return Err(refuse("A remap has only remap, scope and undo."));
    }
    if entry.get("scope").and_then(Value::as_str) != Some("line_items") {
        return Err(refuse(
            "A remap moves line-item columns: its scope is \"line_items\".",
        ));
    }
    let undo = match entry.get("undo") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(undo)) => *undo,
        Some(_) => return Err(refuse("undo is true or false.")),
    };
    let remap = entry
        .get("remap")
        .and_then(Value::as_object)
        .ok_or_else(|| refuse("remap is an object with from and to."))?;
    if remap.keys().any(|k| k != "from" && k != "to") {
        return Err(refuse("remap has only from and to."));
    }
    let column = |key: &str| -> ApiResult<String> {
        remap
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|c| !c.is_empty() && c.chars().count() <= MAX_COLUMN_CHARS)
            .map(str::to_owned)
            .ok_or_else(|| refuse(&format!("remap.{key} names a line-item column.")))
    };
    let (from, to) = (column("from")?, column("to")?);
    if from == to {
        return Err(refuse("remap.from and remap.to are different columns."));
    }
    Ok(Remap {
        from,
        to,
        undo,
        position,
    })
}

/// A remapped value: text and true/false move as they are, a number as its
/// decimal text; nothing else (an empty slot, a nested group) moves.
fn movable(value: &Value) -> Option<Value> {
    match value {
        Value::String(_) | Value::Bool(_) => Some(value.clone()),
        Value::Number(number) => Some(Value::String(number.to_string())),
        _ => None,
    }
}

/// Applies one remap to every document's line items; returns the slots
/// changed per document (documents without a change are left out).
pub fn remap_line_items(
    document: &mut OcrDocument,
    remap: &Remap,
) -> ApiResult<Vec<(usize, usize)>> {
    let refused = |message: String| bad("edits", message).with("edit", remap.position);
    let has = |column: &str| {
        document
            .documents
            .iter()
            .any(|d| d.line_items.iter().any(|item| item.contains_key(column)))
    };
    if !(has(&remap.from) || (remap.undo && has(&remap.to))) {
        return Err(refused(format!(
            "No line item has a column {:?}.",
            remap.from
        )));
    }
    let mut changed = Vec::new();
    for (index, extracted) in document.documents.iter_mut().enumerate() {
        let mut count = 0;
        for item in &mut extracted.line_items {
            let before = item.clone();
            if remap.undo {
                for column in [&remap.from, &remap.to] {
                    if let Some(Value::Object(slot)) = item.get_mut(column.as_str()) {
                        slot.remove(edits::EDITED_VALUE);
                    }
                }
            } else {
                let Some(moved) = item
                    .get(remap.from.as_str())
                    .and_then(|slot| movable(edits::effective_value(slot)))
                else {
                    continue;
                };
                if let Some(text) = moved.as_str()
                    && text.chars().count() > edits::MAX_EDIT_CHARS
                {
                    return Err(refused(edit_error(EditError::BadValue).message));
                }
                let target = item
                    .entry(remap.to.clone())
                    .or_insert_with(|| json!({ "value": null }));
                set_correction(target, moved);
                if let Some(source) = item.get_mut(remap.from.as_str()) {
                    set_correction(source, Value::String(String::new()));
                }
            }
            count += item
                .iter()
                .filter(|(key, slot)| before.get(key.as_str()) != Some(*slot))
                .count()
                + before
                    .keys()
                    .filter(|key| !item.contains_key(key.as_str()))
                    .count();
        }
        if count > 0 {
            changed.push((index, count));
        }
    }
    Ok(changed)
}

/// `edited_value` of a slot (a bare value becomes `{ "value": … }` first).
fn set_correction(slot: &mut Value, value: Value) {
    if !slot.is_object() {
        let original = slot.take();
        *slot = json!({ "value": original });
    }
    if let Some(object) = slot.as_object_mut() {
        object.insert(edits::EDITED_VALUE.into(), value);
    }
}

/// Adds `count` slots changed in document `index` to `changed`.
fn add_changed(changed: &mut Vec<(usize, usize)>, index: usize, count: usize) {
    match changed.iter_mut().find(|(d, _)| *d == index) {
        Some((_, total)) => *total += count,
        None => changed.push((index, count)),
    }
}

/// Applies every remap, then every document's corrections, to `document`, or
/// none: they are applied to a copy, which replaces the result only when all
/// of them apply. Returns the slots changed per document: the documents the
/// request names in request order, then any other document a remap changed.
pub fn apply_all(document: &mut OcrDocument, request: &Request) -> ApiResult<Vec<(usize, usize)>> {
    let mut copy = document.clone();
    let mut remapped: Vec<(usize, usize)> = Vec::new();
    for remap in &request.remaps {
        for (index, count) in remap_line_items(&mut copy, remap)? {
            add_changed(&mut remapped, index, count);
        }
    }
    let mut changed = Vec::with_capacity(request.documents.len() + remapped.len());
    for (index, edits) in &request.documents {
        let count = edits::apply(&mut copy, *index, edits).map_err(|error| {
            let position = request.position_of(*index, &error);
            let mut refused = edit_error(error);
            if request.bulk {
                refused = refused.with("document", *index);
                if let Some(position) = position {
                    refused = refused.with("edit", position);
                }
            }
            refused
        })?;
        changed.push((*index, count));
    }
    for (index, count) in remapped {
        add_changed(&mut changed, index, count);
    }
    *document = copy;
    Ok(changed)
}

/// The body as [`DocumentEdits`].
pub fn parse(body: &Value) -> ApiResult<DocumentEdits> {
    let object = body
        .as_object()
        .ok_or_else(|| OcrApiError::invalid("The body must be a JSON object."))?;
    if let Some(unknown) = object
        .keys()
        .find(|k| !matches!(k.as_str(), "fields" | "line_items"))
    {
        return Err(bad(unknown, format!("Unknown field {unknown:?}.")));
    }
    let mut edits = DocumentEdits::default();
    match object.get("fields") {
        None | Some(Value::Null) => {}
        Some(Value::Object(fields)) => {
            for (name, value) in fields {
                edits
                    .fields
                    .push((name.clone(), value_or_clear(value, "fields")?));
            }
        }
        Some(_) => {
            return Err(bad(
                "fields",
                "fields must be an object of field name to value.",
            ));
        }
    }
    match object.get("line_items") {
        None | Some(Value::Null) => {}
        Some(Value::Array(rows)) => {
            for row in rows {
                let index = row
                    .get("index")
                    .and_then(Value::as_u64)
                    .and_then(|i| usize::try_from(i).ok())
                    .ok_or_else(|| {
                        bad("line_items", "Each line item edit needs its 0-based index.")
                    })?;
                let columns = row
                    .get("fields")
                    .and_then(Value::as_object)
                    .ok_or_else(|| bad("line_items", "Each line item edit needs fields."))?;
                if row
                    .as_object()
                    .is_some_and(|r| r.keys().any(|k| k != "index" && k != "fields"))
                {
                    return Err(bad(
                        "line_items",
                        "A line item edit has only index and fields.",
                    ));
                }
                for (column, value) in columns {
                    edits.line_items.push((
                        index,
                        column.clone(),
                        value_or_clear(value, "line_items")?,
                    ));
                }
            }
        }
        Some(_) => return Err(bad("line_items", "line_items must be an array.")),
    }
    if edits.is_empty() {
        return Err(OcrApiError::invalid("Send at least one corrected value."));
    }
    if edits.fields.len() + edits.line_items.len() > MAX_EDITS {
        return Err(OcrApiError::invalid(format!(
            "At most {MAX_EDITS} values per request."
        )));
    }
    Ok(edits)
}

fn edit_error(error: EditError) -> OcrApiError {
    let param = match &error {
        EditError::NoDocument(_) => "document",
        EditError::UnknownField(_) => "fields",
        EditError::NoLineItem(_) | EditError::UnknownColumn(..) => "line_items",
        EditError::BadValue => "fields",
    };
    match error {
        EditError::NoDocument(_) => {
            OcrApiError::new(ApiCode::NotFound).message("The result has no such document.")
        }
        other => bad(param, format!("{}.", capitalize(&other.to_string()))),
    }
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

fn storage_error(error: impl std::fmt::Display) -> OcrApiError {
    OcrApiError::new(ApiCode::EngineBusy)
        .message("The result is unavailable right now; retry.")
        .detail(error)
}

/// `PATCH /api/ocr/v1/jobs/{id}/documents/{n}/fields` (module docs).
pub async fn patch(
    ctx: Ctx,
    Extension(config): Extension<Arc<OcrConfig>>,
    Path((id, index)): Path<(String, String)>,
    body: Body,
) -> Response {
    api::run(&ctx, async {
        let caller = api::caller(&ctx, &config, true).await?;
        caller.require_scope("jobs:write")?;
        let idempotency_key = idempotency::require_key(&ctx.headers)?;
        // QF-4745 (WF-157): each job takes a few edits a minute.
        api::throttle(&ctx, &format!("ocr:edit:{id}"), EDITS_PER_JOB_MINUTE).await?;
        let index: usize = index
            .parse()
            .ok()
            .filter(|n: &usize| *n < 10_000)
            .ok_or_else(|| {
                OcrApiError::new(ApiCode::NotFound).message("The result has no such document.")
            })?;
        let bytes = crate::upload::read_limited(&ctx.headers, body, MAX_BODY)
            .await
            .map_err(|_| OcrApiError::invalid("The body is too large."))?;
        let input: Value = serde_json::from_slice(&bytes)
            .map_err(|_| OcrApiError::invalid("The body is not valid JSON."))?;
        let request = parse_request(&input, index)?;
        if request.total() > MAX_EDITS {
            return Err(OcrApiError::invalid(format!(
                "At most {MAX_EDITS} values per request."
            )));
        }
        let pool = &ctx.state.pool;
        // A retry with the same key replays the first answer instead of
        // applying the request again: a column remap applied twice would
        // move the emptied column over the values it moved the first time.
        let fingerprint = idempotency::fingerprint(&[
            PATCH_SCOPE.as_bytes(),
            id.as_bytes(),
            index.to_string().as_bytes(),
            idempotency::canonical_json(&input).as_bytes(),
        ]);
        let claim = match idempotency::begin(
            pool,
            &caller.user_id,
            &idempotency_key,
            PATCH_SCOPE,
            &fingerprint,
        )
        .await?
        {
            idempotency::Begin::Replay { status, body, .. } => {
                return Ok(idempotency::replay_response(status, &body));
            }
            idempotency::Begin::Proceed(claim) => claim,
        };
        let result = apply_patch(&ctx, &caller, &id, index, &request).await;
        match &result {
            Ok(body) => {
                idempotency::complete(pool, &claim, 200, body, Some(&id)).await?;
            }
            Err(_) => idempotency::abandon(pool, &claim).await,
        }
        result.map(|body| no_store_json(200, &body))
    })
    .await
}

const PATCH_SCOPE: &str = "PATCH /api/ocr/v1/jobs/{id}/documents/{index}/fields";

/// Applies a parsed PATCH under the job's row lock and returns the answer.
async fn apply_patch(
    ctx: &Ctx,
    caller: &crate::auth::Caller,
    id: &str,
    index: usize,
    request: &Request,
) -> ApiResult<Value> {
    let pool = &ctx.state.pool;
    let owned = lifecycle::load_job(pool, &caller.user_id, id)
        .await
        .map_err(OcrApiError::internal)?
        .ok_or_else(|| OcrApiError::new(ApiCode::JobNotFound))?;
    let current = now();
    // Expired on the database's clock, as the retention sweeper's.
    if owned.content_deleted_at.is_some() || owned.retention_expires_at <= owned.as_of {
        return Err(OcrApiError::new(ApiCode::ResultExpired));
    }
    if !matches!(
        owned.status,
        JobStatus::Completed | JobStatus::PartiallyCompleted
    ) {
        return Err(OcrApiError::new(ApiCode::ResultNotReady).with("status", owned.status.as_str()));
    }
    if owned.test_mode {
        return Err(OcrApiError::invalid(
            "Test keys return a fixed sample, which cannot be corrected.",
        ));
    }
    let key = owned.result_key.clone().ok_or_else(|| {
        OcrApiError::new(ApiCode::ResultNotReady).with("status", owned.status.as_str())
    })?;
    let storage = ctx.state.storage().map_err(storage_error)?;
    let mut tx = pool.begin().await?;
    // One edit at a time per job: the read-modify-write below holds the row lock.
    lifecycle::lock_job(&mut tx, &owned.id)
        .await
        .map_err(OcrApiError::internal)?;
    let object = storage.get_object(&key).await.map_err(storage_error)?;
    let mut document: OcrDocument = serde_json::from_slice(&object.body)
        .map_err(|error| OcrApiError::internal(format!("stored document: {error}")))?;
    let per_document = apply_all(&mut document, request)?;
    let changed: usize = per_document.iter().map(|(_, n)| n).sum();
    let mut rerender = false;
    if changed > 0 {
        let bytes = serde_json::to_vec(&document).map_err(OcrApiError::internal)?;
        storage
            .put_object(PutObject {
                key: key.clone(),
                body: bytes.into(),
                content_type: "application/json".into(),
                cache_control: None,
            })
            .await
            .map_err(storage_error)?;
        rerender = requested_rerender(&owned.options);
        if rerender {
            queue_rerender(&mut tx, &owned.id, &owned.user_id, current).await?;
        }
    }
    tx.commit().await?;
    if request.bulk {
        let documents: Vec<Value> = per_document
                .iter()
                .map(|(n, count)| {
                    json!({ "index": n, "changed": count, "document": document.documents.get(*n) })
                })
                .collect();
        return Ok(json!({
            "object": "ocr.document_edits",
            "job_id": owned.id,
            "changed": changed,
            "rendering": rerender,
            "documents": documents,
        }));
    }
    let shown = document.documents.get(index).cloned();
    Ok(json!({
        "object": "ocr.document",
        "job_id": owned.id,
        "index": index,
        "changed": changed,
        "rendering": rerender,
        "document": shown,
    }))
}

/// Whether the job has a rendered format that shows extracted values.
pub fn requested_rerender(options: &Value) -> bool {
    options
        .get("outputs")
        .and_then(Value::as_array)
        .is_some_and(|outputs| {
            outputs
                .iter()
                .filter_map(Value::as_str)
                .any(|f| RERENDERED.contains(&f))
        })
}

/// Edits one job takes per minute (QF-4745).
pub const EDITS_PER_JOB_MINUTE: i64 = 20;

/// Queues the re-render of version n+1 (a `finalize` task with `pageNo` n+1).
///
/// QF-4745 (security assessment 2026-11-10 WF-157): re-renders coalesce. A
/// re-render still queued (not yet leased) renders the stored document as
/// it is when it runs, so a later edit adds nothing; only an edit after the
/// queued one was leased queues another. A re-render queues at the job's own
/// priority (an API job's 1, a browser job's 0), never ahead of other work.
async fn queue_rerender(
    conn: &mut sqlx::PgConnection,
    job_id: &str,
    user_id: &str,
    now: chrono::NaiveDateTime,
) -> ApiResult<i32> {
    let queued: Option<i32> = sqlx::query_scalar(
        r#"SELECT "pageNo" FROM "OcrPageTask" WHERE "jobId" = $1 AND stage = 'finalize' AND "pageNo" > 0 AND status = 'queued'
           ORDER BY "pageNo" DESC LIMIT 1"#,
    )
    .bind(job_id)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(version) = queued {
        return Ok(version);
    }
    let version: i32 = sqlx::query_scalar(
        r#"SELECT COALESCE(MAX("pageNo"), 0) + 1 FROM "OcrPageTask" WHERE "jobId" = $1 AND stage = 'finalize'"#,
    )
    .bind(job_id)
    .fetch_one(&mut *conn)
    .await?;
    sqlx::query(&format!(
        r#"INSERT INTO "OcrPageTask" (id, "jobId", "userId", "pageNo", stage, status, attempts, "maxAttempts", priority, "availableAt",
             payload, "createdAt", "updatedAt")
           SELECT $1, $2, $3, $4, 'finalize', 'queued', 0, 5, CASE WHEN j.channel = 'api' THEN 1 ELSE 0 END, {due}, '{{}}'::jsonb, $5, $5
           FROM "OcrJob" j WHERE j.id = $2"#,
        due = crate::queue::DB_NOW,
    ))
    .bind(format!("ocrtask_{}", wf_foundation::ids::row_id()))
    .bind(job_id)
    .bind(user_id)
    .bind(version)
    .bind(now)
    .execute(&mut *conn)
    .await?;
    Ok(version)
}

/// `409 result_not_ready` while a re-render after an edit is outstanding,
/// so a download never serves values from before the edit.
pub async fn require_rendered(pool: &PgPool, job_id: &str) -> ApiResult<()> {
    let pending: Option<String> = sqlx::query_scalar(
        r#"SELECT status FROM "OcrPageTask" WHERE "jobId" = $1 AND stage = 'finalize' AND "pageNo" > 0 AND status <> 'succeeded'
           ORDER BY "pageNo" DESC LIMIT 1"#,
    )
    .bind(job_id)
    .fetch_optional(pool)
    .await?;
    match pending.as_deref() {
        None => Ok(()),
        Some("queued" | "leased") => {
            let mut error = OcrApiError::new(ApiCode::ResultNotReady)
                .message("The corrected files are being prepared; retry in a few seconds.");
            error.retry_after = Some(5);
            Err(error)
        }
        Some(_) => Err(OcrApiError::new(ApiCode::EngineBusy)
            .message("The corrected files could not be prepared; save the correction again.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bodies_become_edits_or_are_refused() {
        let edits = parse(&json!({
            "fields": {"invoice_number": "INV-2042", "total": null, "paid": true},
            "line_items": [{"index": 1, "fields": {"amount": "10.00"}}]
        }))
        .unwrap();
        assert_eq!(edits.fields.len(), 3);
        assert_eq!(edits.fields[1], ("total".into(), None));
        assert_eq!(
            edits.line_items,
            [(1, "amount".to_owned(), Some(json!("10.00")))]
        );
        for (body, param) in [
            (json!({"fields": {"total": 12.5}}), Some("fields")),
            (json!({"fields": ["x"]}), Some("fields")),
            (
                json!({"line_items": [{"fields": {"a": "b"}}]}),
                Some("line_items"),
            ),
            (
                json!({"line_items": [{"index": 0, "fields": {"a": "b"}, "x": 1}]}),
                Some("line_items"),
            ),
            (json!({"colour": "red"}), Some("colour")),
            (json!({}), None),
        ] {
            let error = parse(&body).unwrap_err();
            assert_eq!(
                error.extra.get("param").and_then(Value::as_str),
                param,
                "{body}"
            );
        }
        assert!(requested_rerender(&json!({"outputs": ["json", "xlsx"]})));
        assert!(!requested_rerender(
            &json!({"outputs": ["json", "txt", "searchable_pdf"]})
        ));
        assert_eq!(
            edit_error(EditError::UnknownField("x".into())).message,
            "The document has no field \"x\"."
        );
    }

    fn two_invoices() -> OcrDocument {
        let invoice = |number: &str| {
            json!({
                "type": "invoice", "type_confidence": 0.9, "pages": [1], "document_inconsistent": false,
                "fields": { "invoice_number": { "value": number }, "total": { "value": "100.00" } },
                "line_items": [{ "amount": { "value": "100.00" } }]
            })
        };
        serde_json::from_value(json!({
            "job_id": "ocrjob_1", "engine": "extract-v1", "pages": [],
            "documents": [invoice("A-1"), invoice("B-1")],
            "usage": { "pages_charged": 0, "pages_free": 0 }
        }))
        .unwrap()
    }

    #[test]
    fn bulk_edits_apply_across_documents_all_or_none_and_keep_the_originals() {
        let body = json!({ "edits": [
            { "field": "invoice_number", "value": "A-2" },
            { "document": 1, "field": "total", "value": "120.00" },
            { "document": 1, "line_item": 0, "field": "amount", "value": "120.00" },
            { "document": 1, "field": "invoice_number", "value": "B-2" }
        ] });
        let request = parse_request(&body, 0).unwrap();
        assert!(request.bulk);
        assert_eq!(request.total(), 4);
        assert_eq!(
            request
                .documents
                .iter()
                .map(|(d, _)| *d)
                .collect::<Vec<_>>(),
            [0, 1]
        );
        let mut document = two_invoices();
        let changed = apply_all(&mut document, &request).unwrap();
        assert_eq!(changed, [(0, 1), (1, 3)]);
        let (a, b) = (&document.documents[0], &document.documents[1]);
        assert_eq!(
            a.fields["invoice_number"]["value"], "A-1",
            "the original stays"
        );
        assert_eq!(a.fields["invoice_number"]["edited_value"], "A-2");
        assert_eq!(b.fields["total"]["edited_value"], "120.00");
        assert_eq!(b.line_items[0]["amount"]["value"], "100.00");
        assert_eq!(b.line_items[0]["amount"]["edited_value"], "120.00");

        // One edit that cannot apply (the third) refuses the whole request,
        // names its position, and changes nothing.
        let before = two_invoices();
        let mut document = before.clone();
        let bad = json!({ "edits": [
            { "field": "invoice_number", "value": "A-3" },
            { "document": 1, "field": "total", "value": "1.00" },
            { "document": 1, "line_item": 4, "field": "amount", "value": "1.00" }
        ] });
        let error = apply_all(&mut document, &parse_request(&bad, 0).unwrap()).unwrap_err();
        assert_eq!(
            error.extra.get("edit"),
            Some(&json!(2)),
            "{:?}",
            error.extra
        );
        assert_eq!(error.extra.get("document"), Some(&json!(1)));
        assert_eq!(document, before, "nothing changed");
        let missing = json!({ "edits": [{ "document": 7, "field": "total", "value": "1" }] });
        let error = apply_all(&mut document, &parse_request(&missing, 0).unwrap()).unwrap_err();
        assert_eq!(error.code.as_str(), "not_found");
        assert_eq!(document, before);

        // The single-document shape still works and is not bulk.
        let single = parse_request(&json!({ "fields": { "total": "9.00" } }), 1).unwrap();
        assert!(!single.bulk);
        assert_eq!(apply_all(&mut document, &single).unwrap(), [(1, 1)]);
        assert_eq!(
            document.documents[1].fields["total"]["edited_value"],
            "9.00"
        );

        // Refused shapes, each naming the list position.
        for (body, edit) in [
            (json!({ "edits": [] }), None),
            (json!({ "edits": {} }), None),
            (
                json!({ "edits": [{ "field": "a", "value": "b" }], "fields": {} }),
                None,
            ),
            (json!({ "edits": [{ "value": "b" }] }), Some(0)),
            (
                json!({ "edits": [{ "field": "a", "value": "b" }, { "field": "a" }] }),
                Some(1),
            ),
            (
                json!({ "edits": [{ "field": "a", "value": 12.5 }] }),
                Some(0),
            ),
            (
                json!({ "edits": [{ "field": "a", "value": "b", "colour": 1 }] }),
                Some(0),
            ),
            (
                json!({ "edits": [{ "field": "a", "value": "b", "document": -1 }] }),
                Some(0),
            ),
        ] {
            let error = parse_request(&body, 0).unwrap_err();
            assert_eq!(error.code.as_str(), "invalid_request", "{body}");
            assert_eq!(
                error.extra.get("edit").and_then(Value::as_u64),
                edit.map(|e| e as u64),
                "{body}"
            );
        }
    }

    fn mapped_wrong() -> OcrDocument {
        let invoice = |rows: Vec<Value>| {
            json!({
                "type": "invoice", "type_confidence": 0.9, "pages": [1], "document_inconsistent": false,
                "fields": { "total": { "value": "100.00" } },
                "line_items": rows
            })
        };
        serde_json::from_value(json!({
            "job_id": "ocrjob_1", "engine": "extract-v1", "pages": [],
            "documents": [
                invoice(vec![
                    json!({ "description": { "value": "Bolts" }, "unit": { "value": "7318" }, "hsn_sac": { "value": null } }),
                    json!({ "description": { "value": "Nuts" }, "unit": { "value": "7318", "edited_value": "7319" } }),
                ]),
                invoice(vec![json!({ "description": { "value": "Washers" }, "unit": "7320" })]),
                invoice(vec![json!({ "description": { "value": "Labour" } })]),
            ],
            "usage": { "pages_charged": 0, "pages_free": 0 }
        }))
        .unwrap()
    }

    #[test]
    fn a_column_remap_moves_values_in_every_document_and_undo_restores_what_was_read() {
        let body = json!({ "edits": [
            { "remap": { "from": "unit", "to": "hsn_sac" }, "scope": "line_items" }
        ] });
        let request = parse_request(&body, 0).unwrap();
        assert!(request.bulk);
        assert_eq!(request.total(), 1);
        assert_eq!(
            request.remaps,
            [Remap {
                from: "unit".into(),
                to: "hsn_sac".into(),
                undo: false,
                position: 0
            }]
        );
        let original = mapped_wrong();
        let mut document = original.clone();
        let changed = apply_all(&mut document, &request).unwrap();
        // Two slots per moved row; the document without the column is untouched.
        assert_eq!(changed, [(0, 4), (1, 2)]);
        let rows = &document.documents[0].line_items;
        assert_eq!(
            rows[0]["hsn_sac"],
            json!({ "value": null, "edited_value": "7318" })
        );
        assert_eq!(
            rows[0]["unit"],
            json!({ "value": "7318", "edited_value": "" }),
            "the value read stays"
        );
        // A corrected source moves its correction; a missing target column is added.
        assert_eq!(
            rows[1]["hsn_sac"],
            json!({ "value": null, "edited_value": "7319" })
        );
        assert_eq!(
            document.documents[1].line_items[0]["unit"],
            json!({ "value": "7320", "edited_value": "" })
        );
        assert_eq!(
            document.documents[1].line_items[0]["hsn_sac"]["edited_value"],
            "7320"
        );
        assert_eq!(document.documents[2], original.documents[2]);
        // Downloads show the moved values.
        let shown = ocr_core::edits::effective(&document);
        assert_eq!(shown.documents[0].line_items[0]["hsn_sac"]["value"], "7318");
        assert_eq!(shown.documents[0].line_items[0]["unit"]["value"], "");

        // Undo removes both columns' corrections.
        let undo = json!({ "edits": [
            { "remap": { "from": "unit", "to": "hsn_sac" }, "scope": "line_items", "undo": true }
        ] });
        apply_all(&mut document, &parse_request(&undo, 0).unwrap()).unwrap();
        let rows = &document.documents[0].line_items;
        assert_eq!(rows[0], original.documents[0].line_items[0]);
        assert_eq!(
            rows[1]["unit"],
            json!({ "value": "7318" }),
            "back to the value read"
        );
        assert_eq!(
            rows[1]["hsn_sac"],
            json!({ "value": null }),
            "an added column stays, empty"
        );
        assert_eq!(
            document.documents[1].line_items[0]["unit"],
            json!({ "value": "7320" })
        );
        assert_eq!(
            ocr_core::edits::effective(&document).documents[1].line_items[0]["hsn_sac"]["value"],
            Value::Null
        );

        // A remap with value edits: the remap first, then the edits, all or none.
        let mut document = original.clone();
        let mixed = json!({ "edits": [
            { "document": 2, "field": "total", "value": "90.00" },
            { "remap": { "from": "unit", "to": "hsn_sac" }, "scope": "line_items" }
        ] });
        let changed = apply_all(&mut document, &parse_request(&mixed, 0).unwrap()).unwrap();
        assert_eq!(changed, [(2, 1), (0, 4), (1, 2)]);
        let mut document = original.clone();
        let refused = json!({ "edits": [
            { "remap": { "from": "unit", "to": "hsn_sac" }, "scope": "line_items" },
            { "remap": { "from": "colour", "to": "unit" }, "scope": "line_items" }
        ] });
        let error = apply_all(&mut document, &parse_request(&refused, 0).unwrap()).unwrap_err();
        assert_eq!(error.extra.get("edit"), Some(&json!(1)));
        assert_eq!(document, original, "nothing changed");

        // Refused remap shapes name their position.
        for body in [
            json!({ "edits": [{ "remap": { "from": "unit", "to": "hsn_sac" } }] }),
            json!({ "edits": [{ "remap": { "from": "unit", "to": "hsn_sac" }, "scope": "fields" }] }),
            json!({ "edits": [{ "remap": { "from": "unit", "to": "unit" }, "scope": "line_items" }] }),
            json!({ "edits": [{ "remap": { "from": " ", "to": "a" }, "scope": "line_items" }] }),
            json!({ "edits": [{ "remap": { "from": "a", "to": "b", "x": 1 }, "scope": "line_items" }] }),
            json!({ "edits": [{ "remap": "unit", "scope": "line_items" }] }),
            json!({ "edits": [{ "remap": { "from": "a", "to": "b" }, "scope": "line_items", "undo": "yes" }] }),
            json!({ "edits": [{ "remap": { "from": "a", "to": "b" }, "scope": "line_items", "field": "a" }] }),
        ] {
            let error = parse_request(&body, 0).unwrap_err();
            assert_eq!(error.code.as_str(), "invalid_request", "{body}");
            assert_eq!(error.extra.get("edit"), Some(&json!(0)), "{body}");
        }
    }
}
