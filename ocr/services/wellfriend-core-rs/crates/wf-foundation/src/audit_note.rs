//! Batch 17 (QF-3725): the complete audit note every `AuditLog` row carries in
//! `metadata.note`, whichever writer recorded it.
//!
//! `AuditLog` has columns for the actor, the action, the target and the
//! reason, and a free `metadata` object. Each writer used to put the rest
//! (before → after, the request key, the session, the result, linked records)
//! into `metadata` its own way, or not at all, so the audit views could not
//! show a field diff or who acted from where. Every shared writer now passes
//! what it knows to [`Note::attach`], which adds one object of a fixed shape under `auditNote`:
//!
//! ```json
//! { "v": 1,
//!   "actor":  { "role", "employeeCode", "roleId", "email", "publicUserId" },
//!   "record": { "type", "id", "publicId" },
//!   "changes": [ { "field", "before", "after" } ],
//!   "reason": "…",
//!   "from":   { "sessionId", "device", "ip" },
//!   "result": "applied" | "replayed" | "refused" | "failed",
//!   "links":  [ { "type", "id" } ],
//!   "requestKey": "…" }
//! ```
//!
//! What the writer did not pass is derived from the metadata it already
//! records: `changes` from an explicit list or from `before`/`after`,
//! `previous*`/`resulting*`, `from*`/`to*`, `old*`/`new*` pairs; the request key
//! from `requestId`/`requestKey`/`idempotencyKey`; linked records from the other
//! `*Id`/`*Ref` keys; the employee code, role and session from the employee
//! writer's keys. The session and device of the request come from the request
//! scope ([`request_scope`], a layer on the core's router): a short hash of the
//! session cookie (never the token) and a summary of the user agent.
//!
//! Values of sensitive fields (passwords, secrets, tokens, keys) are redacted
//! in `changes` the way the audit writers redact metadata keys.

use axum::extract::Request;
use axum::middleware::Next;
use axum::response::Response;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// `auditNote`, never `note`: many writers record a `note` of their own (an OCR review note, a
/// proposal note), which the audit note must not overwrite.
pub const NOTE_KEY: &str = "auditNote";
pub const NOTE_VERSION: u64 = 1;

const SENSITIVE_PARTS: [&str; 17] = [
    "password", "passcode", "secret", "token", "cookie", "credential", "authorization", "apikey", "privatekey",
    "databaseurl", "redisurl", "smtp", "otpcode", "backupcode", "pepper", "hash", "iban",
];

/// A field whose value never goes into an audit note in clear (the writers' metadata rule, plus codes and hashes).
pub fn is_sensitive_field(field: &str) -> bool {
    let folded: String = field.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
    SENSITIVE_PARTS.iter().any(|part| folded.contains(part))
}

/// What the request in flight tells an audit writer: its session (a short
/// hash of the session cookie) and device (the user agent's summary).
#[derive(Debug, Clone, Default)]
pub struct RequestFacts {
    pub session: Option<String>,
    pub device: Option<String>,
    pub user_agent: Option<String>,
}

tokio::task_local! {
    static REQUEST: RequestFacts;
}

