//! `Idempotency-Key` on every write (architecture §13.3, §19.6):
//!
//! - the first request with a key claims it (`pending`) and runs;
//! - a success is stored with the key (24 hours), and a retry with the same
//!   request replays that response (`Idempotent-Replayed: true`) without
//!   running again — no second job, no second charge;
//! - the same key with a different request (method, path or body
//!   fingerprint) is `409 idempotency_conflict`; so is a retry while the first
//!   request is still running, for at most [`LEASE_MINUTES`]: a claim still
//!   pending after that belongs to a request that died (a crash, a restart),
//!   and a retry of the same request takes it over under a new claim id, so
//!   the dead request's late `complete` or `abandon` changes nothing;
//! - a request that fails releases its claim, so a corrected retry can run.
//!
//! A key's expiry and its claim's lease are set and compared on the
//! database's clock ([`crate::queue::DB_NOW`]), never on the clock of the API
//! server a request reached: a server hours ahead would otherwise take over a
//! live claim of its peers (or never let a dead one go), and keep or drop a
//! stored answer hours from its 24.
//!
//! Secrets shown once (a new API key, a webhook signing secret) are never
//! stored: their stored response has the secret replaced by `null`.

use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use chrono::NaiveDateTime;
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use wf_foundation::http::no_store_json;
use wf_foundation::ids::row_id;

use crate::error::{ApiCode, ApiResult, OcrApiError};

pub const HEADER: &str = "idempotency-key";
pub const RETENTION_HOURS: i64 = 24;
/// How long a pending claim holds its key against a retry. Longer than any
/// request runs while it holds a claim (the URL fetch's and the payment
/// provider's 30 s timeouts, `/detect`'s wait of at most 110 s).
pub const LEASE_MINUTES: i64 = 5;

/// The key from the request; required on every write.
pub fn require_key(headers: &HeaderMap) -> ApiResult<String> {
    let value = headers.get(HEADER).ok_or_else(|| {
        OcrApiError::invalid("An Idempotency-Key header is required on this request.")
            .with("param", "Idempotency-Key")
    })?;
    let key = value.to_str().map(str::trim).unwrap_or("");
    if key.is_empty() || key.len() > 255 || !key.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return Err(OcrApiError::invalid(
            "Idempotency-Key must be 1-255 visible ASCII characters.",
        )
        .with("param", "Idempotency-Key"));
    }
    Ok(key.to_owned())
}

/// SHA-256 over the request's identifying parts (length-prefixed, so no two
/// different part lists collide by concatenation).
pub fn fingerprint(parts: &[&[u8]]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    hex::encode(hash.finalize())
}

/// JSON with object keys sorted, so two equal bodies fingerprint equally
/// whatever their key order.
pub fn canonical_json(value: &Value) -> String {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                Value::Object(
                    keys.into_iter()
                        .map(|k| (k.clone(), sorted(&map[k])))
                        .collect(),
                )
            }
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    sorted(value).to_string()
}

/// A claimed key; [`complete`] or [`abandon`] it.
#[derive(Debug)]
pub struct Claim {
    pub id: String,
}

#[derive(Debug)]
pub enum Begin {
    Proceed(Claim),
    /// The stored response of the first request, and the resource it made.
    Replay {
        status: u16,
        body: Value,
        resource_id: Option<String>,
    },
}

/// Whether this caller already sent this Idempotency-Key (QF-4742): a
/// replay or a conflicting reuse skips the early admission refusals, so the
/// first response is replayed exactly.
pub async fn exists(pool: &PgPool, user_id: &str, key: &str) -> ApiResult<bool> {
    Ok(sqlx::query_scalar(
        r#"SELECT EXISTS (SELECT 1 FROM "OcrIdempotencyKey" WHERE "userId" = $1 AND key = $2)"#,
    )
    .bind(user_id)
    .bind(key)
    .fetch_one(pool)
    .await?)
}

