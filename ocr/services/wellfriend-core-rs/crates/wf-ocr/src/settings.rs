//! `GET` / `PATCH /api/ocr/v1/settings`: the person's OCR settings
//! (architecture §3.1, §19.5). Today that is one switch, `overflow`: whether
//! browser jobs may spend top-up pages once plan and free browser pages run
//! out. It is on by default; turning it off makes a browser job with only
//! top-up pages left answer `402 insufficient_pages`, naming `overflow:
//! false` and the pages it could use with overflow on (`jobs::check_balance`).
//! API calls always spend top-up pages; the switch never touches them.
//!
//! Session only: the setting decides how browser pages are spent, and an API
//! key cannot change it. The `PATCH` carries an `Idempotency-Key` like every
//! other write; setting the same value again is a no-op.

use std::sync::Arc;

use axum::Extension;
use axum::body::Body;
use axum::response::Response;
use serde_json::{Value, json};
use wf_foundation::Ctx;
use wf_foundation::http::no_store_json;
use wf_foundation::time::now;

use crate::config::OcrConfig;
use crate::error::{ApiResult, OcrApiError};
use crate::ledger::db as ledger;
use crate::{api, idempotency, upload};

const MAX_BODY_BYTES: usize = 4 * 1024;

fn internal(error: crate::ledger::LedgerError) -> OcrApiError {
    OcrApiError::internal(format!("settings: {error}"))
}

fn settings_json(overflow: bool) -> Value {
    json!({ "object": "ocr.settings", "overflow": overflow })
}

/// The `overflow` value of a `PATCH` body: a JSON object with only that
/// field, a boolean.
pub fn parse_patch(bytes: &[u8]) -> ApiResult<bool> {
    let input: Value = serde_json::from_slice(bytes)
        .map_err(|_| OcrApiError::invalid("The body is not valid JSON."))?;
    let object = input
        .as_object()
        .ok_or_else(|| OcrApiError::invalid("The body must be a JSON object."))?;
    if let Some(unknown) = object.keys().find(|key| key.as_str() != "overflow") {
        return Err(OcrApiError::invalid(format!("Unknown field {unknown:?}."))
            .with("param", unknown.as_str()));
    }
    object
        .get("overflow")
        .and_then(Value::as_bool)
        .ok_or_else(|| {
            OcrApiError::invalid("overflow must be true or false.").with("param", "overflow")
        })
}

/// `GET /settings`.
pub async fn get(ctx: Ctx, Extension(config): Extension<Arc<OcrConfig>>) -> Response {
    api::run(&ctx, async {
        let caller = api::caller(&ctx, &config, false).await?;
        caller.require_session()?;
        let account = ledger::account(&ctx.state.pool, &caller.user_id)
            .await
            .map_err(internal)?;
        let overflow = account.as_ref().is_none_or(|account| account.overflow);
        Ok(no_store_json(200, &settings_json(overflow)))
    })
    .await
}

/// `PATCH /settings` `{ "overflow": false }`.
pub async fn patch(ctx: Ctx, Extension(config): Extension<Arc<OcrConfig>>, body: Body) -> Response {
    api::run(&ctx, async {
        let caller = api::caller(&ctx, &config, true).await?;
        caller.require_session()?;
        idempotency::require_key(&ctx.headers)?;
        let bytes = upload::read_limited(&ctx.headers, body, MAX_BODY_BYTES)
            .await
            .map_err(|_| OcrApiError::invalid("The body is too large."))?;
        let overflow = parse_patch(&bytes)?;
        ledger::set_overflow(&ctx.state.pool, &caller.user_id, overflow, now())
            .await
            .map_err(internal)?;
        Ok(no_store_json(200, &settings_json(overflow)))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_patch_sets_only_the_overflow_switch() {
        assert!(!parse_patch(br#"{"overflow":false}"#).unwrap());
        assert!(parse_patch(br#"{"overflow":true}"#).unwrap());
        for bad in [
            &br#"{}"#[..],
            br#"{"overflow":"off"}"#,
            br#"{"overflow":0}"#,
            br#"{"overflow":false,"plan":true}"#,
            br#"[false]"#,
            b"not json",
        ] {
            let error = parse_patch(bad).unwrap_err();
            assert_eq!(error.code.as_str(), "invalid_request", "{bad:?}");
        }
    }
}