impl RequestFacts {
    pub fn from_headers(headers: &axum::http::HeaderMap) -> Self {
        let user_agent = headers
            .get(axum::http::header::USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(|v| v.chars().take(512).collect::<String>());
        let session = headers
            .get_all(axum::http::header::COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(';'))
            .map(str::trim)
            .find(|pair| {
                pair.split_once('=').is_some_and(|(name, value)| {
                    name.to_ascii_lowercase().contains("session") && !value.is_empty()
                })
            })
            .map(session_reference);
        Self {
            session,
            device: user_agent.as_deref().map(device_summary),
            user_agent,
        }
    }
}

/// `sess_` and 16 hex characters of SHA-256 over the cookie pair: stable for
/// one session, never the token.
pub fn session_reference(cookie_pair: &str) -> String {
    let digest = Sha256::digest(format!("wellfriend-audit-session/v1:{cookie_pair}").as_bytes());
    format!("sess_{}", &hex_lower(&digest)[..16])
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The core router's layer: every handler runs inside the request's facts.
pub async fn request_scope(request: Request, next: Next) -> Response {
    let facts = RequestFacts::from_headers(request.headers());
    REQUEST.scope(facts, next.run(request)).await
}

/// The facts of the request in flight, when there is one (a worker has none).
pub fn current_request() -> Option<RequestFacts> {
    REQUEST.try_with(Clone::clone).ok()
}

/// "Chrome 131 on Windows", "Safari 18 on iPhone", "curl 8": short, no build numbers.
pub fn device_summary(user_agent: &str) -> String {
    let ua = user_agent;
    let version = |marker: &str| -> Option<String> {
        let start = ua.find(marker)? + marker.len();
        let digits: String = ua[start..].chars().take_while(char::is_ascii_digit).collect();
        (!digits.is_empty()).then_some(digits)
    };
    let browser = if let Some(v) = version("Edg/") {
        format!("Edge {v}")
    } else if let Some(v) = version("OPR/") {
        format!("Opera {v}")
    } else if let Some(v) = version("Firefox/") {
        format!("Firefox {v}")
    } else if let Some(v) = version("CriOS/").or_else(|| version("Chrome/")) {
        format!("Chrome {v}")
    } else if ua.contains("Safari/") {
        version("Version/").map_or_else(|| "Safari".to_owned(), |v| format!("Safari {v}"))
    } else if let Some(v) = version("curl/") {
        format!("curl {v}")
    } else {
        ua.split(['/', ' ']).next().unwrap_or("Unknown").chars().take(32).collect()
    };
    let os = if ua.contains("iPhone") {
        Some("iPhone")
    } else if ua.contains("iPad") {
        Some("iPad")
    } else if ua.contains("Android") {
        Some("Android")
    } else if ua.contains("Windows") {
        Some("Windows")
    } else if ua.contains("Mac OS X") || ua.contains("Macintosh") {
        Some("macOS")
    } else if ua.contains("CrOS") {
        Some("ChromeOS")
    } else if ua.contains("Linux") {
        Some("Linux")
    } else {
        None
    };
    match os {
        Some(os) => format!("{browser} on {os}"),
        None => browser,
    }
}

/// Who acted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Owner,
    Employee,
    Customer,
    Candidate,
    System,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Owner => "owner",
            Role::Employee => "employee",
            Role::Customer => "customer",
            Role::Candidate => "candidate",
            Role::System => "system",
        }
    }

    /// The role an action name implies when the writer does not say.
    pub fn of_action(action: &str, has_actor: bool) -> Role {
        let a = action.to_ascii_lowercase();
        if a.starts_with("work.") {
            Role::Employee
        } else if a.starts_with("system.") || a.starts_with("worker.") || !has_actor {
            Role::System
        } else if a.starts_with("candidate.")
            || a.starts_with("recruitment.candidate")
            || a.starts_with("preboarding.")
            || a.contains(".candidate_")
        {
            Role::Candidate
        } else if a.starts_with("customer.")
            || a.starts_with("user.")
            || a.starts_with("account.")
            || a.starts_with("auth.")
            || a.starts_with("portal.")
            || a.starts_with("employee_portal.")
            || a.starts_with("employee.self")
        {
            Role::Customer
        } else {
            Role::Owner
        }
    }
}

/// What a writer knows about one audited action. Every field is optional;
/// [`Note::attach`] derives the rest from the row's metadata.
#[derive(Debug, Clone, Default)]
pub struct Note<'a> {
    pub action: &'a str,
    pub role: Option<Role>,
    pub actor_present: bool,
    pub employee_code: Option<&'a str>,
    pub role_id: Option<&'a str>,
    pub email: Option<&'a str>,
    pub public_user_id: Option<&'a str>,
    pub record_type: Option<&'a str>,
    pub record_id: Option<&'a str>,
    pub record_public_id: Option<&'a str>,
    pub reason: Option<&'a str>,
    pub session_id: Option<&'a str>,
    pub user_agent: Option<&'a str>,
    pub ip: Option<&'a str>,
    pub result: Option<&'a str>,
}

fn text<'v>(map: &'v Map<String, Value>, keys: &[&str]) -> Option<&'v str> {
    keys.iter()
        .find_map(|k| map.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|v| !v.is_empty())
}

