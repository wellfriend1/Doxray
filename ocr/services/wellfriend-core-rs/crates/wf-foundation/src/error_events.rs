//! r52 (QF-3781): the error reference store. Every refusal the core and the
//! platform API answer carries a reference (`X-Wellfriend-Reference-Id`,
//! `referenceId`); the person quotes it, and the owner pastes it into the
//! Admin universal search. Before r52 the reference lived only in the
//! journal (`application_error`), so the search could not find it.
//!
//! - [`capture`]: the outermost layer of the core's router. It runs the
//!   request inside a [`Scope`] (the actor the request authenticated as, its
//!   request key, a linked record) and, for a response of status 400 and
//!   above that names a reference, builds one [`ErrorEvent`] from the request
//!   (method, path with secrets masked, surface), the refusal
//!   ([`ErrorDetail`], which `ApiError::into_response` leaves on the
//!   response, or the small JSON body of a hand-written refusal) and the
//!   scope.
//! - [`enqueue`]: a bounded, non-blocking queue. A full queue never slows the
//!   request: the event is dropped, counted ([`stats`]) and logged
//!   (`error_event_dropped`, at most once a minute).
//! - [`start`]: the writer task that drains the queue in batches into
//!   `"ErrorEvent"` (one `INSERT … SELECT FROM UNNEST` per batch). A process
//!   that never starts it (a worker, a test) only counts its events as
//!   unstarted.
//!
//! What is stored: the reference, time, route and method, status, code,
//! message, the server's reason (the logged cause, with credentials masked
//! and at most 2000 characters), the actor (kind, row id, public reference;
//! never a token, cookie or payload), the session reference (a hash, never
//! the cookie), the request key and the linked record. The query string and
//! the request body are never stored. `wf-observability-retention` deletes
//! rows older than `WELLFRIEND_ERROR_EVENT_RETENTION_DAYS` (90).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use axum::body::Body;
use axum::extract::Request;
use axum::http::HeaderMap;
use axum::middleware::Next;
use axum::response::Response;
use axum::body::HttpBody as _;
use chrono::NaiveDateTime;
use serde_json::Value;
use sqlx::PgPool;
use tokio::sync::mpsc;

use crate::errors::ERROR_REFERENCE_HEADER;

/// The queue's bound. At 4096 queued events the writer is far behind (or
/// the database is down); a request then drops its event instead of waiting.
pub const QUEUE_CAPACITY: usize = 4096;
/// The most events one INSERT writes.
pub const BATCH_SIZE: usize = 200;
/// The largest hand-written refusal body the capture layer reads to find its
/// code; a larger or streaming body is stored without one.
pub const MAX_PARSED_BODY: usize = 16 * 1024;
/// The longest stored reason, in characters.
pub const MAX_REASON_CHARS: usize = 2000;
/// The longest stored message, route and request key, in characters.
const MAX_TEXT_CHARS: usize = 500;
/// The days an error reference is kept (`WELLFRIEND_ERROR_EVENT_RETENTION_DAYS`).
pub const DEFAULT_RETENTION_DAYS: i64 = 90;
/// The edge's context for a direct request to an `/api` path no route lists
/// (`wf_edge`, QF-3279): a scanner's probe, never stored.
pub const SCANNER_PROBE_CONTEXT: &str = "core-rs:edge:no-route";

/// Who the request authenticated as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActorKind {
    /// A signed-in customer or owner (`User`).
    User,
    /// An Employee Website session (`EmployeePortalSession`).
    Employee,
    /// A Developer API key (its public id only).
    ApiKey,
    /// A browser with a session cookie that did not authenticate.
    Guest,
    /// No credentials at all.
    Anonymous,
}

impl ActorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ActorKind::User => "user",
            ActorKind::Employee => "employee",
            ActorKind::ApiKey => "api_key",
            ActorKind::Guest => "guest",
            ActorKind::Anonymous => "anonymous",
        }
    }

    fn rank(self) -> u8 {
        match self {
            ActorKind::Anonymous => 0,
            ActorKind::Guest => 1,
            ActorKind::ApiKey | ActorKind::User => 2,
            ActorKind::Employee => 3,
        }
    }
}

/// The actor of one request: its kind, row id and public reference
/// (`WF-CUST-…`, the employee code, `wf_pub_…`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Actor {
    pub kind: ActorKind,
    pub id: Option<String>,
    pub reference: Option<String>,
}

/// What `ApiError::into_response` leaves on its response (an extension) for
/// the capture layer: the registry code, the route's own code when it differs,
/// the safe message and the server's reason (cause and context).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorDetail {
    pub code: String,
    pub reason_code: Option<String>,
    pub message: String,
    pub reason: Option<String>,
    pub context: Option<String>,
}

/// One stored error reference (`"ErrorEvent"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorEvent {
    pub reference_id: String,
    pub occurred_at: NaiveDateTime,
    /// `core` or `platform`.
    pub service: &'static str,
    /// `admin`, `employee`, `customer` or `developer`.
    pub surface: &'static str,
    pub method: String,
    pub route: String,
    pub status: u16,
    pub code: Option<String>,
    pub reason_code: Option<String>,
    pub message: Option<String>,
    pub reason: Option<String>,
    pub context: Option<String>,
    pub actor: Actor,
    pub session_ref: Option<String>,
    pub request_key: Option<String>,
    pub record_reference: Option<String>,
}

