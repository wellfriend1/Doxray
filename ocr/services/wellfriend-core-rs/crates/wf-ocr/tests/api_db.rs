//! The `/api/ocr/v1` API against PostgreSQL: sign-in (session and API key,
//! revoked keys), idempotency, admission and the `402` refusal, the job
//! lifecycle through the worker functions (reserve at intake, commit on
//! success, release on blank / failed / cancel), results and `410` after
//! deletion, test keys, signed webhooks with retries, and retention.
//!
//! Skipped without `WF_CORE_TEST_DATABASE_URL`.

mod common;

use std::sync::Mutex;

use axum::http::StatusCode;
use common::{Auth, Payload, env, unique};
use ocr_core::OcrErrorCode;
use serde_json::{Value, json};
use wf_foundation::time::now;
use wf_ocr::ledger::db::{self as ledger, Credit};
use wf_ocr::ledger::{BucketChannel, EntryType, Source};
use wf_ocr::lifecycle::{self, Admitted, JobStatus, PageEnd, PageResult, Settled};
use wf_ocr::webhooks::{self, Outgoing, SendFuture, Sender};
use wf_ocr::{queue, store, sweepers};

const PDF: &[u8] = b"%PDF-1.7\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n";

fn no_vendor(text: &str) {
    let lower = text.to_lowercase();
    for name in wf_ocr::FORBIDDEN_NAMES {
        assert!(!lower.contains(name), "a response names {name}: {text}");
    }
}

