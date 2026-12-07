//! The Wellfriend OCR AI-processing agreement (architecture §14.4):
//! `GET` / `POST /api/ocr/v1/consent` and the browser gate in job admission.
//!
//! The agreement's version, text and acceptance line live in this module
//! only ([`AGREEMENT_VERSION`], [`AGREEMENT_TEXT`], [`ACCEPT_LABEL`]); the
//! browser shows what `GET /consent` answers, so there is one source. Each
//! is the owner-wording placeholder ([`OWNER_WORDING_MARKER`]) until the
//! owner replaces all three. While any is the placeholder the agreement is
//! not in force ([`Agreement::owner`] is `None`): `GET` answers `active:
//! false`, the browser shows no agreement, and browser jobs are admitted as
//! before, so the gate can never block anyone without real text.
//!
//! Once it is in force, a browser job (`POST /jobs`, `POST /detect` with
//! the session) answers `409 consent_required` until the person accepts the
//! current agreement with `POST /consent`. An acceptance counts for one
//! version *and* the exact text it was given ([`Agreement::sha256`]), so a
//! new version, or any edit of the text or the acceptance line, has to be
//! accepted again. API keys are not gated: the agreement is accepted in the
//! browser. Acceptances are kept as evidence (`OcrConsent`, one row per
//! person, version and text) and pseudonymized, not deleted, when the
//! account is erased ([`crate::erasure`]).
//!
//! Both routes are session only. `POST` carries an `Idempotency-Key` like
//! every other write and names the `agreement_version` and `text_sha256` it
//! showed, so an acceptance is only recorded for the text the person saw;
//! accepting again is a no-op that answers the first acceptance.

use std::sync::Arc;

use axum::Extension;
use axum::body::Body;
use axum::response::Response;
use chrono::NaiveDateTime;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use wf_foundation::Ctx;
use wf_foundation::http::no_store_json;
use wf_foundation::ids::row_id;
use wf_foundation::time::{iso, now};

use crate::config::OcrConfig;
use crate::error::{ApiCode, ApiResult, OcrApiError};
use crate::{api, idempotency, upload};

/// Marks text the owner has not written yet (the same marker as the
/// deletion screen's warning, `src/lib/ocr/deletion.ts`).
pub const OWNER_WORDING_MARKER: &str = "[OWNER WORDING NEEDED]";

/// OWNER: the agreement's version, such as `2026-11-01` (1–64 letters,
/// digits, `.`, `_` or `-`). Change it whenever the text changes.
pub const AGREEMENT_VERSION: &str = OWNER_WORDING_MARKER;

/// OWNER: the agreement's full text, shown in full above the acceptance
/// line. Paragraphs are separated by a blank line.
pub const AGREEMENT_TEXT: &str = OWNER_WORDING_MARKER;

/// OWNER: the acceptance line beside the checkbox.
pub const ACCEPT_LABEL: &str = OWNER_WORDING_MARKER;

const MAX_BODY_BYTES: usize = 4 * 1024;

/// The agreement in force.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Agreement {
    pub version: String,
    pub text: String,
    pub accept_label: String,
    /// SHA-256 (hex) of exactly what is accepted: [`text_sha256`].
    pub sha256: String,
}

impl Agreement {
    /// The agreement from its parts, or `None` while any part is the
    /// owner-wording placeholder or empty, or the version is not a version.
    pub fn new(version: &str, text: &str, accept_label: &str) -> Option<Self> {
        let parts = [version, text, accept_label];
        if parts
            .iter()
            .any(|part| part.trim().is_empty() || part.contains(OWNER_WORDING_MARKER))
            || !valid_version(version)
        {
            return None;
        }
        Some(Agreement {
            version: version.to_owned(),
            text: text.to_owned(),
            accept_label: accept_label.to_owned(),
            sha256: text_sha256(text, accept_label),
        })
    }

