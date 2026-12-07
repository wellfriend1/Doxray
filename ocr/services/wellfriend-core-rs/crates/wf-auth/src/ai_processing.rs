//! `/api/user/ai-processing` (`src/app/api/user/ai-processing/route.ts`): the
//! account-level AI processing acceptance of `src/lib/ai-processing-consent.ts`.
//! Acceptance writes a `UserConsent` row (the agreement version, the exact
//! notice text and the request evidence) in the transaction that sets
//! `User.aiProcessingAllowed`; withdrawal clears the column and revokes the
//! active acceptances. Neither write goes through a cached Prisma model
//! (`$executeRaw` and `userConsent`), so no session tags are published.
//!
//! Since 2026-10-27 AI processing is part of the Terms of Service and Privacy
//! Policy: accepting them, at sign-up ([`crate::consent::record_signup_consent`])
//! or at the legal gate ([`crate::legal::record_current_acceptance`]), records
//! the AI processing acceptance in the same transaction
//! ([`record_with_legal_acceptance`]). The product has no separate prompt; an
//! account that has not accepted that policy version stays locked out of AI
//! mode because its latest acceptance is of an older agreement version.

use axum::body::Body;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use sqlx::Row;
use wf_foundation::body::{BodyError, DEFAULT_JSON_BODY_LIMIT, read_bounded_json};
use wf_foundation::http::plain_json;
use wf_foundation::identity::{AssuranceOptions, CurrentUser};
use wf_foundation::ids::row_id;
use wf_foundation::time::{iso, now};
use wf_foundation::{ApiError, Ctx};

/// `AI_PROCESSING_AGREEMENT_TYPE`.
const AGREEMENT_TYPE: &str = "ai_processing";
/// `AI_PROCESSING_AGREEMENT_VERSION` (the Go admission gate mirrors it): the
/// Terms of Service and Privacy Policy version that includes AI processing.
pub const AGREEMENT_VERSION: &str = "2026-10-27";
/// `AI_PROCESSING_SETTINGS_HREF`.
const SETTINGS_HREF: &str = "/terms#ai-features";
/// `AI_PROCESSING_AGREEMENT_TEXT`, stored verbatim as `noticeText`.
const AGREEMENT_TEXT: &str = "I agree that documents I process in AI mode, or send to Wellfriend AI document features, are sent to a third-party AI processing provider acting as Wellfriend's sub-processor. Copies sent to the provider are deleted after processing. AI outputs are proposals that I review before relying on or applying them.";

/// The legal acceptance an AI processing acceptance is recorded with.
pub(crate) struct LegalAcceptance<'a> {
    pub user_id: &'a str,
    pub agreed_at: chrono::NaiveDateTime,
    pub ip_address: Option<&'a str>,
    pub user_agent: Option<&'a str>,
    pub method: &'a str,
    pub flow: &'a str,
    pub request_id: &'a str,
    /// The legal acceptance's consent metadata (request context, source).
    pub metadata: &'a serde_json::Map<String, Value>,
}

/// `recordAIProcessingWithLegalAcceptance(tx, acceptance)`: accepting the
/// Terms of Service and Privacy Policy accepts the AI processing they
/// include. Sets `User.aiProcessingAllowed` and writes the `ai_processing`
/// acceptance of [`AGREEMENT_VERSION`] under the legal acceptance's request
/// id, inside the caller's transaction (a replayed request id writes nothing).
pub(crate) async fn record_with_legal_acceptance(
    tx: &mut sqlx::PgConnection,
    acceptance: LegalAcceptance<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(r#"UPDATE "User" SET "aiProcessingAllowed" = true WHERE id = $1"#)
        .bind(acceptance.user_id)
        .execute(&mut *tx)
        .await?;
    let mut metadata = acceptance.metadata.clone();
    metadata.insert("policy".into(), json!(AGREEMENT_TYPE));
    metadata.insert("acceptedWith".into(), json!(["terms", "privacy"]));
    sqlx::query(
        r#"INSERT INTO "UserConsent" (id, "userId", type, version, "agreedAt", "ipAddress", "userAgent", method, flow, "requestId",
             "policyUrl", "noticeText", metadata)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13) ON CONFLICT DO NOTHING"#,
    )
    .bind(row_id())
    .bind(acceptance.user_id)
    .bind(AGREEMENT_TYPE)
    .bind(AGREEMENT_VERSION)
    .bind(acceptance.agreed_at)
    .bind(acceptance.ip_address)
    .bind(acceptance.user_agent)
    .bind(acceptance.method)
    .bind(acceptance.flow)
    .bind(acceptance.request_id)
    .bind(crate::consent::TERMS_POLICY_URL)
    .bind(AGREEMENT_TEXT)
    .bind(Value::Object(metadata))
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// `getAIProcessingAgreementState(userId)` as the route's `stateBody`.
async fn state_body(ctx: &Ctx, user_id: &str) -> Result<Value, sqlx::Error> {
    agreement_state(&ctx.state.pool, user_id).await
}

