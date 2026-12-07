//! The OCR AI-processing agreement against PostgreSQL (architecture §14.4,
//! `wf_ocr::consent`): with the owner-wording placeholder there is no gate;
//! with an agreement in force a browser job answers `409 consent_required`
//! until the current version (and text) is accepted, API keys are not gated,
//! and account erasure keeps acceptances under the pseudonym.
//!
//! Skipped without `WF_CORE_TEST_DATABASE_URL`.

mod common;

use std::sync::Arc;

use axum::http::StatusCode;
use common::{Auth, Env, Payload, env_with, unique};
use serde_json::json;
use wf_foundation::time::now;
use wf_ocr::consent::{self, Agreement, OWNER_WORDING_MARKER};
use wf_ocr::erasure;

const PDF: &[u8] = b"%PDF-1.7\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n";

/// Test wording only; the owner's agreement lives in `wf_ocr::consent`.
fn agreement(version: &str, text: &str) -> Agreement {
    Agreement::new(version, text, "Test acceptance line.").unwrap()
}

fn with_agreement(agreement: Option<Agreement>) -> wf_ocr::OcrConfig {
    let mut config = common::config();
    config.agreement = agreement.map(Arc::new);
    config
}

/// The same person behind a router built with `agreement` (a deploy that
/// changed the agreement).
fn redeploy(env: &mut Env, agreement: Option<Agreement>) {
    env.config = with_agreement(agreement);
    env.app = wf_ocr::router_with(env.config.clone()).with_state(env.state.clone());
}

async fn job(env: &Env, auth: Auth<'_>) -> common::Reply {
    env.call(
        "POST",
        "/api/ocr/v1/jobs",
        auth,
        Some(&unique("job")),
        Payload::Upload {
            options: json!({}),
            name: "a.pdf",
            bytes: PDF,
        },
    )
    .await
}

async fn read_consent(env: &Env, auth: Auth<'_>) -> common::Reply {
    env.call("GET", "/api/ocr/v1/consent", auth, None, Payload::Empty)
        .await
}

async fn accept(env: &Env, version: &str, sha256: &str) -> common::Reply {
    env.call(
        "POST",
        "/api/ocr/v1/consent",
        Auth::Session,
        Some(&unique("c")),
        Payload::Json(json!({ "agreement_version": version, "text_sha256": sha256 })),
    )
    .await
}