    /// The owner's agreement from this module's constants; `None` (no gate)
    /// while they are the placeholder.
    pub fn owner() -> Option<Self> {
        Self::new(AGREEMENT_VERSION, AGREEMENT_TEXT, ACCEPT_LABEL)
    }
}

/// `1–64` of `A–Z a–z 0–9 . _ -`.
pub fn valid_version(version: &str) -> bool {
    (1..=64).contains(&version.len())
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// The SHA-256 (hex) of what a person accepts: the text, a blank line, and
/// the acceptance line, as UTF-8.
pub fn text_sha256(text: &str, accept_label: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(text.as_bytes());
    digest.update(b"\n\n");
    digest.update(accept_label.as_bytes());
    hex::encode(digest.finalize())
}

/// When the person accepted `agreement` (this version and this text).
pub async fn accepted_at(
    pool: &PgPool,
    user_id: &str,
    agreement: &Agreement,
) -> Result<Option<NaiveDateTime>, sqlx::Error> {
    sqlx::query_scalar(
        r#"SELECT "acceptedAt" FROM "OcrConsent" WHERE "userId" = $1 AND "agreementVersion" = $2 AND "textSha256" = $3"#,
    )
    .bind(user_id)
    .bind(&agreement.version)
    .bind(&agreement.sha256)
    .fetch_optional(pool)
    .await
}

/// Records the acceptance (once): answers when it was first accepted.
pub async fn accept(
    pool: &PgPool,
    user_id: &str,
    agreement: &Agreement,
    now: NaiveDateTime,
) -> Result<NaiveDateTime, sqlx::Error> {
    sqlx::query(
        r#"INSERT INTO "OcrConsent" (id, "userId", "agreementVersion", "textSha256", "acceptedAt")
           VALUES ($1, $2, $3, $4, $5)
           ON CONFLICT ("userId", "agreementVersion", "textSha256") DO NOTHING"#,
    )
    .bind(format!("ocrconsent_{}", row_id()))
    .bind(user_id)
    .bind(&agreement.version)
    .bind(&agreement.sha256)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(accepted_at(pool, user_id, agreement).await?.unwrap_or(now))
}

/// The core's AI processing agreement version (`wf_auth::ai_processing::
/// AGREEMENT_VERSION`, `AI_PROCESSING_AGREEMENT_VERSION` in the web app and
/// the tools service). `tests::the_ai_processing_version_is_the_cores`
/// fails when they differ.
pub const AI_PROCESSING_VERSION: &str = "2026-10-27";

/// Where an account accepts the updated policies, AI processing included.
pub const AI_PROCESSING_URL: &str = "/legal/accept";

/// The account gate of job admission (QF-2591): a job that would send a
/// document to the AI processing provider is refused with the tools
/// service's `403 AI_PROCESSING_NOT_ENABLED` until the account has accepted
/// the current AI processing agreement. OCR reads the acceptance only
/// through the core-owned function `wellfriend_ai_processing_accepted`
/// (migration `20261104020000_ai_processing_agreement_reader`), never the
/// account tables (`tests/isolation.rs`).
pub async fn require_ai_processing(pool: &PgPool, user_id: &str) -> ApiResult<()> {
    let accepted: bool =
        sqlx::query_scalar("SELECT public.wellfriend_ai_processing_accepted($1, $2)")
            .bind(user_id)
            .bind(AI_PROCESSING_VERSION)
            .fetch_one(pool)
            .await
            .map_err(|error| OcrApiError::internal(format!("ai processing agreement: {error}")))?;
    if accepted {
        return Ok(());
    }
    Err(OcrApiError::new(ApiCode::AiProcessingNotEnabled)
        .with("agreement_url", AI_PROCESSING_URL)
        .with("agreement_version", AI_PROCESSING_VERSION))
}

/// The browser gate of job admission: `409 consent_required` while the
/// agreement is in force and the person has not accepted it.
pub async fn require(pool: &PgPool, config: &OcrConfig, user_id: &str) -> ApiResult<()> {
    let Some(agreement) = config.agreement.as_deref() else {
        return Ok(());
    };
    let accepted = accepted_at(pool, user_id, agreement)
        .await
        .map_err(|error| OcrApiError::internal(format!("consent: {error}")))?;
    match accepted {
        Some(_) => Ok(()),
        None => Err(consent_required(agreement)),
    }
}

fn consent_required(agreement: &Agreement) -> OcrApiError {
    OcrApiError::new(ApiCode::ConsentRequired).with("agreement_version", agreement.version.as_str())
}

fn consent_json(agreement: Option<&Agreement>, accepted_at: Option<NaiveDateTime>) -> Value {
    match agreement {
        None => json!({
            "object": "ocr.consent",
            "active": false,
            "agreement_version": null,
            "text": null,
            "accept_label": null,
            "text_sha256": null,
            "accepted": false,
            "accepted_at": null,
        }),
        Some(agreement) => json!({
            "object": "ocr.consent",
            "active": true,
            "agreement_version": agreement.version,
            "text": agreement.text,
            "accept_label": agreement.accept_label,
            "text_sha256": agreement.sha256,
            "accepted": accepted_at.is_some(),
            "accepted_at": accepted_at.map(iso),
        }),
    }
}

/// What a `POST` names: the version and text hash the person was shown.
#[derive(Debug, PartialEq, Eq)]
pub struct Acceptance {
    pub agreement_version: String,
    pub text_sha256: String,
}

/// A `POST` body: a JSON object with exactly `agreement_version` and
/// `text_sha256`, both strings.
pub fn parse_post(bytes: &[u8]) -> ApiResult<Acceptance> {
    let input: Value = serde_json::from_slice(bytes)
        .map_err(|_| OcrApiError::invalid("The body is not valid JSON."))?;
    let object = input
        .as_object()
        .ok_or_else(|| OcrApiError::invalid("The body must be a JSON object."))?;
    if let Some(unknown) = object
        .keys()
        .find(|key| !matches!(key.as_str(), "agreement_version" | "text_sha256"))
    {
        return Err(OcrApiError::invalid(format!("Unknown field {unknown:?}."))
            .with("param", unknown.as_str()));
    }
    let field = |name: &str| {
        object
            .get(name)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty() && value.len() <= 128)
            .map(str::to_owned)
            .ok_or_else(|| {
                OcrApiError::invalid(format!("{name} must name the agreement shown."))
                    .with("param", name)
            })
    };
    Ok(Acceptance {
        agreement_version: field("agreement_version")?,
        text_sha256: field("text_sha256")?,
    })
}

