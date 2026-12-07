//! The service-side items of `/api/ocr/v1` against PostgreSQL (QF-2431,
//! QF-2424, QF-2428 open items): a failed job refunds the pages it charged,
//! intake progress keeps the stuck-job sweeper away (and a batch job waits
//! 48 hours), the job list, review-screen corrections, saved templates, URL
//! input refusals and the multi-table CSV served as a zip.
//!
//! Skipped without `WF_CORE_TEST_DATABASE_URL`.

mod common;

use axum::http::StatusCode;
use chrono::{Duration, NaiveDateTime};
use common::{Auth, Env, Payload, env, unique};
use ocr_core::{EngineVersion, ExtractedDocument, OcrDocument};
use serde_json::{Value, json};
use wf_foundation::time::now;
use wf_ocr::ledger::Source;
use wf_ocr::ledger::db as ledger;
use wf_ocr::lifecycle::{self, JobStatus, PageEnd, PageResult};
use wf_ocr::{queue, store, sweepers, templates};

/// (type, reversesId, reason, pageNo) of a ledger entry.
type Entry = (String, Option<String>, Option<String>, Option<i32>);

const PDF: &[u8] = b"%PDF-1.7\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n";

async fn submit(env: &Env, options: Value) -> String {
    let created = env
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Session,
            Some(&unique("job")),
            Payload::Upload {
                options,
                name: "scan.pdf",
                bytes: PDF,
            },
        )
        .await;
    assert_eq!(created.status, StatusCode::ACCEPTED, "{}", created.body);
    created.body["id"].as_str().unwrap().to_owned()
}

/// (used, reserved) of the free browser bucket (session jobs spend it).
async fn browser_bucket(env: &Env) -> (i64, i64) {
    let bucket = ledger::buckets(&env.pool, &env.user)
        .await
        .unwrap()
        .into_iter()
        .find(|b| b.view.source == Source::FreeBrowser)
        .unwrap()
        .view;
    (bucket.used, bucket.reserved)
}

async fn settle(env: &Env, job: &str, ends: &[PageEnd]) {
    let at = now();
    lifecycle::admit_pages(
        &env.pool,
        job,
        ends.len() as i64,
        2000,
        at + Duration::hours(6),
        at,
    )
    .await
    .unwrap();
    for (i, end) in ends.iter().enumerate() {
        let page = i as i64 + 1;
        let result = PageResult {
            kind: Some("scanned".into()),
            result_key: Some(format!(
                "ocr/{}/{job}/stages/{page}/page-{}",
                env.user,
                "ab".repeat(32)
            )),
            ..PageResult::default()
        };
        lifecycle::page_done(&env.pool, job, page, *end, &result, at)
            .await
            .unwrap();
    }
}

/// `?by=day` of a day series: (date, browser, total) of each day.
async fn usage_by_day(env: &Env, query: &str) -> (StatusCode, Value) {
    let reply = env
        .call(
            "GET",
            &format!("/api/ocr/v1/usage?{query}"),
            Auth::Session,
            None,
            Payload::Empty,
        )
        .await;
    (reply.status, reply.body)
}

#[tokio::test]
async fn usage_by_day_lists_every_day_and_a_refund_lowers_the_day_of_use() {
    let Some(env) = env(true).await else { return };
    // Browser pages are charged once the month's free runs are used.
    env.use_up_free_runs().await;
    let kept = submit(&env, json!({})).await;
    settle(
        &env,
        &kept,
        &[PageEnd::Succeeded, PageEnd::Succeeded, PageEnd::Blank],
    )
    .await;
    let refunded = submit(&env, json!({})).await;
    settle(&env, &refunded, &[PageEnd::Succeeded]).await;
    lifecycle::fail(&env.pool, &refunded, "engine_timeout", now())
        .await
        .unwrap();
    // The kept job came through the API.
    sqlx::query(r#"UPDATE "OcrJob" SET channel = 'api' WHERE id = $1"#)
        .bind(&kept)
        .execute(&env.pool)
        .await
        .unwrap();
    let (status, body) = usage_by_day(&env, "by=day&days=7").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["object"], "ocr.usage_by_day");
    let days = body["days"].as_array().unwrap();
    assert_eq!(days.len(), 7, "every day of the window");
    assert_eq!(days[0]["date"], body["from"]);
    assert_eq!(days[6]["date"], body["to"]);
    let today = &days[6];
    assert_eq!(
        (
            today["api"].as_i64(),
            today["browser"].as_i64(),
            today["total"].as_i64()
        ),
        (Some(2), Some(0), Some(2)),
        "two pages used; the failed job's refunded page is not counted: {body}"
    );
    assert!(days[..6].iter().all(|d| d["total"] == 0));
    let (_, default) = usage_by_day(&env, "by=day").await;
    assert_eq!(default["days"].as_array().unwrap().len(), 30);
    for (query, param) in [
        ("by=week", "by"),
        ("by=day&days=3", "days"),
        ("by=day&days=91", "days"),
    ] {
        let (status, body) = usage_by_day(&env, query).await;
        assert_eq!(
            (status, body["error"]["param"].as_str()),
            (StatusCode::BAD_REQUEST, Some(param)),
            "{query}"
        );
    }
    // Without `by` the balance is unchanged.
    let (_, balance) = usage_by_day(&env, "").await;
    assert_eq!(balance["object"], "ocr.usage");
}