async fn consent_rows(env: &Env, user: &str) -> i64 {
    sqlx::query_scalar(r#"SELECT COUNT(*) FROM "OcrConsent" WHERE "userId" = $1"#)
        .bind(user)
        .fetch_one(&env.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn the_placeholder_agreement_shows_nothing_and_gates_nothing() {
    let placeholder = Agreement::new(
        OWNER_WORDING_MARKER,
        OWNER_WORDING_MARKER,
        OWNER_WORDING_MARKER,
    );
    assert!(placeholder.is_none());
    let Some(env) = env_with(true, with_agreement(placeholder)).await else {
        return;
    };
    let reply = read_consent(&env, Auth::Session).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["object"], "ocr.consent");
    assert_eq!(reply.body["active"], false);
    assert_eq!(reply.body["accepted"], false);
    assert!(reply.body["text"].is_null() && reply.body["agreement_version"].is_null());
    assert!(
        !reply
            .raw
            .windows(OWNER_WORDING_MARKER.len())
            .any(|w| w == OWNER_WORDING_MARKER.as_bytes())
    );
    // Nothing to accept.
    let refused = accept(&env, "v1", &"0".repeat(64)).await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    // Browser jobs are admitted as before.
    let admitted = job(&env, Auth::Session).await;
    assert_eq!(admitted.status, StatusCode::ACCEPTED, "{}", admitted.body);
    assert_eq!(consent_rows(&env, &env.user).await, 0);
}

#[tokio::test]
async fn browser_jobs_wait_for_the_current_agreement_and_api_keys_do_not() {
    let first = agreement("2026-test-1", "Test agreement text, version one.");
    let Some(mut env) = env_with(true, with_agreement(Some(first.clone()))).await else {
        return;
    };
    let (_, key) = env.key("live").await;

    // Not accepted: the browser job is refused and names the version.
    let refused = job(&env, Auth::Session).await;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert_eq!(refused.body["error"]["code"], "consent_required");
    assert_eq!(refused.body["error"]["agreement_version"], "2026-test-1");
    // An API key job is not gated.
    let api = job(&env, Auth::Key(&key)).await;
    assert_eq!(api.status, StatusCode::ACCEPTED, "{}", api.body);

    // The agreement, as the browser shows it.
    let reply = read_consent(&env, Auth::Session).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(
        reply.body,
        json!({
            "object": "ocr.consent",
            "active": true,
            "agreement_version": "2026-test-1",
            "text": "Test agreement text, version one.",
            "accept_label": "Test acceptance line.",
            "text_sha256": first.sha256,
            "accepted": false,
            "accepted_at": null,
        })
    );
    // Session only, and a write needs an Idempotency-Key.
    assert_eq!(
        read_consent(&env, Auth::Key(&key)).await.status,
        StatusCode::FORBIDDEN
    );
    let keyed = env
        .call(
            "POST",
            "/api/ocr/v1/consent",
            Auth::Key(&key),
            Some(&unique("c")),
            Payload::Json(
                json!({ "agreement_version": first.version, "text_sha256": first.sha256 }),
            ),
        )
        .await;
    assert_eq!(keyed.status, StatusCode::FORBIDDEN, "{}", keyed.body);
    let unkeyed = env
        .call(
            "POST",
            "/api/ocr/v1/consent",
            Auth::Session,
            None,
            Payload::Json(
                json!({ "agreement_version": first.version, "text_sha256": first.sha256 }),
            ),
        )
        .await;
    assert_eq!(unkeyed.status, StatusCode::BAD_REQUEST, "{}", unkeyed.body);
    // Accepting other text than the one in force records nothing.
    let stale = accept(&env, &first.version, &"0".repeat(64)).await;
    assert_eq!(stale.status, StatusCode::CONFLICT, "{}", stale.body);
    assert_eq!(stale.body["error"]["code"], "consent_required");
    assert_eq!(consent_rows(&env, &env.user).await, 0);

    // Accepted: recorded once with the text's hash, and the job is admitted.
    let accepted = accept(&env, &first.version, &first.sha256).await;
    assert_eq!(accepted.status, StatusCode::OK, "{}", accepted.body);
    assert_eq!(accepted.body["accepted"], true);
    let at = accepted.body["accepted_at"].clone();
    assert!(at.is_string());
    let again = accept(&env, &first.version, &first.sha256).await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.body);
    assert_eq!(again.body["accepted_at"], at, "accepting again is a no-op");
    assert_eq!(consent_rows(&env, &env.user).await, 1);
    let stored: (String, String) = sqlx::query_as(
        r#"SELECT "agreementVersion", "textSha256" FROM "OcrConsent" WHERE "userId" = $1"#,
    )
    .bind(&env.user)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(stored, (first.version.clone(), first.sha256.clone()));
    assert_eq!(
        read_consent(&env, Auth::Session).await.body["accepted"],
        true
    );
    let admitted = job(&env, Auth::Session).await;
    assert_eq!(admitted.status, StatusCode::ACCEPTED, "{}", admitted.body);

    // A new version must be accepted again.
    let second = agreement("2026-test-2", "Test agreement text, version two.");
    redeploy(&mut env, Some(second.clone()));
    let refused = job(&env, Auth::Session).await;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert_eq!(refused.body["error"]["agreement_version"], "2026-test-2");
    assert_eq!(
        read_consent(&env, Auth::Session).await.body["accepted"],
        false
    );
    assert_eq!(
        accept(&env, &first.version, &first.sha256).await.status,
        StatusCode::CONFLICT,
        "the old version cannot be accepted any more"
    );
    assert_eq!(
        accept(&env, &second.version, &second.sha256).await.status,
        StatusCode::OK
    );
    assert_eq!(job(&env, Auth::Session).await.status, StatusCode::ACCEPTED);

    // So must edited text under the same version.
    let edited = agreement("2026-test-2", "Test agreement text, version two, edited.");
    redeploy(&mut env, Some(edited.clone()));
    assert_eq!(job(&env, Auth::Session).await.status, StatusCode::CONFLICT);
    assert_eq!(
        accept(&env, &edited.version, &edited.sha256).await.status,
        StatusCode::OK
    );
    assert_eq!(job(&env, Auth::Session).await.status, StatusCode::ACCEPTED);
    assert_eq!(consent_rows(&env, &env.user).await, 3);

    // Back to the placeholder: no gate, even for someone who never accepted.
    let Some(other) = env_with(true, with_agreement(None)).await else {
        return;
    };
    assert_eq!(
        job(&other, Auth::Session).await.status,
        StatusCode::ACCEPTED
    );
}

#[tokio::test]
async fn erasure_keeps_acceptances_under_the_pseudonym() {
    let Some(env) = env_with(true, common::config()).await else {
        return;
    };
    let accepted = agreement("2026-test-1", "Test agreement text.");
    consent::accept(&env.pool, &env.user, &accepted, now())
        .await
        .unwrap();
    // Accepting twice keeps one row.
    consent::accept(&env.pool, &env.user, &accepted, now())
        .await
        .unwrap();
    assert_eq!(consent_rows(&env, &env.user).await, 1);
    let pseudonym = erasure::pseudonym(&unique("del_"));
    let report = erasure::erase_account(
        &env.pool,
        Some(env.storage.as_ref()),
        &env.user,
        &pseudonym,
        now(),
    )
    .await
    .unwrap();
    assert!(report.rows_pseudonymized >= 1);
    assert_eq!(consent_rows(&env, &env.user).await, 0);
    assert_eq!(consent_rows(&env, &pseudonym).await, 1);
    assert!(
        consent::accepted_at(&env.pool, &pseudonym, &accepted)
            .await
            .unwrap()
            .is_some(),
        "the evidence is kept with the version and text hash"
    );
    // A retry changes nothing.
    erasure::erase_account(
        &env.pool,
        Some(env.storage.as_ref()),
        &env.user,
        &pseudonym,
        now(),
    )
    .await
    .unwrap();
    assert_eq!(consent_rows(&env, &pseudonym).await, 1);
}