/// `GET /consent`: the agreement in force (if any) and whether the caller
/// accepted it.
pub async fn get(ctx: Ctx, Extension(config): Extension<Arc<OcrConfig>>) -> Response {
    api::run(&ctx, async {
        let caller = api::caller(&ctx, &config, false).await?;
        caller.require_session()?;
        let agreement = config.agreement.as_deref();
        let accepted = match agreement {
            Some(agreement) => accepted_at(&ctx.state.pool, &caller.user_id, agreement)
                .await
                .map_err(|error| OcrApiError::internal(format!("consent: {error}")))?,
            None => None,
        };
        Ok(no_store_json(200, &consent_json(agreement, accepted)))
    })
    .await
}

/// `POST /consent` `{ "agreement_version": "…", "text_sha256": "…" }`:
/// accepts the agreement in force. `409 consent_required` when it is no
/// longer the one named (read it again); `400` when none is in force.
pub async fn post(ctx: Ctx, Extension(config): Extension<Arc<OcrConfig>>, body: Body) -> Response {
    api::run(&ctx, async {
        let caller = api::caller(&ctx, &config, true).await?;
        caller.require_session()?;
        idempotency::require_key(&ctx.headers)?;
        let bytes = upload::read_limited(&ctx.headers, body, MAX_BODY_BYTES)
            .await
            .map_err(|_| OcrApiError::invalid("The body is too large."))?;
        let acceptance = parse_post(&bytes)?;
        let Some(agreement) = config.agreement.as_deref() else {
            return Err(OcrApiError::invalid("There is no agreement to accept."));
        };
        if acceptance.agreement_version != agreement.version
            || acceptance.text_sha256 != agreement.sha256
        {
            return Err(consent_required(agreement)
                .message("The agreement has changed. Read the current version and accept it."));
        }
        let accepted = accept(&ctx.state.pool, &caller.user_id, agreement, now())
            .await
            .map_err(|error| OcrApiError::internal(format!("consent: {error}")))?;
        Ok(no_store_json(
            200,
            &consent_json(Some(agreement), Some(accepted)),
        ))
    })
    .await
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_ai_processing_version_is_the_cores() {
        let core = include_str!("../../wf-auth/src/ai_processing.rs");
        let line = format!(
            "pub const AGREEMENT_VERSION: &str = \"{}\";",
            super::AI_PROCESSING_VERSION
        );
        assert!(
            core.contains(&line),
            "wf-ocr's AI processing version differs from wf-auth's"
        );
    }

    use super::*;

    #[test]
    fn the_owner_agreement_is_all_placeholder_or_all_written() {
        // Half-replaced wording would leave the gate silently off: the owner
        // replaces the version, the text and the acceptance line together.
        let parts = [AGREEMENT_VERSION, AGREEMENT_TEXT, ACCEPT_LABEL];
        let placeholders = parts
            .iter()
            .filter(|part| part.contains(OWNER_WORDING_MARKER))
            .count();
        assert!(
            placeholders == 0 || placeholders == parts.len(),
            "OWNER: replace AGREEMENT_VERSION, AGREEMENT_TEXT and ACCEPT_LABEL together"
        );
        assert_eq!(Agreement::owner().is_none(), placeholders > 0);
    }

    #[test]
    fn a_placeholder_or_incomplete_agreement_is_not_in_force() {
        let m = OWNER_WORDING_MARKER;
        assert!(Agreement::new(m, m, m).is_none());
        assert!(Agreement::new("v1", m, "label").is_none());
        assert!(Agreement::new("v1", "text", m).is_none());
        assert!(Agreement::new(m, "text", "label").is_none());
        assert!(Agreement::new("v1", &format!("text {m}"), "label").is_none());
        assert!(Agreement::new("v1", " ", "label").is_none());
        assert!(Agreement::new("v 1", "text", "label").is_none());
        assert!(Agreement::new(&"v".repeat(65), "text", "label").is_none());
        let agreement = Agreement::new("2026-11-01", "text", "label").unwrap();
        assert_eq!(agreement.sha256, text_sha256("text", "label"));
        assert_eq!(agreement.sha256.len(), 64);
        // The hash covers the text and the acceptance line.
        assert_ne!(text_sha256("text", "label"), text_sha256("text", "label."));
        assert_ne!(text_sha256("text", "label"), text_sha256("text.", "label"));
    }

    #[test]
    fn a_post_names_the_version_and_text_shown() {
        let parsed = parse_post(br#"{"agreement_version":"v1","text_sha256":"ab"}"#).unwrap();
        assert_eq!(
            parsed,
            Acceptance {
                agreement_version: "v1".into(),
                text_sha256: "ab".into()
            }
        );
        for bad in [
            &br#"{}"#[..],
            br#"{"agreement_version":"v1"}"#,
            br#"{"agreement_version":"","text_sha256":"ab"}"#,
            br#"{"agreement_version":1,"text_sha256":"ab"}"#,
            br#"{"agreement_version":"v1","text_sha256":"ab","accepted":true}"#,
            br#"["v1"]"#,
            b"not json",
        ] {
            let error = parse_post(bad).unwrap_err();
            assert_eq!(error.code.as_str(), "invalid_request", "{bad:?}");
        }
    }

    #[test]
    fn a_placeholder_agreement_answers_inactive() {
        let body = consent_json(None, None);
        assert_eq!(body["active"], false);
        assert_eq!(body["accepted"], false);
        assert!(body["text"].is_null());
    }
}
