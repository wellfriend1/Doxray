//! The monthly browser allowance against PostgreSQL (architecture §3.8,
//! `wf_ocr::allowance`): 100 free browser runs per UTC month, each free only
//! up to 15 pages; any other run is charged in full from the page balance;
//! API keys never use the allowance; a failed or canceled free run is
//! returned once; browser uploads are capped at 50 MB without a developer
//! plan.
//!
//! Skipped without `WF_CORE_TEST_DATABASE_URL`.

mod common;

use axum::http::StatusCode;
use chrono::{Duration, NaiveDate};
use common::{Auth, Env, Payload, env, env_with, unique};
use serde_json::json;
use wf_foundation::time::now;
use wf_ocr::allowance::{self, MonthlyAllowance};
use wf_ocr::ledger::Source;
use wf_ocr::ledger::db as ledger;
use wf_ocr::lifecycle::{self, Admitted, JobStatus, PageEnd, PageResult};

const PDF: &[u8] = b"%PDF-1.7\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n";

/// A job created through `POST /jobs` (a session is the browser channel).
async fn submit(env: &Env, auth: Auth<'_>) -> String {
    let created = env
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            auth,
            Some(&unique("job")),
            Payload::Upload {
                options: json!({}),
                name: "scan.pdf",
                bytes: PDF,
            },
        )
        .await;
    assert_eq!(created.status, StatusCode::ACCEPTED, "{}", created.body);
    created.body["id"].as_str().unwrap().to_owned()
}

/// Intake counted `pages` pages.
async fn admit(env: &Env, job: &str, pages: i64) -> Admitted {
    let at = now();
    lifecycle::admit_pages(&env.pool, job, pages, 2_000, at + Duration::hours(6), at)
        .await
        .unwrap()
}

async fn allowance(env: &Env) -> MonthlyAllowance {
    allowance::monthly_allowance(&env.pool, &env.user)
        .await
        .unwrap()
}

/// (used, reserved) of a bucket of the person's.
async fn bucket(env: &Env, source: Source) -> (i64, i64) {
    let view = ledger::buckets(&env.pool, &env.user)
        .await
        .unwrap()
        .into_iter()
        .find(|b| b.view.source == source)
        .unwrap()
        .view;
    (view.used, view.reserved)
}

async fn reserved_pages(env: &Env, job: &str) -> Option<i64> {
    ledger::reservation_for_job(&env.pool, job)
        .await
        .unwrap()
        .map(|reservation| reservation.pages)
}