#[derive(Debug, Default)]
struct ScopeData {
    actor: Option<Actor>,
    request_key: Option<String>,
    record: Option<String>,
    /// QF-4980: a private Admin principal passed its session gate on this request.
    admin: bool,
}

/// The facts a request's handlers learn about it, read when it fails.
#[derive(Debug, Clone, Default)]
pub struct Scope(Arc<Mutex<ScopeData>>);

tokio::task_local! {
    static SCOPE: Scope;
}

impl Scope {
    fn with<R>(&self, f: impl FnOnce(&mut ScopeData) -> R) -> R {
        let mut data = self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        f(&mut data)
    }
}

fn in_scope(f: impl FnOnce(&mut ScopeData)) {
    let _ = SCOPE.try_with(|scope| scope.with(f));
}

/// The request authenticated as `kind` (`id` its row id, `reference` its
/// public reference). A stronger identity replaces a weaker one (an employee
/// session over the user it belongs to, a user over a guest); the first of
/// equal rank stays.
pub fn note_actor(kind: ActorKind, id: &str, reference: Option<&str>) {
    let actor = Actor {
        kind,
        id: clean(Some(id), 128),
        reference: clean(reference, 128),
    };
    in_scope(|data| {
        if data.actor.as_ref().is_none_or(|current| kind.rank() > current.kind.rank()) {
            data.actor = Some(actor);
        }
    });
}

/// The request's key (an audit note's `requestKey`, an idempotency key).
/// The first one stays.
pub fn note_request_key(key: &str) {
    let key = clean(Some(key), 200);
    in_scope(|data| {
        if data.request_key.is_none() {
            data.request_key = key;
        }
    });
}

/// QF-4980: the request is made by a private Admin principal whose session
/// passed the Admin gate (`require_admin_session_principal`). Only then does
/// a refusal of this request carry `adminDetail` (code, status, route, time,
/// context and the server's masked cause); a customer, employee or anonymous
/// caller never receives it.
pub fn note_admin_principal() {
    in_scope(|data| data.admin = true);
}

/// The record the request acted on (its canonical reference or public id).
pub fn note_record(reference: &str) {
    let reference = clean(Some(reference), 200);
    in_scope(|data| {
        if data.record.is_none() {
            data.record = reference;
        }
    });
}

fn clean(value: Option<&str>, max: usize) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.chars().filter(|c| !c.is_control()).take(max).collect())
}

/// The surface a path belongs to.
pub fn surface_of(path: &str) -> &'static str {
    let under = |prefix: &str| path == prefix || path.starts_with(&format!("{prefix}/"));
    if ["/api/admin", "/api/page-data/admin", "/admin", "/api/private-admin"].iter().any(|p| under(p)) {
        "admin"
    } else if [
        "/api/employee-portal",
        "/api/employee-access",
        "/api/employment",
        "/api/workspace",
        "/api/page-data/employee",
        "/api/page-data/employee-portal",
        "/api/page-data/workspace",
    ]
    .iter()
    .any(|p| under(p))
    {
        "employee"
    } else {
        "customer"
    }
}

/// Whether a request on `path` is captured: everything but the probes.
fn captured(path: &str) -> bool {
    !matches!(path, "/health" | "/healthz" | "/ready" | "/readyz" | "/metrics" | "/internal/core-rs/edge")
        && !path.starts_with("/internal/core-rs/health")
}

fn is_uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