fn lc_first(name: &str) -> String {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn redact(field: &str, value: &Value) -> Value {
    if is_sensitive_field(field) && !value.is_null() {
        Value::from("[redacted]")
    } else {
        value.clone()
    }
}

fn push_change(out: &mut Vec<Value>, field: &str, before: &Value, after: &Value) {
    if before == after || out.iter().any(|c| c["field"] == field) {
        return;
    }
    out.push(json!({ "field": field, "before": redact(field, before), "after": redact(field, after) }));
}

/// Changes between two values: per key for two objects, else one `value` change.
fn diff(out: &mut Vec<Value>, prefix: &str, before: &Value, after: &Value) {
    match (before, after) {
        (Value::Object(b), Value::Object(a)) => {
            let mut keys: Vec<&String> = b.keys().chain(a.keys()).collect();
            keys.sort();
            keys.dedup();
            for key in keys {
                let field = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                push_change(
                    out,
                    &field,
                    b.get(key).unwrap_or(&Value::Null),
                    a.get(key).unwrap_or(&Value::Null),
                );
            }
        }
        (Value::Null, Value::Object(a)) => {
            for (key, value) in a {
                let field = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                push_change(out, &field, &Value::Null, value);
            }
        }
        (Value::Object(b), Value::Null) => {
            for (key, value) in b {
                let field = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                push_change(out, &field, value, &Value::Null);
            }
        }
        _ => push_change(out, if prefix.is_empty() { "value" } else { prefix }, before, after),
    }
}

const PAIRS: [(&str, &str); 6] = [
    ("previous", "resulting"),
    ("previous", "new"),
    ("before", "after"),
    ("old", "new"),
    ("from", "to"),
    ("prior", "next"),
];

/// The field changes the metadata records, in a stable order.
pub fn changes_of(metadata: &Map<String, Value>) -> Vec<Value> {
    let mut out = Vec::new();
    if let Some(explicit) = metadata.get("changes") {
        match explicit {
            Value::Array(items) => {
                for item in items {
                    if let Some(field) = item.get("field").and_then(Value::as_str) {
                        push_change(
                            &mut out,
                            field,
                            item.get("before").unwrap_or(&Value::Null),
                            item.get("after").unwrap_or(&Value::Null),
                        );
                    }
                }
            }
            Value::Object(map) => {
                for (field, change) in map {
                    let before = change.get("before").or_else(|| change.get("from"));
                    let after = change.get("after").or_else(|| change.get("to"));
                    if before.is_some() || after.is_some() {
                        push_change(
                            &mut out,
                            field,
                            before.unwrap_or(&Value::Null),
                            after.unwrap_or(&Value::Null),
                        );
                    }
                }
            }
            _ => {}
        }
    }
    let mut keys: Vec<&String> = metadata.keys().collect();
    keys.sort();
    for (old, new) in PAIRS {
        for key in &keys {
            let Some(rest) = key.strip_prefix(old) else {
                continue;
            };
            if !rest.is_empty() && !rest.starts_with(|c: char| c.is_ascii_uppercase()) {
                continue;
            }
            let partner = format!("{new}{rest}");
            let Some(after) = metadata.get(&partner) else {
                continue;
            };
            let before = &metadata[key.as_str()];
            let field = if rest.is_empty() || rest == "State" {
                String::new()
            } else {
                lc_first(rest)
            };
            diff(&mut out, &field, before, after);
        }
    }
    out
}

const NOT_LINKS: [&str; 16] = [
    "requestId",
    "requestKey",
    "idempotencyKey",
    "sessionId",
    "roleId",
    "capability",
    "actorId",
    "actorUserId",
    "adminId",
    "credentialId",
    "traceId",
    "correlationId",
    "referenceId",
    "employeeCode",
    "commandId",
    "receiptId",
];

/// The other records a row names (`ticketId`, `invoiceRef`, `customerId`, …).
pub fn links_of(metadata: &Map<String, Value>, record_ids: &[&str]) -> Vec<Value> {
    let mut keys: Vec<&String> = metadata.keys().collect();
    keys.sort();
    let mut out: Vec<Value> = Vec::new();
    for key in keys {
        if NOT_LINKS.contains(&key.as_str()) || is_sensitive_field(key) {
            continue;
        }
        let kind = ["PublicId", "Reference", "Ref", "Id"]
            .iter()
            .find_map(|suffix| key.strip_suffix(suffix))
            .filter(|kind| !kind.is_empty() && kind.chars().all(|c| c.is_ascii_alphanumeric()));
        let Some(kind) = kind else { continue };
        let Some(id) = metadata[key.as_str()].as_str().map(str::trim).filter(|v| !v.is_empty() && v.len() <= 160) else {
            continue;
        };
        if record_ids.contains(&id) || out.iter().any(|l| l["id"] == id) {
            continue;
        }
        out.push(json!({ "type": kind, "id": id }));
        if out.len() >= 20 {
            break;
        }
    }
    out
}

fn result_of(metadata: &Map<String, Value>, explicit: Option<&str>) -> &'static str {
    let given = explicit.or_else(|| text(metadata, &["result"]));
    if metadata.get("replayed").and_then(Value::as_bool) == Some(true) {
        return "replayed";
    }
    match given.map(str::to_ascii_lowercase).as_deref() {
        Some("replayed" | "replay") => "replayed",
        Some("refused" | "rejected" | "denied" | "blocked") => "refused",
        Some("failed" | "failure" | "error") => "failed",
        _ => "applied",
    }
}

