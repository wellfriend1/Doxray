//! API keys for a signed-in person (`/api/ocr/v1/keys`): create (the key is
//! shown once), list, revoke. A key can never manage keys. A revoked key fails
//! at once with `401 invalid_api_key`.

use std::sync::Arc;

use axum::Extension;
use axum::body::Body;
use axum::extract::Path;
use axum::response::Response;
use serde_json::{Value, json};
use sqlx::Row;
use wf_foundation::Ctx;
use wf_foundation::http::no_store_json;
use wf_foundation::ids::row_id;
use wf_foundation::time::{iso, iso_opt, now};

use crate::auth::{KeyMode, SCOPES, generate_key, key_hmac};
use crate::config::OcrConfig;
use crate::error::{ApiCode, ApiResult, OcrApiError};
use crate::{api, idempotency};

pub const MAX_ACTIVE_KEYS: i64 = 20;
const COLUMNS: &str =
    r#"id, name, mode, prefix, last4, scopes, "lastUsedAt", "revokedAt", "createdAt""#;

fn key_json(row: &sqlx::postgres::PgRow) -> Value {
    json!({
        "id": row.get::<String, _>("id"),
        "object": "ocr.api_key",
        "name": row.get::<String, _>("name"),
        "mode": row.get::<String, _>("mode"),
        "display": format!("{}…{}", row.get::<String, _>("prefix"), row.get::<String, _>("last4")),
        "scopes": row.get::<Vec<String>, _>("scopes"),
        "last_used_at": iso_opt(row.get("lastUsedAt")),
        "revoked_at": iso_opt(row.get("revokedAt")),
        "created_at": iso(row.get("createdAt")),
    })
}

fn pepper(config: &OcrConfig) -> ApiResult<&[u8]> {
    config.api_key_pepper.as_deref().ok_or_else(|| {
        OcrApiError::new(ApiCode::EngineBusy)
            .message("API keys are not available right now.")
            .detail("no pepper")
    })
}

pub async fn list(ctx: Ctx, Extension(config): Extension<Arc<OcrConfig>>) -> Response {
    api::run(&ctx, async {
        let caller = api::caller(&ctx, &config, false).await?;
        caller.require_session()?;
        let rows = sqlx::query(&format!(
            r#"SELECT {COLUMNS} FROM "OcrApiKey" WHERE "userId" = $1 ORDER BY "createdAt" DESC"#
        ))
        .bind(&caller.user_id)
        .fetch_all(&ctx.state.pool)
        .await?;
        Ok(no_store_json(
            200,
            &json!({ "object": "list", "data": rows.iter().map(key_json).collect::<Vec<_>>() }),
        ))
    })
    .await
}

