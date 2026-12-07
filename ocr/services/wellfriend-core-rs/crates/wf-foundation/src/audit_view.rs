//! Batch 17 (QF-3727): one readable shape for every `AuditLog` row an audit
//! view shows (the Admin audit log and its export, the employee control
//! page's audit and work history, the Employee Access trail, per-record
//! histories).
//!
//! A row written since QF-3725 carries `metadata.note` ([`crate::audit_note`]);
//! older rows and rows of writers that have not passed one do not. [`normalize`]
//! answers the same object for both, so a view never has to know which writer
//! recorded a row:
//!
//! ```json
//! { "id", "at", "action", "actionLabel",
//!   "actor":  { "role", "employeeCode", "roleId", "email", "publicUserId", "label" },
//!   "record": { "type", "id", "publicId", "label", "href" },
//!   "changes": [ { "field", "label", "before", "after" } ],
//!   "reason", "from": { "sessionId", "device", "ip" }, "result",
//!   "links": [ { "type", "id", "href" } ], "requestKey",
//!   "derived": true | false }
//! ```
//!
//! `derived` is true when the row had no note and the parts were read from the
//! legacy columns and metadata keys (`before`/`after`, `previous*`/`resulting*`,
//! `from*`/`to*`, `previousState`/`resultingState`, `change`, `employeeCode`,
//! `roleId`, `sessionId`, `requestId`/`requestKey`/`idempotencyKey`,
//! `outcome`/`result`, `*Id`/`*Ref` links, the `reason` column or
//! `metadata.reason`). A record link is an Admin page that serves that kind of
//! reference ([`admin_href`]); a reference no page serves gets no link.
//! Values are bounded (300 characters) and sensitive fields stay redacted.

use serde_json::{Map, Value, json};

use crate::audit_note::{Role, changes_of, device_summary, is_sensitive_field, links_of};

/// The `jsonb` object of one `AuditLog` row (alias `a`) that [`normalize`] reads.
pub fn row_json_sql(alias: &str) -> String {
    format!(
        r#"jsonb_build_object('id', {a}.id, 'action', {a}.action, 'adminId', {a}."adminId", 'actorUserId', {a}."actorUserId", 'actorEmail', {a}."actorEmail",
           'actorPublicUserId', {a}."actorPublicUserId", 'targetType', {a}."targetType", 'targetId', {a}."targetId", 'targetPublicId', {a}."targetPublicId",
           'targetUserId', {a}."targetUserId", 'reason', {a}.reason, 'metadata', {a}.metadata, 'ipAddress', {a}."ipAddress", 'userAgent', {a}."userAgent",
           'createdAt', to_char({a}."createdAt", 'YYYY-MM-DD"T"HH24:MI:SS.MS"Z"'))"#,
        a = alias
    )
}

const MAX_TEXT: usize = 300;
const MAX_CHANGES: usize = 40;

fn text<'v>(map: &'v Map<String, Value>, keys: &[&str]) -> Option<&'v str> {
    keys.iter()
        .find_map(|k| map.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|v| !v.is_empty())
}

fn bounded(value: &str) -> String {
    if value.chars().count() <= MAX_TEXT {
        value.to_owned()
    } else {
        let cut: String = value.chars().take(MAX_TEXT).collect();
        format!("{cut}…")
    }
}

/// A value as a view shows it: scalars kept, long text and objects bounded.
fn shown(field: &str, value: &Value) -> Value {
    if value.is_null() {
        return Value::Null;
    }
    if is_sensitive_field(field) || value.as_str() == Some("[redacted]") {
        return Value::from("[redacted]");
    }
    match value {
        Value::String(s) => Value::from(bounded(s)),
        Value::Bool(_) | Value::Number(_) => value.clone(),
        other => Value::from(bounded(&other.to_string())),
    }
}