fn is_cuid(value: &str) -> bool {
    (24..=32).contains(&value.len())
        && value.starts_with('c')
        && value.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// A path segment that is a record reference, not a secret: a canonical
/// `WF-…` reference or code, a UUID, a cuid, or a prefixed public id
/// (`doc_…`, `wf_usr_…`, `ref_…`).
fn reference_segment(segment: &str) -> bool {
    let upper = segment.to_ascii_uppercase();
    upper.starts_with("WF-")
        || is_uuid(segment)
        || is_cuid(segment)
        || segment
            .split_once('_')
            .is_some_and(|(prefix, rest)| (1..=8).contains(&prefix.len()) && prefix.bytes().all(|b| b.is_ascii_lowercase()) && !rest.is_empty())
}

/// The stored route: the path without its query, with e-mail addresses and
/// token-like segments (20 or more URL-safe characters that are not a
/// record reference) replaced, so a link token or reset code in a path is
/// never stored.
pub fn safe_route(path: &str) -> String {
    let path = path.split('?').next().unwrap_or("");
    let masked: Vec<String> = path
        .split('/')
        .map(|segment| {
            let decoded = percent_encoding::percent_decode_str(segment).decode_utf8_lossy();
            if decoded.contains('@') {
                ":email".to_owned()
            } else if decoded.len() >= 20
                && decoded.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
                && !reference_segment(&decoded)
            {
                ":token".to_owned()
            } else {
                segment.to_owned()
            }
        })
        .collect();
    masked.join("/").chars().take(MAX_TEXT_CHARS).collect()
}

/// The first record reference in a path (`WF-…`, a prefixed public id), the
/// linked record when the handler named none.
pub fn record_in_path(path: &str) -> Option<String> {
    path.split('?')
        .next()
        .unwrap_or("")
        .split('/')
        .skip(1)
        .map(|segment| percent_encoding::percent_decode_str(segment).decode_utf8_lossy().into_owned())
        .find(|segment| {
            let upper = segment.to_ascii_uppercase();
            (upper.starts_with("WF-") && upper.len() >= 8 && upper.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
                || (segment.contains('_') && reference_segment(segment) && segment.len() >= 8)
        })
}

/// Masks credentials in a logged cause before it is stored: the user and
/// password of a URL, a bearer or basic credential, the value of a
/// `password=`, `secret=`, `token=`, `key=` pair, and a Developer API secret.
pub fn redact_reason(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    // `scheme://user:pass@host` → `scheme://***@host`.
    while let Some(index) = rest.find("://") {
        let (head, tail) = rest.split_at(index + 3);
        out.push_str(head);
        let end = tail.find(|c: char| c.is_whitespace() || c == '/' || c == '"' || c == '\'').unwrap_or(tail.len());
        match tail[..end].rfind('@') {
            Some(at) => {
                out.push_str("***");
                out.push_str(&tail[at..end]);
            }
            None => out.push_str(&tail[..end]),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    let mut words: Vec<String> = Vec::new();
    let mut mask_next = false;
    for word in out.split(' ') {
        if mask_next && !word.is_empty() {
            words.push("***".to_owned());
            mask_next = false;
            continue;
        }
        let lower = word.to_ascii_lowercase();
        if lower == "bearer" || lower == "basic" {
            mask_next = true;
            words.push(word.to_owned());
            continue;
        }
        if lower.starts_with("wf_sec_") || lower.contains(".wf_sec_") {
            words.push("***".to_owned());
            continue;
        }
        let masked = match word.split_once(['=', ':']) {
            Some((name, secret))
                if !secret.is_empty()
                    && crate::audit_note::is_sensitive_field(name.trim_matches(|c: char| !c.is_ascii_alphanumeric())) =>
            {
                let separator = &word[name.len()..name.len() + 1];
                format!("{name}{separator}***")
            }
            _ => word.to_owned(),
        };
        words.push(masked);
    }
    words.join(" ").chars().take(MAX_REASON_CHARS).collect()
}

/// The request key a client sent in a header.
fn header_request_key(headers: &HeaderMap) -> Option<String> {
    ["idempotency-key", "x-idempotency-key", "x-request-key"]
        .iter()
        .find_map(|name| headers.get(*name).and_then(|value| value.to_str().ok()))
        .and_then(|value| clean(Some(value), 200))
}

/// The Developer API key's public id (`wf_pub_…`) of an `Authorization`
/// header, never its secret.
pub fn api_key_public_id(headers: &HeaderMap) -> Option<String> {
    let authorization = headers.get(axum::http::header::AUTHORIZATION)?.to_str().ok()?;
    let token = authorization.trim().strip_prefix("Bearer ").unwrap_or(authorization).trim();
    token
        .split('.')
        .find(|part| part.starts_with("wf_pub_") && part.len() <= 64 && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
        .map(str::to_owned)
}

/// The code, route code and message of a JSON refusal body (flat
/// `{ code, message, reasonCode }` or developer `{ error: { code, message } }`).
pub fn detail_of_body(body: &Value) -> Option<ErrorDetail> {
    let nested = body.get("error").filter(|value| value.is_object());
    let text = |key: &str| {
        nested
            .and_then(|error| error.get(key))
            .or_else(|| body.get(key))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let code = text("code").or_else(|| body.get("error").and_then(Value::as_str).filter(|value| is_code(value)).map(str::to_owned))?;
    let message = text("message")
        .or_else(|| body.get("error").and_then(Value::as_str).filter(|value| !is_code(value)).map(str::to_owned))
        .unwrap_or_default();
    Some(ErrorDetail {
        code,
        reason_code: text("reasonCode"),
        message,
        reason: None,
        context: None,
    })
}

fn is_code(value: &str) -> bool {
    (3..=64).contains(&value.len())
        && value.as_bytes()[0].is_ascii_uppercase()
        && value.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

/// The refusal detail of a response: the extension `ApiError` left, else the
/// parsed small JSON body (the response is rebuilt with the same bytes).
async fn detail_of_response(response: Response) -> (Response, Option<ErrorDetail>) {
    if let Some(detail) = response.extensions().get::<ErrorDetail>().cloned() {
        return (response, Some(detail));
    }
    let json = response
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("json"));
    let small = response.body().size_hint().exact().is_some_and(|size| size as usize <= MAX_PARSED_BODY);
    if !json || !small {
        return (response, None);
    }
    let (parts, body) = response.into_parts();
    match axum::body::to_bytes(body, MAX_PARSED_BODY).await {
        Ok(bytes) => {
            let detail = serde_json::from_slice::<Value>(&bytes).ok().as_ref().and_then(detail_of_body);
            (Response::from_parts(parts, Body::from(bytes)), detail)
        }
        Err(_) => (Response::from_parts(parts, Body::empty()), None),
    }
}

/// The input of [`event`]: what the capture layer knows about one failed request.
pub struct Observed<'a> {
    pub service: &'static str,
    pub surface: &'static str,
    pub method: &'a str,
    pub path: &'a str,
    pub status: u16,
    pub reference_id: &'a str,
    pub detail: Option<ErrorDetail>,
    pub actor: Option<Actor>,
    pub session_ref: Option<String>,
    pub request_key: Option<String>,
    pub record: Option<String>,
}

/// The stored event of one failed request.
pub fn event(observed: Observed<'_>) -> ErrorEvent {
    let detail = observed.detail;
    let actor = observed.actor.unwrap_or_else(|| Actor {
        kind: if observed.session_ref.is_some() { ActorKind::Guest } else { ActorKind::Anonymous },
        id: None,
        reference: None,
    });
    ErrorEvent {
        reference_id: observed.reference_id.chars().take(128).collect(),
        occurred_at: crate::time::now(),
        service: observed.service,
        surface: observed.surface,
        method: observed.method.chars().take(16).collect(),
        route: safe_route(observed.path),
        status: observed.status,
        code: detail.as_ref().map(|d| d.code.chars().take(64).collect()),
        reason_code: detail.as_ref().and_then(|d| d.reason_code.clone()).filter(|code| is_code(code)),
        message: detail.as_ref().map(|d| d.message.chars().take(MAX_TEXT_CHARS).collect()).filter(|m: &String| !m.is_empty()),
        reason: detail.as_ref().and_then(|d| d.reason.as_deref()).map(redact_reason).filter(|r| !r.is_empty()),
        context: detail.as_ref().and_then(|d| d.context.clone()),
        actor,
        session_ref: observed.session_ref,
        request_key: observed.request_key,
        record_reference: observed.record.or_else(|| record_in_path(observed.path)),
    }
}

/// The core router's outermost layer (see the module documentation).
pub async fn capture(request: Request, next: Next) -> Response {
    let path = request.uri().path().to_owned();
    if !captured(&path) {
        return next.run(request).await;
    }
    let method = request.method().as_str().to_owned();
    let session_ref = crate::audit_note::RequestFacts::from_headers(request.headers()).session;
    let header_key = header_request_key(request.headers());
    let scope = Scope::default();
    let response = SCOPE.scope(scope.clone(), next.run(request)).await;
    let status = response.status().as_u16();
    if status < 400 {
        return response;
    }
    let Some(reference) = response
        .headers()
        .get(ERROR_REFERENCE_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
    else {
        return response;
    };
    let (response, detail) = detail_of_response(response).await;
    // An internet scanner's probe of an /api path no route lists (QF-3279) is
    // not a refusal anyone quotes; it would only fill the store.
    if detail.as_ref().and_then(|detail| detail.context.as_deref()) == Some(SCANNER_PROBE_CONTEXT) {
        return response;
    }
    let (actor, request_key, record, admin) =
        scope.with(|data| (data.actor.take(), data.request_key.take(), data.record.take(), data.admin));
    let stored = event(Observed {
        service: "core",
        surface: surface_of(&path),
        method: &method,
        path: &path,
        status,
        reference_id: &reference,
        detail,
        actor,
        session_ref,
        request_key: request_key.or(header_key),
        record,
    });
    let response = if admin { attach_admin_detail(response, &stored).await } else { response };
    enqueue(stored);
    response
}

/// QF-4980: the `adminDetail` object an Admin principal's refusal carries.
/// Everything in it is already stored in the error reference store: the
/// registry and route codes, the status, method, masked route, time, context
/// and the masked cause. Never a token, cookie, query string or body.
pub fn admin_detail(event: &ErrorEvent) -> Value {
    serde_json::json!({
        "code": event.code,
        "reasonCode": event.reason_code,
        "httpStatus": event.status,
        "referenceId": event.reference_id,
        "method": event.method,
        "route": event.route,
        "occurredAt": event.occurred_at.and_utc().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "surface": event.surface,
        "context": event.context,
        "cause": event.reason,
        "message": event.message,
    })
}

/// QF-4980: the same JSON refusal with `adminDetail` added (a flat body at
/// its top level, a developer body inside `error`). A body that is not a
/// small JSON object is passed on unchanged.
pub async fn attach_admin_detail(response: Response, event: &ErrorEvent) -> Response {
    let json = response
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("json"));
    let small = response.body().size_hint().exact().is_some_and(|size| size as usize <= MAX_PARSED_BODY);
    if !json || !small {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, MAX_PARSED_BODY).await else {
        return Response::from_parts(parts, Body::empty());
    };
    let Ok(mut value) = serde_json::from_slice::<Value>(&bytes) else {
        return Response::from_parts(parts, Body::from(bytes));
    };
    let target = match value.get_mut("error") {
        Some(nested) if nested.is_object() => nested,
        _ => &mut value,
    };
    let Some(object) = target.as_object_mut() else {
        return Response::from_parts(parts, Body::from(bytes));
    };
    object.insert("adminDetail".into(), admin_detail(event));
    let Ok(rewritten) = serde_json::to_vec(&value) else {
        return Response::from_parts(parts, Body::from(bytes));
    };
    parts.headers.remove(axum::http::header::CONTENT_LENGTH);
    Response::from_parts(parts, Body::from(rewritten))
}

/// The platform API's capture (its handlers run on their own task, so the
/// actor is its key's public id from the `Authorization` header).
pub fn capture_platform(method: &str, path: &str, headers: &HeaderMap, status: u16, reference: &str, body: Option<&[u8]>) {
    if status < 400 || !captured(path) {
        return;
    }
    let detail = body.and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok()).as_ref().and_then(detail_of_body);
    let actor = api_key_public_id(headers).map(|public_id| Actor { kind: ActorKind::ApiKey, id: None, reference: Some(public_id) });
    enqueue(event(Observed {
        service: "platform",
        surface: "developer",
        method,
        path,
        status,
        reference_id: reference,
        detail,
        actor,
        session_ref: None,
        request_key: header_request_key(headers),
        record: None,
    }));
}

/// The queue counters, served by `GET /api/admin/search?…` as `errorStore`.
#[derive(Debug, Default)]
pub struct Stats {
    pub queued: AtomicU64,
    pub dropped: AtomicU64,
    pub written: AtomicU64,
    pub failed: AtomicU64,
    pub unstarted: AtomicU64,
    last_drop_log: AtomicU64,
}

/// A snapshot of [`Stats`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatsSnapshot {
    pub queued: u64,
    pub dropped: u64,
    pub written: u64,
    pub failed: u64,
    pub unstarted: u64,
}

impl Stats {
    pub fn snapshot(&self) -> StatsSnapshot {
        StatsSnapshot {
            queued: self.queued.load(Ordering::Relaxed),
            dropped: self.dropped.load(Ordering::Relaxed),
            written: self.written.load(Ordering::Relaxed),
            failed: self.failed.load(Ordering::Relaxed),
            unstarted: self.unstarted.load(Ordering::Relaxed),
        }
    }
}

/// What [`Sink::offer`] did with an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offered {
    Queued,
    /// The queue was full (or its writer gone): dropped and counted.
    Dropped,
}

/// The sending side of the bounded queue.
#[derive(Debug, Clone)]
pub struct Sink {
    tx: mpsc::Sender<ErrorEvent>,
    pub stats: Arc<Stats>,
}

impl Sink {
    /// A queue of `capacity` and its receiver.
    pub fn bounded(capacity: usize) -> (Sink, mpsc::Receiver<ErrorEvent>) {
        let (tx, rx) = mpsc::channel(capacity.max(1));
        (Sink { tx, stats: Arc::new(Stats::default()) }, rx)
    }

    /// Never waits: a full queue drops the event, counts it and logs it at
    /// most once a minute.
    pub fn offer(&self, event: ErrorEvent) -> Offered {
        match self.tx.try_send(event) {
            Ok(()) => {
                self.stats.queued.fetch_add(1, Ordering::Relaxed);
                Offered::Queued
            }
            Err(error) => {
                let dropped = self.stats.dropped.fetch_add(1, Ordering::Relaxed) + 1;
                let now = chrono::Utc::now().timestamp().max(0) as u64;
                let last = self.stats.last_drop_log.load(Ordering::Relaxed);
                if now.saturating_sub(last) >= 60
                    && self.stats.last_drop_log.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_ok()
                {
                    let reference = match &error {
                        mpsc::error::TrySendError::Full(event) | mpsc::error::TrySendError::Closed(event) => event.reference_id.clone(),
                    };
                    tracing::warn!(
                        event = "error_event_dropped",
                        code = "ERROR_EVENT_QUEUE_FULL",
                        dropped_total = dropped,
                        reference_id = %reference,
                        capacity = QUEUE_CAPACITY,
                        "the error reference queue is full; this reference is in the journal only"
                    );
                }
                Offered::Dropped
            }
        }
    }
}

static SINK: OnceLock<Sink> = OnceLock::new();
static UNSTARTED: AtomicU64 = AtomicU64::new(0);

/// Queues one event for the writer. Never waits.
pub fn enqueue(event: ErrorEvent) {
    match SINK.get() {
        Some(sink) => {
            sink.offer(event);
        }
        None => {
            UNSTARTED.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// The process's queue counters.
pub fn stats() -> StatsSnapshot {
    let mut snapshot = SINK.get().map(|sink| sink.stats.snapshot()).unwrap_or(StatsSnapshot {
        queued: 0,
        dropped: 0,
        written: 0,
        failed: 0,
        unstarted: 0,
    });
    snapshot.unstarted = UNSTARTED.load(Ordering::Relaxed);
    snapshot
}

/// Starts the writer of this process (once; later calls do nothing).
pub fn start(pool: PgPool) {
    if SINK.get().is_some() {
        return;
    }
    let (sink, rx) = Sink::bounded(QUEUE_CAPACITY);
    let stats = sink.stats.clone();
    if SINK.set(sink).is_ok() {
        tokio::spawn(run_writer(pool, rx, stats));
    }
}

/// Drains `rx` in batches of up to [`BATCH_SIZE`] until every sender is gone.
pub async fn run_writer(pool: PgPool, mut rx: mpsc::Receiver<ErrorEvent>, stats: Arc<Stats>) {
    let mut batch = Vec::with_capacity(BATCH_SIZE);
    while let Some(first) = rx.recv().await {
        batch.push(first);
        while batch.len() < BATCH_SIZE {
            match rx.try_recv() {
                Ok(next) => batch.push(next),
                Err(_) => break,
            }
        }
        match write(&pool, &batch).await {
            Ok(written) => {
                stats.written.fetch_add(written, Ordering::Relaxed);
            }
            Err(error) => {
                stats.failed.fetch_add(batch.len() as u64, Ordering::Relaxed);
                tracing::error!(
                    event = "error_event_write_failed",
                    code = "ERROR_EVENT_WRITE_FAILED",
                    count = batch.len(),
                    first_reference_id = %batch[0].reference_id,
                    error = %error,
                    "the error references of this batch were not stored; they are in the journal"
                );
            }
        }
        batch.clear();
    }
}

/// Writes `events` in one statement; answers the rows written.
pub async fn write(pool: &PgPool, events: &[ErrorEvent]) -> Result<u64, sqlx::Error> {
    if events.is_empty() {
        return Ok(0);
    }
    let column = |f: &dyn Fn(&ErrorEvent) -> Option<String>| events.iter().map(f).collect::<Vec<Option<String>>>();
    let ids: Vec<String> = events.iter().map(|_| crate::ids::row_id()).collect();
    let references: Vec<String> = events.iter().map(|e| e.reference_id.clone()).collect();
    let at: Vec<NaiveDateTime> = events.iter().map(|e| e.occurred_at).collect();
    let status: Vec<i32> = events.iter().map(|e| i32::from(e.status)).collect();
    let result = sqlx::query(
        r#"INSERT INTO "ErrorEvent" (id, "referenceId", "referenceKey", "occurredAt", service, surface, method, route,
             status, code, "reasonCode", message, reason, context, "actorType", "actorId", "actorReference",
             "sessionRef", "requestKey", "recordReference", "createdAt")
           SELECT t.id, t.reference, lower(t.reference), t.at, t.service, t.surface, t.method, t.route, t.status, t.code,
             t.reason_code, t.message, t.reason, t.context, t.actor_type, t.actor_id, t.actor_reference, t.session_ref,
             t.request_key, t.record_reference, LOCALTIMESTAMP(3)
           FROM UNNEST($1::text[], $2::text[], $3::timestamp(3)[], $4::text[], $5::text[], $6::text[], $7::text[],
             $8::int4[], $9::text[], $10::text[], $11::text[], $12::text[], $13::text[], $14::text[], $15::text[],
             $16::text[], $17::text[], $18::text[], $19::text[])
             AS t(id, reference, at, service, surface, method, route, status, code, reason_code, message, reason, context,
                  actor_type, actor_id, actor_reference, session_ref, request_key, record_reference)"#,
    )
    .bind(&ids)
    .bind(&references)
    .bind(&at)
    .bind(column(&|e| Some(e.service.to_owned())))
    .bind(column(&|e| Some(e.surface.to_owned())))
    .bind(column(&|e| Some(e.method.clone())))
    .bind(column(&|e| Some(e.route.clone())))
    .bind(&status)
    .bind(column(&|e| e.code.clone()))
    .bind(column(&|e| e.reason_code.clone()))
    .bind(column(&|e| e.message.clone()))
    .bind(column(&|e| e.reason.clone()))
    .bind(column(&|e| e.context.clone()))
    .bind(column(&|e| Some(e.actor.kind.as_str().to_owned())))
    .bind(column(&|e| e.actor.id.clone()))
    .bind(column(&|e| e.actor.reference.clone()))
    .bind(column(&|e| e.session_ref.clone()))
    .bind(column(&|e| e.request_key.clone()))
    .bind(column(&|e| e.record_reference.clone()))
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::http::{HeaderValue, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::get;
    use tower::ServiceExt;

    fn sample(reference: &str) -> ErrorEvent {
        event(Observed {
            service: "core",
            surface: "admin",
            method: "GET",
            path: "/api/admin/tickets/WF-TKT-0001234",
            status: 404,
            reference_id: reference,
            detail: None,
            actor: None,
            session_ref: None,
            request_key: None,
            record: None,
        })
    }

    #[test]
    fn a_full_queue_drops_counts_and_never_waits() {
        let (sink, mut rx) = Sink::bounded(2);
        assert_eq!(sink.offer(sample("ref_1")), Offered::Queued);
        assert_eq!(sink.offer(sample("ref_2")), Offered::Queued);
        assert_eq!(sink.offer(sample("ref_3")), Offered::Dropped);
        assert_eq!(sink.offer(sample("ref_4")), Offered::Dropped);
        let stats = sink.stats.snapshot();
        assert_eq!((stats.queued, stats.dropped), (2, 2));
        assert_eq!(rx.try_recv().unwrap().reference_id, "ref_1");
    }

    #[test]
    fn routes_never_keep_queries_tokens_or_emails() {
        assert_eq!(safe_route("/api/admin/tickets/WF-TKT-0001234?q=mary@x.com"), "/api/admin/tickets/WF-TKT-0001234");
        assert_eq!(safe_route("/api/links/AbCdEfGhIjKlMnOpQrStUvWxYz012345/open"), "/api/links/:token/open");
        assert_eq!(safe_route("/api/admin/customers/mary%40example.com"), "/api/admin/customers/:email");
        assert_eq!(safe_route("/api/document-platform/documents/doc_AbCdEfGhIjKlMnOpQrStUvWx"), "/api/document-platform/documents/doc_AbCdEfGhIjKlMnOpQrStUvWx");
        assert_eq!(safe_route("/api/admin/x/cjld2cjxh0000qzrmn831i7rn"), "/api/admin/x/cjld2cjxh0000qzrmn831i7rn");
        assert_eq!(safe_route("/api/admin/x/21988bb7-012d-4c41-a452-6b78d370518b"), "/api/admin/x/21988bb7-012d-4c41-a452-6b78d370518b");
        assert_eq!(record_in_path("/api/admin/tickets/WF-TKT-0001234/reply").as_deref(), Some("WF-TKT-0001234"));
        assert_eq!(record_in_path("/api/document-platform/documents/doc_AbCdEfGh/versions").as_deref(), Some("doc_AbCdEfGh"));
        assert_eq!(record_in_path("/api/admin/search"), None);
    }

    #[test]
    fn reasons_lose_their_credentials() {
        assert_eq!(
            redact_reason("connect postgres://wf:hunter2@db:5432/wf failed"),
            "connect postgres://***@db:5432/wf failed"
        );
        assert_eq!(redact_reason("Authorization: Bearer abc.def"), "Authorization: Bearer ***");
        assert_eq!(redact_reason("password=hunter2 token:xyz user=7"), "password=*** token:*** user=7");
        assert_eq!(redact_reason("key wf_v2_live.wf_pub_a.wf_sec_b"), "key ***");
        assert_eq!(redact_reason(&"x".repeat(3000)).chars().count(), MAX_REASON_CHARS);
    }

    #[test]
    fn surfaces_follow_the_path() {
        assert_eq!(surface_of("/api/admin/search"), "admin");
        assert_eq!(surface_of("/api/page-data/admin/customers"), "admin");
        assert_eq!(surface_of("/api/employee-portal/leave"), "employee");
        assert_eq!(surface_of("/api/billing/checkout"), "customer");
        assert_eq!(surface_of("/api/administrator"), "customer");
    }

    #[test]
    fn hand_written_and_developer_bodies_name_their_code() {
        let flat = serde_json::json!({ "ok": false, "code": "STALE_STATUS", "message": "Refresh first." });
        assert_eq!(detail_of_body(&flat).unwrap().code, "STALE_STATUS");
        let developer = serde_json::json!({ "error": { "code": "NOT_FOUND", "message": "No such document.", "referenceId": "ref_1" } });
        let detail = detail_of_body(&developer).unwrap();
        assert_eq!((detail.code.as_str(), detail.message.as_str()), ("NOT_FOUND", "No such document."));
        let legacy = serde_json::json!({ "error": "FORBIDDEN" });
        assert_eq!(detail_of_body(&legacy).unwrap().code, "FORBIDDEN");
        assert!(detail_of_body(&serde_json::json!({ "items": [] })).is_none());
    }

    #[test]
    fn api_keys_name_only_their_public_id() {
        let mut headers = HeaderMap::new();
        headers.insert("authorization", HeaderValue::from_static("Bearer wf_v2_live.wf_pub_abcdefghijklmnopqrstuv.wf_sec_abcdefghijklmnopqrstuvwxyz0123456789"));
        assert_eq!(api_key_public_id(&headers).as_deref(), Some("wf_pub_abcdefghijklmnopqrstuv"));
        headers.insert("authorization", HeaderValue::from_static("Bearer nope"));
        assert_eq!(api_key_public_id(&headers), None);
    }

    /// The capture layer reads the refusal, the actor and the request key
    /// the handler noted, and leaves the response unchanged.
    #[tokio::test]
    async fn the_capture_layer_records_one_event_per_refusal() {
        async fn refuse() -> Response {
            note_actor(ActorKind::Guest, "guest", None);
            note_actor(ActorKind::User, "user_1", Some("WF-CUST-0000001"));
            note_actor(ActorKind::Guest, "guest_2", None);
            note_request_key("rk-42");
            crate::errors::ApiError::new("TICKET_MERGE_STALE", "21988bb7-012d-4c41-a452-6b78d370518b")
                .status(409)
                .context("support:merge")
                .cause("stale row password=hunter2")
                .into_response()
        }
        async fn plain() -> Response {
            let mut response = (StatusCode::BAD_REQUEST, axum::Json(serde_json::json!({ "ok": false, "code": "STALE_STATUS", "message": "Refresh." }))).into_response();
            response.headers_mut().insert(ERROR_REFERENCE_HEADER, HeaderValue::from_static("ref_plain_000001"));
            response
        }
        let (sink, mut rx) = Sink::bounded(8);
        let _ = SINK.set(sink);
        let app = Router::new()
            .route("/api/admin/tickets/{id}/merge", get(refuse))
            .route("/api/plain", get(plain))
            .route("/api/ok", get(|| async { "ok" }))
            .route(
                "/api/env",
                get(|| async { crate::errors::ApiError::new("NOT_FOUND", "ref_probe_00000001").context(SCANNER_PROBE_CONTEXT).into_response() }),
            )
            .layer(axum::middleware::from_fn(capture));
        let response = app
            .clone()
            .oneshot(Request::builder().uri("/api/admin/tickets/WF-TKT-0001234/merge?x=1").header("cookie", "wf_session=abc").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = axum::body::to_bytes(response.into_body(), 1 << 16).await.unwrap();
        assert!(String::from_utf8_lossy(&body).contains("TICKET_MERGE_STALE"));
        let stored = rx.recv().await.unwrap();
        assert_eq!(stored.reference_id, "21988bb7-012d-4c41-a452-6b78d370518b");
        assert_eq!((stored.surface, stored.status, stored.code.as_deref()), ("admin", 409, Some("CONFLICT")));
        assert_eq!(stored.reason_code.as_deref(), Some("TICKET_MERGE_STALE"));
        assert_eq!(stored.reason.as_deref(), Some("stale row password=***"));
        assert_eq!(stored.context.as_deref(), Some("support:merge"));
        assert_eq!(stored.route, "/api/admin/tickets/WF-TKT-0001234/merge");
        assert_eq!(stored.actor, Actor { kind: ActorKind::User, id: Some("user_1".into()), reference: Some("WF-CUST-0000001".into()) });
        assert_eq!(stored.request_key.as_deref(), Some("rk-42"));
        assert_eq!(stored.record_reference.as_deref(), Some("WF-TKT-0001234"));
        assert!(stored.session_ref.as_deref().is_some_and(|s| s.starts_with("sess_")));

        let response = app.clone().oneshot(Request::builder().uri("/api/plain").header("idempotency-key", "idem-7").body(Body::empty()).unwrap()).await.unwrap();
        let body = axum::body::to_bytes(response.into_body(), 1 << 16).await.unwrap();
        assert!(String::from_utf8_lossy(&body).contains("STALE_STATUS"), "the body is passed on unchanged");
        let stored = rx.recv().await.unwrap();
        assert_eq!((stored.code.as_deref(), stored.request_key.as_deref()), (Some("STALE_STATUS"), Some("idem-7")));
        assert_eq!(stored.actor.kind, ActorKind::Anonymous);

        let response = app.clone().oneshot(Request::builder().uri("/api/ok").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(rx.try_recv().is_err(), "a success is never stored");
        let probe = app.clone().oneshot(Request::builder().uri("/api/env").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(probe.status(), StatusCode::NOT_FOUND);
        assert!(rx.try_recv().is_err(), "a scanner's probe is not stored");
    }

    /// QF-4980: only a request whose Admin session passed the gate is marked.
    #[tokio::test]
    async fn only_an_admin_principal_marks_its_scope() {
        let customer = Scope::default();
        SCOPE.scope(customer.clone(), async { note_actor(ActorKind::User, "user_1", Some("WF-CUST-0000001")) }).await;
        assert!(!customer.with(|data| data.admin), "a customer request is never marked");
        let admin = Scope::default();
        SCOPE.scope(admin.clone(), async { note_admin_principal() }).await;
        assert!(admin.with(|data| data.admin));
        // Outside a request scope the call is a no-op and never panics.
        note_admin_principal();
    }

    /// QF-4980: the Admin detail rides inside the same refusal (flat and
    /// developer bodies), with the masked cause and never the query string.
    #[tokio::test]
    async fn admin_detail_is_added_to_the_refusal_body() {
        let mut stored = event(Observed {
            service: "core",
            surface: "admin",
            method: "POST",
            path: "/api/admin/tickets/WF-TKT-0001234/merge?token=abc",
            status: 409,
            reference_id: "21988bb7-012d-4c41-a452-6b78d370518b",
            detail: Some(ErrorDetail {
                code: "CONFLICT".into(),
                reason_code: Some("TICKET_MERGE_STALE".into()),
                message: "The record changed.".into(),
                reason: Some("stale row password=hunter2".into()),
                context: Some("support:merge".into()),
            }),
            actor: None,
            session_ref: None,
            request_key: None,
            record: None,
        });
        stored.occurred_at = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap().naive_utc();
        let flat = crate::errors::ApiError::new("TICKET_MERGE_STALE", "21988bb7-012d-4c41-a452-6b78d370518b").status(409).into_response();
        let response = attach_admin_detail(flat, &stored).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body: Value = serde_json::from_slice(&axum::body::to_bytes(response.into_body(), 1 << 16).await.unwrap()).unwrap();
        let detail = &body["adminDetail"];
        assert_eq!(detail["reasonCode"], "TICKET_MERGE_STALE");
        assert_eq!(detail["httpStatus"], 409);
        assert_eq!(detail["method"], "POST");
        assert_eq!(detail["route"], "/api/admin/tickets/WF-TKT-0001234/merge");
        assert_eq!(detail["context"], "support:merge");
        assert_eq!(detail["cause"], "stale row password=***");
        assert_eq!(detail["occurredAt"], "2027-01-15T08:00:00.000Z");
        let text = body.to_string();
        assert!(!text.contains("hunter2") && !text.contains("token=abc"), "no secret or query string: {text}");

        let developer = crate::errors::ApiError::new("NOT_FOUND", "ref_dev_000000001").developer().into_response();
        let response = attach_admin_detail(developer, &sample("ref_dev_000000001")).await;
        let body: Value = serde_json::from_slice(&axum::body::to_bytes(response.into_body(), 1 << 16).await.unwrap()).unwrap();
        assert_eq!(body["error"]["adminDetail"]["httpStatus"], 404);

        let plain = (StatusCode::BAD_GATEWAY, "upstream down").into_response();
        let response = attach_admin_detail(plain, &sample("ref_plain_00000002")).await;
        let body = axum::body::to_bytes(response.into_body(), 1 << 16).await.unwrap();
        assert_eq!(&body[..], b"upstream down", "a non-JSON body is passed on unchanged");
    }
}