pub async fn create(
    ctx: Ctx,
    Extension(config): Extension<Arc<OcrConfig>>,
    body: Body,
) -> Response {
    api::run(&ctx, async {
        let caller = api::caller(&ctx, &config, true).await?;
        caller.require_session()?;
        let key = idempotency::require_key(&ctx.headers)?;
        let pepper = pepper(&config)?;
        let bytes = crate::upload::read_limited(&ctx.headers, body, 16 * 1024).await.map_err(|_| OcrApiError::invalid("The body is too large."))?;
        let input: Value = if bytes.is_empty() {
            json!({})
        } else {
            serde_json::from_slice(&bytes).map_err(|_| OcrApiError::invalid("The body is not valid JSON."))?
        };
        let object = input.as_object().ok_or_else(|| OcrApiError::invalid("The body must be a JSON object."))?;
        if let Some(unknown) = object.keys().find(|k| !matches!(k.as_str(), "name" | "mode" | "scopes")) {
            return Err(OcrApiError::invalid(format!("Unknown field {unknown:?}.")).with("param", unknown.as_str()));
        }
        let name = match object.get("name") {
            None => "API key".to_owned(),
            Some(Value::String(name)) if !name.trim().is_empty() && name.chars().count() <= 80 => name.trim().to_owned(),
            Some(_) => return Err(OcrApiError::invalid("name must be 1-80 characters.").with("param", "name")),
        };
        let mode = match object.get("mode") {
            None => KeyMode::Live,
            Some(Value::String(mode)) => {
                KeyMode::parse(mode).ok_or_else(|| OcrApiError::invalid("mode must be \"live\" or \"test\".").with("param", "mode"))?
            }
            Some(_) => return Err(OcrApiError::invalid("mode must be \"live\" or \"test\".").with("param", "mode")),
        };
        let scopes: Vec<String> = match object.get("scopes") {
            None => SCOPES.iter().map(|s| (*s).to_owned()).collect(),
            Some(Value::Array(items)) if !items.is_empty() => {
                let mut scopes = Vec::new();
                for item in items {
                    let scope = item.as_str().filter(|s| SCOPES.contains(s)).ok_or_else(|| {
                        OcrApiError::invalid(format!("scopes must be among {}.", SCOPES.join(", "))).with("param", "scopes")
                    })?;
                    if !scopes.iter().any(|s: &String| s == scope) {
                        scopes.push(scope.to_owned());
                    }
                }
                scopes
            }
            Some(_) => return Err(OcrApiError::invalid("scopes must be a non-empty array.").with("param", "scopes")),
        };
        let pool = &ctx.state.pool;
        let current = now();
        let fingerprint = idempotency::fingerprint(&[b"POST /api/ocr/v1/keys", idempotency::canonical_json(&input).as_bytes()]);
        let claim = match idempotency::begin(pool, &caller.user_id, &key, "POST /api/ocr/v1/keys", &fingerprint).await? {
            idempotency::Begin::Replay { status, body, .. } => return Ok(idempotency::replay_response(status, &body)),
            idempotency::Begin::Proceed(claim) => claim,
        };
        let result: ApiResult<Response> = async {
            // QF-4744 (WF-245): count and insert under one per-person lock.
            let mut tx = pool.begin().await?;
            crate::templates::lock_person(&mut tx, "ocr-keys", &caller.user_id).await?;
            let active: i64 = sqlx::query_scalar(r#"SELECT COUNT(*) FROM "OcrApiKey" WHERE "userId" = $1 AND "revokedAt" IS NULL"#)
                .bind(&caller.user_id)
                .fetch_one(&mut *tx)
                .await?;
            if active >= MAX_ACTIVE_KEYS {
                return Err(OcrApiError::invalid(format!("At most {MAX_ACTIVE_KEYS} active keys; revoke one first.")));
            }
            let secret = generate_key(mode);
            let id = row_id();
            let row = sqlx::query(&format!(
                r#"INSERT INTO "OcrApiKey" (id, "userId", name, mode, prefix, "keyHmac", last4, scopes, "createdAt", "updatedAt")
                   VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9) RETURNING {COLUMNS}"#
            ))
            .bind(&id)
            .bind(&caller.user_id)
            .bind(&name)
            .bind(mode.as_str())
            .bind(mode.prefix())
            .bind(key_hmac(pepper, &secret))
            .bind(&secret[secret.len() - 4..])
            .bind(&scopes)
            .bind(current)
            .fetch_one(&mut *tx)
            .await?;
            tx.commit().await?;
            let mut body = key_json(&row);
            // The key is shown once and never stored, not even for a replay.
            body["key"] = Value::Null;
            idempotency::complete(pool, &claim, 201, &body, Some(&id)).await?;
            body["key"] = Value::String(secret);
            Ok(no_store_json(201, &body))
        }
        .await;
        if result.is_err() {
            idempotency::abandon(pool, &claim).await;
        }
        result
    })
    .await
}

pub async fn revoke(
    ctx: Ctx,
    Extension(config): Extension<Arc<OcrConfig>>,
    Path(id): Path<String>,
) -> Response {
    api::run(&ctx, async {
        let caller = api::caller(&ctx, &config, true).await?;
        caller.require_session()?;
        idempotency::require_key(&ctx.headers)?;
        let current = now();
        let row = sqlx::query(&format!(
            r#"UPDATE "OcrApiKey" SET "revokedAt" = COALESCE("revokedAt", $3), "updatedAt" = $3 WHERE id = $1 AND "userId" = $2 RETURNING {COLUMNS}"#
        ))
        .bind(&id)
        .bind(&caller.user_id)
        .bind(current)
        .fetch_optional(&ctx.state.pool)
        .await?
        .ok_or_else(|| OcrApiError::new(ApiCode::NotFound).message("No such API key."))?;
        Ok(no_store_json(200, &key_json(&row)))
    })
    .await
}