#[tokio::test]
async fn an_exhausted_finalize_task_refunds_every_charged_page_exactly_once() {
    let Some(env) = env(true).await else { return };
    // Browser pages are charged once the month's free runs are used.
    env.use_up_free_runs().await;
    let job = submit(&env, json!({})).await;
    settle(
        &env,
        &job,
        &[PageEnd::Succeeded, PageEnd::Succeeded, PageEnd::Blank],
    )
    .await;
    assert_eq!(
        browser_bucket(&env).await,
        (2, 0),
        "two pages charged, one released"
    );
    // The finalize task runs out of attempts (its last lease expired).
    queue::enqueue_finalize(&env.pool, Some(&job), now(), 1)
        .await
        .unwrap();
    sqlx::query(
        r#"UPDATE "OcrPageTask" SET status = 'leased', attempts = "maxAttempts", "leaseOwner" = 'dead-worker',
             "leaseExpiresAt" = now() - interval '1 minute' WHERE "jobId" = $1 AND stage = 'finalize'"#,
    )
    .bind(&job)
    .execute(&env.pool)
    .await
    .unwrap();
    assert!(
        sweepers::fail_exhausted_tasks(&env.state, now())
            .await
            .unwrap()
            >= 1
    );
    let row = lifecycle::load_job(&env.pool, &env.user, &job)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            row.status,
            row.error_code.as_deref(),
            row.pages_charged,
            row.pages_free
        ),
        (JobStatus::Failed, Some("engine_timeout"), 0, 3)
    );
    assert_eq!(
        browser_bucket(&env).await,
        (0, 0),
        "every charged page came back"
    );
    let entries: Vec<Entry> = sqlx::query_as(
        r#"SELECT type, "reversesId", reason, "pageNo" FROM "OcrLedgerEntry" WHERE "jobId" = $1 AND type IN ('COMMIT','REFUND') ORDER BY type, "pageNo""#,
    )
    .bind(&job)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    let commits: Vec<_> = entries.iter().filter(|e| e.0 == "COMMIT").collect();
    let refunds: Vec<_> = entries.iter().filter(|e| e.0 == "REFUND").collect();
    assert_eq!((commits.len(), refunds.len()), (2, 2));
    for refund in &refunds {
        assert_eq!(refund.2.as_deref(), Some(lifecycle::REFUND_JOB_FAILED));
        assert!(
            refund.1.is_some(),
            "each refund names the commit it reverses"
        );
    }
    let charged: i64 =
        sqlx::query_scalar(r#"SELECT COUNT(*) FROM "OcrPage" WHERE "jobId" = $1 AND charged"#)
            .bind(&job)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(charged, 0);
    // Exactly once: failing again, refunding the job again, or refunding a
    // commit directly changes nothing.
    assert_eq!(
        lifecycle::fail(&env.pool, &job, "engine_timeout", now())
            .await
            .unwrap(),
        JobStatus::Failed
    );
    let mut tx = env.pool.begin().await.unwrap();
    assert_eq!(
        lifecycle::refund_job_tx(&mut tx, &row, now())
            .await
            .unwrap(),
        0
    );
    tx.commit().await.unwrap();
    let commit: String = sqlx::query_scalar(
        r#"SELECT id FROM "OcrLedgerEntry" WHERE "jobId" = $1 AND type = 'COMMIT' LIMIT 1"#,
    )
    .bind(&job)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert!(
        !ledger::refund(&env.pool, &commit, "again", now())
            .await
            .unwrap()
            .applied()
    );
    assert_eq!(browser_bucket(&env).await, (0, 0));
    assert_eq!(
        ledger::reconcile(&env.pool, &env.user).await.unwrap(),
        Vec::<String>::new()
    );
    let reply = env
        .call(
            "GET",
            &format!("/api/ocr/v1/jobs/{job}"),
            Auth::Session,
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(
        (
            reply.body["status"].as_str(),
            reply.body["pages"]["charged"].as_i64()
        ),
        (Some("failed"), Some(0))
    );

    // A partially completed job keeps its charges (only failed jobs refund).
    let kept = submit(&env, json!({})).await;
    settle(&env, &kept, &[PageEnd::Succeeded]).await;
    assert_eq!(
        lifecycle::finish(&env.pool, &kept, None, now())
            .await
            .unwrap(),
        JobStatus::Completed
    );
    assert_eq!(browser_bucket(&env).await, (1, 0));
}

#[tokio::test]
async fn intake_progress_and_the_batch_limit_keep_the_stuck_job_sweeper_away() {
    let Some(env) = env(true).await else { return };
    let at = now();
    // Two intakes started two hours ago; one stamped progress 20 minutes ago.
    // Progress is stamped on the database's clock, moved here to each time.
    let clock = |when: NaiveDateTime| {
        let env = &env;
        async move { env.clock.set(&env.pool, when).await }
    };
    let moving = submit(&env, json!({})).await;
    let stalled = submit(&env, json!({})).await;
    for job in [&moving, &stalled] {
        clock(at - Duration::hours(2)).await;
        lifecycle::start(&env.pool, job, at - Duration::hours(2))
            .await
            .unwrap();
        clock(at - Duration::minutes(100)).await;
        assert!(lifecycle::progress(&env.pool, job).await.unwrap());
    }
    for minutes in [60, 20] {
        clock(at - Duration::minutes(minutes)).await;
        assert!(lifecycle::progress(&env.pool, &moving).await.unwrap());
    }
    // Time never moves back.
    clock(at - Duration::hours(3)).await;
    assert!(lifecycle::progress(&env.pool, &moving).await.unwrap());
    // Batch jobs: 47 and 49 hours without progress.
    let batch_young = submit(&env, json!({ "batch": true })).await;
    let batch_old = submit(&env, json!({ "batch": true })).await;
    clock(at - Duration::hours(47)).await;
    lifecycle::start(&env.pool, &batch_young, at - Duration::hours(47))
        .await
        .unwrap();
    clock(at - Duration::hours(49)).await;
    lifecycle::start(&env.pool, &batch_old, at - Duration::hours(49))
        .await
        .unwrap();
    clock(at).await;
    sweepers::fail_stuck_jobs(&env.state, at).await.unwrap();
    let status = |job: String| {
        let env = &env;
        async move {
            lifecycle::load_job(&env.pool, &env.user, &job)
                .await
                .unwrap()
                .unwrap()
                .status
        }
    };
    assert_eq!(
        status(moving.clone()).await,
        JobStatus::Running,
        "progress 20 minutes ago"
    );
    assert_eq!(
        status(stalled.clone()).await,
        JobStatus::Failed,
        "no progress for 100 minutes"
    );
    assert_eq!(
        status(batch_young).await,
        JobStatus::Running,
        "a batch job waits 48 hours"
    );
    assert_eq!(status(batch_old).await, JobStatus::Failed);
    assert!(
        !lifecycle::progress(&env.pool, &stalled).await.unwrap(),
        "a finished job is not stamped"
    );
    // The option is stored, and `?mode=batch` asks for the same; /detect refuses it.
    let created = env
        .call(
            "POST",
            "/api/ocr/v1/jobs?mode=batch",
            Auth::Session,
            Some(&unique("job")),
            Payload::Upload {
                options: json!({}),
                name: "scan.pdf",
                bytes: PDF,
            },
        )
        .await;
    assert_eq!(created.body["options"]["batch"], true, "{}", created.body);
    let refused = env
        .call(
            "POST",
            "/api/ocr/v1/detect",
            Auth::Session,
            Some(&unique("job")),
            Payload::Upload {
                options: json!({ "batch": true }),
                name: "scan.pdf",
                bytes: PDF,
            },
        )
        .await;
    assert_eq!(
        (refused.status, refused.body["error"]["param"].as_str()),
        (StatusCode::BAD_REQUEST, Some("batch"))
    );
}

#[tokio::test]
async fn the_job_list_is_the_callers_own_newest_first_in_keyset_pages() {
    let Some(env) = env(true).await else { return };
    let Some(other) = common::env(true).await else {
        return;
    };
    let mut mine = Vec::new();
    for _ in 0..5 {
        mine.push(submit(&env, json!({})).await);
    }
    let theirs = submit(&other, json!({})).await;
    // Same createdAt for two jobs: the id breaks the tie, nothing is skipped.
    sqlx::query(r#"UPDATE "OcrJob" SET "createdAt" = (SELECT "createdAt" FROM "OcrJob" WHERE id = $1) WHERE id = $2"#)
        .bind(&mine[2])
        .bind(&mine[3])
        .execute(&env.pool)
        .await
        .unwrap();
    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let path = match &cursor {
            Some(c) => format!("/api/ocr/v1/jobs?limit=2&cursor={c}"),
            None => "/api/ocr/v1/jobs?limit=2".to_owned(),
        };
        let reply = env
            .call("GET", &path, Auth::Session, None, Payload::Empty)
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(reply.body["object"], "list");
        let data = reply.body["data"].as_array().unwrap();
        assert!(data.len() <= 2);
        for job in data {
            assert_eq!(job["object"], "ocr.job");
            seen.push((
                job["created_at"].as_str().unwrap().to_owned(),
                job["id"].as_str().unwrap().to_owned(),
            ));
        }
        pages += 1;
        match reply.body["next_cursor"].as_str() {
            Some(next) => cursor = Some(next.to_owned()),
            None => break,
        }
    }
    assert_eq!(pages, 3);
    let ids: Vec<&String> = seen.iter().map(|(_, id)| id).collect();
    assert_eq!(ids.len(), 5, "every job once");
    for id in &mine {
        assert!(ids.contains(&id));
    }
    assert!(!ids.contains(&&theirs), "never another person's job");
    let mut sorted = seen.clone();
    sorted.sort_by(|a, b| b.cmp(a));
    assert_eq!(seen, sorted, "newest first");
    let bad = env
        .call(
            "GET",
            "/api/ocr/v1/jobs?cursor=nonsense",
            Auth::Session,
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(
        (bad.status, bad.body["error"]["param"].as_str()),
        (StatusCode::BAD_REQUEST, Some("cursor"))
    );
    let bad = env
        .call(
            "GET",
            "/api/ocr/v1/jobs?limit=500",
            Auth::Session,
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(bad.body["error"]["param"].as_str(), Some("limit"));

    // The name search (History): case-insensitive, literal `%`, keyset pages.
    for (id, name) in [
        (&mine[0], "March INVOICE.pdf"),
        (&mine[1], "invoice-2.png"),
        (&mine[4], "100%_scan.pdf"),
    ] {
        sqlx::query(r#"UPDATE "OcrJob" SET "inputName" = $2 WHERE id = $1"#)
            .bind(id)
            .bind(name)
            .execute(&env.pool)
            .await
            .unwrap();
    }
    sqlx::query(r#"UPDATE "OcrJob" SET "inputName" = 'invoice-theirs.pdf' WHERE id = $1"#)
        .bind(&theirs)
        .execute(&env.pool)
        .await
        .unwrap();
    let (first, next) = job_names(&env, "/api/ocr/v1/jobs?limit=1&q=Invoice").await;
    assert_eq!(first, ["invoice-2.png"]);
    let (second, last) = job_names(
        &env,
        format!(
            "/api/ocr/v1/jobs?limit=1&q=Invoice&cursor={}",
            next.unwrap()
        ),
    )
    .await;
    assert_eq!(second, ["March INVOICE.pdf"]);
    if let Some(last) = last {
        assert!(
            job_names(
                &env,
                format!("/api/ocr/v1/jobs?limit=1&q=Invoice&cursor={last}")
            )
            .await
            .0
            .is_empty()
        );
    }
    assert_eq!(
        job_names(&env, "/api/ocr/v1/jobs?q=%25_").await.0,
        ["100%_scan.pdf"]
    );
    assert!(
        job_names(&env, "/api/ocr/v1/jobs?q=%25%25")
            .await
            .0
            .is_empty()
    );
    let long = "x".repeat(201);
    let bad = env
        .call(
            "GET",
            &format!("/api/ocr/v1/jobs?q={long}"),
            Auth::Session,
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(bad.body["error"]["param"].as_str(), Some("q"));
}

/// The file names of a job list page, and its cursor.
async fn job_names(env: &Env, path: impl Into<String>) -> (Vec<String>, Option<String>) {
    let reply = env
        .call("GET", &path.into(), Auth::Session, None, Payload::Empty)
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let names: Vec<String> = reply.body["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|job| job["input"]["name"].as_str().unwrap().to_owned())
        .collect();
    (names, reply.body["next_cursor"].as_str().map(str::to_owned))
}

/// A finished extract job whose stored result has one extracted document.
async fn extracted_job(env: &Env, outputs: Value) -> String {
    let job = submit(env, json!({ "mode": "extract", "outputs": outputs })).await;
    settle(env, &job, &[PageEnd::Succeeded]).await;
    let key = store::document_key(&env.user, &job).unwrap();
    let mut fields = serde_json::Map::new();
    fields.insert(
        "invoice_number".into(),
        json!({ "value": "INV-2041", "confidence": 0.6 }),
    );
    fields.insert(
        "total".into(),
        json!({ "value": "11800.00", "confidence": 1.0 }),
    );
    let mut item = serde_json::Map::new();
    item.insert("amount".into(), json!({ "value": "10000.00" }));
    let document = OcrDocument {
        job_id: job.clone(),
        engine: EngineVersion::ExtractV1,
        pages: Vec::new(),
        documents: vec![ExtractedDocument {
            doc_type: "invoice".into(),
            type_confidence: 0.97,
            pages: vec![1],
            fields,
            line_items: vec![item],
            checks: Vec::new(),
            document_inconsistent: false,
            flags: Vec::new(),
        }],
        failed_pages: Vec::new(),
        usage: Default::default(),
        shaping: None,
    };
    env.storage
        .put(&key, &serde_json::to_vec(&document).unwrap());
    env.storage.put(
        &store::output_key(&env.user, &job, "xlsx").unwrap(),
        b"PK\x03\x04old",
    );
    assert_eq!(
        lifecycle::finish(&env.pool, &job, Some(&key), now())
            .await
            .unwrap(),
        JobStatus::Completed
    );
    job
}

#[tokio::test]
async fn corrections_sit_next_to_the_original_and_downloads_wait_for_the_rerender() {
    let Some(env) = env(true).await else { return };
    let job = extracted_job(&env, json!(["json", "xlsx"])).await;
    let path = format!("/api/ocr/v1/jobs/{job}/documents/0/fields");
    let patch = |body: Value| {
        let (env, path) = (&env, path.clone());
        async move {
            env.call(
                "PATCH",
                &path,
                Auth::Session,
                Some(&unique("edit")),
                Payload::Json(body),
            )
            .await
        }
    };
    let reply = patch(json!({
        "fields": { "invoice_number": "INV-2042" },
        "line_items": [{ "index": 0, "fields": { "amount": "10500.00" } }]
    }))
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(
        (
            reply.body["changed"].as_i64(),
            reply.body["rendering"].as_bool()
        ),
        (Some(2), Some(true))
    );
    assert_eq!(
        reply.body["document"]["fields"]["invoice_number"],
        json!({ "value": "INV-2041", "confidence": 0.6, "edited_value": "INV-2042" })
    );
    // The JSON result has the correction at once.
    let result = env
        .call(
            "GET",
            &format!("/api/ocr/v1/jobs/{job}/result?format=json"),
            Auth::Session,
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(
        result.body["documents"][0]["fields"]["invoice_number"]["edited_value"],
        "INV-2042"
    );
    assert_eq!(
        result.body["documents"][0]["line_items"][0]["amount"]["edited_value"],
        "10500.00"
    );
    assert_eq!(
        result.body["documents"][0]["fields"]["invoice_number"]["value"],
        "INV-2041"
    );
    // A rendered format waits for the worker's re-render (a finalize task, version 1).
    let xlsx = env
        .call(
            "GET",
            &format!("/api/ocr/v1/jobs/{job}/result?format=xlsx"),
            Auth::Session,
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(
        (xlsx.status, xlsx.body["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("result_not_ready"))
    );
    let versions: Vec<(i32, String)> = sqlx::query_as(
        r#"SELECT "pageNo", status FROM "OcrPageTask" WHERE "jobId" = $1 AND stage = 'finalize' AND "pageNo" > 0"#,
    )
    .bind(&job)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(versions, [(1, "queued".to_owned())]);
    sqlx::query(r#"UPDATE "OcrPageTask" SET status = 'succeeded' WHERE "jobId" = $1 AND stage = 'finalize' AND "pageNo" > 0"#)
        .bind(&job)
        .execute(&env.pool)
        .await
        .unwrap();
    let xlsx = env
        .call(
            "GET",
            &format!("/api/ocr/v1/jobs/{job}/result?format=xlsx"),
            Auth::Session,
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(xlsx.status, StatusCode::OK);
    // null undoes; a second edit is version 2; a replayed edit changes nothing.
    let reply = patch(json!({ "fields": { "invoice_number": null } })).await;
    assert_eq!(
        reply.body["document"]["fields"]["invoice_number"],
        json!({ "value": "INV-2041", "confidence": 0.6 })
    );
    let reply = patch(json!({ "fields": { "invoice_number": null } })).await;
    assert_eq!(
        (
            reply.body["changed"].as_i64(),
            reply.body["rendering"].as_bool()
        ),
        (Some(0), Some(false))
    );
    let max: i32 = sqlx::query_scalar(
        r#"SELECT MAX("pageNo") FROM "OcrPageTask" WHERE "jobId" = $1 AND stage = 'finalize'"#,
    )
    .bind(&job)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(max, 2);
    // QF-4745 (WF-157): while version 2 is still queued, later edits
    // coalesce into it, queued at the job's own priority (never the old
    // re-render boost of 2).
    for value in ["INV-9", "INV-10", "INV-11"] {
        let reply = patch(json!({ "fields": { "invoice_number": value } })).await;
        assert_eq!(reply.body["rendering"].as_bool(), Some(true), "{}", reply.body);
    }
    let queued: Vec<(i32, i32, bool)> = sqlx::query_as(
        r#"SELECT t."pageNo", t.priority, t.priority = CASE WHEN j.channel = 'api' THEN 1 ELSE 0 END
           FROM "OcrPageTask" t JOIN "OcrJob" j ON j.id = t."jobId"
           WHERE t."jobId" = $1 AND t.stage = 'finalize' AND t."pageNo" > 0 AND t.status = 'queued'"#,
    )
    .bind(&job)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(queued.len(), 1, "{queued:?}");
    assert_eq!(queued[0].0, 2);
    assert!(queued[0].2, "{queued:?}");
    // Refusals: unknown field, bad value, no such document, no key, other person.
    for (body, status, param) in [
        (
            json!({ "fields": { "vendor": "x" } }),
            StatusCode::BAD_REQUEST,
            Some("fields"),
        ),
        (
            json!({ "fields": { "total": 11800 } }),
            StatusCode::BAD_REQUEST,
            Some("fields"),
        ),
        (
            json!({ "line_items": [{ "index": 4, "fields": { "amount": "1" } }] }),
            StatusCode::BAD_REQUEST,
            Some("line_items"),
        ),
    ] {
        let reply = patch(body.clone()).await;
        assert_eq!(
            (reply.status, reply.body["error"]["param"].as_str()),
            (status, param),
            "{body}"
        );
    }
    let missing = env
        .call(
            "PATCH",
            &format!("/api/ocr/v1/jobs/{job}/documents/3/fields"),
            Auth::Session,
            Some(&unique("e")),
            Payload::Json(json!({ "fields": { "total": "1" } })),
        )
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    let unkeyed = env
        .call(
            "PATCH",
            &path,
            Auth::Session,
            None,
            Payload::Json(json!({ "fields": { "total": "1" } })),
        )
        .await;
    assert_eq!(unkeyed.status, StatusCode::BAD_REQUEST);
    let Some(other) = common::env(true).await else {
        return;
    };
    let foreign = other
        .call(
            "PATCH",
            &path,
            Auth::Session,
            Some(&unique("e")),
            Payload::Json(json!({ "fields": { "total": "1" } })),
        )
        .await;
    assert_eq!(
        (foreign.status, foreign.body["error"]["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("job_not_found"))
    );
    // A job that is still running cannot be corrected.
    let running = submit(&env, json!({ "mode": "extract" })).await;
    let reply = env
        .call(
            "PATCH",
            &format!("/api/ocr/v1/jobs/{running}/documents/0/fields"),
            Auth::Session,
            Some(&unique("e")),
            Payload::Json(json!({ "fields": { "total": "1" } })),
        )
        .await;
    assert_eq!(reply.body["error"]["code"], "result_not_ready");
}

#[tokio::test]
async fn a_job_that_asked_for_txt_downloads_the_rendered_text_with_its_tables() {
    let Some(env) = env(true).await else { return };
    let text_of = |job: String| {
        let env = &env;
        async move {
            let reply = env
                .call(
                    "GET",
                    &format!("/api/ocr/v1/jobs/{job}/result?format=txt"),
                    Auth::Session,
                    None,
                    Payload::Empty,
                )
                .await;
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
            String::from_utf8(reply.raw.to_vec()).unwrap()
        }
    };
    let finished = |outputs: Value| {
        let env = &env;
        async move {
            let job = submit(env, json!({ "outputs": outputs })).await;
            settle(env, &job, &[PageEnd::Succeeded]).await;
            let key = store::document_key(&env.user, &job).unwrap();
            let document = OcrDocument {
                job_id: job.clone(),
                engine: EngineVersion::ReadV1,
                pages: Vec::new(),
                documents: Vec::new(),
                failed_pages: Vec::new(),
                usage: Default::default(),
                shaping: None,
            };
            env.storage
                .put(&key, &serde_json::to_vec(&document).unwrap());
            // The worker's TXT: the page's table as tab-separated rows.
            env.storage.put(
                &store::output_key(&env.user, &job, "txt").unwrap(),
                b"Item\tAmount\nFee\t10.00\n",
            );
            lifecycle::finish(&env.pool, &job, Some(&key), now())
                .await
                .unwrap();
            job
        }
    };
    let asked = finished(json!(["json", "txt"])).await;
    assert_eq!(text_of(asked).await, "Item\tAmount\nFee\t10.00\n");
    // A job that did not ask for TXT still gets text, from the document.
    let unasked = finished(json!(["json"])).await;
    assert_eq!(text_of(unasked).await, "");
}

#[tokio::test]
async fn a_retried_correction_with_the_same_key_is_replayed_not_applied_twice() {
    let Some(env) = env(true).await else { return };
    let job = extracted_job(&env, json!(["json"])).await;
    let path = format!("/api/ocr/v1/jobs/{job}/documents/0/fields");
    let remap = json!({ "edits": [{ "remap": { "from": "amount", "to": "hsn_sac" }, "scope": "line_items" }] });
    let key = unique("remap");
    let send = |body: Value, key: String| {
        let (env, path) = (&env, path.clone());
        async move {
            env.call(
                "PATCH",
                &path,
                Auth::Session,
                Some(&key),
                Payload::Json(body),
            )
            .await
        }
    };
    let first = send(remap.clone(), key.clone()).await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    // The client did not see the answer and sends the same request again.
    let retry = send(remap.clone(), key.clone()).await;
    assert_eq!(retry.status, StatusCode::OK, "{}", retry.body);
    assert_eq!(retry.body, first.body, "the first answer is replayed");
    let result = env
        .call(
            "GET",
            &format!("/api/ocr/v1/jobs/{job}/result?format=json"),
            Auth::Session,
            None,
            Payload::Empty,
        )
        .await;
    let item = &result.body["documents"][0]["line_items"][0];
    assert_eq!(
        (
            item["hsn_sac"]["edited_value"].as_str(),
            item["amount"]["edited_value"].as_str()
        ),
        (Some("10000.00"), Some("")),
        "the moved values survive the retry: {item}"
    );
    // The same key with another body is a conflict, not a second edit.
    let other = send(json!({ "fields": { "total": "1" } }), key).await;
    assert_eq!(other.status, StatusCode::CONFLICT, "{}", other.body);
}

#[tokio::test]
async fn a_template_holds_an_output_shaping_checked_against_its_fields_and_copied_into_jobs() {
    let Some(env) = env(true).await else { return };
    let schema = json!({ "properties": {
        "total": { "type": "money" },
        "items": { "type": "array", "items": { "properties": { "amount": { "type": "money" } } } }
    } });
    let shaping = json!({ "columns": [{ "key": "$document", "name": "No." }, { "key": "total", "name": "Total" },
        { "key": "line_items.amount", "name": "Amount" }], "grain": "line_item", "date_style": "dd/mm/yyyy",
        "decimal": ",", "thousands": ".", "currency": "code" });
    let call = |method: &'static str, path: String, body: Value| {
        let env = &env;
        async move {
            env.call(
                method,
                &path,
                Auth::Session,
                Some(&unique("t")),
                Payload::Json(body),
            )
            .await
        }
    };
    // A column that is not a field of the template is refused, with why.
    let refused = call(
        "POST",
        "/api/ocr/v1/templates".into(),
        json!({ "name": "Shaped", "schema": schema, "shaping": { "columns": [{ "key": "vat" }] } }),
    )
    .await;
    assert_eq!(
        (refused.status, refused.body["error"]["param"].as_str()),
        (StatusCode::BAD_REQUEST, Some("shaping"))
    );
    assert!(
        refused.body["error"]["reason"]
            .as_str()
            .unwrap()
            .contains("vat")
    );
    let created = call(
        "POST",
        "/api/ocr/v1/templates".into(),
        json!({ "name": "Shaped", "schema": schema, "shaping": shaping }),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let id = created.body["id"].as_str().unwrap().to_owned();
    assert_eq!(created.body["shaping"]["grain"], "line_item");
    assert_eq!(
        created.body["shaping"]["metadata"], false,
        "defaults are written out"
    );
    // Replacing the schema with one that lacks a shaped column is refused.
    let dropped = call(
        "PATCH",
        format!("/api/ocr/v1/templates/{id}"),
        json!({ "schema": { "properties": { "vendor": { "type": "string" } } } }),
    )
    .await;
    assert_eq!(
        dropped.body["error"]["param"], "shaping",
        "{}",
        dropped.body
    );
    // A job naming the template gets its shaping; a job's own shaping wins.
    let job = submit(
        &env,
        json!({ "mode": "extract", "template_id": id, "outputs": ["xlsx", "csv"] }),
    )
    .await;
    let row = lifecycle::load_job(&env.pool, &env.user, &job)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.options["shaping"]["columns"][1]["name"], "Total");
    assert_eq!(row.options["shaping"]["date_style"], "dd/mm/yyyy");
    let own = submit(&env, json!({ "mode": "extract", "template_id": id, "shaping": { "columns": [{ "key": "total" }] } })).await;
    let row = lifecycle::load_job(&env.pool, &env.user, &own)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        row.options["shaping"]["columns"],
        json!([{ "key": "total" }])
    );
    let foreign_column = env
        .call("POST", "/api/ocr/v1/jobs", Auth::Session, Some(&unique("job")),
            Payload::Upload { options: json!({ "mode": "extract", "template_id": id, "shaping": { "columns": [{ "key": "vat" }] } }), name: "s.pdf", bytes: PDF })
        .await;
    assert_eq!(
        foreign_column.body["error"]["param"], "shaping",
        "{}",
        foreign_column.body
    );
    // PATCH null removes it; questions templates take q1, q2... columns.
    let cleared = call(
        "PATCH",
        format!("/api/ocr/v1/templates/{id}"),
        json!({ "shaping": null }),
    )
    .await;
    assert_eq!(
        (cleared.status, &cleared.body["shaping"]),
        (StatusCode::OK, &Value::Null)
    );
    let questions = call("POST", "/api/ocr/v1/templates".into(),
        json!({ "name": "Questions", "queries": ["Total?"], "shaping": { "columns": [{ "key": "q1", "name": "Total" }] } })).await;
    assert_eq!(questions.status, StatusCode::CREATED, "{}", questions.body);
}

#[tokio::test]
async fn templates_are_validated_owned_and_copied_into_jobs() {
    let Some(env) = env(true).await else { return };
    let schema = json!({ "type": "object", "properties": {
        "gst_number": { "type": "string" },
        "items": { "type": "array", "items": { "properties": { "hsn": { "type": "string" }, "amount": { "type": "money" } } } }
    } });
    let created = env
        .call(
            "POST",
            "/api/ocr/v1/templates",
            Auth::Session,
            Some(&unique("t")),
            Payload::Json(json!({ "name": "GST invoice", "schema": schema })),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let id = created.body["id"].as_str().unwrap().to_owned();
    assert!(id.starts_with("ocrtpl_"));
    let invalid = env
        .call("POST", "/api/ocr/v1/templates", Auth::Session, Some(&unique("t")),
            Payload::Json(json!({ "name": "Bad", "schema": { "properties": { "Vendor Name": { "type": "string" } } } })))
        .await;
    assert_eq!(
        (invalid.status, invalid.body["error"]["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("schema_invalid"))
    );
    assert!(
        invalid.body["error"]["reason"]
            .as_str()
            .unwrap()
            .contains("snake_case")
    );
    let duplicate = env
        .call(
            "POST",
            "/api/ocr/v1/templates",
            Auth::Session,
            Some(&unique("t")),
            Payload::Json(json!({ "name": "GST invoice", "queries": ["What is the total?"] })),
        )
        .await;
    assert_eq!(duplicate.body["error"]["param"], "name");
    // Read, list, rename.
    let one = env
        .call(
            "GET",
            &format!("/api/ocr/v1/templates/{id}"),
            Auth::Session,
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(one.body["schema"], schema);
    let list = env
        .call(
            "GET",
            "/api/ocr/v1/templates",
            Auth::Session,
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(list.body["data"].as_array().unwrap().len(), 1);
    let renamed = env
        .call(
            "PATCH",
            &format!("/api/ocr/v1/templates/{id}"),
            Auth::Session,
            Some(&unique("t")),
            Payload::Json(json!({ "name": "GST invoice (India)" })),
        )
        .await;
    assert_eq!(
        (renamed.status, renamed.body["name"].as_str()),
        (StatusCode::OK, Some("GST invoice (India)"))
    );
    // A job names it: the schema is copied into the job's options.
    let job = submit(&env, json!({ "mode": "extract", "template_id": id })).await;
    let row = lifecycle::load_job(&env.pool, &env.user, &job)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            row.options["schema"].clone(),
            row.options["template_id"].as_str()
        ),
        (schema.clone(), Some(id.as_str()))
    );
    // A raw schema on a job is checked by the same rules.
    let refused = env
        .call("POST", "/api/ocr/v1/jobs", Auth::Session, Some(&unique("job")),
            Payload::Upload { options: json!({ "mode": "extract", "schema": { "properties": { "a": { "type": "binary" } } } }), name: "s.pdf", bytes: PDF })
        .await;
    assert_eq!(
        (refused.status, refused.body["error"]["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("schema_invalid"))
    );
    // Another person's template is not found, for reading, jobs and deleting.
    let Some(other) = common::env(true).await else {
        return;
    };
    let foreign = other
        .call(
            "GET",
            &format!("/api/ocr/v1/templates/{id}"),
            Auth::Session,
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(foreign.status, StatusCode::NOT_FOUND);
    let foreign_job = other
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Session,
            Some(&unique("job")),
            Payload::Upload {
                options: json!({ "mode": "extract", "template_id": id }),
                name: "s.pdf",
                bytes: PDF,
            },
        )
        .await;
    assert_eq!(
        (
            foreign_job.status,
            foreign_job.body["error"]["param"].as_str()
        ),
        (StatusCode::NOT_FOUND, Some("template_id"))
    );
    let foreign_delete = other
        .call(
            "DELETE",
            &format!("/api/ocr/v1/templates/{id}"),
            Auth::Session,
            Some(&unique("t")),
            Payload::Empty,
        )
        .await;
    assert_eq!(foreign_delete.status, StatusCode::NOT_FOUND);
    // Deleting it leaves the queued job's copy alone.
    let deleted = env
        .call(
            "DELETE",
            &format!("/api/ocr/v1/templates/{id}"),
            Auth::Session,
            Some(&unique("t")),
            Payload::Empty,
        )
        .await;
    assert_eq!(
        (deleted.status, deleted.body["deleted"].as_bool()),
        (StatusCode::OK, Some(true))
    );
    let row = lifecycle::load_job(&env.pool, &env.user, &job)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.options["schema"], schema);
}

#[tokio::test]
async fn url_input_refuses_private_addresses_and_a_file_with_a_url() {
    let Some(env) = env(true).await else { return };
    for url in [
        "http://127.0.0.1:9/scan.pdf",
        "https://10.0.0.8/scan.pdf",
        "https://169.254.169.254/latest",
        "https://localhost/x.pdf",
        "ftp://example.com/x.pdf",
    ] {
        let reply = env
            .call(
                "POST",
                "/api/ocr/v1/jobs",
                Auth::Session,
                Some(&unique("job")),
                Payload::Json(json!({ "url": url })),
            )
            .await;
        assert_eq!(
            (reply.status, reply.body["error"]["param"].as_str()),
            (StatusCode::BAD_REQUEST, Some("url")),
            "{url}: {}",
            reply.body
        );
    }
    let both = env
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Session,
            Some(&unique("job")),
            Payload::Upload {
                options: json!({ "url": "https://example.com/x.pdf" }),
                name: "x.pdf",
                bytes: PDF,
            },
        )
        .await;
    assert_eq!(
        (both.status, both.body["error"]["param"].as_str()),
        (StatusCode::BAD_REQUEST, Some("url"))
    );
    let jobs: i64 = sqlx::query_scalar(r#"SELECT COUNT(*) FROM "OcrJob" WHERE "userId" = $1"#)
        .bind(&env.user)
        .fetch_one(&env.pool)
        .await
        .unwrap();
    assert_eq!(jobs, 0, "nothing was admitted");
}

#[tokio::test]
async fn a_multi_table_csv_is_served_as_a_zip_and_one_table_as_csv() {
    let Some(env) = env(true).await else { return };
    for (zipped, job) in [
        (true, extracted_job(&env, json!(["json", "csv"])).await),
        (false, extracted_job(&env, json!(["json", "csv"])).await),
    ] {
        let key = if zipped {
            store::output_key_for(&env.user, &job, "csv", "application/zip").unwrap()
        } else {
            store::output_key(&env.user, &job, "csv").unwrap()
        };
        env.storage
            .put(&key, if zipped { b"PK\x03\x04zip" } else { b"a,b\r\n" });
        let reply = env
            .call(
                "GET",
                &format!("/api/ocr/v1/jobs/{job}/result?format=csv"),
                Auth::Session,
                None,
                Payload::Empty,
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK);
        let content_type = reply.headers["content-type"].to_str().unwrap();
        let disposition = reply.headers["content-disposition"].to_str().unwrap();
        if zipped {
            assert_eq!(content_type, "application/zip");
            assert_eq!(
                disposition,
                format!("attachment; filename=\"{job}.csv.zip\"")
            );
        } else {
            assert!(content_type.starts_with("text/csv"));
            assert_eq!(disposition, format!("attachment; filename=\"{job}.csv\""));
        }
    }
}

#[tokio::test]
async fn bulk_corrections_apply_across_documents_all_or_none_next_to_the_originals() {
    let Some(env) = env(true).await else { return };
    let job = extracted_job(&env, json!(["json", "xlsx"])).await;
    // A second extracted document in the same result.
    let key = store::document_key(&env.user, &job).unwrap();
    let stored = env.storage.objects.lock().unwrap()[&key].0.clone();
    let mut document: OcrDocument = serde_json::from_slice(&stored).unwrap();
    let mut second = document.documents[0].clone();
    second
        .fields
        .insert("invoice_number".into(), json!({ "value": "INV-3001" }));
    document.documents.push(second);
    env.storage
        .put(&key, &serde_json::to_vec(&document).unwrap());
    let path = format!("/api/ocr/v1/jobs/{job}/documents/0/fields");
    let patch = |body: Value| {
        let (env, path) = (&env, path.clone());
        async move {
            env.call(
                "PATCH",
                &path,
                Auth::Session,
                Some(&unique("edit")),
                Payload::Json(body),
            )
            .await
        }
    };
    let result = || async {
        env.call(
            "GET",
            &format!("/api/ocr/v1/jobs/{job}/result?format=json"),
            Auth::Session,
            None,
            Payload::Empty,
        )
        .await
        .body
    };

    // One request corrects both documents, a field and a line item each.
    let reply = patch(json!({ "edits": [
        { "field": "invoice_number", "value": "INV-2042" },
        { "line_item": 0, "field": "amount", "value": "10500.00" },
        { "document": 1, "field": "invoice_number", "value": "INV-3002" },
        { "document": 1, "field": "total", "value": "12000.00" }
    ] }))
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["object"], "ocr.document_edits");
    assert_eq!(
        (
            reply.body["changed"].as_i64(),
            reply.body["rendering"].as_bool()
        ),
        (Some(4), Some(true))
    );
    assert_eq!(reply.body["documents"][0]["index"], 0);
    assert_eq!(reply.body["documents"][1]["changed"], 2);
    let stored = result().await;
    let docs = &stored["documents"];
    // Each correction sits next to the value read, exactly as a single edit does.
    assert_eq!(
        docs[0]["fields"]["invoice_number"],
        json!({ "value": "INV-2041", "confidence": 0.6, "edited_value": "INV-2042" })
    );
    assert_eq!(
        docs[0]["line_items"][0]["amount"],
        json!({ "value": "10000.00", "edited_value": "10500.00" })
    );
    assert_eq!(
        docs[1]["fields"]["invoice_number"],
        json!({ "value": "INV-3001", "edited_value": "INV-3002" })
    );
    assert_eq!(docs[1]["fields"]["total"]["edited_value"], "12000.00");
    // One re-render for the whole request.
    let versions: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM "OcrPageTask" WHERE "jobId" = $1 AND stage = 'finalize' AND "pageNo" > 0"#,
    )
    .bind(&job)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(versions, 1);

    // One edit that cannot apply refuses the whole list: nothing changes,
    // no re-render is queued, and the error names the edit.
    let before = result().await;
    let reply = patch(json!({ "edits": [
        { "field": "invoice_number", "value": "INV-9999" },
        { "document": 1, "field": "total", "value": "1.00" },
        { "document": 1, "field": "vendor", "value": "x" }
    ] }))
    .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
    assert_eq!(reply.body["error"]["edit"], 2, "{}", reply.body);
    assert_eq!(reply.body["error"]["document"], 1);
    let reply = patch(json!({ "edits": [
        { "field": "invoice_number", "value": "INV-9999" },
        { "document": 5, "field": "total", "value": "1.00" }
    ] }))
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
    assert_eq!(result().await, before, "a refused list changes nothing");
    let versions: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM "OcrPageTask" WHERE "jobId" = $1 AND stage = 'finalize' AND "pageNo" > 0"#,
    )
    .bind(&job)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(versions, 1);

    // The single-document shape keeps working, and null still undoes.
    let reply = patch(json!({ "fields": { "invoice_number": null } })).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["object"], "ocr.document");
    assert_eq!(
        reply.body["document"]["fields"]["invoice_number"],
        json!({ "value": "INV-2041", "confidence": 0.6 })
    );
}

/// A building template's id, created with `?wait=false`.
async fn building_template(env: &Env, name: &str, description: &str) -> String {
    let created = env
        .call(
            "POST",
            "/api/ocr/v1/templates?wait=false",
            Auth::Session,
            Some(&unique("t")),
            Payload::Json(json!({ "name": name, "description": description })),
        )
        .await;
    assert_eq!(created.status, StatusCode::ACCEPTED, "{}", created.body);
    assert_eq!(created.body["status"], "building");
    assert_eq!(created.body["description"], description);
    assert!(created.body["schema"].is_null());
    created.body["id"].as_str().unwrap().to_owned()
}

/// Leases this person's waiting builds as the worker would.
async fn lease(env: &Env, worker: &str) -> Vec<templates::SchemaBuild> {
    templates::lease_builds_for(
        &env.pool,
        &env.config,
        worker,
        Some(&env.user),
        10,
        std::time::Duration::from_secs(120),
        now(),
    )
    .await
    .unwrap()
}

async fn template(env: &Env, id: &str) -> Value {
    let reply = env
        .call(
            "GET",
            &format!("/api/ocr/v1/templates/{id}"),
            Auth::Session,
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    reply.body
}

#[tokio::test]
async fn templates_from_plain_english_are_built_validated_and_stored_and_failures_never_500() {
    let Some(env) = env(true).await else { return };
    let description = "vendor, invoice date, GST number, grand total";
    let id = building_template(&env, "From words", description).await;
    // A job cannot use it until it is built.
    let job = env
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Session,
            Some(&unique("job")),
            Payload::Upload {
                options: json!({ "mode": "extract", "template_id": id }),
                name: "scan.pdf",
                bytes: PDF,
            },
        )
        .await;
    assert_eq!(
        (job.status, job.body["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("result_not_ready")),
        "{}",
        job.body
    );
    // The worker leases it once, with its description.
    let builds = lease(&env, "worker-a").await;
    assert_eq!(builds.len(), 1);
    assert_eq!(
        (
            builds[0].id.as_str(),
            builds[0].description.as_str(),
            builds[0].attempts
        ),
        (id.as_str(), description, 1)
    );
    assert!(
        lease(&env, "worker-b").await.is_empty(),
        "one lease at a time"
    );
    // Build leases run on the database's clock: a worker whose clock is
    // hours ahead does not take it either.
    assert!(
        templates::lease_builds_for(
            &env.pool,
            &env.config,
            "worker-ahead",
            Some(&env.user),
            10,
            std::time::Duration::from_secs(120),
            now() + chrono::Duration::hours(3),
        )
        .await
        .unwrap()
        .is_empty(),
        "a clock ahead takes no live build lease"
    );
    // The model's field list passes the schema rules and is stored as it is.
    let schema = json!({ "fields": [
        { "name": "vendor", "type": "string", "description": "Top of the page", "enum_values": [], "items": [] },
        { "name": "invoice_date", "type": "date", "description": "Near the number", "enum_values": [], "items": [] },
        { "name": "gst_number", "type": "string", "description": "Under the vendor", "enum_values": [], "items": [] },
        { "name": "grand_total", "type": "number", "description": "Bottom right", "enum_values": [], "items": [] }
    ] });
    let finished = templates::finish_build(
        &env.pool,
        &builds[0],
        "worker-a",
        templates::BuildOutcome::Built(schema.clone()),
        now(),
    )
    .await
    .unwrap();
    assert_eq!(finished, Some("ready"));
    let ready = template(&env, &id).await;
    assert_eq!(
        (ready["status"].as_str(), &ready["schema"], &ready["error"]),
        (Some("ready"), &schema, &Value::Null)
    );
    // A late answer from another worker changes nothing.
    assert_eq!(
        templates::finish_build(
            &env.pool,
            &builds[0],
            "worker-b",
            templates::BuildOutcome::Failed {
                code: ocr_core::OcrErrorCode::ContentRefused
            },
            now()
        )
        .await
        .unwrap(),
        None
    );
    // Like any template, it is copied into a job.
    let job = env
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Session,
            Some(&unique("job")),
            Payload::Upload {
                options: json!({ "mode": "extract", "template_id": id }),
                name: "scan.pdf",
                bytes: PDF,
            },
        )
        .await;
    assert_eq!(job.status, StatusCode::ACCEPTED, "{}", job.body);
    let stored: Value = sqlx::query_scalar(r#"SELECT options FROM "OcrJob" WHERE id = $1"#)
        .bind(job.body["id"].as_str().unwrap())
        .fetch_one(&env.pool)
        .await
        .unwrap();
    assert_eq!(stored["schema"], schema);

    // A schema the rules refuse fails the template with the reason.
    let bad = building_template(&env, "Bad words", "Vendor Name").await;
    let builds = lease(&env, "worker-a").await;
    let refused = json!({ "fields": [{ "name": "Vendor Name", "type": "string", "description": "", "enum_values": [], "items": [] }] });
    templates::finish_build(
        &env.pool,
        &builds[0],
        "worker-a",
        templates::BuildOutcome::Built(refused),
        now(),
    )
    .await
    .unwrap();
    let failed = template(&env, &bad).await;
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["error"]["code"], "schema_invalid");
    assert!(
        failed["error"]["reason"]
            .as_str()
            .unwrap()
            .contains("snake_case")
    );
    assert!(failed["schema"].is_null());
    let job = env
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Session,
            Some(&unique("job")),
            Payload::Upload {
                options: json!({ "mode": "extract", "template_id": bad }),
                name: "scan.pdf",
                bytes: PDF,
            },
        )
        .await;
    assert_eq!(
        (job.status, job.body["error"]["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("schema_invalid"))
    );
    // Saving a schema over the failed build makes it ready.
    let fixed = env
        .call(
            "PATCH",
            &format!("/api/ocr/v1/templates/{bad}"),
            Auth::Session,
            Some(&unique("t")),
            Payload::Json(
                json!({ "schema": { "properties": { "vendor_name": { "type": "string" } } } }),
            ),
        )
        .await;
    assert_eq!(fixed.status, StatusCode::OK, "{}", fixed.body);
    assert_eq!(
        (fixed.body["status"].as_str(), &fixed.body["error"]),
        (Some("ready"), &Value::Null)
    );

    // An unavailable engine retries with backoff, then fails engine_busy.
    let busy = building_template(&env, "Busy words", "total").await;
    let mut attempts = 0;
    loop {
        sqlx::query(r#"UPDATE "OcrTemplate" SET "buildAvailableAt" = $2 WHERE id = $1"#)
            .bind(&busy)
            .bind(now() - Duration::seconds(1))
            .execute(&env.pool)
            .await
            .unwrap();
        let builds = lease(&env, "worker-a").await;
        assert_eq!(builds.len(), 1, "attempt {attempts}");
        attempts += 1;
        let status = templates::finish_build(
            &env.pool,
            &builds[0],
            "worker-a",
            templates::BuildOutcome::Retry {
                code: ocr_core::OcrErrorCode::EngineUnavailable,
                after: std::time::Duration::from_secs(30),
            },
            now(),
        )
        .await
        .unwrap();
        if status == Some("failed") {
            break;
        }
        assert_eq!(status, Some("building"));
        assert!(
            lease(&env, "worker-a").await.is_empty(),
            "the backoff holds it back"
        );
    }
    assert_eq!(attempts, templates::MAX_BUILD_ATTEMPTS);
    let failed = template(&env, &busy).await;
    assert_eq!(failed["error"]["code"], "engine_busy");

    // Waiting on the create: a refusal comes back as the catalogue's error
    // with the template's id, never a 500.
    let key = unique("t");
    let creating = env.call(
        "POST",
        "/api/ocr/v1/templates",
        Auth::Session,
        Some(&key),
        Payload::Json(json!({ "name": "Refused words", "description": "anything" })),
    );
    let building = async {
        for _ in 0..100 {
            let builds = lease(&env, "worker-c").await;
            if let Some(build) = builds.first() {
                templates::finish_build(
                    &env.pool,
                    build,
                    "worker-c",
                    templates::BuildOutcome::Failed {
                        code: ocr_core::OcrErrorCode::ContentRefused,
                    },
                    now(),
                )
                .await
                .unwrap();
                return build.id.clone();
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!("the create never saved a building template");
    };
    let (reply, refused_id) = tokio::join!(creating, building);
    assert_eq!(
        (reply.status, reply.body["error"]["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("content_refused")),
        "{}",
        reply.body
    );
    assert_eq!(reply.body["error"]["template_id"], refused_id);
    // With no worker answering, the create answers 202 when the wait ends.
    let reply = env
        .call(
            "POST",
            "/api/ocr/v1/templates",
            Auth::Session,
            Some(&unique("t")),
            Payload::Json(json!({ "name": "Slow words", "description": "vendor" })),
        )
        .await;
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.body);
    assert_eq!(reply.body["status"], "building");
    // A build of a template deleted meanwhile is dropped.
    let slow = reply.body["id"].as_str().unwrap().to_owned();
    let builds = lease(&env, "worker-a").await;
    let deleted = env
        .call(
            "DELETE",
            &format!("/api/ocr/v1/templates/{slow}"),
            Auth::Session,
            Some(&unique("t")),
            Payload::Empty,
        )
        .await;
    assert_eq!(deleted.status, StatusCode::OK);
    let build = builds.iter().find(|b| b.id == slow).unwrap();
    assert_eq!(
        templates::finish_build(
            &env.pool,
            build,
            "worker-a",
            templates::BuildOutcome::Built(
                json!({ "properties": { "vendor": { "type": "string" } } })
            ),
            now()
        )
        .await
        .unwrap(),
        None
    );
}

async fn health(env: &Env) -> bool {
    let reply = env
        .call(
            "GET",
            "/api/ocr/v1/health",
            Auth::Nobody,
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    reply.body["degraded"].as_bool().unwrap()
}

/// A tag no other test's rows carry, so the shared database's other calls
/// stay out of these groups.
fn call(
    tag: &str,
    page: Option<i32>,
    role: &str,
    escalation: i32,
    outcome: &str,
    cost: i64,
) -> wf_ocr::monitoring::ModelCall {
    wf_ocr::monitoring::ModelCall {
        page_no: page,
        role: role.into(),
        model_key: format!("{tag}/model"),
        escalation,
        outcome: outcome.into(),
        attempts: 1,
        cost_micro_usd: cost,
        latency_ms: 800,
        ..Default::default()
    }
}

#[tokio::test]
async fn model_calls_are_read_per_model_and_document_type_and_health_reports_a_degraded_engine() {
    use wf_ocr::monitoring::{self, DocumentOutcome};
    let Some(env) = env(true).await else { return };
    let tag = unique("mon");
    let job = submit(&env, json!({ "mode": "extract" })).await;
    let at = now();
    let mut extract = call(&tag, None, "extract", 0, "ok", 400);
    extract.doc_type = Some(format!("{tag}-invoice"));
    extract.document_no = Some(0);
    extract.document = Some(DocumentOutcome {
        pages: 2,
        checks_passed: false,
        repaired: true,
        confidence: Some(0.5),
    });
    let mut repair = call(&tag, None, "repair", 1, "ok", 100);
    repair.doc_type = extract.doc_type.clone();
    repair.document_no = Some(0);
    let mut second = call(&tag, None, "extract", 0, "ok", 300);
    second.doc_type = extract.doc_type.clone();
    second.document_no = Some(1);
    second.document = Some(DocumentOutcome {
        pages: 1,
        checks_passed: true,
        repaired: false,
        confidence: Some(0.9),
    });
    let calls = vec![
        call(&tag, Some(1), "transcribe", 0, "ok", 1000),
        call(&tag, Some(2), "transcribe", 0, "refused", 0),
        call(&tag, Some(2), "transcribe", 1, "ok", 2000),
        call(&tag, Some(3), "transcribe", 0, "timeout", 0),
        extract,
        repair,
        second,
    ];
    assert_eq!(
        monitoring::record_calls(&env.pool, &env.user, Some(&job), &calls)
            .await
            .unwrap(),
        7
    );
    let since = at - Duration::minutes(1);
    let models = monitoring::model_stats(&env.pool, since).await.unwrap();
    let model = models
        .iter()
        .find(|m| m["model"] == format!("{tag}/model"))
        .unwrap();
    assert_eq!(model["calls"], 7);
    assert_eq!(model["documents"], 2);
    assert_eq!(
        model["pages"],
        3 + 3,
        "three pages read, three document pages"
    );
    assert_eq!(model["check_pass_rate"], 0.5);
    assert_eq!(model["repair_rate"], 0.5);
    assert_eq!(model["fallback_rate"], 2.0 / 7.0);
    assert_eq!(model["refusal_rate"], 1.0 / 7.0);
    assert_eq!(model["failure_rate"], 1.0 / 7.0);
    assert_eq!(model["average_confidence"], 0.7);
    assert_eq!(model["cost_micro_usd"], 3800);
    assert_eq!(model["cost_per_page_micro_usd"], 3800 / 6);
    let types = monitoring::document_type_stats(&env.pool, since)
        .await
        .unwrap();
    let invoice = types
        .iter()
        .find(|t| t["document_type"] == format!("{tag}-invoice"))
        .unwrap();
    assert_eq!(
        (
            invoice["calls"].as_i64(),
            invoice["documents"].as_i64(),
            invoice["pages"].as_i64()
        ),
        (Some(3), Some(2), Some(3))
    );
    assert_eq!(invoice["cost_per_page_micro_usd"], 800 / 3);
    assert_eq!(invoice["fallback_rate"], 1.0 / 3.0);
    // Calls before the window are left out.
    assert!(
        monitoring::model_stats(&env.pool, at + Duration::minutes(1))
            .await
            .unwrap()
            .iter()
            .all(|m| m["model"] != format!("{tag}/model"))
    );

    // The degraded flag: a fresh degraded report raises it; a stale one, or
    // the same worker recovering, lowers it. Other tests' workers report
    // healthy or not at all, so only this worker decides here.
    sqlx::query(r#"DELETE FROM "OcrEngineStatus""#)
        .execute(&env.pool)
        .await
        .unwrap();
    assert!(!health(&env).await);
    let worker = unique("worker");
    monitoring::report_engine_status(&env.pool, &worker, 1, false)
        .await
        .unwrap();
    assert!(health(&env).await, "an open circuit");
    monitoring::report_engine_status(&env.pool, &worker, 0, true)
        .await
        .unwrap();
    assert!(health(&env).await, "a paused queue");
    monitoring::report_engine_status(&env.pool, &worker, 0, false)
        .await
        .unwrap();
    assert!(!health(&env).await, "recovered");
    // Reports are stamped on the database's clock: this one is sent past
    // the freshness window.
    env.clock
        .set(
            &env.pool,
            now() - Duration::seconds(monitoring::STATUS_FRESH_SECONDS + 5),
        )
        .await;
    monitoring::report_engine_status(&env.pool, &worker, 2, false)
        .await
        .unwrap();
    env.clock.reset();
    assert!(!health(&env).await, "a stale report is ignored");
    let board = monitoring::dashboard(&env.pool, 7, now()).await.unwrap();
    assert_eq!(board["degraded"], false);
    assert_eq!(board["days"], 7);
    assert!(
        board["models"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["model"] == format!("{tag}/model"))
    );
}

/// `documents` extract calls of `tag`'s model at `at`, the first `passed`
/// of them with every check passed.
async fn record_documents(
    env: &Env,
    job: &str,
    tag: &str,
    documents: usize,
    passed: usize,
    at: chrono::NaiveDateTime,
) {
    let calls: Vec<_> = (0..documents)
        .map(|i| {
            let mut extract = call(tag, None, "extract", 0, "ok", 100);
            extract.doc_type = Some("invoice".into());
            extract.document_no = Some(i as i32);
            extract.document = Some(wf_ocr::monitoring::DocumentOutcome {
                pages: 1,
                checks_passed: i < passed,
                repaired: false,
                confidence: Some(0.9),
            });
            extract
        })
        .collect();
    // Calls are stamped on the database's clock: recorded at `at`.
    env.clock.set(&env.pool, at).await;
    wf_ocr::monitoring::record_calls(&env.pool, &env.user, Some(job), &calls)
        .await
        .unwrap();
    env.clock.reset();
}

/// Architecture §17.4: "A 2-point drop in check-pass rate pages the
/// owner": the day's rate against the 7 days before it, once per model per
/// day, an `ocr_quality_alert` error for the on-call alert, never with too
/// few documents to judge.
#[tokio::test]
async fn a_two_point_check_pass_drop_pages_once_per_model_per_day() {
    use wf_ocr::monitoring::{
        QUALITY_MIN_BASELINE_DOCUMENTS, QUALITY_MIN_DOCUMENTS, review_quality,
    };
    let Some(env) = env(true).await else { return };
    let tag = unique("qa");
    let model = format!("{tag}/model");
    let job = submit(&env, json!({ "mode": "extract" })).await;
    // A day of its own, far from every other test's calls.
    let noon = chrono::NaiveDate::from_ymd_opt(2031, 3, 10)
        .unwrap()
        .and_hms_opt(12, 0, 0)
        .unwrap();
    let mine = |alerts: Vec<wf_ocr::monitoring::QualityAlert>| -> Vec<_> {
        alerts
            .into_iter()
            .filter(|a| a.model_key == model)
            .collect()
    };
    // Baseline: 200 documents, 95 % passed, three days back.
    record_documents(&env, &job, &tag, 200, 190, noon - Duration::days(3)).await;
    assert_eq!(QUALITY_MIN_BASELINE_DOCUMENTS, 200);
    // Too few documents today to judge, even at 80 %.
    record_documents(&env, &job, &tag, 10, 8, noon - Duration::hours(2)).await;
    assert!(mine(review_quality(&env.pool, noon).await.unwrap()).is_empty());
    // 50 documents at 94 %: one point down, no page.
    assert_eq!(QUALITY_MIN_DOCUMENTS, 50);
    record_documents(&env, &job, &tag, 40, 39, noon - Duration::hours(1)).await;
    assert!(mine(review_quality(&env.pool, noon).await.unwrap()).is_empty());
    // 100 documents at 92 %: three points down, one page.
    record_documents(&env, &job, &tag, 50, 45, noon - Duration::minutes(30)).await;
    let alerts = mine(review_quality(&env.pool, noon).await.unwrap());
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert_eq!(
        (alerts[0].documents, alerts[0].baseline_documents),
        (100, 200)
    );
    assert!((alerts[0].check_pass_rate - 0.92).abs() < 1e-9);
    assert!((alerts[0].baseline_rate - 0.95).abs() < 1e-9);
    // The same day pages no more, however low it goes.
    record_documents(&env, &job, &tag, 50, 0, noon + Duration::hours(1)).await;
    assert!(
        mine(
            review_quality(&env.pool, noon + Duration::hours(2))
                .await
                .unwrap()
        )
        .is_empty()
    );
    let stored: Vec<(String, f64)> = sqlx::query_as(
        r#"SELECT "modelKey", "checkPassRate" FROM "OcrQualityAlert" WHERE "modelKey" = $1"#,
    )
    .bind(&model)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(stored.len(), 1);
    // The next day is a new window: a new drop pages again.
    let tomorrow = noon + Duration::days(1);
    record_documents(&env, &job, &tag, 60, 30, tomorrow - Duration::hours(1)).await;
    assert_eq!(
        mine(review_quality(&env.pool, tomorrow).await.unwrap()).len(),
        1
    );
    // The Admin dashboard lists the pages of its window.
    let dashboard = wf_ocr::monitoring::dashboard(&env.pool, 7, tomorrow)
        .await
        .unwrap();
    let listed: Vec<&Value> = dashboard["quality_alerts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["model"] == model.as_str())
        .collect();
    assert_eq!(listed.len(), 2);
}

/// The worker writes a page's model calls as one multi-row INSERT (it was one
/// statement per call); a document step with more calls than one INSERT
/// holds still records every one of them.
#[tokio::test]
async fn model_calls_are_written_in_one_statement_and_a_long_document_step_keeps_every_call() {
    let Some(env) = env(true).await else { return };
    let job = unique("ocrjob_calls");
    let calls: Vec<wf_ocr::monitoring::ModelCall> = (0..2_345)
        .map(|n| wf_ocr::monitoring::ModelCall {
            page_no: Some(n % 7),
            role: "extract".into(),
            model_key: "mock/haiku".into(),
            outcome: "ok".into(),
            attempts: 1,
            cost_micro_usd: 3,
            ..wf_ocr::monitoring::ModelCall::default()
        })
        .collect();
    for slice in [&calls[..3], &calls[3..]] {
        assert_eq!(
            wf_ocr::monitoring::record_calls(&env.pool, &env.user, Some(&job), slice)
                .await
                .unwrap(),
            slice.len()
        );
    }
    let (rows, cost): (i64, i64) = sqlx::query_as(
        r#"SELECT COUNT(DISTINCT id), COALESCE(SUM("costMicroUsd"), 0)::bigint FROM "OcrModelCall" WHERE "jobId" = $1"#,
    )
    .bind(&job)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!((rows, cost), (2_345, 7_035));
}
