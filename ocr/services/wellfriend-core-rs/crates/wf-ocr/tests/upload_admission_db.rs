//! QF-4742 (security assessment 2026-11-10 WF-26): an OCR job request is
//! refused for its balance, agreement or unfinished jobs before its body is
//! read, and its body's bytes are reserved from the process's upload budget
//! before one byte is buffered (`503 engine_busy` when it is spent).
//!
//! Skipped without `WF_CORE_TEST_DATABASE_URL`.

mod common;

use axum::http::StatusCode;
use common::{Auth, Payload, config, env_with, unique};
use serde_json::json;
use wf_ocr::upload::UploadBudget;

const PDF: &[u8] = b"%PDF-1.7\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n";

#[tokio::test]
async fn an_empty_balance_is_refused_before_the_body_is_read() {
    let mut config = config();
    // A cap the upload is over: were the body read first, the answer would
    // be `file_too_large`.
    config.limits.max_upload_bytes = 1024;
    // No verified e-mail: no free grant, no page to run on.
    let Some(env) = env_with(false, config).await else {
        return;
    };
    let (_, key) = env.key("live").await;
    let mut big = PDF.to_vec();
    big.resize(64 * 1024, b' ');
    let refused = env
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Key(&key),
            Some(&unique("job")),
            Payload::Upload {
                options: json!({}),
                name: "a.pdf",
                bytes: &big,
            },
        )
        .await;
    assert_eq!(refused.status, StatusCode::PAYMENT_REQUIRED, "{}", refused.body);
    assert_eq!(refused.body["error"]["code"], "insufficient_pages");
    assert!(env.storage.keys().is_empty());
}

#[tokio::test]
async fn a_spent_upload_budget_answers_503_before_buffering() {
    let mut config = config();
    let budget = UploadBudget::new(1024 * 1024);
    config.upload_budget = budget.clone();
    let Some(env) = env_with(true, config).await else {
        return;
    };
    // A test key: no balance or agreement stands in the way.
    let (_, key) = env.key("test").await;
    let held = budget.reserve(1024 * 1024).unwrap();
    let busy = submit(&env, &key).await;
    assert_eq!(busy.status, StatusCode::SERVICE_UNAVAILABLE, "{}", busy.body);
    assert_eq!(busy.body["error"]["code"], "engine_busy");
    drop(held);
    let accepted = submit(&env, &key).await;
    assert_eq!(accepted.status, StatusCode::ACCEPTED, "{}", accepted.body);
    // Every reservation was returned.
    assert_eq!(budget.available_kib(), 1024);
}

async fn submit(env: &common::Env, key: &str) -> common::Reply {
    env.call(
        "POST",
        "/api/ocr/v1/jobs",
        Auth::Key(key),
        Some(&unique("job")),
        Payload::Upload {
            options: json!({}),
            name: "a.pdf",
            bytes: PDF,
        },
    )
    .await
}