impl Note<'_> {
    /// The note for this row, given the metadata the writer records.
    pub fn build(&self, metadata: &Map<String, Value>) -> Value {
        let request = current_request();
        let existing = metadata.get(NOTE_KEY).and_then(Value::as_object);
        let role = self
            .role
            .unwrap_or_else(|| Role::of_action(self.action, self.actor_present));
        let employee_code = self.employee_code.or_else(|| text(metadata, &["employeeCode"]));
        let role_id = self.role_id.or_else(|| text(metadata, &["roleId"]));
        let reason = self
            .reason
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .or_else(|| text(metadata, &["reason", "decisionNote", "systemReason"]));
        let session = self
            .session_id
            .or_else(|| text(metadata, &["sessionId"]))
            .map(str::to_owned)
            .or_else(|| request.as_ref().and_then(|r| r.session.clone()));
        let device = self
            .user_agent
            .map(device_summary)
            .or_else(|| request.as_ref().and_then(|r| r.device.clone()));
        let request_key = text(metadata, &["requestKey", "requestId", "idempotencyKey", "request_id"]);
        // r52 (QF-3781): a refusal of the same request is stored with this key,
        // so the error page lists the audit entries of its request.
        if let Some(key) = request_key {
            crate::error_events::note_request_key(key);
        }
        let mut record_ids: Vec<&str> = Vec::new();
        record_ids.extend(self.record_id);
        record_ids.extend(self.record_public_id);
        let mut note = json!({
            "v": NOTE_VERSION,
            "actor": {
                "role": role.as_str(),
                "employeeCode": employee_code,
                "roleId": role_id,
                "email": self.email,
                "publicUserId": self.public_user_id,
            },
            "record": {
                "type": self.record_type,
                "id": self.record_id,
                "publicId": self.record_public_id,
            },
            "changes": changes_of(metadata),
            "reason": reason,
            "from": { "sessionId": session, "device": device, "ip": self.ip },
            "result": result_of(metadata, self.result),
            "links": links_of(metadata, &record_ids),
            "requestKey": request_key,
        });
        // A writer that already built a note keeps what it said.
        if let (Some(given), Some(out)) = (existing, note.as_object_mut()) {
            for (key, value) in given {
                let empty = value.is_null()
                    || value.as_array().is_some_and(Vec::is_empty)
                    || value.as_object().is_some_and(|o| o.values().all(Value::is_null));
                if !empty {
                    out.insert(key.clone(), value.clone());
                }
            }
        }
        note
    }

    /// `metadata` (an object, or `{}`) with `note` added.
    pub fn attach(&self, metadata: Option<Value>) -> Value {
        let mut map = match metadata {
            Some(Value::Object(map)) => map,
            Some(Value::Null) | None => Map::new(),
            Some(other) => {
                let mut map = Map::new();
                map.insert("value".into(), other);
                map
            }
        };
        let note = self.build(&map);
        map.insert(NOTE_KEY.into(), note);
        Value::Object(map)
    }
}

/// `{ "before": …, "after": … }` for a writer that has both states at hand.
pub fn before_after(before: Value, after: Value) -> Value {
    json!({ "before": before, "after": after })
}

/// The metadata of a direct `AuditLog` insert with its note: for the writers that bind their own columns.
pub fn noted(
    action: &str,
    record_type: Option<&str>,
    record_id: Option<&str>,
    reason: Option<&str>,
    actor_email: Option<&str>,
    metadata: Option<Value>,
) -> Value {
    Note {
        action,
        actor_present: actor_email.is_some(),
        email: actor_email,
        record_type,
        record_id,
        reason,
        ..Default::default()
    }
    .attach(metadata)
}