/// `employeeCode` → "Employee code", `fromStatus` → "From status", `plan.tier` → "Plan › tier".
pub fn field_label(field: &str) -> String {
    let mut out = String::new();
    for (index, part) in field.split('.').enumerate() {
        if index > 0 {
            out.push_str(" › ");
        }
        let mut words = String::new();
        let mut previous_lower = false;
        for c in part.chars() {
            if c == '_' || c == '-' {
                words.push(' ');
                previous_lower = false;
            } else if c.is_ascii_uppercase() && previous_lower {
                words.push(' ');
                words.push(c.to_ascii_lowercase());
                previous_lower = false;
            } else {
                words.push(if index == 0 && words.is_empty() { c.to_ascii_uppercase() } else { c });
                previous_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
            }
        }
        out.push_str(words.trim());
    }
    out
}

/// `work.support.state` → "Support · state", `admin.customer_suspended` → "Customer suspended".
pub fn action_label(action: &str) -> String {
    let parts: Vec<&str> = action.split('.').filter(|p| !p.is_empty()).collect();
    let meaningful: Vec<&str> = match parts.first() {
        Some(&"admin") | Some(&"work") | Some(&"system") | Some(&"portal") if parts.len() > 1 => parts[1..].to_vec(),
        _ => parts,
    };
    let joined = meaningful
        .iter()
        .map(|p| p.replace(['_', '-'], " "))
        .collect::<Vec<_>>()
        .join(" · ");
    let mut chars = joined.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => action.to_owned(),
    }
}

fn digits(value: &str, count: usize) -> bool {
    value.len() == count && value.bytes().all(|b| b.is_ascii_digit())
}

fn ref_safe(value: &str) -> bool {
    (3..=64).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// `^WF-([A-Z][A-Z0-9]{1,15})-(\d{7})$`, the canonical references `/admin/search/record/{ref}` resolves.
fn canonical(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("WF-") else { return false };
    let Some((prefix, suffix)) = rest.rsplit_once('-') else { return false };
    (2..=16).contains(&prefix.len())
        && prefix.as_bytes()[0].is_ascii_uppercase()
        && prefix.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        && digits(suffix, 7)
}

/// The Admin page that serves this reference, or `None` when no page serves it.
/// Customer, ticket, employee, HR request, proposal, incident, message and lead
/// references open their own pages; any other canonical reference opens the
/// generic record page (`/admin/search/record/{ref}`).
pub fn admin_href(kind: Option<&str>, reference: &str) -> Option<String> {
    let reference = reference.trim();
    if !ref_safe(reference) {
        return None;
    }
    let tail = |prefix: &str| reference.strip_prefix(prefix).filter(|t| !t.is_empty());
    if tail("WF-CUST-").is_some_and(|t| digits(t, 7)) {
        return Some(format!("/admin/customer-360/{reference}"));
    }
    if tail("WF-TKT-").is_some_and(|t| t.bytes().all(|b| b.is_ascii_digit())) {
        return Some(format!("/admin/support/tickets/{reference}"));
    }
    if tail("WF-INCD-D-").is_some_and(|t| digits(t, 7)) {
        return Some(format!("/admin/operations/incidents/{reference}"));
    }
    if tail("WF-HRQ-").is_some_and(|t| digits(t, 7)) {
        return Some(format!("/admin/employees/inbox/{reference}"));
    }
    if tail("WF-PROP-").is_some() {
        return Some(format!("/admin/employees/access/proposals/{reference}"));
    }
    if tail("WF-MSG-").is_some_and(|t| digits(t, 7)) {
        return Some(format!("/admin/employees/messages/{reference}"));
    }
    if tail("WF-LEAD-").is_some() {
        return Some(format!("/admin/employees/recruitment/candidate-leads/{reference}"));
    }
    let employee_kind = kind.is_some_and(|k| {
        let k = k.to_ascii_lowercase();
        k == "employeeprofile" || k == "employee" || k == "employee_profile"
    });
    if tail("WF-EMP-").is_some() || employee_kind && reference.starts_with("WF-") {
        return Some(format!("/admin/employees/people/{reference}"));
    }
    if canonical(reference) {
        return Some(format!("/admin/search/record/{reference}"));
    }
    None
}

fn masked_ip(ip: &str) -> Option<String> {
    let ip = ip.trim();
    if ip.is_empty() {
        return None;
    }
    if let Ok(v4) = ip.parse::<std::net::Ipv4Addr>() {
        let o = v4.octets();
        return Some(format!("{}.{}.{}.x", o[0], o[1], o[2]));
    }
    if let Ok(v6) = ip.parse::<std::net::Ipv6Addr>() {
        let s = v6.segments();
        return Some(format!("{:x}:{:x}:{:x}::x", s[0], s[1], s[2]));
    }
    // The employee writer stores a hash of the address, never the address.
    Some(format!("hashed {}", ip.chars().take(10).collect::<String>()))
}

fn result_word(value: Option<&str>, replayed: bool) -> &'static str {
    if replayed {
        return "replayed";
    }
    match value.map(str::to_ascii_lowercase).as_deref() {
        Some("replayed" | "replay") => "replayed",
        Some("refused" | "rejected" | "denied" | "blocked") => "refused",
        Some("failed" | "failure" | "error") => "failed",
        _ => "applied",
    }
}

