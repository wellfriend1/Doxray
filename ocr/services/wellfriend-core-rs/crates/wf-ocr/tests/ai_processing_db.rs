//! QF-2591: Wellfriend OCR refuses every job that would reach the AI
//! provider while the account has not accepted the AI processing agreement,
//! with the tools service's `403 AI_PROCESSING_NOT_ENABLED` and the page
//! where it is accepted; after accepting (or accepting again after a
//! withdrawal) the job is admitted. Test keys, which do no AI work, are not
//! gated. Skipped without `WF_CORE_TEST_DATABASE_URL`.

mod common;

use axum::http::StatusCode;
use common::{Auth, Env, Payload, env, set_ai_processing, unique};
use serde_json::json;

const PDF: &[u8] = b"%PDF-1.7\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n";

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

fn assert_refused(reply: &common::Reply) {
    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.body);
    assert_eq!(
        reply.body["error"]["code"], "AI_PROCESSING_NOT_ENABLED",
        "{}",
        reply.body
    );
    assert_eq!(
        reply.body["error"]["agreement_url"], "/legal/accept",
        "{}",
        reply.body
    );
    assert_eq!(
        reply.body["error"]["agreement_version"],
        wf_ocr::consent::AI_PROCESSING_VERSION
    );
    assert!(
        reply.body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("/legal/accept")
    );
}

async fn jobs(env: &Env) -> i64 {
    sqlx::query_scalar(r#"SELECT COUNT(*) FROM "OcrJob" WHERE "userId" = $1"#)
        .bind(&env.user)
        .fetch_one(&env.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn jobs_wait_for_the_account_ai_processing_agreement() {
    let Some(env) = env(true).await else {
        return;
    };
    let (_, live) = env.key("live").await;
    let (_, test_key) = env.key("test").await;

    // Never accepted (the column is off and no acceptance exists).
    sqlx::query(r#"DELETE FROM "UserConsent" WHERE "userId" = $1"#)
        .bind(&env.user)
        .execute(&env.pool)
        .await
        .unwrap();
    set_ai_processing(&env.pool, &env.user, false).await;
    assert_refused(&job(&env, Auth::Session).await);
    assert_refused(&job(&env, Auth::Key(&live)).await);
    assert_eq!(jobs(&env).await, 0, "a refused job stores nothing");
    // A test key's sample job does no AI work.
    assert_eq!(
        job(&env, Auth::Key(&test_key)).await.status,
        StatusCode::ACCEPTED
    );

    // An acceptance of an older agreement version does not count.
    sqlx::query(
        r#"INSERT INTO "UserConsent" (id, "userId", type, version, "agreedAt") VALUES ($1, $2, 'ai_processing', '2026-01-01', clock_timestamp())"#,
    )
    .bind(unique("consent_"))
    .bind(&env.user)
    .execute(&env.pool)
    .await
    .unwrap();
    sqlx::query(r#"UPDATE "User" SET "aiProcessingAllowed" = true WHERE id = $1"#)
        .bind(&env.user)
        .execute(&env.pool)
        .await
        .unwrap();
    assert_refused(&job(&env, Auth::Session).await);

    // Accepted: admitted on both channels.
    set_ai_processing(&env.pool, &env.user, true).await;
    assert_eq!(job(&env, Auth::Session).await.status, StatusCode::ACCEPTED);
    assert_eq!(
        job(&env, Auth::Key(&live)).await.status,
        StatusCode::ACCEPTED
    );

    // Withdrawn, then accepted again.
    set_ai_processing(&env.pool, &env.user, false).await;
    assert_refused(&job(&env, Auth::Session).await);
    set_ai_processing(&env.pool, &env.user, true).await;
    assert_eq!(job(&env, Auth::Session).await.status, StatusCode::ACCEPTED);
}