/// [`noted`] for a row whose actor is known to be present without an e-mail at hand, or a worker's row.
pub fn noted_as(
    role: Role,
    action: &str,
    record_type: Option<&str>,
    record_id: Option<&str>,
    reason: Option<&str>,
    metadata: Option<Value>,
) -> Value {
    Note {
        action,
        role: Some(role),
        actor_present: role != Role::System,
        record_type,
        record_id,
        reason,
        ..Default::default()
    }
    .attach(metadata)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairs_and_explicit_changes_become_field_changes() {
        let metadata = json!({
            "previousStatus": "open", "resultingStatus": "resolved",
            "fromVersion": 3, "toVersion": 4,
            "before": { "title": "A", "secretToken": "x" }, "after": { "title": "B", "secretToken": "y" },
            "requestId": "req-1", "ticketId": "WF-TKT-1", "sessionId": "s1", "employeeCode": "WF-EMP-1",
        });
        let note = Note { action: "work.support.state", reason: Some("Customer confirmed"), ..Default::default() }
            .attach(Some(metadata));
        let n = &note["auditNote"];
        let fields: Vec<&str> = n["changes"].as_array().unwrap().iter().map(|c| c["field"].as_str().unwrap()).collect();
        assert!(fields.contains(&"status"), "{fields:?}");
        assert!(fields.contains(&"version"));
        assert!(fields.contains(&"title"));
        let token = n["changes"].as_array().unwrap().iter().find(|c| c["field"] == "secretToken").unwrap();
        assert_eq!(token["before"], "[redacted]");
        assert_eq!(n["actor"]["role"], "employee");
        assert_eq!(n["actor"]["employeeCode"], "WF-EMP-1");
        assert_eq!(n["requestKey"], "req-1");
        assert_eq!(n["from"]["sessionId"], "s1");
        assert_eq!(n["reason"], "Customer confirmed");
        assert_eq!(n["result"], "applied");
        assert_eq!(n["links"][0], json!({ "type": "ticket", "id": "WF-TKT-1" }));
        assert_eq!(n["v"], 1);
    }

    #[test]
    fn previous_and_resulting_state_objects_are_diffed_per_key() {
        let note = Note { action: "admin.plan.update", actor_present: true, ..Default::default() }.attach(Some(json!({
            "previousState": { "plan": "FREE", "seats": 1 }, "resultingState": { "plan": "PRO", "seats": 1 }, "replayed": true,
        })));
        assert_eq!(note["auditNote"]["changes"], json!([{ "field": "plan", "before": "FREE", "after": "PRO" }]));
        assert_eq!(note["auditNote"]["result"], "replayed");
        assert_eq!(note["auditNote"]["actor"]["role"], "owner");
    }

    #[test]
    fn a_create_records_null_before_and_a_worker_is_the_system() {
        let note = Note { action: "support.sla.breached", ..Default::default() }
            .attach(Some(json!({ "before": null, "after": { "state": "breached" } })));
        assert_eq!(note["auditNote"]["changes"], json!([{ "field": "state", "before": null, "after": "breached" }]));
        assert_eq!(note["auditNote"]["actor"]["role"], "system");
        let empty = Note { action: "x.y", actor_present: true, ..Default::default() }.attach(None);
        assert_eq!(empty["auditNote"]["changes"], json!([]));
    }

    #[test]
    fn devices_are_summarised_and_sessions_hashed() {
        assert_eq!(
            device_summary("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"),
            "Chrome 131 on Windows"
        );
        assert_eq!(
            device_summary("Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1"),
            "Safari 18 on iPhone"
        );
        assert_eq!(device_summary("curl/8.5.0"), "curl 8");
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(axum::http::header::COOKIE, "theme=dark; __Secure-better-auth.session_token=abc.def".parse().unwrap());
        let facts = RequestFacts::from_headers(&headers);
        let session = facts.session.unwrap();
        assert!(session.starts_with("sess_") && session.len() == 21);
        assert!(!session.contains("abc"));
    }

    #[tokio::test]
    async fn the_request_scope_reaches_the_writer() {
        let facts = RequestFacts { session: Some("sess_1".into()), device: Some("Firefox 133 on Linux".into()), user_agent: None };
        let note = REQUEST
            .scope(facts, async { Note { action: "admin.x", actor_present: true, ..Default::default() }.attach(None) })
            .await;
        assert_eq!(note["auditNote"]["from"]["sessionId"], "sess_1");
        assert_eq!(note["auditNote"]["from"]["device"], "Firefox 133 on Linux");
    }
}