fn linked(kind: Option<&str>, id: &str) -> Value {
    json!({ "type": kind, "id": id, "href": admin_href(kind, id) })
}

/// The readable shape of one `AuditLog` row ([`row_json_sql`]'s object, or any
/// object with the same camelCase column keys).
pub fn normalize(row: &Value) -> Value {
    let empty = Map::new();
    let columns = row.as_object().unwrap_or(&empty);
    let metadata = columns.get("metadata").and_then(Value::as_object).unwrap_or(&empty);
    let note = metadata
        .get(crate::audit_note::NOTE_KEY)
        .and_then(Value::as_object)
        .filter(|n| n.get("v").and_then(Value::as_u64) == Some(1));
    let col = |key: &str| text(columns, &[key]);
    let action = col("action").unwrap_or("").to_owned();
    let section = |key: &str| note.and_then(|n| n.get(key)).and_then(Value::as_object);

    // Who.
    let actor_note = section("actor");
    let pick = |note_key: &str, fallback: Option<&str>| -> Option<String> {
        actor_note
            .and_then(|a| text(a, &[note_key]))
            .or(fallback)
            .map(str::to_owned)
    };
    let actor_present = col("actorUserId").is_some() || col("adminId").is_some() || col("actorEmail").is_some();
    let self_action = col("actorUserId").is_some() && col("actorUserId") == col("targetUserId") && !action.starts_with("admin.");
    let inferred = if action.starts_with("admin.") {
        Role::Owner
    } else if self_action && !action.starts_with("work.") {
        Role::Customer
    } else {
        Role::of_action(&action, actor_present)
    };
    let role = pick("role", Some(inferred.as_str())).unwrap_or_else(|| "system".into());
    let employee_code = pick("employeeCode", text(metadata, &["employeeCode", "actorEmployeeCode"]));
    let role_id = pick("roleId", text(metadata, &["roleId"]));
    let email = pick("email", col("actorEmail"));
    let public_user_id = pick("publicUserId", col("actorPublicUserId"));
    let label = match role.as_str() {
        "owner" => "Owner (Founder)".to_owned(),
        "system" if email.is_none() && employee_code.is_none() => "System".to_owned(),
        _ => employee_code
            .clone()
            .or_else(|| email.clone())
            .or_else(|| public_user_id.clone())
            .unwrap_or_else(|| field_label(&role)),
    };
    let label = if role == "owner" {
        email.as_ref().map(|e| format!("Owner · {e}")).unwrap_or(label)
    } else if role == "employee" {
        match (&employee_code, &email) {
            (Some(code), _) => format!("Employee · {code}"),
            (None, Some(e)) => format!("Employee · {e}"),
            _ => "Employee".to_owned(),
        }
    } else {
        label
    };

    // What record.
    let record_note = section("record");
    let record_type = record_note.and_then(|r| text(r, &["type"])).or(col("targetType")).map(str::to_owned);
    let record_id = record_note.and_then(|r| text(r, &["id"])).or(col("targetId")).map(str::to_owned);
    let record_public = record_note.and_then(|r| text(r, &["publicId"])).or(col("targetPublicId")).map(str::to_owned);
    let record_label = record_public.clone().or_else(|| record_id.clone());
    let record_href = record_public
        .as_deref()
        .and_then(|p| admin_href(record_type.as_deref(), p))
        .or_else(|| record_id.as_deref().and_then(|i| admin_href(record_type.as_deref(), i)));

    // Field changes.
    let raw_changes: Vec<Value> = match note.and_then(|n| n.get("changes")).and_then(Value::as_array) {
        Some(list) if !list.is_empty() => list.clone(),
        _ => {
            let mut list = changes_of(metadata);
            // `change` / `changes` without a before: what was set, the earlier value not recorded.
            if list.is_empty()
                && let Some(Value::Object(change)) = metadata.get("change").or_else(|| metadata.get("after"))
            {
                for (field, value) in change {
                    list.push(json!({ "field": field, "before": Value::Null, "after": value, "beforeRecorded": false }));
                }
            }
            list
        }
    };
    let changes: Vec<Value> = raw_changes
        .iter()
        .filter_map(|c| {
            let field = c.get("field").and_then(Value::as_str)?;
            let mut out = json!({
                "field": field,
                "label": field_label(field),
                "before": shown(field, c.get("before").unwrap_or(&Value::Null)),
                "after": shown(field, c.get("after").unwrap_or(&Value::Null)),
            });
            if c.get("beforeRecorded") == Some(&Value::Bool(false)) {
                out["beforeRecorded"] = Value::Bool(false);
            }
            Some(out)
        })
        .take(MAX_CHANGES)
        .collect();

    // Why, from where, the result.
    let reason = note
        .and_then(|n| n.get("reason"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .or(col("reason"))
        .or_else(|| text(metadata, &["reason", "decisionNote", "systemReason"]))
        .map(bounded);
    let from_note = section("from");
    let session = from_note
        .and_then(|f| text(f, &["sessionId"]))
        .or_else(|| text(metadata, &["sessionId"]))
        .map(str::to_owned);
    let device = from_note
        .and_then(|f| text(f, &["device"]))
        .map(str::to_owned)
        .or_else(|| text(metadata, &["deviceLabel", "device"]).map(str::to_owned))
        .or_else(|| col("userAgent").map(device_summary));
    let ip = from_note
        .and_then(|f| text(f, &["ip"]))
        .or(col("ipAddress"))
        .and_then(masked_ip);
    let result = note
        .and_then(|n| n.get("result"))
        .and_then(Value::as_str)
        .map(|r| result_word(Some(r), false))
        .unwrap_or_else(|| {
            result_word(
                text(metadata, &["result", "outcome"]),
                metadata.get("replayed").and_then(Value::as_bool) == Some(true),
            )
        });
    let request_key = note
        .and_then(|n| n.get("requestKey"))
        .and_then(Value::as_str)
        .or_else(|| text(metadata, &["requestKey", "requestId", "idempotencyKey", "request_id"]))
        .map(bounded);

    // Linked records.
    let mut record_ids: Vec<&str> = Vec::new();
    record_ids.extend(record_id.as_deref());
    record_ids.extend(record_public.as_deref());
    let raw_links: Vec<Value> = match note.and_then(|n| n.get("links")).and_then(Value::as_array) {
        Some(list) if !list.is_empty() => list.clone(),
        _ => links_of(metadata, &record_ids),
    };
    let links: Vec<Value> = raw_links
        .iter()
        .filter_map(|l| {
            let id = l.get("id").and_then(Value::as_str)?;
            Some(linked(l.get("type").and_then(Value::as_str), id))
        })
        .take(20)
        .collect();

    json!({
        "id": col("id"),
        "at": col("createdAt"),
        "action": action,
        "actionLabel": action_label(&action),
        "actor": {
            "role": role,
            "employeeCode": employee_code,
            "roleId": role_id,
            "email": email,
            "publicUserId": public_user_id,
            "label": label,
        },
        "record": {
            "type": record_type,
            "id": record_id,
            "publicId": record_public,
            "label": record_label,
            "href": record_href,
        },
        "changes": changes,
        "reason": reason,
        "from": { "sessionId": session, "device": device, "ip": ip },
        "result": result,
        "links": links,
        "requestKey": request_key,
        "derived": note.is_none(),
    })
}

/// One CSV cell of a normalized row's changes: `field: before → after; …`.
pub fn changes_text(normalized: &Value) -> String {
    let show = |v: &Value| match v {
        Value::Null => "—".to_owned(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    normalized["changes"]
        .as_array()
        .map(|list| {
            list.iter()
                .map(|c| {
                    let before = if c.get("beforeRecorded") == Some(&Value::Bool(false)) {
                        "(not recorded)".to_owned()
                    } else {
                        show(&c["before"])
                    };
                    format!("{}: {} → {}", c["field"].as_str().unwrap_or(""), before, show(&c["after"]))
                })
                .collect::<Vec<_>>()
                .join("; ")
        })
        .unwrap_or_default()
}

/// One CSV cell of a normalized row's links: `type id; …`.
pub fn links_text(normalized: &Value) -> String {
    normalized["links"]
        .as_array()
        .map(|list| {
            list.iter()
                .map(|l| format!("{} {}", l["type"].as_str().unwrap_or("record"), l["id"].as_str().unwrap_or("")))
                .collect::<Vec<_>>()
                .join("; ")
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(action: &str, metadata: Value) -> Value {
        json!({ "id": "a1", "action": action, "adminId": null, "actorUserId": "u1", "actorEmail": null, "actorPublicUserId": null,
            "targetType": "SupportTicket", "targetId": "t1", "targetPublicId": "WF-TKT-0004211", "targetUserId": null, "reason": null,
            "metadata": metadata, "ipAddress": "203.0.113.9", "userAgent": "Mozilla/5.0 (Windows NT 10.0) AppleWebKit Chrome/131.0 Safari/537.36",
            "createdAt": "2026-11-13T10:00:00.000Z" })
    }

    #[test]
    fn a_legacy_employee_row_is_read_from_its_metadata_keys() {
        let n = normalize(&row("work.support.state", json!({
            "employeeCode": "WF-EMP-000042", "roleId": "support_agent", "sessionId": "s-1", "capability": "support.write",
            "fromStatus": "open", "toStatus": "resolved", "requestKey": "rk-1", "customerId": "WF-CUST-0000001", "reason": "Customer confirmed the fix."
        })));
        assert_eq!(n["derived"], json!(true));
        assert_eq!(n["actor"]["role"], json!("employee"));
        assert_eq!(n["actor"]["label"], json!("Employee · WF-EMP-000042"));
        assert_eq!(n["changes"], json!([{ "field": "status", "label": "Status", "before": "open", "after": "resolved" }]));
        assert_eq!(n["reason"], json!("Customer confirmed the fix."));
        assert_eq!(n["from"]["sessionId"], json!("s-1"));
        assert_eq!(n["from"]["device"], json!(device_summary("Mozilla/5.0 (Windows NT 10.0) AppleWebKit Chrome/131.0 Safari/537.36")));
        assert_eq!(n["from"]["ip"], json!("203.0.113.x"));
        assert_eq!(n["requestKey"], json!("rk-1"));
        assert_eq!(n["record"]["href"], json!("/admin/support/tickets/WF-TKT-0004211"));
        assert_eq!(n["links"], json!([{ "type": "customer", "id": "WF-CUST-0000001", "href": "/admin/customer-360/WF-CUST-0000001" }]));
        assert_eq!(n["result"], json!("applied"));
        assert_eq!(n["actionLabel"], json!("Support · state"));
    }

    #[test]
    fn a_note_wins_over_the_legacy_keys() {
        let n = normalize(&row("admin.plan.update", json!({
            "fromStatus": "x", "toStatus": "y",
            "auditNote": { "v": 1, "actor": { "role": "owner", "email": "owner@wellfriend.dev" }, "record": { "type": "User", "id": "u2", "publicId": "WF-CUST-0000002" },
                "changes": [{ "field": "plan", "before": "FREE", "after": "PRO" }], "reason": "Annual contract signed.",
                "from": { "sessionId": "abc123", "device": "Firefox on macOS", "ip": null }, "result": "replayed",
                "links": [{ "type": "invoice", "id": "WF-INV-0000007" }], "requestKey": "req-9" }
        })));
        assert_eq!(n["derived"], json!(false));
        assert_eq!(n["actor"]["label"], json!("Owner · owner@wellfriend.dev"));
        assert_eq!(n["changes"][0]["after"], json!("PRO"));
        assert_eq!(n["changes"].as_array().unwrap().len(), 1, "the note's changes, not the legacy keys");
        assert_eq!(n["record"]["href"], json!("/admin/customer-360/WF-CUST-0000002"));
        assert_eq!(n["links"][0]["href"], json!("/admin/search/record/WF-INV-0000007"));
        assert_eq!(n["result"], json!("replayed"));
        assert_eq!(n["from"]["device"], json!("Firefox on macOS"));
        assert_eq!(n["from"]["ip"], json!("203.0.113.x"), "the column fills what the note left empty");
    }

    #[test]
    fn before_after_objects_and_state_pairs_become_field_changes() {
        let n = normalize(&row("admin.employee.change", json!({ "before": { "title": "Agent", "level": "mid" }, "after": { "title": "Lead", "level": "mid", "password": "x" } })));
        let fields: Vec<&str> = n["changes"].as_array().unwrap().iter().map(|c| c["field"].as_str().unwrap()).collect();
        assert!(fields.contains(&"title") && !fields.contains(&"level"), "{fields:?}");
        let secret = n["changes"].as_array().unwrap().iter().find(|c| c["field"] == "password").unwrap();
        assert_eq!(secret["after"], json!("[redacted]"));
        let s = normalize(&row("admin.case", json!({ "previousState": "open", "resultingState": "closed" })));
        assert_eq!(s["changes"][0]["before"], json!("open"));
        let c = normalize(&row("work.sales.opportunity_update", json!({ "change": { "stage": "won" } })));
        assert_eq!(c["changes"][0], json!({ "field": "stage", "label": "Stage", "before": null, "after": "won", "beforeRecorded": false }));
        assert_eq!(changes_text(&c), "stage: (not recorded) → won");
    }

    #[test]
    fn long_values_are_bounded_and_unknown_references_get_no_link() {
        let long = "x".repeat(900);
        let n = normalize(&row("admin.note", json!({ "before": { "body": "" }, "after": { "body": long } })));
        assert!(n["changes"][0]["after"].as_str().unwrap().chars().count() <= MAX_TEXT + 1);
        assert_eq!(admin_href(None, "cus_123"), None);
        assert_eq!(admin_href(None, "WF-CUST-12"), None);
        assert_eq!(admin_href(None, "WF-HRQ-0000001").as_deref(), Some("/admin/employees/inbox/WF-HRQ-0000001"));
        assert_eq!(admin_href(Some("EmployeeProfile"), "WF-EMP-000042").as_deref(), Some("/admin/employees/people/WF-EMP-000042"));
        assert_eq!(admin_href(None, "WF-INCD-D-0000042").as_deref(), Some("/admin/operations/incidents/WF-INCD-D-0000042"));
        assert_eq!(admin_href(None, "WF-X/../-0000001"), None);
    }

    #[test]
    fn roles_without_a_note_follow_the_action_and_the_actor() {
        let mut customer = row("account.password_changed", json!({}));
        customer["targetUserId"] = json!("u1");
        assert_eq!(normalize(&customer)["actor"]["role"], json!("customer"));
        let mut system = row("sla.breached", json!({}));
        system["actorUserId"] = Value::Null;
        assert_eq!(normalize(&system)["actor"]["role"], json!("system"));
        assert_eq!(normalize(&system)["actor"]["label"], json!("System"));
        let mut owner = row("admin.customer_suspended", json!({ "outcome": "refused" }));
        owner["actorEmail"] = json!("owner@wellfriend.dev");
        let o = normalize(&owner);
        assert_eq!(o["actor"]["role"], json!("owner"));
        assert_eq!(o["result"], json!("refused"));
        assert_eq!(field_label("plan.tierCode"), "Plan › tier code");
        assert_eq!(action_label("admin.customer_suspended"), "Customer suspended");
    }
}
