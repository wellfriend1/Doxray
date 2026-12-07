//! The job lifecycle's last steps against PostgreSQL (architecture §13.2,
//! §13.4, §15.1, §15.5): a cancel that keeps the pages already done and gives
//! the job a result covering them, the public page failure codes, account
//! erasure of OCR content with the ledger kept under a pseudonym, and the
//! 13-month purge of job metadata.
//!
//! Skipped without `WF_CORE_TEST_DATABASE_URL`.

mod common;

use axum::http::StatusCode;
use common::{Auth, Payload, env, unique};
use ocr_core::OcrErrorCode;
use serde_json::{Value, json};
use wf_foundation::time::now;
use wf_ocr::ledger::Source;
use wf_ocr::ledger::db as ledger;
use wf_ocr::lifecycle::{self, JobStatus, PageEnd, PageResult, Settled};
use wf_ocr::{erasure, store};

const PDF: &[u8] = b"%PDF-1.7\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n";

/// A live job of `env` with `pages` pages admitted (reserved).
async fn admitted_job(env: &common::Env, key: &str, pages: i64) -> String {
    let created = env
        .call(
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
        .await;
    assert_eq!(created.status, StatusCode::ACCEPTED, "{}", created.body);
    let job = created.body["id"].as_str().unwrap().to_owned();
    let at = now();
    lifecycle::admit_pages(
        &env.pool,
        &job,
        pages,
        2000,
        at + chrono::Duration::hours(6),
        at,
    )
    .await
    .unwrap();
    job
}

/// (used, reserved) of the person's free API bucket.
async fn free_api(env: &common::Env) -> (i64, i64) {
    let bucket = ledger::buckets(&env.pool, &env.user)
        .await
        .unwrap()
        .into_iter()
        .find(|b| b.view.source == Source::FreeApi)
        .unwrap()
        .view;
    (bucket.used, bucket.reserved)
}

/// (type, pages, pageNo) of the job's ledger entries, by type and page.
async fn job_entries(env: &common::Env, job: &str) -> Vec<(String, i32, Option<i32>)> {
    sqlx::query_as(
        r#"SELECT type, pages, "pageNo" FROM "OcrLedgerEntry" WHERE "jobId" = $1
           ORDER BY CASE type WHEN 'RESERVE' THEN 0 WHEN 'COMMIT' THEN 1 ELSE 2 END, "pageNo" NULLS LAST"#,
    )
    .bind(job)
    .fetch_all(&env.pool)
    .await
    .unwrap()
}

async fn finalize_task(env: &common::Env, job: &str) -> Option<(String, i32)> {
    sqlx::query_as(
        r#"SELECT status, attempts FROM "OcrPageTask" WHERE "jobId" = $1 AND stage = 'finalize' AND "pageNo" = 0"#,
    )
    .bind(job)
    .fetch_optional(&env.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn cancel_releases_pending_pages_exactly_and_keeps_a_result_for_the_done_ones() {
    let Some(env) = env(true).await else { return };
    let Some(other) = common::env(true).await else {
        return;
    };
    let (_, key) = env.key("live").await;
    let job = admitted_job(&env, &key, 5).await;
    let at = now();
    let read = PageResult {
        kind: Some("born_digital".into()),
        result_key: Some(format!(
            "{}pages/1.json",
            store::job_prefix(&env.user, &job).unwrap()
        )),
        ..PageResult::default()
    };
    // Page 1 read (charged), page 2 blank (released), page 3 failed (released);
    // pages 4 and 5 are still pending, and a finalize task was queued early.
    lifecycle::page_done(&env.pool, &job, 1, PageEnd::Succeeded, &read, at)
        .await
        .unwrap();
    lifecycle::page_done(
        &env.pool,
        &job,
        2,
        PageEnd::Blank,
        &PageResult::default(),
        at,
    )
    .await
    .unwrap();
    lifecycle::page_failed(&env.pool, &job, 3, OcrErrorCode::EngineOutputInvalid, at)
        .await
        .unwrap();
    sqlx::query(
        r#"INSERT INTO "OcrPageTask" (id, "jobId", "userId", "pageNo", stage, status, attempts, "maxAttempts", priority, "availableAt", payload, "createdAt", "updatedAt")
           VALUES ($1, $2, $3, 0, 'finalize', 'leased', 2, 5, 1, now(), '{}'::jsonb, now(), now())"#,
    )
    .bind(unique("ocrtask_"))
    .bind(&job)
    .bind(&env.user)
    .execute(&env.pool)
    .await
    .unwrap();
    assert_eq!(free_api(&env).await, (1, 2), "two pages still held");

    let path = format!("/api/ocr/v1/jobs/{job}/cancel");
    // A write needs its Idempotency-Key; another person's job is not found.
    let missing = env
        .call("POST", &path, Auth::Key(&key), None, Payload::Empty)
        .await;
    assert_eq!(missing.status, StatusCode::BAD_REQUEST, "{}", missing.body);
    let (_, other_key) = other.key("live").await;
    let foreign = other
        .call(
            "POST",
            &path,
            Auth::Key(&other_key),
            Some(&unique("c")),
            Payload::Empty,
        )
        .await;
    assert_eq!(
        (foreign.status, foreign.body["error"]["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("job_not_found"))
    );

    let canceled = env
        .call(
            "POST",
            &path,
            Auth::Key(&key),
            Some(&unique("c")),
            Payload::Empty,
        )
        .await;
    assert_eq!(canceled.status, StatusCode::OK, "{}", canceled.body);
    assert_eq!(canceled.body["status"], "canceled");
    assert_eq!(canceled.body["canceled_now"], true);
    assert_eq!(
        canceled.body["pages"],
        json!({ "total": 5, "done": 2, "failed": 1, "charged": 1, "free": 1 })
    );
    assert_eq!(
        (
            canceled.body["result"]["available"].as_bool(),
            canceled.body["result"]["pending"].as_bool(),
            canceled.body["result"]["expired"].as_bool(),
        ),
        (Some(false), Some(true), Some(false)),
        "the done pages' result is being assembled"
    );
    // The public code of the failed page (architecture §13.4).
    assert_eq!(
        canceled.body["failed_pages"],
        json!([{ "page_no": 3, "code": "engine_failed" }])
    );

    // The ledger: page 1 committed, pages 2 and 3 released one by one, and
    // exactly the two pending pages released by the cancel.
    assert_eq!(
        free_api(&env).await,
        (1, 0),
        "done pages stay charged; the rest are released"
    );
    let entries = job_entries(&env, &job).await;
    assert_eq!(
        entries
            .iter()
            .map(|(kind, pages, page)| (kind.as_str(), *pages, *page))
            .collect::<Vec<_>>(),
        [
            ("RESERVE", 5, None),
            ("COMMIT", 1, Some(1)),
            ("RELEASE", 1, Some(2)),
            ("RELEASE", 1, Some(3)),
            ("RELEASE", 2, None),
        ],
        "{entries:?}"
    );
    let pages: Vec<(i32, String)> = sqlx::query_as(
        r#"SELECT "pageNo", status FROM "OcrPage" WHERE "jobId" = $1 ORDER BY "pageNo""#,
    )
    .bind(&job)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(
        pages
            .iter()
            .map(|(n, s)| (*n, s.as_str()))
            .collect::<Vec<_>>(),
        [
            (1, "succeeded"),
            (2, "blank"),
            (3, "failed"),
            (4, "canceled"),
            (5, "canceled")
        ]
    );
    let page_tasks: Vec<String> = sqlx::query_scalar(
        r#"SELECT DISTINCT status FROM "OcrPageTask" WHERE "jobId" = $1 AND stage = 'page' AND "pageNo" > 3"#,
    )
    .bind(&job)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(page_tasks, ["canceled"]);
    assert_eq!(
        finalize_task(&env, &job).await,
        Some(("queued".into(), 0)),
        "the finalize the cancel stopped is queued again, with fresh attempts"
    );
    // A page that finishes after the cancel is never charged.
    assert_eq!(
        lifecycle::page_done(&env.pool, &job, 4, PageEnd::Succeeded, &read, now())
            .await
            .unwrap(),
        Settled::JobClosed
    );
    // Canceling again changes nothing and writes no entry.
    let again = env
        .call(
            "POST",
            &path,
            Auth::Key(&key),
            Some(&unique("c")),
            Payload::Empty,
        )
        .await;
    assert_eq!(again.status, StatusCode::OK);
    assert_eq!(
        (
            again.body["status"].as_str(),
            again.body["canceled_now"].as_bool()
        ),
        (Some("canceled"), Some(false))
    );
    assert_eq!(job_entries(&env, &job).await.len(), entries.len());
    let not_yet = env
        .call(
            "GET",
            &format!("/api/ocr/v1/jobs/{job}/result"),
            Auth::Key(&key),
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(
        (not_yet.status, not_yet.body["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("result_not_ready"))
    );

    // The worker's finalize stores the document of the done pages and
    // records it; the job stays canceled, with a result.
    let mut document = wf_ocr::sample::document(&job, false);
    document.pages.truncate(1);
    document.failed_pages = vec![ocr_core::FailedPage {
        page_no: 3,
        code: "engine_output_invalid".into(),
        retryable: false,
    }];
    let document_key = store::document_key(&env.user, &job).unwrap();
    env.storage
        .put(&document_key, &serde_json::to_vec(&document).unwrap());
    sqlx::query(r#"UPDATE "OcrPageTask" SET status = 'succeeded' WHERE "jobId" = $1 AND stage = 'finalize'"#)
        .bind(&job)
        .execute(&env.pool)
        .await
        .unwrap();
    assert!(
        lifecycle::finish_canceled(&env.pool, &job, &document_key, now())
            .await
            .unwrap()
    );
    assert!(
        !lifecycle::finish_canceled(&env.pool, &job, &document_key, now())
            .await
            .unwrap(),
        "recorded once"
    );
    let shown = env
        .call(
            "GET",
            &format!("/api/ocr/v1/jobs/{job}"),
            Auth::Key(&key),
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(shown.body["status"], "canceled");
    assert_eq!(
        (
            shown.body["result"]["available"].as_bool(),
            shown.body["result"]["pending"].as_bool()
        ),
        (Some(true), Some(false))
    );
    let result = env
        .call(
            "GET",
            &format!("/api/ocr/v1/jobs/{job}/result?format=json"),
            Auth::Key(&key),
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(result.status, StatusCode::OK, "{}", result.body);
    assert_eq!(result.body["status"], "canceled");
    assert_eq!(result.body["pages"].as_array().unwrap().len(), 1);
    assert_eq!(
        result.body["failed_pages"][0]["code"], "engine_failed",
        "a stored engine code is shown by its public name"
    );
    assert_eq!(
        free_api(&env).await,
        (1, 0),
        "the result costs nothing more"
    );
    assert_eq!(
        ledger::reconcile(&env.pool, &env.user).await.unwrap(),
        Vec::<String>::new()
    );

    // DELETE still deletes the results.
    let deleted = env
        .call(
            "DELETE",
            &format!("/api/ocr/v1/jobs/{job}"),
            Auth::Key(&key),
            Some(&unique("d")),
            Payload::Empty,
        )
        .await;
    assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.body);
    assert_eq!(deleted.body["result"]["expired"], true);
    assert!(env.storage.keys().is_empty());
    assert!(
        !lifecycle::finish_canceled(&env.pool, &job, &document_key, now())
            .await
            .unwrap(),
        "a late finalize never brings deleted results back"
    );

    // A finished job is answered unchanged; a job canceled before any page
    // was done queues no finalize.
    let quiet = admitted_job(&env, &key, 2).await;
    let reply = env
        .call(
            "POST",
            &format!("/api/ocr/v1/jobs/{quiet}/cancel"),
            Auth::Key(&key),
            Some(&unique("c")),
            Payload::Empty,
        )
        .await;
    assert_eq!(
        (
            reply.body["status"].as_str(),
            reply.body["result"]["pending"].as_bool()
        ),
        (Some("canceled"), Some(false))
    );
    assert_eq!(finalize_task(&env, &quiet).await, None);
    let finished = admitted_job(&env, &key, 1).await;
    lifecycle::page_done(&env.pool, &finished, 1, PageEnd::Succeeded, &read, now())
        .await
        .unwrap();
    assert_eq!(
        lifecycle::finish(&env.pool, &finished, None, now())
            .await
            .unwrap(),
        JobStatus::Completed
    );
    let unchanged = env
        .call(
            "POST",
            &format!("/api/ocr/v1/jobs/{finished}/cancel"),
            Auth::Key(&key),
            Some(&unique("c")),
            Payload::Empty,
        )
        .await;
    assert_eq!(unchanged.status, StatusCode::OK);
    assert_eq!(
        (
            unchanged.body["status"].as_str(),
            unchanged.body["canceled_now"].as_bool()
        ),
        (Some("completed"), Some(false))
    );
    assert_eq!(free_api(&env).await, (2, 0));
    assert_eq!(
        ledger::reconcile(&env.pool, &env.user).await.unwrap(),
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn failed_pages_answer_with_the_public_page_codes() {
    let Some(env) = env(true).await else { return };
    let (_, key) = env.key("live").await;
    let job = admitted_job(&env, &key, 5).await;
    let at = now();
    lifecycle::page_done(
        &env.pool,
        &job,
        1,
        PageEnd::Succeeded,
        &PageResult::default(),
        at,
    )
    .await
    .unwrap();
    for (page, code) in [
        (2, OcrErrorCode::FileCorrupt),
        (3, OcrErrorCode::EngineUnavailable),
        (4, OcrErrorCode::EngineTimeout),
        (5, OcrErrorCode::ContentRefused),
    ] {
        lifecycle::page_failed(&env.pool, &job, page, code, at)
            .await
            .unwrap();
    }
    let reply = env
        .call(
            "GET",
            &format!("/api/ocr/v1/jobs/{job}"),
            Auth::Key(&key),
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(
        reply.body["failed_pages"],
        json!([
            { "page_no": 2, "code": "unreadable" },
            { "page_no": 3, "code": "engine_failed" },
            { "page_no": 4, "code": "timeout" },
            { "page_no": 5, "code": "content_refused" },
        ])
    );
    // The page rows and the ledger keep the engine's own codes.
    let stored: Vec<String> = sqlx::query_scalar(
        r#"SELECT "errorCode" FROM "OcrPage" WHERE "jobId" = $1 AND status = 'failed' ORDER BY "pageNo""#,
    )
    .bind(&job)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(
        stored,
        [
            "file_corrupt",
            "engine_unavailable",
            "engine_timeout",
            "content_refused"
        ]
    );
    let reasons: Vec<Option<String>> = sqlx::query_scalar(
        r#"SELECT reason FROM "OcrLedgerEntry" WHERE "jobId" = $1 AND type = 'RELEASE' ORDER BY "pageNo""#,
    )
    .bind(&job)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(reasons[0].as_deref(), Some("file_corrupt"));
    let _: Value = reply.body;
}

/// Rows still carrying `user` in any OCR table with a `userId` column.
async fn rows_keyed_on(env: &common::Env, user: &str) -> Vec<(String, i64)> {
    let tables: Vec<String> = sqlx::query_scalar(
        r#"SELECT table_name::text FROM information_schema.columns
           WHERE table_schema = current_schema() AND column_name = 'userId' AND table_name LIKE 'Ocr%' ORDER BY 1"#,
    )
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert!(tables.len() >= 18, "{tables:?}");
    let mut found = Vec::new();
    for table in tables {
        let count: i64 = sqlx::query_scalar(&format!(
            r#"SELECT COUNT(*) FROM "{table}" WHERE "userId" = $1"#
        ))
        .bind(user)
        .fetch_one(&env.pool)
        .await
        .unwrap();
        if count > 0 {
            found.push((table, count));
        }
    }
    found
}

#[tokio::test]
async fn account_erasure_deletes_ocr_content_and_keeps_the_ledger_under_a_pseudonym() {
    let Some(env) = env(true).await else { return };
    let Some(other) = common::env(true).await else {
        return;
    };
    let (_, key) = env.key("live").await;
    // A finished job with a result, a running job holding pages, a template,
    // a webhook endpoint with a delivery, a browser plan and a pending top-up.
    let finished = admitted_job(&env, &key, 1).await;
    lifecycle::page_done(
        &env.pool,
        &finished,
        1,
        PageEnd::Succeeded,
        &PageResult::default(),
        now(),
    )
    .await
    .unwrap();
    let document_key = store::document_key(&env.user, &finished).unwrap();
    env.storage.put(&document_key, b"{}");
    lifecycle::finish(&env.pool, &finished, Some(&document_key), now())
        .await
        .unwrap();
    let running = admitted_job(&env, &key, 3).await;
    lifecycle::page_done(
        &env.pool,
        &running,
        1,
        PageEnd::Succeeded,
        &PageResult::default(),
        now(),
    )
    .await
    .unwrap();
    env.storage.put(
        &format!(
            "{}stages/1/intake-{}",
            store::job_prefix(&env.user, &running).unwrap(),
            "ab".repeat(32)
        ),
        b"page",
    );
    let template = env
        .call(
            "POST",
            "/api/ocr/v1/templates",
            Auth::Session,
            Some(&unique("t")),
            Payload::Json(json!({ "name": "Invoices", "queries": ["What is the total?"] })),
        )
        .await;
    assert_eq!(template.status, StatusCode::CREATED, "{}", template.body);
    let endpoint = unique("ocrwh_");
    sqlx::query(
        r#"INSERT INTO "OcrWebhookEndpoint" (id, "userId", url, events, "secretCiphertext", "secretEncryption", "secretWrappedKey", "secretSha256", "secretLast4", "updatedAt")
           VALUES ($1, $2, 'https://hooks.example.test/ocr', ARRAY['ocr.job.completed'], '\x00'::bytea, '{}'::jsonb, 'k', 's', 'abcd', now())"#,
    )
    .bind(&endpoint)
    .bind(&env.user)
    .execute(&env.pool)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO "OcrWebhookDelivery" (id, "endpointId", "userId", "jobId", event, "dedupeKey", payload, "nextAttemptAt", "updatedAt")
           VALUES ($1, $2, $3, $4, 'ocr.job.completed', $1, '{"job":{"input":"secret.pdf"}}'::jsonb, now(), now())"#,
    )
    .bind(unique("ocrmsg_"))
    .bind(&endpoint)
    .bind(&env.user)
    .bind(&finished)
    .execute(&env.pool)
    .await
    .unwrap();
    let plan = unique("ocrplan_");
    sqlx::query(
        r#"INSERT INTO "OcrPlanSubscription" (id, "userId", status, mode, "idempotencyKey", "updatedAt")
           VALUES ($1, $2, 'active', 'test', $3, now())"#,
    )
    .bind(&plan)
    .bind(&env.user)
    .bind(unique("k"))
    .execute(&env.pool)
    .await
    .unwrap();
    other
        .storage
        .put(&format!("ocr/{}/kept/input/a.pdf", other.user), b"x");
    env.storage
        .put(&format!("ocr/{}/kept/input/a.pdf", other.user), b"x");
    let entries_before: i64 =
        sqlx::query_scalar(r#"SELECT COUNT(*) FROM "OcrLedgerEntry" WHERE "userId" = $1"#)
            .bind(&env.user)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    let email_hash: String =
        sqlx::query_scalar(r#"SELECT "emailHash" FROM "OcrFreeGrant" WHERE "userId" = $1"#)
            .bind(&env.user)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    let pseudonym = erasure::pseudonym(&unique("del_"));

    // A plan that still renews refuses the erasure; nothing is touched.
    let refused = erasure::erase_account(
        &env.pool,
        Some(env.storage.as_ref()),
        &env.user,
        &pseudonym,
        now(),
    )
    .await;
    assert!(
        matches!(refused, Err(erasure::ErasureError::PlanRenewing)),
        "{refused:?}"
    );
    assert!(
        refused
            .unwrap_err()
            .to_string()
            .starts_with("ocr_plan_renewing")
    );
    assert!(
        env.storage
            .keys()
            .iter()
            .any(|k| k.starts_with(&format!("ocr/{}/", env.user)))
    );
    sqlx::query(r#"UPDATE "OcrPlanSubscription" SET "cancelAtPeriodEnd" = true WHERE id = $1"#)
        .bind(&plan)
        .execute(&env.pool)
        .await
        .unwrap();

    let report = erasure::erase_account(
        &env.pool,
        Some(env.storage.as_ref()),
        &env.user,
        &pseudonym,
        now(),
    )
    .await
    .unwrap();
    assert_eq!(report.jobs_canceled, 1, "the running job is canceled first");
    assert_eq!(
        report.objects_deleted, 4,
        "two uploads, a result and a stage checkpoint"
    );
    assert!(report.rows_deleted > 0 && report.rows_pseudonymized > 0);
    // No object and no row keeps the person's id; another person's files stay.
    assert_eq!(
        env.storage.keys(),
        [format!("ocr/{}/kept/input/a.pdf", other.user)]
    );
    assert_eq!(
        rows_keyed_on(&env, &env.user).await,
        Vec::<(String, i64)>::new()
    );
    for table in [
        "OcrJob",
        "OcrPage",
        "OcrPageTask",
        "OcrApiKey",
        "OcrTemplate",
        "OcrWebhookEndpoint",
        "OcrWebhookDelivery",
        "OcrIdempotencyKey",
    ] {
        let left: i64 = sqlx::query_scalar(&format!(
            r#"SELECT COUNT(*) FROM "{table}" WHERE "userId" = $1"#
        ))
        .bind(&pseudonym)
        .fetch_one(&env.pool)
        .await
        .unwrap();
        assert_eq!(left, 0, "{table} rows are deleted, not pseudonymized");
    }
    // The ledger and the money records stay, whole, under the pseudonym, and
    // still balance (the running job's held pages were released).
    let entries_after: i64 =
        sqlx::query_scalar(r#"SELECT COUNT(*) FROM "OcrLedgerEntry" WHERE "userId" = $1"#)
            .bind(&pseudonym)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(
        entries_after,
        entries_before + 1,
        "one RELEASE for the canceled job, nothing removed"
    );
    assert_eq!(
        ledger::reconcile(&env.pool, &pseudonym).await.unwrap(),
        Vec::<String>::new()
    );
    let kept: (String, i64) = sqlx::query_as(
        r#"SELECT (SELECT "emailHash" FROM "OcrFreeGrant" WHERE "userId" = $1),
                  (SELECT COUNT(*) FROM "OcrPlanSubscription" WHERE "userId" = $1)"#,
    )
    .bind(&pseudonym)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(kept, (email_hash, 1));
    // The append-only trigger allows the pseudonym and nothing else.
    for statement in [
        r#"UPDATE "OcrLedgerEntry" SET reason = 'changed' WHERE "userId" = $1"#,
        r#"DELETE FROM "OcrLedgerEntry" WHERE "userId" = $1"#,
    ] {
        let error = sqlx::query(statement)
            .bind(&pseudonym)
            .execute(&env.pool)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("append-only"), "{error}");
    }
    // The old key is gone; the same e-mail is never granted free pages again.
    let revoked = env
        .call(
            "GET",
            "/api/ocr/v1/usage",
            Auth::Key(&key),
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(revoked.status, StatusCode::UNAUTHORIZED, "{}", revoked.body);
    assert!(
        !ledger::grant_free(&env.pool, &unique("ocr_again_"), &env.email, true, now())
            .await
            .unwrap()
    );
    // A retry finds nothing left to do.
    let again = erasure::erase_account(
        &env.pool,
        Some(env.storage.as_ref()),
        &env.user,
        &pseudonym,
        now(),
    )
    .await
    .unwrap();
    assert_eq!(again.affected(), 0, "{again:?}");
    assert!(matches!(
        erasure::erase_account(&env.pool, None, &env.user, &env.user, now()).await,
        Err(erasure::ErasureError::InvalidPseudonym)
    ));
}

#[tokio::test]
async fn job_metadata_older_than_13_months_is_purged_and_the_ledger_stays() {
    let Some(env) = env(true).await else { return };
    let (_, key) = env.key("live").await;
    let mut jobs = Vec::new();
    for _ in 0..2 {
        let job = admitted_job(&env, &key, 1).await;
        lifecycle::page_done(
            &env.pool,
            &job,
            1,
            PageEnd::Succeeded,
            &PageResult::default(),
            now(),
        )
        .await
        .unwrap();
        lifecycle::finish(&env.pool, &job, None, now())
            .await
            .unwrap();
        jobs.push(job);
    }
    let unfinished = admitted_job(&env, &key, 1).await;
    let at = now();
    let old = at.checked_sub_months(chrono::Months::new(13)).unwrap() - chrono::Duration::days(1);
    let recent = at.checked_sub_months(chrono::Months::new(12)).unwrap();
    for (job, created) in [(&jobs[0], old), (&jobs[1], recent), (&unfinished, old)] {
        sqlx::query(r#"UPDATE "OcrJob" SET "createdAt" = $2 WHERE id = $1"#)
            .bind(job)
            .bind(created)
            .execute(&env.pool)
            .await
            .unwrap();
    }
    // A file the retention sweeper missed goes with the row.
    env.storage.put(
        &format!(
            "{}result/document.json",
            store::job_prefix(&env.user, &jobs[0]).unwrap()
        ),
        b"{}",
    );
    let entries_before: i64 =
        sqlx::query_scalar(r#"SELECT COUNT(*) FROM "OcrLedgerEntry" WHERE "jobId" = $1"#)
            .bind(&jobs[0])
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert!(entries_before >= 2);

    let purged = wf_ocr::sweepers::purge_job_metadata(&env.state, at)
        .await
        .unwrap();
    assert!(purged >= 1);
    let left: Vec<String> =
        sqlx::query_scalar(r#"SELECT id FROM "OcrJob" WHERE "userId" = $1 ORDER BY id"#)
            .bind(&env.user)
            .fetch_all(&env.pool)
            .await
            .unwrap();
    let mut expected = vec![jobs[1].clone(), unfinished.clone()];
    expected.sort();
    assert_eq!(left, expected, "only the finished job past 13 months goes");
    let pages: i64 = sqlx::query_scalar(r#"SELECT COUNT(*) FROM "OcrPage" WHERE "jobId" = $1"#)
        .bind(&jobs[0])
        .fetch_one(&env.pool)
        .await
        .unwrap();
    assert_eq!(pages, 0);
    assert!(env.storage.keys().iter().all(|k| !k.contains(&jobs[0])));
    let entries_after: i64 =
        sqlx::query_scalar(r#"SELECT COUNT(*) FROM "OcrLedgerEntry" WHERE "jobId" = $1"#)
            .bind(&jobs[0])
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(entries_after, entries_before, "the ledger is permanent");
    assert_eq!(
        ledger::reconcile(&env.pool, &env.user).await.unwrap(),
        Vec::<String>::new()
    );
}

/// A stage checkpoint of `job`'s page 1: its object and its index row.
async fn checkpoint(env: &common::Env, job: &str, stage: &str) -> String {
    let hash = ocr_core::sha256_hex(format!("{job}{stage}").as_bytes());
    let key = store::stage_key(&env.user, job, 1, stage, &hash).unwrap();
    env.storage.put(&key, b"stage output");
    sqlx::query(
        r#"INSERT INTO "OcrStageCheckpoint" (id, "jobId", "userId", "pageNo", stage, "inputHash", "outputKey", "createdAt")
           VALUES ($1, $2, $3, 1, $4, $5, $6, now())"#,
    )
    .bind(unique("ocrstage_"))
    .bind(job)
    .bind(&env.user)
    .bind(stage)
    .bind(&hash)
    .bind(&key)
    .execute(&env.pool)
    .await
    .unwrap();
    key
}

async fn checkpoint_rows(env: &common::Env, job: &str) -> i64 {
    sqlx::query_scalar(r#"SELECT COUNT(*) FROM "OcrStageCheckpoint" WHERE "jobId" = $1"#)
        .bind(job)
        .fetch_one(&env.pool)
        .await
        .unwrap()
}

/// Architecture §15.5, checked in the database as well as in storage: the
/// 24-hour deletion of a job's page images and checkpoints takes their index
/// rows with them (they used to stay for 13 months, pointing at nothing), a
/// deleted job loses its rows at once, files a worker stored after the
/// deletion go with the 13-month purge, and model-call metrics go after 13
/// months like the jobs they describe.
#[tokio::test]
async fn retention_deletes_checkpoint_rows_with_their_objects_and_old_model_calls() {
    let Some(env) = env(true).await else { return };
    let (_, key) = env.key("live").await;
    let at = now();
    // A finished job whose inputs reach their 24 hours.
    let job = admitted_job(&env, &key, 1).await;
    lifecycle::page_done(
        &env.pool,
        &job,
        1,
        PageEnd::Succeeded,
        &PageResult::default(),
        at,
    )
    .await
    .unwrap();
    lifecycle::finish(&env.pool, &job, None, at).await.unwrap();
    let objects = [
        checkpoint(&env, &job, "intake").await,
        checkpoint(&env, &job, "page").await,
    ];
    assert_eq!(checkpoint_rows(&env, &job).await, 2);
    sqlx::query(
        r#"UPDATE "OcrJob" SET "inputExpiresAt" = now() - interval '1 minute' WHERE id = $1"#,
    )
    .bind(&job)
    .execute(&env.pool)
    .await
    .unwrap();
    wf_ocr::sweepers::retention(&env.state, now())
        .await
        .unwrap();
    let keys = env.storage.keys();
    assert!(objects.iter().all(|k| !keys.contains(k)), "{keys:?}");
    assert_eq!(
        checkpoint_rows(&env, &job).await,
        0,
        "the rows go with their objects"
    );

    // A job deleted while a page of it was still being read: its rows go at
    // once, and what the worker stored after the deletion goes at the purge.
    let deleted = admitted_job(&env, &key, 1).await;
    checkpoint(&env, &deleted, "intake").await;
    let mut tx = env.pool.begin().await.unwrap();
    lifecycle::cancel_tx(&mut tx, &deleted, at).await.unwrap();
    tx.commit().await.unwrap();
    wf_ocr::jobs::delete_content(&env.state, &env.user, &deleted, at)
        .await
        .unwrap();
    assert_eq!(checkpoint_rows(&env, &deleted).await, 0);
    let late = checkpoint(&env, &deleted, "page").await;
    let old = at.checked_sub_months(chrono::Months::new(13)).unwrap() - chrono::Duration::days(1);
    sqlx::query(r#"UPDATE "OcrJob" SET "createdAt" = $2 WHERE id = $1"#)
        .bind(&deleted)
        .bind(old)
        .execute(&env.pool)
        .await
        .unwrap();
    wf_ocr::sweepers::purge_job_metadata(&env.state, at)
        .await
        .unwrap();
    assert!(
        !env.storage.keys().contains(&late),
        "the late file is purged"
    );
    assert_eq!(checkpoint_rows(&env, &deleted).await, 0);

    // Model-call metrics: older than 13 months go, newer stay.
    let mut ids = Vec::new();
    for created in [old, at - chrono::Duration::days(90)] {
        let id = unique("ocrcall_");
        sqlx::query(
            r#"INSERT INTO "OcrModelCall" (id, "userId", "jobId", role, "modelKey", outcome, "createdAt")
               VALUES ($1, $2, $3, 'transcribe', 'mock/haiku', 'ok', $4)"#,
        )
        .bind(&id)
        .bind(&env.user)
        .bind(&job)
        .bind(created)
        .execute(&env.pool)
        .await
        .unwrap();
        ids.push(id);
    }
    assert!(
        wf_ocr::sweepers::purge_model_calls(&env.state, at)
            .await
            .unwrap()
            >= 1
    );
    let left: Vec<String> = sqlx::query_scalar(
        r#"SELECT id FROM "OcrModelCall" WHERE id = ANY($1) ORDER BY "createdAt""#,
    )
    .bind(&ids)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(left, [ids[1].clone()]);
}

/// Each worker process start reported under a new id (`ocr-worker-<pid>`)
/// and its `OcrEngineStatus` row was never deleted. A row whose worker
/// stopped reporting a day ago is purged; a live worker's row, and what the
/// monitoring reads show, stay.
#[tokio::test]
async fn engine_status_rows_of_workers_gone_a_day_are_purged() {
    let Some(env) = env(true).await else { return };
    let at = now();
    let (live, gone, quiet) = (
        unique("ocr-worker-live-"),
        unique("ocr-worker-gone-"),
        unique("ocr-worker-quiet-"),
    );
    // Reports are stamped on the database's clock: each is sent at its time.
    env.clock
        .set(&env.pool, at - chrono::Duration::days(3))
        .await;
    wf_ocr::monitoring::report_engine_status(&env.pool, &gone, 1, false)
        .await
        .unwrap();
    wf_ocr::model_routes::report_status(&env.pool, &gone, "builtin", None)
        .await
        .unwrap();
    // Quiet for an hour (a paused deploy): kept.
    env.clock
        .set(&env.pool, at - chrono::Duration::hours(1))
        .await;
    wf_ocr::monitoring::report_engine_status(&env.pool, &quiet, 0, false)
        .await
        .unwrap();
    env.clock.set(&env.pool, at).await;
    wf_ocr::monitoring::report_engine_status(&env.pool, &live, 0, false)
        .await
        .unwrap();
    assert!(
        wf_ocr::sweepers::purge_engine_status(&env.state, at)
            .await
            .unwrap()
            >= 1
    );
    let left: Vec<String> = sqlx::query_scalar(
        r#"SELECT "workerId" FROM "OcrEngineStatus" WHERE "workerId" = ANY($1) ORDER BY "workerId""#,
    )
    .bind(vec![live.clone(), gone.clone(), quiet.clone()])
    .fetch_all(&env.pool)
    .await
    .unwrap();
    let mut kept = vec![live.clone(), quiet];
    kept.sort();
    assert_eq!(left, kept);
    let dashboard = wf_ocr::monitoring::dashboard(&env.pool, 7, at)
        .await
        .unwrap();
    assert!(
        dashboard["workers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["worker_id"] == live.as_str()),
        "{dashboard}"
    );
    // The sweep pass runs it.
    assert!(
        include_str!("../src/sweepers.rs")
            .contains("engine_status_purged: purge_engine_status(state, now).await?,")
    );
}