async fn settle_all(env: &Env, job: &str, pages: i64) {
    for page in 1..=pages {
        lifecycle::page_done(
            &env.pool,
            job,
            page,
            PageEnd::Succeeded,
            &PageResult::default(),
            now(),
        )
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn a_browser_run_of_up_to_15_pages_is_free_and_charges_no_page() {
    let Some(env) = env(true).await else { return };
    let job = submit(&env, Auth::Session).await;
    assert!(matches!(
        admit(&env, &job, 15).await,
        Admitted::Ready {
            pages: 15,
            reservation_id: None
        }
    ));
    assert_eq!(reserved_pages(&env, &job).await, None, "no page is held");
    settle_all(&env, &job, 15).await;
    assert_eq!(
        lifecycle::finish(&env.pool, &job, None, now())
            .await
            .unwrap(),
        JobStatus::Completed
    );
    assert_eq!(
        bucket(&env, Source::FreeBrowser).await,
        (0, 0),
        "the one-time grant is untouched"
    );
    let row = lifecycle::load_job(&env.pool, &env.user, &job)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((row.pages_charged, row.pages_free), (0, 15));

    let usage = env
        .call(
            "GET",
            "/api/ocr/v1/usage",
            Auth::Session,
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(usage.status, StatusCode::OK, "{}", usage.body);
    let month = allowance(&env).await.month;
    assert_eq!(
        usage.body["monthlyAllowance"],
        json!({ "month": month, "freeRuns": 100, "used": 1, "remaining": 99, "freePageLimit": 15 })
    );
    assert_eq!(usage.body["upload"]["maxBytes"], wf_ocr::allowance::browser_max_upload_bytes());
    assert_eq!(usage.body["available"]["browser"], 2_000);
}

#[tokio::test]
async fn a_browser_run_of_16_pages_is_charged_in_full() {
    let Some(env) = env(true).await else { return };
    let job = submit(&env, Auth::Session).await;
    assert!(matches!(
        admit(&env, &job, 16).await,
        Admitted::Ready {
            pages: 16,
            reservation_id: Some(_)
        }
    ));
    assert_eq!(
        reserved_pages(&env, &job).await,
        Some(16),
        "every page, not 16 - 15"
    );
    assert_eq!(bucket(&env, Source::FreeBrowser).await, (0, 16));
    settle_all(&env, &job, 16).await;
    assert_eq!(bucket(&env, Source::FreeBrowser).await, (16, 0));
    let row = lifecycle::load_job(&env.pool, &env.user, &job)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((row.pages_charged, row.pages_free), (16, 0));
    assert_eq!(
        allowance(&env).await.used,
        0,
        "a charged run takes no free run"
    );
}

#[tokio::test]
async fn the_101st_run_of_the_month_is_charged() {
    let Some(env) = env(true).await else { return };
    env.take_free_runs(99).await;
    let hundredth = submit(&env, Auth::Session).await;
    let next = submit(&env, Auth::Session).await;
    assert!(matches!(
        admit(&env, &hundredth, 1).await,
        Admitted::Ready {
            reservation_id: None,
            ..
        }
    ));
    assert_eq!(allowance(&env).await.remaining, 0);
    assert!(matches!(
        admit(&env, &next, 1).await,
        Admitted::Ready {
            reservation_id: Some(_),
            ..
        }
    ));
    assert_eq!(reserved_pages(&env, &next).await, Some(1));
    assert_eq!(bucket(&env, Source::FreeBrowser).await, (0, 1));
    assert_eq!(allowance(&env).await.used, 100);
}

#[tokio::test]
async fn an_insufficient_balance_is_refused_before_any_engine_work() {
    // No verified e-mail: no one-time grant, so no page at all.
    let Some(env) = env(false).await else { return };
    // A free run is left, so the job is admitted; intake counts 16 pages,
    // which the allowance does not cover and the balance cannot pay.
    let job = submit(&env, Auth::Session).await;
    assert_eq!(
        admit(&env, &job, 16).await,
        Admitted::Refused("insufficient_pages".into())
    );
    let row = lifecycle::load_job(&env.pool, &env.user, &job)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (row.status, row.error_code.as_deref()),
        (JobStatus::Failed, Some("insufficient_pages"))
    );
    let (pages, tasks): (i64, i64) = sqlx::query_as(
        r#"SELECT (SELECT COUNT(*) FROM "OcrPage" WHERE "jobId" = $1),
                  (SELECT COUNT(*) FROM "OcrPageTask" WHERE "jobId" = $1 AND stage = 'page')"#,
    )
    .bind(&job)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!((pages, tasks), (0, 0), "no page is queued for the engine");
    assert_eq!(reserved_pages(&env, &job).await, None);
    assert_eq!(
        allowance(&env).await.used,
        0,
        "the refused run takes no free run"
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
    assert_eq!(reply.body["error"]["code"], "insufficient_pages");

    // With the month's free runs used up, admission refuses at once.
    env.use_up_free_runs().await;
    let refused = env
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Session,
            Some(&unique("job")),
            Payload::Upload {
                options: json!({}),
                name: "scan.pdf",
                bytes: PDF,
            },
        )
        .await;
    assert_eq!(
        refused.status,
        StatusCode::PAYMENT_REQUIRED,
        "{}",
        refused.body
    );
    assert_eq!(refused.body["error"]["code"], "insufficient_pages");
    assert_eq!(refused.body["error"]["pages_available"], 0);
}

#[tokio::test]
async fn concurrent_runs_cannot_both_take_the_last_free_runs() {
    let Some(env) = env(true).await else { return };
    env.take_free_runs(95).await;
    let mut jobs = Vec::new();
    for _ in 0..8 {
        jobs.push(submit(&env, Auth::Session).await);
    }
    let admitted = futures_util::future::join_all(jobs.iter().map(|job| admit(&env, job, 1))).await;
    let free = admitted
        .iter()
        .filter(|a| {
            matches!(
                a,
                Admitted::Ready {
                    reservation_id: None,
                    ..
                }
            )
        })
        .count();
    let charged = admitted
        .iter()
        .filter(|a| {
            matches!(
                a,
                Admitted::Ready {
                    reservation_id: Some(_),
                    ..
                }
            )
        })
        .count();
    assert_eq!((free, charged), (5, 3), "{admitted:?}");
    let state = allowance(&env).await;
    assert_eq!((state.used, state.remaining), (100, 0));
    assert_eq!(bucket(&env, Source::FreeBrowser).await, (0, 3));
}

#[tokio::test]
async fn a_failed_or_canceled_free_run_is_returned_once() {
    let Some(env) = env(true).await else { return };
    let failed = submit(&env, Auth::Session).await;
    admit(&env, &failed, 3).await;
    assert_eq!(allowance(&env).await.used, 1);
    lifecycle::fail(&env.pool, &failed, "engine_timeout", now())
        .await
        .unwrap();
    assert_eq!(allowance(&env).await.used, 0, "the failed run came back");
    // Failing again, or returning it directly, gives nothing back twice.
    lifecycle::fail(&env.pool, &failed, "engine_timeout", now())
        .await
        .unwrap();
    let mut conn = env.pool.acquire().await.unwrap();
    assert!(
        !allowance::return_tx(&mut conn, &failed, now())
            .await
            .unwrap()
    );
    drop(conn);
    let returned: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM "OcrMonthlyFreeRun" WHERE "jobId" = $1 AND "returnedAt" IS NOT NULL"#,
    )
    .bind(&failed)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(returned, 1);
    assert_eq!(allowance(&env).await.used, 0);

    // Canceled through the API: returned too.
    let canceled = submit(&env, Auth::Session).await;
    admit(&env, &canceled, 2).await;
    assert_eq!(allowance(&env).await.used, 1);
    let reply = env
        .call(
            "POST",
            &format!("/api/ocr/v1/jobs/{canceled}/cancel"),
            Auth::Session,
            Some(&unique("c")),
            Payload::Empty,
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(allowance(&env).await.used, 0);

    // QF-4607 (WF-47): canceled after a page was done, the run keeps its
    // free run (the done pages are still delivered).
    let partial = submit(&env, Auth::Session).await;
    admit(&env, &partial, 2).await;
    settle_all(&env, &partial, 1).await;
    assert_eq!(allowance(&env).await.used, 1);
    let reply = env
        .call(
            "POST",
            &format!("/api/ocr/v1/jobs/{partial}/cancel"),
            Auth::Session,
            Some(&unique("c")),
            Payload::Empty,
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(allowance(&env).await.used, 1, "a canceled run with a done page keeps its free run");
    lifecycle::fail(&env.pool, &partial, "engine_timeout", now()).await.unwrap();
    assert_eq!(allowance(&env).await.used, 1);

    // A completed run keeps its free run.
    let kept = submit(&env, Auth::Session).await;
    admit(&env, &kept, 1).await;
    settle_all(&env, &kept, 1).await;
    lifecycle::finish(&env.pool, &kept, None, now())
        .await
        .unwrap();
    assert_eq!(allowance(&env).await.used, 2, "the partial run and the completed run");
    assert_eq!(bucket(&env, Source::FreeBrowser).await, (0, 0));
}

#[tokio::test]
async fn free_runs_count_again_from_the_first_of_each_utc_month() {
    let Some(env) = env(true).await else { return };
    let at = |d: NaiveDate, h, m| d.and_hms_opt(h, m, 0).unwrap();
    let october = NaiveDate::from_ymd_opt(2026, 10, 31).unwrap();
    env.clock.set(&env.pool, at(october, 23, 58)).await;
    env.use_up_free_runs().await;
    let state = allowance(&env).await;
    assert_eq!((state.month.as_str(), state.remaining), ("2026-10", 0));
    let late = submit(&env, Auth::Session).await;
    assert!(matches!(
        admit(&env, &late, 1).await,
        Admitted::Ready {
            reservation_id: Some(_),
            ..
        }
    ));

    env.clock
        .set(
            &env.pool,
            at(NaiveDate::from_ymd_opt(2026, 11, 1).unwrap(), 0, 1),
        )
        .await;
    let state = allowance(&env).await;
    assert_eq!(
        (state.month.as_str(), state.used, state.remaining),
        ("2026-11", 0, 100)
    );
    let early = submit(&env, Auth::Session).await;
    assert!(matches!(
        admit(&env, &early, 1).await,
        Admitted::Ready {
            reservation_id: None,
            ..
        }
    ));
    assert_eq!(allowance(&env).await.used, 1);
}

#[tokio::test]
async fn api_key_runs_never_use_the_allowance() {
    let Some(env) = env(true).await else { return };
    let (_, key) = env.key("live").await;
    let job = submit(&env, Auth::Key(&key)).await;
    assert!(matches!(
        admit(&env, &job, 1).await,
        Admitted::Ready {
            reservation_id: Some(_),
            ..
        }
    ));
    assert_eq!(bucket(&env, Source::FreeApi).await, (0, 1));
    assert_eq!(allowance(&env).await.used, 0);
    let usage = env
        .call(
            "GET",
            "/api/ocr/v1/usage",
            Auth::Key(&key),
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(usage.body["monthlyAllowance"]["used"], 0);

    // No API pages at all: a key is refused at once even with free browser runs left.
    let Some(bare) = common::env(false).await else {
        return;
    };
    let (_, bare_key) = bare.key("live").await;
    let refused = bare
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Key(&bare_key),
            Some(&unique("job")),
            Payload::Upload {
                options: json!({}),
                name: "scan.pdf",
                bytes: PDF,
            },
        )
        .await;
    assert_eq!(
        refused.status,
        StatusCode::PAYMENT_REQUIRED,
        "{}",
        refused.body
    );
    assert_eq!(allowance(&bare).await.remaining, 100);
}

#[tokio::test]
async fn browser_uploads_are_capped_at_the_free_plan_file_limit_unless_on_a_developer_plan() {
    // An API cap above the FREE plan's per-file limit (QF-5913), so the browser cap is what refuses.
    let plan_cap = wf_ocr::allowance::browser_max_upload_bytes();
    let mut config = common::config();
    config.limits.max_upload_bytes = plan_cap + 2 * 1024 * 1024;
    let Some(env) = env_with(true, config).await else {
        return;
    };
    let mut big = PDF.to_vec();
    big.resize(plan_cap + 1, b' ');
    let upload = |bytes| Payload::Upload {
        options: json!({}),
        name: "big.pdf",
        bytes,
    };

    let refused = env
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Session,
            Some(&unique("job")),
            upload(&big),
        )
        .await;
    assert_eq!(
        refused.status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "{}",
        refused.body
    );
    assert_eq!(refused.body["error"]["code"], "file_too_large");
    assert_eq!(refused.body["error"]["max_bytes"], plan_cap);
    // API keys keep the API's cap.
    let (_, key) = env.key("live").await;
    let by_key = env
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Key(&key),
            Some(&unique("job")),
            upload(&big),
        )
        .await;
    assert_eq!(by_key.status, StatusCode::ACCEPTED, "{}", by_key.body);

    // A developer plan keeps the API's cap in the browser too.
    sqlx::query(r#"UPDATE "User" SET "developerPlan" = 'D1' WHERE id = $1"#)
        .bind(&env.user)
        .execute(&env.pool)
        .await
        .unwrap();
    let usage = env
        .call(
            "GET",
            "/api/ocr/v1/usage",
            Auth::Session,
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(usage.body["upload"]["maxBytes"], plan_cap + 2 * 1024 * 1024);
    let accepted = env
        .call(
            "POST",
            "/api/ocr/v1/jobs",
            Auth::Session,
            Some(&unique("job")),
            upload(&big),
        )
        .await;
    assert_eq!(accepted.status, StatusCode::ACCEPTED, "{}", accepted.body);
}
