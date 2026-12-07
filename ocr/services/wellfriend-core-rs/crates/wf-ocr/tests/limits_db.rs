//! QF-4743 and QF-4744 (security assessment 2026-11-10 WF-89, WF-245):
//! a template built from a description is held to a job's rules (no test
//! key, the AI-processing agreement, a daily build quota), and the
//! count-then-insert limits (unfinished jobs, templates) hold under
//! parallel requests.
//!
//! Skipped without `WF_CORE_TEST_DATABASE_URL`.

mod common;

use axum::http::StatusCode;
use common::{Auth, Payload, config, env, env_with, unique};
use serde_json::json;
use wf_ocr::templates::MAX_DESCRIPTION_BUILDS_PER_DAY;

const PDF: &[u8] = b"%PDF-1.7\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n";

async fn describe(env: &common::Env, auth: Auth<'_>, name: &str) -> common::Reply {
    env.call(
        "POST",
        "/api/ocr/v1/templates?wait=false",
        auth,
        Some(&unique("tpl")),
        Payload::Json(json!({ "name": name, "description": "Invoice number, date and total." })),
    )
    .await
}

#[tokio::test]
async fn description_builds_need_a_live_caller_the_agreement_and_stay_within_a_daily_quota() {
    let Some(env) = env(true).await else { return };
    // A test key never reaches the provider.
    let (_, test_key) = env.key("test").await;
    let refused = describe(&env, Auth::Key(&test_key), "from a test key").await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    // Without the AI-processing agreement nothing is sent.
    common::set_ai_processing(&env.pool, &env.user, false).await;
    let refused = describe(&env, Auth::Session, "no agreement").await;
    assert!(refused.status.is_client_error(), "{}", refused.body);
    assert_ne!(refused.status, StatusCode::ACCEPTED);
    common::set_ai_processing(&env.pool, &env.user, true).await;
    // The daily quota.
    for n in 0..MAX_DESCRIPTION_BUILDS_PER_DAY {
        let created = describe(&env, Auth::Session, &format!("t{n}")).await;
        assert_eq!(created.status, StatusCode::ACCEPTED, "{n}: {}", created.body);
    }
    let over = describe(&env, Auth::Session, "one too many").await;
    assert_eq!(over.status, StatusCode::TOO_MANY_REQUESTS, "{}", over.body);
    assert_eq!(over.body["error"]["code"], "rate_limited");
}

#[tokio::test]
async fn parallel_job_requests_cannot_pass_the_unfinished_job_limit() {
    let mut config = config();
    config.limits.concurrent_jobs_free = 1;
    // The upload budget (QF-5964 raised the per-file cap to 100 MB, so four undeclared uploads fill the default 400 MB)
    // is not what this test is about.
    config.upload_budget = wf_ocr::upload::UploadBudget::new(64 * 1024 * 1024 * 1024);
    let Some(env) = env_with(true, config).await else {
        return;
    };
    let keys: Vec<String> = (0..6).map(|_| unique("par")).collect();
    let replies = futures_util::future::join_all(keys.iter().map(|key| {
        env.call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Session,
            Some(key),
            Payload::Upload {
                options: json!({}),
                name: "a.pdf",
                bytes: PDF,
            },
        )
    }))
    .await;
    let accepted = replies.iter().filter(|r| r.status == StatusCode::ACCEPTED).count();
    let limited = replies
        .iter()
        .filter(|r| r.status == StatusCode::TOO_MANY_REQUESTS)
        .count();
    assert_eq!((accepted, limited), (1, 5), "{:?}", replies.iter().map(|r| (r.status, r.body.clone())).collect::<Vec<_>>());
}