/// The account's AI processing agreement state: `{ aiProcessingAllowed,
/// agreement: { accepted, acceptedVersion, acceptedAt, currentVersion } }`.
pub async fn agreement_state(pool: &sqlx::PgPool, user_id: &str) -> Result<Value, sqlx::Error> {
    let column: Option<Option<bool>> =
        sqlx::query_scalar(r#"SELECT "aiProcessingAllowed" FROM "User" WHERE id = $1"#)
            .bind(user_id)
            .fetch_optional(pool)
            .await?;
    let consent = sqlx::query(
        r#"SELECT version, "agreedAt" FROM "UserConsent"
           WHERE "userId" = $1 AND type = $2 AND revoked = false
           ORDER BY "agreedAt" DESC LIMIT 1"#,
    )
    .bind(user_id)
    .bind(AGREEMENT_TYPE)
    .fetch_optional(pool)
    .await?;
    let version: Option<String> = consent.as_ref().map(|row| row.get("version"));
    let agreed_at: Option<chrono::NaiveDateTime> = consent.as_ref().map(|row| row.get("agreedAt"));
    // `isAIProcessingAgreementAccepted(column, version)`.
    let accepted = column.flatten() == Some(true) && version.as_deref() == Some(AGREEMENT_VERSION);
    let state = json!({
        "accepted": accepted,
        "acceptedVersion": version,
        "acceptedAt": agreed_at.map(iso),
        "currentVersion": AGREEMENT_VERSION,
    });
    Ok(json!({ "aiProcessingAllowed": accepted, "agreement": state }))
}

async fn signed_in(ctx: &Ctx) -> Result<CurrentUser, ApiError> {
    ctx.current_user(AssuranceOptions::default())
        .await?
        .ok_or_else(|| ctx.error("").status(401))
}

fn unavailable(ctx: &Ctx, error: impl std::fmt::Display) -> ApiError {
    ctx.error("").status(503).cause(error)
}

async fn get_inner(ctx: &Ctx) -> Result<Response, ApiError> {
    let user = signed_in(ctx).await?;
    let body = state_body(ctx, &user.id)
        .await
        .map_err(|error| unavailable(ctx, error))?;
    Ok(plain_json(200, &body))
}

/// `acceptAIProcessingAgreement` / `withdrawAIProcessingAgreement`: `false`
/// when the user row is gone.
async fn record(ctx: &Ctx, user_id: &str, allowed: bool) -> Result<bool, sqlx::Error> {
    let evidence = crate::consent::request_evidence(ctx);
    record_agreement(&ctx.state.pool, user_id, allowed, evidence).await
}

/// Accept (`allowed`) or withdraw the AI processing agreement for an
/// account, with the request evidence stored on an acceptance. Accepting
/// again after a withdrawal is the same action; its acceptance row is marked
/// `reaccepted` (the AI processing settings' re-accept, QF-2591) so the
/// evidence shows the account turned AI processing back on. `false` when the
/// user row is gone.
pub async fn record_agreement(
    pool: &sqlx::PgPool,
    user_id: &str,
    allowed: bool,
    evidence: Value,
) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let updated = sqlx::query(
        r#"UPDATE "User" SET "aiProcessingAllowed" = $2, "updatedAt" = NOW() WHERE id = $1"#,
    )
    .bind(user_id)
    .bind(allowed)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if updated != 1 {
        return Ok(false);
    }
    if allowed {
        let reaccepted: bool = sqlx::query_scalar(
            r#"SELECT EXISTS (SELECT 1 FROM "UserConsent" WHERE "userId" = $1 AND type = $2 AND revoked = true)"#,
        )
        .bind(user_id)
        .bind(AGREEMENT_TYPE)
        .fetch_one(&mut *tx)
        .await?;
        let text = |key: &str| evidence.get(key).and_then(Value::as_str).map(str::to_owned);
        let request_id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            r#"INSERT INTO "UserConsent" (id, "userId", type, version, "agreedAt", "ipAddress", "userAgent", method, flow, "requestId",
                 "policyUrl", "noticeText", metadata)
               VALUES ($1, $2, $3, $4, $5, $6, $7, 'ai_processing_agreement', 'ai_processing_opt_in', $8, $9, $10, $11)"#,
        )
        .bind(row_id())
        .bind(user_id)
        .bind(AGREEMENT_TYPE)
        .bind(AGREEMENT_VERSION)
        .bind(now())
        .bind(text("ipAddress"))
        .bind(text("userAgent"))
        .bind(&request_id)
        .bind(SETTINGS_HREF)
        .bind(AGREEMENT_TEXT)
        .bind(json!({ "requestId": request_id, "source": "ai-processing-settings", "reaccepted": reaccepted, "requestContext": evidence }))
        .execute(&mut *tx)
        .await?;
    } else {
        sqlx::query(
            r#"UPDATE "UserConsent" SET revoked = true, "revokedAt" = $3
               WHERE "userId" = $1 AND type = $2 AND revoked = false"#,
        )
        .bind(user_id)
        .bind(AGREEMENT_TYPE)
        .bind(now())
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(true)
}