async fn job_count(env: &common::Env) -> i64 {
    sqlx::query_scalar(r#"SELECT COUNT(*) FROM "OcrJob" WHERE "userId" = $1"#)
        .bind(&env.user)
        .fetch_one(&env.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn keys_belong_to_a_session_are_stored_hashed_and_revoke_at_once() {
    let Some(env) = env(true).await else { return };
    // Keys are sign-in only (`GET /usage` also answers a Studio guest).
    let reply = env
        .call(
            "GET",
            "/api/ocr/v1/keys",
            Auth::Nobody,
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert_eq!(reply.body["error"]["code"], "invalid_api_key");
    assert!(
        reply.body["error"]["request_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty()),
        "{}",
        reply.body
    );

    // A signed-in visit grants the free pages once.
    let reply = env
        .call(
            "GET",
            "/api/ocr/v1/usage",
            Auth::Session,
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(
        reply.body["available"],
        json!({ "api": 1000, "browser": 2000 })
    );

    let idempotency = unique("k");
    let created = env
        .call(
            "POST",
            "/api/ocr/v1/keys",
            Auth::Session,
            Some(&idempotency),
            Payload::Json(json!({ "name": "server" })),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let key = created.body["key"].as_str().unwrap().to_owned();
    assert!(key.starts_with("ocr_live_") && key.len() == 41);
    let stored: Vec<String> = sqlx::query_scalar(
        r#"SELECT "keyHmac" || ' ' || last4 || ' ' || name FROM "OcrApiKey" WHERE "userId" = $1"#,
    )
    .bind(&env.user)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(stored.len(), 1);
    assert!(
        !stored[0].contains(&key[9..]),
        "only the digest and the last four characters are stored"
    );
    let replay = env
        .call(
            "POST",
            "/api/ocr/v1/keys",
            Auth::Session,
            Some(&idempotency),
            Payload::Json(json!({ "name": "server" })),
        )
        .await;
    assert_eq!(replay.status, StatusCode::CREATED);
    assert_eq!(replay.headers["idempotent-replayed"], "true");
    assert_eq!(
        replay.body["key"],
        Value::Null,
        "a replay never shows the key again"
    );
    assert_eq!(replay.body["id"], created.body["id"]);

    let listed = env
        .call(
            "GET",
            "/api/ocr/v1/keys",
            Auth::Session,
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(listed.body["data"].as_array().unwrap().len(), 1);
    assert!(!listed.raw.windows(32).any(|w| w == &key.as_bytes()[9..]));

    let usage = env
        .call(
            "GET",
            "/api/ocr/v1/usage",
            Auth::Key(&key),
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(usage.status, StatusCode::OK, "{}", usage.body);
    let forbidden = env
        .call(
            "POST",
            "/api/ocr/v1/keys",
            Auth::Key(&key),
            Some(&unique("k")),
            Payload::Json(json!({})),
        )
        .await;
    assert_eq!(
        (forbidden.status, forbidden.body["error"]["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("forbidden"))
    );
    let wrong = format!(
        "{}{}",
        &key[..40],
        if key.ends_with('a') { 'b' } else { 'a' }
    );
    assert_eq!(
        env.call(
            "GET",
            "/api/ocr/v1/usage",
            Auth::Key(&wrong),
            None,
            Payload::Empty
        )
        .await
        .status,
        StatusCode::UNAUTHORIZED
    );
    let malformed = env
        .call(
            "GET",
            "/api/ocr/v1/usage",
            Auth::Key("wf_sec_abc"),
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(malformed.body["error"]["code"], "invalid_api_key");

    let id = created.body["id"].as_str().unwrap();
    let revoked = env
        .call(
            "DELETE",
            &format!("/api/ocr/v1/keys/{id}"),
            Auth::Session,
            Some(&unique("k")),
            Payload::Empty,
        )
        .await;
    assert_eq!(revoked.status, StatusCode::OK);
    assert!(revoked.body["revoked_at"].is_string());
    let after = env
        .call(
            "GET",
            "/api/ocr/v1/usage",
            Auth::Key(&key),
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(
        (after.status, after.body["error"]["code"].as_str()),
        (StatusCode::UNAUTHORIZED, Some("invalid_api_key"))
    );

    // Scopes: a read-only key cannot submit work.
    let scoped = env
        .call(
            "POST",
            "/api/ocr/v1/keys",
            Auth::Session,
            Some(&unique("k")),
            Payload::Json(json!({ "scopes": ["jobs:read"] })),
        )
        .await;
    let scoped = scoped.body["key"].as_str().unwrap().to_owned();
    let refused = env
        .call(
            "GET",
            "/api/ocr/v1/usage",
            Auth::Key(&scoped),
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn writes_need_an_idempotency_key_and_a_replay_returns_the_first_job() {
    let Some(env) = env(true).await else { return };
    let (_, key) = env.key("live").await;
    let upload = |options: Value| Payload::Upload {
        options,
        name: "scan.pdf",
        bytes: PDF,
    };
    let missing = env
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Key(&key),
            None,
            upload(json!({})),
        )
        .await;
    assert_eq!(missing.status, StatusCode::BAD_REQUEST);
    assert_eq!(missing.body["error"]["param"], "Idempotency-Key");

    let idempotency = unique("job");
    let first = env
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Key(&key),
            Some(&idempotency),
            upload(json!({ "outputs": ["txt"] })),
        )
        .await;
    assert_eq!(first.status, StatusCode::ACCEPTED, "{}", first.body);
    let job = first.body["id"].as_str().unwrap().to_owned();
    assert!(job.starts_with("ocrjob_"));
    assert_eq!(first.body["status"], "queued");
    assert_eq!(first.body["engine"], "read-v1");
    assert_eq!(
        first.headers["location"],
        format!("/api/ocr/v1/jobs/{job}").as_str()
    );
    no_vendor(&first.body.to_string());
    let again = env
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Key(&key),
            Some(&idempotency),
            upload(json!({ "outputs": ["txt"] })),
        )
        .await;
    assert_eq!(again.status, StatusCode::ACCEPTED);
    assert_eq!(again.body["id"], job.as_str());
    assert_eq!(again.headers["idempotent-replayed"], "true");
    assert_eq!(
        job_count(&env).await,
        1,
        "a retried upload never makes a second job"
    );

    let conflict = env
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Key(&key),
            Some(&idempotency),
            upload(json!({ "outputs": ["json"] })),
        )
        .await;
    assert_eq!(
        (conflict.status, conflict.body["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("idempotency_conflict"))
    );
    let other_file = env
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Key(&key),
            Some(&idempotency),
            Payload::Upload {
                options: json!({ "outputs": ["txt"] }),
                name: "scan.pdf",
                bytes: b"%PDF-1.4 other",
            },
        )
        .await;
    assert_eq!(other_file.status, StatusCode::CONFLICT);
    assert_eq!(job_count(&env).await, 1);

    // The upload is stored under the person's and the job's prefix; the intake task carries no plaintext secret.
    let keys = env.storage.keys();
    assert_eq!(keys, [format!("ocr/{}/{job}/input/scan.pdf", env.user)]);
    let tasks: Vec<(String, i32)> =
        sqlx::query_as(r#"SELECT stage, "pageNo" FROM "OcrPageTask" WHERE "jobId" = $1"#)
            .bind(&job)
            .fetch_all(&env.pool)
            .await
            .unwrap();
    assert_eq!(tasks, [("intake".to_owned(), 0)]);

    for (options, param) in [
        (json!({ "bogus": 1 }), "bogus"),
        (json!({ "url": "https://example.com/a.pdf" }), "url"),
        (json!({ "quality": "max" }), "quality"),
    ] {
        let reply = env
            .call(
                "POST",
                "/api/ocr/v1/jobs",
                Auth::Key(&key),
                Some(&unique("job")),
                upload(options),
            )
            .await;
        assert_eq!(
            (reply.status, reply.body["error"]["param"].as_str()),
            (StatusCode::BAD_REQUEST, Some(param)),
            "{}",
            reply.body
        );
    }
    let exe = env
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Key(&key),
            Some(&unique("job")),
            Payload::Upload {
                options: json!({}),
                name: "a.pdf",
                bytes: b"MZ\x90\0binary",
            },
        )
        .await;
    assert_eq!(
        (exe.status, exe.body["error"]["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("unsupported_file_type"))
    );
    // A refused request releases its key: the corrected retry runs.
    assert_eq!(job_count(&env).await, 1);
}

#[tokio::test]
async fn a_claim_left_pending_by_a_dead_request_is_taken_over_after_its_lease() {
    use wf_ocr::error::ApiCode;
    use wf_ocr::idempotency::{self, Begin, LEASE_MINUTES};
    // The lease and the key's expiry run on the database's clock: each step
    // moves it, as time passing would.
    let Some((pool, clock)) = common::clocked_pool().await else {
        return;
    };
    let (user, key, scope, hash) = (unique("user"), unique("key"), "POST /api/ocr/v1/jobs", "h1");
    let at = |when: chrono::NaiveDateTime| {
        let (pool, clock) = (pool.clone(), clock.clone());
        async move { clock.set(&pool, when).await }
    };
    let begin = |request: &'static str| idempotency::begin(&pool, &user, &key, scope, request);
    let started = now();
    // The first request claims the key, then its process dies.
    at(started).await;
    let Begin::Proceed(dead) = begin(hash).await.unwrap() else {
        panic!("a fresh key is claimed");
    };
    // While its lease runs, a retry is told the first is still running.
    at(started + chrono::Duration::minutes(1)).await;
    let busy = begin(hash).await.unwrap_err();
    assert_eq!(busy.code, ApiCode::IdempotencyConflict);
    // After the lease, the retry takes the claim over under a new id...
    let later = started + chrono::Duration::minutes(LEASE_MINUTES) + chrono::Duration::seconds(1);
    at(later).await;
    let Begin::Proceed(retry) = begin(hash).await.unwrap() else {
        panic!("a claim past its lease is taken over");
    };
    assert_ne!(retry.id, dead.id);
    // ...which now holds its own lease; a different request is still refused.
    at(later + chrono::Duration::seconds(1)).await;
    assert!(begin(hash).await.is_err());
    assert!(begin("h2").await.is_err());
    // A late answer of the dead request is not stored as the key's answer.
    idempotency::complete(&pool, &dead, 202, &json!({ "job": "dead" }), Some("dead"))
        .await
        .unwrap();
    at(later + chrono::Duration::seconds(2)).await;
    assert!(begin(hash).await.is_err());
    idempotency::abandon(&pool, &dead).await;
    // The retry's answer is replayed, unchanged, long after any lease.
    idempotency::complete(
        &pool,
        &retry,
        202,
        &json!({ "job": "retry" }),
        Some("retry"),
    )
    .await
    .unwrap();
    for when in [
        later + chrono::Duration::seconds(3),
        started + chrono::Duration::hours(2),
    ] {
        at(when).await;
        match begin(hash).await.unwrap() {
            Begin::Replay {
                status,
                body,
                resource_id,
            } => {
                assert_eq!(
                    (status, body, resource_id.as_deref()),
                    (202, json!({ "job": "retry" }), Some("retry"))
                );
            }
            Begin::Proceed(_) => panic!("a completed key is replayed, never run again"),
        }
    }
}

#[tokio::test]
async fn an_empty_balance_is_refused_and_intake_reserves_exactly_or_fails_the_job() {
    // No verified e-mail: no free grant.
    let Some(env) = env(false).await else { return };
    let (_, key) = env.key("live").await;
    let idempotency = unique("job");
    let payload = || Payload::Upload {
        options: json!({}),
        name: "a.pdf",
        bytes: PDF,
    };
    let refused = env
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Key(&key),
            Some(&idempotency),
            payload(),
        )
        .await;
    assert_eq!(
        refused.status,
        StatusCode::PAYMENT_REQUIRED,
        "{}",
        refused.body
    );
    assert_eq!(refused.body["error"]["code"], "insufficient_pages");
    assert_eq!(
        (
            refused.body["error"]["pages_needed"].as_i64(),
            refused.body["error"]["pages_available"].as_i64()
        ),
        (Some(1), Some(0))
    );
    assert_eq!(job_count(&env).await, 0);
    assert!(
        env.storage.keys().is_empty(),
        "nothing is stored for a refused job"
    );

    let grant = format!("{}:topup", env.user);
    let credit = Credit {
        source: Source::Topup,
        channel: BucketChannel::Both,
        source_ref: "t1",
        pages: 5,
        expires_at: None,
        kind: EntryType::Topup,
        key: &grant,
        reason: None,
    };
    ledger::credit(&env.pool, &env.user, &credit, now())
        .await
        .unwrap();
    let accepted = env
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Key(&key),
            Some(&idempotency),
            payload(),
        )
        .await;
    assert_eq!(
        accepted.status,
        StatusCode::ACCEPTED,
        "the same key runs once the refusal released it: {}",
        accepted.body
    );
    let job = accepted.body["id"].as_str().unwrap().to_owned();

    // Intake counts nine pages; five are available: the job fails, nothing is held.
    let at = now();
    let admitted = lifecycle::admit_pages(
        &env.pool,
        &job,
        9,
        2000,
        at + chrono::Duration::hours(6),
        at,
    )
    .await
    .unwrap();
    assert_eq!(admitted, Admitted::Refused("insufficient_pages".into()));
    let reply = env
        .call(
            "GET",
            &format!("/api/ocr/v1/jobs/{job}"),
            Auth::Key(&key),
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(reply.body["status"], "failed");
    assert_eq!(reply.body["error"]["code"], "insufficient_pages");
    assert_eq!(reply.body["pages"]["total"], 9);
    let bucket = ledger::buckets(&env.pool, &env.user)
        .await
        .unwrap()
        .remove(0)
        .view;
    assert_eq!((bucket.total, bucket.used, bucket.reserved), (5, 0, 0));
    assert!(
        ledger::reservation_for_job(&env.pool, &job)
            .await
            .unwrap()
            .is_none()
    );
}

/// Records every request and answers with a fixed status.
struct Recorder {
    status: u16,
    sent: Mutex<Vec<Outgoing>>,
}

impl Sender for Recorder {
    fn send<'a>(&'a self, request: &'a Outgoing) -> SendFuture<'a> {
        self.sent.lock().unwrap().push(request.clone());
        let status = self.status;
        Box::pin(async move { Ok(status) })
    }
}

fn header(request: &Outgoing, name: &str) -> String {
    request
        .headers
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.clone())
        .unwrap()
}

#[tokio::test]
async fn a_job_charges_only_successful_pages_and_signs_its_webhooks() {
    let Some(env) = env(true).await else { return };
    let hook_url = "https://93.184.215.14/ocr-hook";
    let endpoint = env
        .call(
            "POST",
            "/api/ocr/v1/webhooks",
            Auth::Session,
            Some(&unique("w")),
            Payload::Json(json!({ "url": hook_url, "events": webhooks::EVENTS })),
        )
        .await;
    assert_eq!(endpoint.status, StatusCode::CREATED, "{}", endpoint.body);
    let secret = endpoint.body["secret"].as_str().unwrap().to_owned();
    assert!(secret.starts_with("whsec_"));
    let private = env
        .call(
            "POST",
            "/api/ocr/v1/webhooks",
            Auth::Session,
            Some(&unique("w")),
            Payload::Json(json!({ "url": "https://10.1.2.3/hook" })),
        )
        .await;
    assert_eq!(
        private.status,
        StatusCode::BAD_REQUEST,
        "private destinations are refused when saved"
    );

    let (_, key) = env.key("live").await;
    let options = json!({ "outputs": ["json", "txt", "markdown"], "password": "open sesame", "webhook_url": hook_url });
    let created = env
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Key(&key),
            Some(&unique("job")),
            Payload::Upload {
                options,
                name: "locked.pdf",
                bytes: PDF,
            },
        )
        .await;
    assert_eq!(created.status, StatusCode::ACCEPTED, "{}", created.body);
    let job = created.body["id"].as_str().unwrap().to_owned();
    assert!(
        created.body["options"].get("password").is_none(),
        "the password is not part of the job"
    );
    let payload: Value =
        sqlx::query_scalar(r#"SELECT payload FROM "OcrPageTask" WHERE "jobId" = $1"#)
            .bind(&job)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert!(
        !payload.to_string().contains("open sesame"),
        "the password is sealed in the intake payload"
    );

    // The worker: lease this job's intake, open the password, count three pages.
    let at = now();
    let leased = queue::lease_job(
        &env.pool,
        &env.config,
        "worker-1",
        &job,
        5,
        std::time::Duration::from_secs(300),
        at,
    )
    .await
    .unwrap();
    assert_eq!(leased.len(), 1);
    assert_eq!(
        queue::intake_password(&env.config, &leased[0])
            .await
            .unwrap()
            .as_deref(),
        Some("open sesame")
    );
    let admitted = lifecycle::admit_pages(
        &env.pool,
        &job,
        3,
        2000,
        at + chrono::Duration::hours(6),
        at,
    )
    .await
    .unwrap();
    assert!(matches!(
        admitted,
        Admitted::Ready {
            pages: 3,
            reservation_id: Some(_)
        }
    ));
    assert!(
        queue::complete(&env.pool, &leased[0].id, "worker-1", at)
            .await
            .unwrap()
    );
    let cleared: Value = sqlx::query_scalar(r#"SELECT payload FROM "OcrPageTask" WHERE id = $1"#)
        .bind(&leased[0].id)
        .fetch_one(&env.pool)
        .await
        .unwrap();
    assert_eq!(
        cleared,
        json!({}),
        "the sealed password is gone after intake"
    );
    let usage = env
        .call(
            "GET",
            "/api/ocr/v1/usage",
            Auth::Key(&key),
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(usage.body["available"]["api"], 997, "three pages held");
    let not_ready = env
        .call(
            "GET",
            &format!("/api/ocr/v1/jobs/{job}/result"),
            Auth::Key(&key),
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(
        (not_ready.status, not_ready.body["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("result_not_ready"))
    );

    // Page 1 read (charged; its retry is a no-op), page 2 blank (free), page 3 refused (free).
    let result = PageResult {
        kind: Some("born_digital".into()),
        ..PageResult::default()
    };
    assert_eq!(
        lifecycle::page_done(&env.pool, &job, 1, PageEnd::Succeeded, &result, at)
            .await
            .unwrap(),
        Settled::Recorded
    );
    assert_eq!(
        lifecycle::page_done(&env.pool, &job, 1, PageEnd::Succeeded, &result, at)
            .await
            .unwrap(),
        Settled::AlreadyRecorded
    );
    assert_eq!(
        lifecycle::page_done(
            &env.pool,
            &job,
            2,
            PageEnd::Blank,
            &PageResult::default(),
            at
        )
        .await
        .unwrap(),
        Settled::Recorded
    );
    assert_eq!(
        lifecycle::page_failed(&env.pool, &job, 3, OcrErrorCode::ContentRefused, at)
            .await
            .unwrap(),
        Settled::Recorded
    );
    let mut document = wf_ocr::sample::document(&job, false);
    document.pages[0].charged = true;
    let document_key = store::document_key(&env.user, &job).unwrap();
    env.storage.put(
        &document_key,
        serde_json::to_vec(&document).unwrap().as_slice(),
    );
    env.storage.put(
        &store::output_key(&env.user, &job, "markdown").unwrap(),
        b"# Wellfriend OCR test result\n",
    );
    assert_eq!(
        lifecycle::finish(&env.pool, &job, Some(&document_key), at)
            .await
            .unwrap(),
        JobStatus::PartiallyCompleted
    );
    assert_eq!(
        lifecycle::finish(&env.pool, &job, None, at).await.unwrap(),
        JobStatus::PartiallyCompleted,
        "finishing twice changes nothing"
    );

    let bucket = ledger::buckets(&env.pool, &env.user)
        .await
        .unwrap()
        .into_iter()
        .find(|b| b.view.source == Source::FreeApi)
        .unwrap()
        .view;
    assert_eq!(
        (bucket.total, bucket.used, bucket.reserved),
        (1000, 1, 0),
        "one page charged, two released"
    );
    assert_eq!(
        ledger::reconcile(&env.pool, &env.user).await.unwrap(),
        Vec::<String>::new()
    );

    let reply = env
        .call(
            "GET",
            &format!("/api/ocr/v1/jobs/{job}"),
            Auth::Key(&key),
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(reply.body["status"], "partially_completed");
    assert_eq!(
        reply.body["pages"],
        json!({ "total": 3, "done": 2, "failed": 1, "charged": 1, "free": 1 })
    );
    assert_eq!(
        reply.body["failed_pages"],
        json!([{ "page_no": 3, "code": "content_refused" }])
    );
    no_vendor(&reply.body.to_string());
    let json_result = env
        .call(
            "GET",
            &format!("/api/ocr/v1/jobs/{job}/result?format=json"),
            Auth::Key(&key),
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(json_result.status, StatusCode::OK, "{}", json_result.body);
    assert_eq!(json_result.body["engine"], "read-v1");
    assert_eq!(json_result.body["next_page_token"], Value::Null);
    no_vendor(&json_result.body.to_string());
    let text = env
        .call(
            "GET",
            &format!("/api/ocr/v1/jobs/{job}/result?format=txt"),
            Auth::Key(&key),
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(
        std::str::from_utf8(&text.raw).unwrap(),
        wf_ocr::sample::TEXT
    );
    let markdown = env
        .call(
            "GET",
            &format!("/api/ocr/v1/jobs/{job}/result?format=markdown"),
            Auth::Key(&key),
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(
        (markdown.status, &markdown.raw[..]),
        (StatusCode::OK, &b"# Wellfriend OCR test result\n"[..])
    );
    let unrequested = env
        .call(
            "GET",
            &format!("/api/ocr/v1/jobs/{job}/result?format=hocr"),
            Auth::Key(&key),
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(unrequested.body["error"]["param"], "format");

    // Webhooks: one page event and one job event, each signed for its endpoint.
    let recorder = Recorder {
        status: 204,
        sent: Mutex::new(Vec::new()),
    };
    webhooks::deliver_due(&env.state, &env.config, &recorder, now(), 500)
        .await
        .unwrap();
    let sent: Vec<Outgoing> = recorder
        .sent
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.body.contains(&job))
        .cloned()
        .collect();
    let events: Vec<String> = sent
        .iter()
        .map(|r| {
            serde_json::from_str::<Value>(&r.body).unwrap()["type"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(events.len(), 2, "{events:?}");
    assert!(
        events.contains(&"ocr.job.completed".to_owned())
            && events.contains(&"ocr.page.completed".to_owned())
    );
    for request in &sent {
        assert_eq!(request.url, hook_url);
        let timestamp: i64 = header(request, "webhook-timestamp").parse().unwrap();
        assert!(webhooks::verify(
            &secret,
            &header(request, "webhook-id"),
            timestamp,
            &request.body,
            &header(request, "webhook-signature"),
            timestamp
        ));
        no_vendor(&request.body);
    }
    let statuses: Vec<String> =
        sqlx::query_scalar(r#"SELECT status FROM "OcrWebhookDelivery" WHERE "jobId" = $1"#)
            .bind(&job)
            .fetch_all(&env.pool)
            .await
            .unwrap();
    assert_eq!(statuses, ["delivered", "delivered"]);

    // A failing receiver: five retries with backoff over about a day, then failed.
    let test_key = env.key("test").await.1;
    let sample = env
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Key(&test_key),
            Some(&unique("job")),
            Payload::Upload {
                options: json!({}),
                name: "a.pdf",
                bytes: PDF,
            },
        )
        .await;
    let sample_job = sample.body["id"].as_str().unwrap().to_owned();
    let failing = Recorder {
        status: 500,
        sent: Mutex::new(Vec::new()),
    };
    let mut clock = now();
    for attempt in 1..=6 {
        webhooks::deliver_due(&env.state, &env.config, &failing, clock, 500)
            .await
            .unwrap();
        let (status, attempts): (String, i32) = sqlx::query_as(
            r#"SELECT status, attempts FROM "OcrWebhookDelivery" WHERE "jobId" = $1"#,
        )
        .bind(&sample_job)
        .fetch_one(&env.pool)
        .await
        .unwrap();
        assert_eq!(attempts, attempt);
        assert_eq!(
            status,
            if attempt < 6 { "pending" } else { "failed" },
            "attempt {attempt}"
        );
        clock += chrono::Duration::hours(16);
    }
}

/// A receiver that answers after `delay`, recording every request.
struct SlowReceiver {
    delay: std::time::Duration,
    sent: Mutex<Vec<Outgoing>>,
}

impl Sender for SlowReceiver {
    fn send<'a>(&'a self, request: &'a Outgoing) -> SendFuture<'a> {
        self.sent.lock().unwrap().push(request.clone());
        Box::pin(async move {
            tokio::time::sleep(self.delay).await;
            Ok(204)
        })
    }
}

#[tokio::test]
async fn webhook_deliveries_are_signed_when_sent_and_slow_receivers_are_sent_to_together() {
    let Some(env) = env(true).await else { return };
    let endpoint = env
        .call(
            "POST",
            "/api/ocr/v1/webhooks",
            Auth::Session,
            Some(&unique("w")),
            Payload::Json(json!({ "url": "https://93.184.215.14/slow-hook", "events": ["ocr.job.completed"] })),
        )
        .await;
    assert_eq!(endpoint.status, StatusCode::CREATED, "{}", endpoint.body);
    let secret = endpoint.body["secret"].as_str().unwrap().to_owned();
    let endpoint_id = endpoint.body["id"].as_str().unwrap().to_owned();
    // Twelve test-key jobs: one `ocr.job.completed` delivery each.
    let (_, test_key) = env.key("test").await;
    for _ in 0..12 {
        let reply = env
            .call(
                "POST",
                "/api/ocr/v1/jobs",
                Auth::Key(&test_key),
                Some(&unique("job")),
                Payload::Upload {
                    options: json!({}),
                    name: "a.pdf",
                    bytes: PDF,
                },
            )
            .await;
        assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.body);
    }
    // A pass that began long ago (a sweeper still working through a backlog):
    // only this endpoint's deliveries are due at that time.
    let began = chrono::NaiveDate::from_ymd_opt(2001, 1, 1)
        .unwrap()
        .and_hms_opt(0, 0, 0)
        .unwrap();
    let marked = sqlx::query(
        r#"UPDATE "OcrWebhookDelivery" SET "nextAttemptAt" = $2 WHERE "endpointId" = $1"#,
    )
    .bind(&endpoint_id)
    .bind(began)
    .execute(&env.pool)
    .await
    .unwrap()
    .rows_affected();
    assert_eq!(marked, 12);
    let receiver = SlowReceiver {
        delay: std::time::Duration::from_millis(300),
        sent: Mutex::new(Vec::new()),
    };
    let started = std::time::Instant::now();
    let report = webhooks::deliver_due(&env.state, &env.config, &receiver, began, 500)
        .await
        .unwrap();
    let elapsed = started.elapsed();
    assert_eq!(report.delivered, 12, "{report:?}");
    assert!(
        elapsed < std::time::Duration::from_millis(12 * 300 / 2),
        "sent one after another: {elapsed:?}"
    );
    let sent = receiver.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 12);
    let wall = chrono::Utc::now().timestamp();
    for request in &sent {
        let timestamp: i64 = header(request, "webhook-timestamp").parse().unwrap();
        assert!(
            webhooks::verify(
                &secret,
                &header(request, "webhook-id"),
                timestamp,
                &request.body,
                &header(request, "webhook-signature"),
                wall
            ),
            "a receiver checking the time it receives the request accepts it"
        );
    }
    // A claim covers a full batch sent at this pace.
    assert!(
        webhooks::claim_duration(200)
            >= chrono::Duration::seconds((200 / webhooks::SEND_CONCURRENCY as i64 + 1) * 15)
    );
}

#[tokio::test]
async fn test_keys_get_the_fixed_sample_free_and_detect_waits_or_answers_202() {
    let Some(env) = env(true).await else { return };
    let (_, test_key) = env.key("test").await;
    let reply = env
        .call(
            "POST",
            "/api/ocr/v1/detect",
            Auth::Key(&test_key),
            Some(&unique("d")),
            Payload::Upload {
                options: json!({ "outputs": ["json", "txt"] }),
                name: "a.png",
                bytes: b"\x89PNG\r\n\x1a\nxxxx",
            },
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["job"]["test"], true);
    assert_eq!(reply.body["job"]["pages"]["charged"], 0);
    assert_eq!(
        reply.body["result"]["pages"][0]["blocks"][0]["paragraphs"][0]["lines"][0]["words"][0]["text"],
        "Wellfriend"
    );
    assert!(reply.body["outputs"]["txt"].is_string());
    no_vendor(&reply.body.to_string());
    let usage = env
        .call(
            "GET",
            "/api/ocr/v1/usage",
            Auth::Key(&test_key),
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(
        usage.body["available"]["api"], 1000,
        "test keys charge nothing"
    );
    assert!(env.storage.keys().is_empty(), "test uploads are not stored");

    let (_, live) = env.key("live").await;
    let waited = env
        .call(
            "POST",
            "/api/ocr/v1/detect",
            Auth::Key(&live),
            Some(&unique("d")),
            Payload::Upload {
                options: json!({}),
                name: "a.pdf",
                bytes: PDF,
            },
        )
        .await;
    assert_eq!(
        waited.status,
        StatusCode::ACCEPTED,
        "no worker: the sync wait ends in 202 with the job: {}",
        waited.body
    );
    assert_eq!(waited.body["status"], "queued");
    let job = waited.body["id"].as_str().unwrap();
    let payload: Value =
        sqlx::query_scalar(r#"SELECT payload FROM "OcrPageTask" WHERE "jobId" = $1"#)
            .bind(job)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(payload, json!({ "maxPages": 15, "sync": true }));
    let immediate = env
        .call(
            "POST",
            "/api/ocr/v1/detect?wait=false",
            Auth::Key(&live),
            Some(&unique("d")),
            Payload::Upload {
                options: json!({}),
                name: "b.pdf",
                bytes: PDF,
            },
        )
        .await;
    assert_eq!(immediate.status, StatusCode::ACCEPTED);
}

#[tokio::test]
async fn deleting_a_job_cancels_it_releases_its_pages_and_expires_its_results() {
    let Some(env) = env(true).await else { return };
    let Some(other) = common::env(true).await else {
        return;
    };
    let (_, key) = env.key("live").await;
    let created = env
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Key(&key),
            Some(&unique("job")),
            Payload::Upload {
                options: json!({}),
                name: "a.pdf",
                bytes: PDF,
            },
        )
        .await;
    let job = created.body["id"].as_str().unwrap().to_owned();
    let at = now();
    lifecycle::admit_pages(
        &env.pool,
        &job,
        5,
        2000,
        at + chrono::Duration::hours(6),
        at,
    )
    .await
    .unwrap();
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

    // Another person cannot see or delete it, and cannot tell that it exists.
    let (_, other_key) = other.key("live").await;
    for (method, path) in [
        ("GET", format!("/api/ocr/v1/jobs/{job}")),
        ("DELETE", format!("/api/ocr/v1/jobs/{job}")),
    ] {
        let reply = other
            .call(
                method,
                &path,
                Auth::Key(&other_key),
                Some(&unique("x")),
                Payload::Empty,
            )
            .await;
        assert_eq!(
            (reply.status, reply.body["error"]["code"].as_str()),
            (StatusCode::NOT_FOUND, Some("job_not_found"))
        );
    }

    let missing = env
        .call(
            "DELETE",
            &format!("/api/ocr/v1/jobs/{job}"),
            Auth::Key(&key),
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(missing.status, StatusCode::BAD_REQUEST);
    let deleted = env
        .call(
            "DELETE",
            &format!("/api/ocr/v1/jobs/{job}"),
            Auth::Key(&key),
            Some(&unique("x")),
            Payload::Empty,
        )
        .await;
    assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.body);
    assert_eq!(
        (
            deleted.body["status"].as_str(),
            deleted.body["deleted"].as_bool()
        ),
        (Some("canceled"), Some(true))
    );
    let bucket = ledger::buckets(&env.pool, &env.user)
        .await
        .unwrap()
        .into_iter()
        .find(|b| b.view.source == Source::FreeApi)
        .unwrap()
        .view;
    assert_eq!(
        (bucket.used, bucket.reserved),
        (1, 0),
        "done pages stay charged; the rest are released"
    );
    assert!(env.storage.keys().is_empty(), "the upload is gone");
    let late = lifecycle::page_done(
        &env.pool,
        &job,
        2,
        PageEnd::Succeeded,
        &PageResult::default(),
        now(),
    )
    .await
    .unwrap();
    assert_eq!(
        late,
        Settled::JobClosed,
        "a page that finishes after the cancel is never charged"
    );
    let gone = env
        .call(
            "GET",
            &format!("/api/ocr/v1/jobs/{job}/result"),
            Auth::Key(&key),
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(
        (gone.status, gone.body["error"]["code"].as_str()),
        (StatusCode::GONE, Some("result_expired"))
    );
    let tasks: Vec<String> = sqlx::query_scalar(
        r#"SELECT DISTINCT status FROM "OcrPageTask" WHERE "jobId" = $1 AND stage = 'page'"#,
    )
    .bind(&job)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(tasks, ["canceled"]);
    assert_eq!(
        ledger::reconcile(&env.pool, &env.user).await.unwrap(),
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn retention_deletes_only_under_ocr_and_keeps_the_ledger() {
    let Some(env) = env(true).await else { return };
    let (_, key) = env.key("live").await;
    let created = env
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Key(&key),
            Some(&unique("job")),
            Payload::Upload {
                options: json!({}),
                name: "a.pdf",
                bytes: PDF,
            },
        )
        .await;
    let job = created.body["id"].as_str().unwrap().to_owned();
    let at = now();
    lifecycle::admit_pages(
        &env.pool,
        &job,
        1,
        2000,
        at + chrono::Duration::hours(6),
        at,
    )
    .await
    .unwrap();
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
    let document_key = store::document_key(&env.user, &job).unwrap();
    env.storage.put(&document_key, b"{}");
    // The page is settled: the job's finalize task is queued once.
    assert_eq!(
        queue::enqueue_finalize(&env.pool, Some(&job), at, 10)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        queue::enqueue_finalize(&env.pool, Some(&job), at, 10)
            .await
            .unwrap(),
        0,
        "one finalize task per job"
    );
    lifecycle::finish(&env.pool, &job, Some(&document_key), at)
        .await
        .unwrap();
    let stage_key = store::stage_key(&env.user, &job, 1, "intake", &"ab".repeat(32)).unwrap();
    env.storage.put(&stage_key, b"page image");
    env.storage.put("documents/keep/me.pdf", b"not OCR");
    env.storage.put(
        &format!("ocr/{}/other-job/result/document.json", env.user),
        b"another job",
    );
    let entries_before: i64 =
        sqlx::query_scalar(r#"SELECT COUNT(*) FROM "OcrLedgerEntry" WHERE "userId" = $1"#)
            .bind(&env.user)
            .fetch_one(&env.pool)
            .await
            .unwrap();

    // Not yet due: nothing happens.
    let input_key = format!("ocr/{}/{job}/input/a.pdf", env.user);
    let report = sweepers::retention(&env.state, now()).await.unwrap();
    assert!(env.storage.keys().contains(&document_key), "{report:?}");
    assert!(env.storage.keys().contains(&input_key));
    // The sweeper is global, so only this job is aged (other tests run beside it).
    let age = |column: &'static str| {
        let (pool, job) = (env.pool.clone(), job.clone());
        async move {
            sqlx::query(&format!(
                r#"UPDATE "OcrJob" SET "{column}" = now() - interval '1 minute' WHERE id = $1"#
            ))
            .bind(&job)
            .execute(&pool)
            .await
            .unwrap();
        }
    };
    // Inputs go after 24 hours; the result stays until its own retention.
    age("inputExpiresAt").await;
    sweepers::retention(&env.state, now()).await.unwrap();
    let keys = env.storage.keys();
    assert!(
        !keys.contains(&input_key) && !keys.contains(&stage_key) && keys.contains(&document_key),
        "{keys:?}"
    );
    age("retentionExpiresAt").await;
    sweepers::retention(&env.state, now()).await.unwrap();
    let keys = env.storage.keys();
    assert!(
        keys.contains(&"documents/keep/me.pdf".to_owned()),
        "nothing outside ocr/ is touched"
    );
    assert!(
        keys.contains(&format!("ocr/{}/other-job/result/document.json", env.user)),
        "only the expired job's prefix"
    );
    assert!(!keys.iter().any(|k| k.contains(&job)), "{keys:?}");
    let entries_after: i64 =
        sqlx::query_scalar(r#"SELECT COUNT(*) FROM "OcrLedgerEntry" WHERE "userId" = $1"#)
            .bind(&env.user)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(entries_before, entries_after, "the ledger is permanent");
    let gone = env
        .call(
            "GET",
            &format!("/api/ocr/v1/jobs/{job}/result"),
            Auth::Key(&key),
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(gone.status, StatusCode::GONE);
    assert!(
        store::delete_prefix(env.storage.as_ref(), "documents/")
            .await
            .is_err(),
        "deletion refuses any prefix outside ocr/"
    );
    assert!(
        store::delete_prefix(env.storage.as_ref(), "ocr/")
            .await
            .is_err(),
        "and the whole OCR root"
    );
}

/// Stores page `page_no`'s intake checkpoint the way the worker does
/// (`ocr_core::PageUnit` under `stages/`, indexed by `OcrStageCheckpoint`),
/// with `image` as its reference image: in the binary layout
/// (`store::encode_intake_unit`, the image as its own bytes), or with
/// `json_layout` as the whole unit in JSON, as checkpoints written before it
/// are (still read for their 24 hours).
async fn store_intake(
    env: &common::Env,
    job: &str,
    page_no: u32,
    image: Option<ocr_core::PageImage>,
    json_layout: bool,
) {
    let unit = ocr_core::PageUnit {
        page_no,
        source: ocr_core::SourceRef {
            file_name: "scan.pdf".into(),
            path_in_archive: None,
            file_index: 0,
            page_in_file: page_no,
        },
        cells: image.is_none().then(|| vec![vec!["a".to_owned()]]),
        image,
        native_words: None,
        image_sha256: None,
        text_sha256: None,
    };
    let bytes = if json_layout {
        serde_json::to_vec(&unit).unwrap()
    } else {
        store::encode_intake_unit(unit).unwrap()
    };
    let hash = format!("{:064x}", page_no);
    let key = store::stage_key(&env.user, job, page_no, store::INTAKE_STAGE, &hash).unwrap();
    env.storage.put(&key, &bytes);
    sqlx::query(
        r#"INSERT INTO "OcrStageCheckpoint" (id, "jobId", "userId", "pageNo", stage, "inputHash", "outputKey", "outputSha256", "createdAt")
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, now())"#,
    )
    .bind(unique("ocrstage_"))
    .bind(job)
    .bind(&env.user)
    .bind(page_no as i32)
    .bind(store::INTAKE_STAGE)
    .bind(&hash)
    .bind(&key)
    .bind(ocr_core::sha256_hex(&bytes))
    .execute(&env.pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn page_images_are_served_to_their_owner_with_their_type_until_the_inputs_are_deleted() {
    let Some(env) = env(true).await else { return };
    let Some(other) = common::env(true).await else {
        return;
    };
    let (_, key) = env.key("live").await;
    let created = env
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Key(&key),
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
    let image = |page: u32| format!("/api/ocr/v1/jobs/{job}/pages/{page}/image");
    let get = |path: String, auth: Auth<'static>| {
        let env = &env;
        async move { env.call("GET", &path, auth, None, Payload::Empty).await }
    };

    // Intake has not stored the page yet: not ready (the job is still running).
    let waiting = get(image(1), Auth::Session).await;
    assert_eq!(waiting.status, StatusCode::CONFLICT, "{}", waiting.body);
    assert_eq!(waiting.body["error"]["code"], "result_not_ready");

    let at = now();
    lifecycle::admit_pages(
        &env.pool,
        &job,
        3,
        2000,
        at + chrono::Duration::hours(6),
        at,
    )
    .await
    .unwrap();
    let png = b"\x89PNG\r\n\x1a\nnot-really-a-png".to_vec();
    let jpeg = b"\xff\xd8\xff\xe0jpeg-bytes".to_vec();
    let picture = |media_type: &str, bytes: &[u8]| ocr_core::PageImage {
        media_type: media_type.into(),
        bytes: bytes.to_vec(),
        width: 850,
        height: 1100,
        dpi: Some(100.0),
        pdf_points: None,
    };
    store_intake(&env, &job, 1, Some(picture("image/png", &png)), false).await;
    // A checkpoint stored before the binary layout reads the same.
    store_intake(&env, &job, 2, Some(picture("image/jpeg", &jpeg)), true).await;
    // A spreadsheet page has cells and no image.
    store_intake(&env, &job, 3, None, false).await;
    for page in 1..=3 {
        lifecycle::page_done(
            &env.pool,
            &job,
            page,
            PageEnd::Succeeded,
            &PageResult::default(),
            at,
        )
        .await
        .unwrap();
    }
    let document_key = store::document_key(&env.user, &job).unwrap();
    env.storage.put(&document_key, b"{}");
    lifecycle::finish(&env.pool, &job, Some(&document_key), at)
        .await
        .unwrap();

    // The owner, signed in: the stored bytes, with their own content type,
    // cached privately for at most an hour (one hour of retention remains), never sniffed.
    for (page, bytes, media_type) in [(1, &png, "image/png"), (2, &jpeg, "image/jpeg")] {
        let reply = get(image(page), Auth::Session).await;
        assert_eq!(reply.status, StatusCode::OK, "page {page}: {}", reply.body);
        assert_eq!(reply.raw.as_ref(), bytes.as_slice());
        assert_eq!(reply.headers["content-type"], media_type);
        let cache = reply.headers["cache-control"].to_str().unwrap().to_owned();
        let age: u64 = cache.strip_prefix("private, max-age=").expect(&cache).parse().unwrap();
        assert!((3590..=3600).contains(&age), "{cache}");
        assert_eq!(reply.headers["x-content-type-options"], "nosniff");
    }
    // A key with jobs:read reads it too; a key without it is refused.
    let reply = env
        .call("GET", &image(1), Auth::Key(&key), None, Payload::Empty)
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let narrow = env
        .call(
            "POST",
            "/api/ocr/v1/keys",
            Auth::Session,
            Some(&unique("k")),
            Payload::Json(
                json!({ "name": "write only", "mode": "live", "scopes": ["jobs:write"] }),
            ),
        )
        .await;
    assert_eq!(narrow.status, StatusCode::CREATED, "{}", narrow.body);
    let narrow = narrow.body["key"].as_str().unwrap().to_owned();
    let refused = env
        .call("GET", &image(1), Auth::Key(&narrow), None, Payload::Empty)
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(refused.body["error"]["code"], "forbidden");

    // Another person's job is not found, never forbidden, and gives nothing away.
    let foreign = other
        .call("GET", &image(1), Auth::Session, None, Payload::Empty)
        .await;
    assert_eq!(foreign.status, StatusCode::NOT_FOUND, "{}", foreign.body);
    assert_eq!(foreign.body["error"]["code"], "job_not_found");
    assert!(
        !foreign.raw.windows(4).any(|w| w == b"PNG\r"),
        "no image bytes"
    );

    // A page with no image, a page the job does not have, and a bad page number.
    let cells = get(image(3), Auth::Session).await;
    assert_eq!(cells.status, StatusCode::NOT_FOUND, "{}", cells.body);
    assert_eq!(cells.body["error"]["code"], "not_found");
    assert_eq!(cells.headers["cache-control"], "no-store");
    let beyond = get(image(4), Auth::Session).await;
    assert_eq!(beyond.status, StatusCode::NOT_FOUND, "{}", beyond.body);
    assert_eq!(beyond.body["error"]["code"], "not_found");
    let zero = get(
        format!("/api/ocr/v1/jobs/{job}/pages/0/image"),
        Auth::Session,
    )
    .await;
    assert_eq!(zero.status, StatusCode::BAD_REQUEST, "{}", zero.body);
    assert_eq!(zero.body["error"]["param"], "page");

    // Two minutes before the 24-hour deletion: cached for two minutes at most.
    sqlx::query(
        r#"UPDATE "OcrJob" SET "inputExpiresAt" = now() + interval '2 minutes' WHERE id = $1"#,
    )
    .bind(&job)
    .execute(&env.pool)
    .await
    .unwrap();
    let late = get(image(1), Auth::Session).await;
    assert_eq!(late.status, StatusCode::OK);
    let max_age: i64 = late.headers["cache-control"]
        .to_str()
        .unwrap()
        .strip_prefix("private, max-age=")
        .unwrap()
        .parse()
        .unwrap();
    assert!((60..=120).contains(&max_age), "{max_age}");

    // Past the deletion time the image is gone, even before the sweeper has run;
    // after it ran too. The result itself is kept to its own retention.
    sqlx::query(
        r#"UPDATE "OcrJob" SET "inputExpiresAt" = now() - interval '1 minute' WHERE id = $1"#,
    )
    .bind(&job)
    .execute(&env.pool)
    .await
    .unwrap();
    for sweep in [false, true] {
        if sweep {
            sweepers::retention(&env.state, now()).await.unwrap();
            assert!(
                !env.storage.keys().iter().any(|k| k.contains("/stages/")),
                "the sweeper deleted the images"
            );
        }
        let gone = get(image(1), Auth::Session).await;
        assert_eq!(gone.status, StatusCode::GONE, "{}", gone.body);
        assert_eq!(gone.body["error"]["code"], "result_expired");
        assert_eq!(
            gone.body["error"]["message"],
            wf_ocr::page_image::EXPIRED_MESSAGE
        );
        assert_eq!(gone.headers["cache-control"], "no-store");
        no_vendor(&gone.body.to_string());
    }
    let kept = get(format!("/api/ocr/v1/jobs/{job}"), Auth::Session).await;
    assert_eq!(kept.status, StatusCode::OK, "{}", kept.body);
    assert_eq!(kept.body["result"]["expired"], false, "{}", kept.body);
}

#[tokio::test]
async fn browser_overflow_is_a_setting_and_a_browser_job_refused_by_it_says_so() {
    // No verified e-mail: no free grant; only top-up pages (both channels).
    let Some(env) = env(false).await else { return };
    let (_, key) = env.key("live").await;
    let grant = format!("{}:topup", env.user);
    let credit = Credit {
        source: Source::Topup,
        channel: BucketChannel::Both,
        source_ref: "t1",
        pages: 5,
        expires_at: None,
        kind: EntryType::Topup,
        key: &grant,
        reason: None,
    };
    ledger::credit(&env.pool, &env.user, &credit, now())
        .await
        .unwrap();
    let settings = |auth, idempotency: Option<String>, body: Option<Value>| {
        settings_call(&env, auth, idempotency, body)
    };
    let upload = || Payload::Upload {
        options: json!({}),
        name: "a.pdf",
        bytes: PDF,
    };

    // On by default.
    let reply = settings(Auth::Session, None, None).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(
        reply.body,
        json!({ "object": "ocr.settings", "overflow": true })
    );
    // An API key can neither read nor change it.
    for reply in [
        settings(Auth::Key(&key), None, None).await,
        settings(
            Auth::Key(&key),
            Some(unique("s")),
            Some(json!({ "overflow": false })),
        )
        .await,
    ] {
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.body);
    }
    // A write needs an Idempotency-Key and only the one field.
    let reply = settings(Auth::Session, None, Some(json!({ "overflow": false }))).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
    let reply = settings(
        Auth::Session,
        Some(unique("s")),
        Some(json!({ "overflow": false, "restricted": false })),
    )
    .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
    assert_eq!(reply.body["error"]["param"], "restricted");

    // Off: a browser job with only top-up pages left (and no free run this
    // month) is refused and says why.
    env.use_up_free_runs().await;
    let reply = settings(
        Auth::Session,
        Some(unique("s")),
        Some(json!({ "overflow": false })),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["overflow"], false);
    assert_eq!(
        settings(Auth::Session, None, None).await.body["overflow"],
        false
    );
    let refused = env
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Session,
            Some(&unique("job")),
            upload(),
        )
        .await;
    assert_eq!(
        refused.status,
        StatusCode::PAYMENT_REQUIRED,
        "{}",
        refused.body
    );
    let error = &refused.body["error"];
    assert_eq!(error["code"], "insufficient_pages");
    assert_eq!(error["pages_available"], 0);
    assert_eq!(error["overflow"], false);
    assert_eq!(error["pages_available_with_overflow"], 5);
    no_vendor(&refused.body.to_string());
    let usage = env
        .call(
            "GET",
            "/api/ocr/v1/usage",
            Auth::Session,
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(usage.body["overflow"], false);
    assert_eq!(usage.body["available"]["browser"], 0);
    assert_eq!(usage.body["available"]["api"], 5);
    // API calls always spend top-up pages.
    let api = env
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Key(&key),
            Some(&unique("job")),
            upload(),
        )
        .await;
    assert_eq!(api.status, StatusCode::ACCEPTED, "{}", api.body);

    // On again: the same browser job is admitted.
    let reply = settings(
        Auth::Session,
        Some(unique("s")),
        Some(json!({ "overflow": true })),
    )
    .await;
    assert_eq!(reply.body["overflow"], true);
    let admitted = env
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Session,
            Some(&unique("job")),
            upload(),
        )
        .await;
    assert_eq!(admitted.status, StatusCode::ACCEPTED, "{}", admitted.body);

    // With overflow on and no page (nor free run) at all, the refusal does
    // not mention it.
    let Some(empty) = common::env(false).await else {
        return;
    };
    empty.use_up_free_runs().await;
    let refused = empty
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Session,
            Some(&unique("job")),
            upload(),
        )
        .await;
    assert_eq!(refused.status, StatusCode::PAYMENT_REQUIRED);
    assert!(
        refused.body["error"].get("overflow").is_none(),
        "{}",
        refused.body
    );
}

/// `GET /settings` (no body) or `PATCH /settings` with `body`.
async fn settings_call(
    env: &common::Env,
    auth: Auth<'_>,
    idempotency: Option<String>,
    body: Option<Value>,
) -> common::Reply {
    match body {
        None => {
            env.call("GET", "/api/ocr/v1/settings", auth, None, Payload::Empty)
                .await
        }
        Some(body) => {
            env.call(
                "PATCH",
                "/api/ocr/v1/settings",
                auth,
                idempotency.as_deref(),
                Payload::Json(body),
            )
            .await
        }
    }
}

/// A v2 developer key of the test user (`wf_v2_<environment>.…`), as the
/// platform API issues it (launch/parity).
async fn developer_key(env: &common::Env, environment: &str, scopes: &[&str]) -> (String, String) {
    use sha2::Digest;
    let tenant = wf_foundation::tenancy::ensure_personal_tenant(&env.pool, &env.user)
        .await
        .unwrap();
    let id = unique("v2key");
    let publishable = format!("wf_pub_{}", unique("p").replace('-', "_"))
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect::<String>()
        + "_0123456789abcdefghij";
    let secret = format!(
        "wf_sec_{}{}",
        id.chars()
            .filter(char::is_ascii_alphanumeric)
            .collect::<String>(),
        "s".repeat(32)
    );
    let hash: String = sha2::Sha256::digest(secret.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    sqlx::query(
        r#"INSERT INTO "UserApiKey" (id, "userId", "organisationId", "workspaceId", name, "publishableKey", "secretKeyHash", "secretKeyPrefix",
             "secretKeyFingerprint", "keyHash", "keyPrefix", scopes, environment, "tokenVersion", "expiresAt")
           VALUES ($1, $2, $3, $4, 'OCR v2 key', $5, $6, 'wf_sec_x', 'fp', $1, 'wf_x', $7, $8, 2, now() + interval '1 day')"#,
    )
    .bind(&id)
    .bind(&env.user)
    .bind(&tenant.organisation_id)
    .bind(&tenant.workspace_id)
    .bind(&publishable)
    .bind(hash)
    .bind(serde_json::to_string(scopes).unwrap())
    .bind(environment)
    .execute(&env.pool)
    .await
    .unwrap();
    (id, format!("wf_v2_{environment}.{publishable}.{secret}"))
}

#[tokio::test]
async fn developer_api_keys_run_ocr_with_their_scopes_and_environment() {
    let Some(env) = env(true).await else { return };
    let (_, test_key) = developer_key(
        &env,
        "test",
        &["documents.process", "documents.read", "usage.read"],
    )
    .await;
    let reply = env
        .call(
            "POST",
            "/api/ocr/v1/detect",
            Auth::Key(&test_key),
            Some(&unique("d")),
            Payload::Upload {
                options: json!({ "outputs": ["json", "txt"] }),
                name: "a.png",
                bytes: b"\x89PNG\r\n\x1a\nxxxx",
            },
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(
        reply.body["job"]["test"], true,
        "a test-environment key is a test-mode caller"
    );
    assert_eq!(reply.body["job"]["pages"]["charged"], 0);

    // documents.process is what jobs:write needs.
    let (_, read_only) = developer_key(&env, "live", &["documents.read"]).await;
    let refused = env
        .call(
            "POST",
            "/api/ocr/v1/detect",
            Auth::Key(&read_only),
            Some(&unique("d")),
            Payload::Upload {
                options: json!({}),
                name: "a.pdf",
                bytes: PDF,
            },
        )
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert!(
        refused.body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("jobs:write")
    );

    // A live key queues a charged job on the holder's API pages.
    let (live_id, live) =
        developer_key(&env, "live", &["documents.process", "documents.read"]).await;
    let unpaid = env
        .call(
            "POST",
            "/api/ocr/v1/detect?wait=false",
            Auth::Key(&live),
            Some(&unique("d")),
            Payload::Upload {
                options: json!({}),
                name: "b.pdf",
                bytes: PDF,
            },
        )
        .await;
    assert_eq!(
        unpaid.status,
        StatusCode::PAYMENT_REQUIRED,
        "a live key spends the holder's API pages: {}",
        unpaid.body
    );
    // A signed-in visit grants the free pages, which the key then spends.
    env.call(
        "GET",
        "/api/ocr/v1/usage",
        Auth::Session,
        None,
        Payload::Empty,
    )
    .await;
    let queued = env
        .call(
            "POST",
            "/api/ocr/v1/detect?wait=false",
            Auth::Key(&live),
            Some(&unique("d")),
            Payload::Upload {
                options: json!({}),
                name: "b.pdf",
                bytes: PDF,
            },
        )
        .await;
    assert_eq!(queued.status, StatusCode::ACCEPTED, "{}", queued.body);
    let key_id: Option<String> =
        sqlx::query_scalar(r#"SELECT "apiKeyId" FROM "OcrJob" WHERE id = $1"#)
            .bind(queued.body["id"].as_str().unwrap())
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(key_id.as_deref(), Some(format!("v2:{live_id}").as_str()));

    // A revoked key is refused at once.
    sqlx::query(r#"UPDATE "UserApiKey" SET "revokedAt" = now() WHERE id = $1"#)
        .bind(&live_id)
        .execute(&env.pool)
        .await
        .unwrap();
    let revoked = env
        .call(
            "GET",
            "/api/ocr/v1/usage",
            Auth::Key(&live),
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(revoked.status, StatusCode::UNAUTHORIZED);
    assert_eq!(revoked.body["error"]["code"], "invalid_api_key");
}