pub async fn begin(
    pool: &PgPool,
    user_id: &str,
    key: &str,
    scope: &str,
    request_hash: &str,
) -> ApiResult<Begin> {
    let db_now = crate::queue::DB_NOW;
    for _ in 0..3 {
        let inserted: Option<String> = sqlx::query_scalar(&format!(
            r#"INSERT INTO "OcrIdempotencyKey" (id, "userId", key, scope, "requestHash", status, "expiresAt", "createdAt", "updatedAt")
               VALUES ($1, $2, $3, $4, $5, 'pending', {db_now} + make_interval(hours => $6), {db_now}, {db_now})
               ON CONFLICT ("userId", key) DO NOTHING RETURNING id"#,
        ))
        .bind(row_id())
        .bind(user_id)
        .bind(key)
        .bind(scope)
        .bind(request_hash)
        .bind(RETENTION_HOURS as i32)
        .fetch_optional(pool)
        .await?;
        if let Some(id) = inserted {
            return Ok(Begin::Proceed(Claim { id }));
        }
        let Some(row) = sqlx::query(&format!(
            r#"SELECT id, scope, "requestHash", status, "responseStatus", "responseBody", "resourceId", "updatedAt",
                      "expiresAt" <= {db_now} AS expired, "updatedAt" + make_interval(mins => $3) > {db_now} AS held
               FROM "OcrIdempotencyKey" WHERE "userId" = $1 AND key = $2"#,
        ))
        .bind(user_id)
        .bind(key)
        .bind(LEASE_MINUTES as i32)
        .fetch_optional(pool)
        .await?
        else {
            continue;
        };
        if row.get::<bool, _>("expired") {
            sqlx::query(&format!(
                r#"DELETE FROM "OcrIdempotencyKey" WHERE id = $1 AND "expiresAt" <= {db_now}"#
            ))
            .bind(row.get::<String, _>("id"))
            .execute(pool)
            .await?;
            continue;
        }
        if row.get::<String, _>("scope") != scope
            || row.get::<String, _>("requestHash") != request_hash
        {
            return Err(OcrApiError::new(ApiCode::IdempotencyConflict));
        }
        if row.get::<String, _>("status") != "completed" {
            if row.get::<bool, _>("held") {
                return Err(OcrApiError::new(ApiCode::IdempotencyConflict).message(
                    "A request with this Idempotency-Key is still being processed; retry shortly.",
                ));
            }
            // The first request died holding the claim: this retry takes it
            // over (compare-and-set on the claim time, so only one does).
            let claimed_at: NaiveDateTime = row.get("updatedAt");
            let id = row_id();
            let taken: Option<String> = sqlx::query_scalar(&format!(
                r#"UPDATE "OcrIdempotencyKey" SET id = $1, "updatedAt" = {db_now}, "expiresAt" = {db_now} + make_interval(hours => $2)
                   WHERE id = $3 AND status = 'pending' AND "updatedAt" = $4 RETURNING id"#,
            ))
            .bind(&id)
            .bind(RETENTION_HOURS as i32)
            .bind(row.get::<String, _>("id"))
            .bind(claimed_at)
            .fetch_optional(pool)
            .await?;
            if taken.is_some() {
                tracing::warn!(
                    scope,
                    "an idempotency claim outlived its lease; a retry took it over"
                );
                return Ok(Begin::Proceed(Claim { id }));
            }
            continue;
        }
        return Ok(Begin::Replay {
            status: row
                .get::<Option<i32>, _>("responseStatus")
                .and_then(|s| u16::try_from(s).ok())
                .unwrap_or(200),
            body: row
                .get::<Option<Value>, _>("responseBody")
                .unwrap_or(Value::Null),
            resource_id: row.get("resourceId"),
        });
    }
    Err(OcrApiError::new(ApiCode::IdempotencyConflict)
        .message("The Idempotency-Key is busy; retry shortly."))
}

/// Stores the response of a successful first request.
pub async fn complete(
    pool: &PgPool,
    claim: &Claim,
    status: u16,
    body: &Value,
    resource_id: Option<&str>,
) -> ApiResult<()> {
    sqlx::query(&format!(
        r#"UPDATE "OcrIdempotencyKey" SET status = 'completed', "responseStatus" = $2, "responseBody" = $3, "resourceId" = $4,
             "updatedAt" = {}
           WHERE id = $1 AND status = 'pending'"#,
        crate::queue::DB_NOW,
    ))
    .bind(&claim.id)
    .bind(i32::from(status))
    .bind(body)
    .bind(resource_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Releases the claim of a request that failed.
pub async fn abandon(pool: &PgPool, claim: &Claim) {
    if let Err(error) =
        sqlx::query(r#"DELETE FROM "OcrIdempotencyKey" WHERE id = $1 AND status = 'pending'"#)
            .bind(&claim.id)
            .execute(pool)
            .await
    {
        tracing::warn!(%error, "ocr idempotency claim was not released");
    }
}

/// The replayed response.
pub fn replay_response(status: u16, body: &Value) -> Response {
    let mut response = no_store_json(status, body);
    response
        .headers_mut()
        .insert("idempotent-replayed", HeaderValue::from_static("true"));
    if StatusCode::from_u16(status).is_err() {
        *response.status_mut() = StatusCode::OK;
    }
    response
}

/// Removes keys past their 24 hours.
pub async fn sweep(pool: &PgPool, now: NaiveDateTime) -> ApiResult<u64> {
    Ok(
        sqlx::query(r#"DELETE FROM "OcrIdempotencyKey" WHERE "expiresAt" <= $1"#)
            .bind(now)
            .execute(pool)
            .await?
            .rows_affected(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keys_are_required_and_bounded() {
        let mut headers = HeaderMap::new();
        assert_eq!(
            require_key(&headers).unwrap_err().code,
            ApiCode::InvalidRequest
        );
        headers.insert(HEADER, HeaderValue::from_static("abc-123"));
        assert_eq!(require_key(&headers).unwrap(), "abc-123");
        headers.insert(HEADER, HeaderValue::from_static("has space"));
        assert!(require_key(&headers).is_err());
        headers.insert(HEADER, HeaderValue::from_str(&"k".repeat(256)).unwrap());
        assert!(require_key(&headers).is_err());
    }

    #[test]
    fn fingerprints_ignore_key_order_but_not_values_or_boundaries() {
        let a = canonical_json(&json!({"mode": "read", "outputs": ["txt", "json"]}));
        let b = canonical_json(&json!({"outputs": ["txt", "json"], "mode": "read"}));
        assert_eq!(a, b);
        assert_ne!(
            a,
            canonical_json(&json!({"mode": "read", "outputs": ["json", "txt"]}))
        );
        assert_ne!(fingerprint(&[b"ab", b"c"]), fingerprint(&[b"a", b"bc"]));
        assert_eq!(fingerprint(&[b"x"]), fingerprint(&[b"x"]));
    }
}