async fn put_inner(ctx: &Ctx, body: Body) -> Result<Response, ApiError> {
    if let Some(denial) = crate::origin::same_origin_mutation_denial(ctx) {
        return Err(denial);
    }
    let user = signed_in(ctx).await?;
    let data = match read_bounded_json(&ctx.headers, body, DEFAULT_JSON_BODY_LIMIT).await {
        Ok(value) => value,
        Err(BodyError::TooLarge) => {
            return Err(ctx
                .error("PAYLOAD_TOO_LARGE")
                .context("ai-processing-consent-json"));
        }
        Err(BodyError::Invalid) => return Err(ctx.error("").status(400)),
    };
    if data.is_null() {
        // `bounded.data.aiProcessingAllowed` on `null` throws a TypeError.
        return Err(ctx
            .error("INTERNAL_ERROR")
            .cause("Cannot read properties of null"));
    }
    let Some(allowed) = data.get("aiProcessingAllowed").and_then(Value::as_bool) else {
        return Err(ctx.error("").status(400));
    };
    if allowed && data.get("accepted") != Some(&Value::Bool(true)) {
        return Err(ctx.error("").status(400));
    }
    if allowed && data.get("agreementVersion").and_then(Value::as_str) != Some(AGREEMENT_VERSION) {
        return Err(ctx.error("").status(409));
    }
    let saved = record(ctx, &user.id, allowed)
        .await
        .map_err(|error| unavailable(ctx, error))?;
    if !saved {
        return Err(ctx.error("").status(404));
    }
    let body = state_body(ctx, &user.id)
        .await
        .map_err(|error| unavailable(ctx, error))?;
    Ok(plain_json(200, &body))
}

/// `GET /api/user/ai-processing`.
pub async fn get(ctx: Result<Ctx, ApiError>) -> Response {
    match ctx {
        Ok(ctx) => get_inner(&ctx)
            .await
            .unwrap_or_else(IntoResponse::into_response),
        Err(error) => error.into_response(),
    }
}

/// `PUT /api/user/ai-processing`.
pub async fn put(ctx: Result<Ctx, ApiError>, body: Body) -> Response {
    match ctx {
        Ok(ctx) => put_inner(&ctx, body)
            .await
            .unwrap_or_else(IntoResponse::into_response),
        Err(error) => error.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_agreement_version_is_the_terms_and_privacy_version_that_includes_ai_processing() {
        assert_eq!(AGREEMENT_VERSION, crate::consent::TERMS_POLICY_VERSION);
        assert_eq!(AGREEMENT_VERSION, crate::consent::PRIVACY_POLICY_VERSION);
    }
}
