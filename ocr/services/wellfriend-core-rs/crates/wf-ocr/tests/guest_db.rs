//! OCR for guests against PostgreSQL (architecture §3.9): a visitor who is
//! not signed in (the Studio guest of `wf_foundation::studio_guest`) may
//! create a job, read its own job and result, cancel it and read its usage;
//! a guest job is free when the guest and its network each have one of the
//! month's 100 free runs left and it has at most 15 pages, decided at
//! intake, and otherwise fails with `sign_up_required` before any engine
//! work. Every other route stays sign-in only, and keys never touch the
//! guest allowance.
//!
//! The human check is on (enforce) in this test binary; a guest's pass is
//! remembered on its `StudioGuest` row, as a real pass would be.
//!
//! Skipped without `WF_CORE_TEST_DATABASE_URL`.

mod common;

use axum::http::StatusCode;
use chrono::Duration;
use common::{Auth, Env, Payload, Reply, config, env, env_with, unique};
use serde_json::json;
use wf_foundation::studio_guest::{self, GUEST_OWNER_USER_ID};
use wf_foundation::time::now;
use wf_ocr::allowance;
use wf_ocr::lifecycle::{self, Admitted};

const PDF: &[u8] = b"%PDF-1.7\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n";

/// The human check is enforced in this binary (no token reaches the
/// provider: a guest without a remembered pass and without a token is
/// refused before any call).
fn enforce_human_check() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: set once, before any guest request of this binary reads it.
        unsafe {
            std::env::set_var("WELLFRIEND_TURNSTILE_MODE", "enforce");
            std::env::set_var("WELLFRIEND_TURNSTILE_SITE_KEY", "test-site-key");
            std::env::set_var("WELLFRIEND_TURNSTILE_SECRET_KEY", "test-secret-key");
        }
    });
}

async fn setup() -> Option<Env> {
    enforce_human_check();
    env(true).await
}

/// A client address of its own (a network nobody else in the run uses).
fn address() -> String {
    format!(
        "10.{}.{}.{}",
        rand::random::<u8>(),
        rand::random::<u8>(),
        rand::random::<u8>().max(1)
    )
}

/// A guest: the cookie the first visit set, its id and its network.
struct Guest {
    cookie: String,
    id: String,
    ip: String,
    network: String,
}

fn network_of(env: &Env, ip: &str) -> String {
    studio_guest::Keys::new(&env.state.config.credentials)
        .network_key(ip)
        .unwrap()
}

/// A first visit from `ip`: `GET /usage` answers the guest view and sets the
/// guest cookie.
async fn visit(env: &Env, ip: &str) -> Guest {
    let reply = env
        .call_as("GET", "/api/ocr/v1/usage", ip, &[], Payload::Empty)
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["viewer"], "guest");
    let set = reply.headers["set-cookie"].to_str().unwrap().to_owned();
    assert!(set.contains("HttpOnly") && set.contains("Secure") && set.contains("SameSite=Lax"));
    assert!(set.contains("Path=/api/"));
    let token = set
        .strip_prefix("wf_studio_guest=")
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let id = token.split('.').nth(1).unwrap().to_owned();
    assert!(studio_guest::valid_guest_id(&id));
    Guest {
        cookie: format!("wf_studio_guest={token}"),
        id,
        ip: ip.to_owned(),
        network: network_of(env, ip),
    }
}

/// A guest who passed the human check within the hour.
async fn checked(env: &Env, ip: &str) -> Guest {
    let guest = visit(env, ip).await;
    studio_guest::remember_human_check(&env.pool, &guest.id)
        .await
        .unwrap();
    guest
}

async fn guest_call(
    env: &Env,
    guest: &Guest,
    method: &str,
    path: &str,
    payload: Payload<'_>,
) -> Reply {
    env.call_as(
        method,
        path,
        &guest.ip,
        &[
            ("cookie", guest.cookie.clone()),
            ("origin", "https://wellfriend.dev".into()),
            ("idempotency-key", unique("guest")),
        ],
        payload,
    )
    .await
}

async fn guest_submit(env: &Env, guest: &Guest, options: serde_json::Value) -> Reply {
    guest_call(
        env,
        guest,
        "POST",
        "/api/ocr/v1/jobs",
        Payload::Upload {
            options,
            name: "scan.pdf",
            bytes: PDF,
        },
    )
    .await
}

async fn guest_job(env: &Env, guest: &Guest) -> String {
    let created = guest_submit(env, guest, json!({})).await;
    assert_eq!(created.status, StatusCode::ACCEPTED, "{}", created.body);
    created.body["id"].as_str().unwrap().to_owned()
}

async fn admit(env: &Env, job: &str, pages: i64) -> Admitted {
    let at = now();
    lifecycle::admit_pages(&env.pool, job, pages, 2_000, at + Duration::hours(6), at)
        .await
        .unwrap()
}

/// `(the guest's, its network's)` free runs this month.
async fn used(env: &Env, guest: &Guest) -> (i64, i64) {
    let (_, own, network) = allowance::guest_used(&env.pool, &guest.id, &guest.network)
        .await
        .unwrap();
    (own, network)
}

/// `count` free runs this month for a guest id and a network key.
async fn fill(env: &Env, guest_id: &str, network: &str, count: i64) {
    for _ in 0..count {
        sqlx::query(
            r#"INSERT INTO "OcrGuestFreeRun" (id, "guestId", "networkKey", month, "jobId", pages, "createdAt")
               VALUES ($1, $2, $3, to_char(now(), 'YYYY-MM'), $4, 1, now())"#,
        )
        .bind(unique("ogfr_"))
        .bind(guest_id)
        .bind(network)
        .bind(unique("ocrjob_filled_"))
        .execute(&env.pool)
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn a_guest_job_of_up_to_15_pages_is_free_and_reserves_nothing() {
    let Some(env) = setup().await else { return };
    let guest = checked(&env, &address()).await;
    let usage = guest_call(&env, &guest, "GET", "/api/ocr/v1/usage", Payload::Empty).await;
    assert_eq!(
        usage.body,
        json!({
            "object": "ocr.usage",
            "viewer": "guest",
            "monthlyAllowance": usage.body["monthlyAllowance"].clone(),
            "upload": { "maxBytes": wf_ocr::allowance::browser_max_upload_bytes() },
            "signUpUrl": "/sign-up",
        })
    );
    assert_eq!(usage.body["monthlyAllowance"]["remaining"], 100);
    assert!(
        usage.headers.get("set-cookie").is_none(),
        "a known guest keeps its cookie"
    );
    let job = guest_job(&env, &guest).await;
    let row = lifecycle::load_job(&env.pool, GUEST_OWNER_USER_ID, &job)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.guest_id.as_deref(), Some(guest.id.as_str()));
    assert_eq!(
        row.guest_network_key.as_deref(),
        Some(guest.network.as_str())
    );
    assert_eq!(row.channel.as_str(), "browser");
    // Kept one hour, like every tool file (QF-5950).
    assert_eq!(
        row.retention_expires_at - row.created_at,
        Duration::hours(1)
    );
    assert!(matches!(
        admit(&env, &job, 15).await,
        Admitted::Ready {
            pages: 15,
            reservation_id: None
        }
    ));
    assert_eq!(used(&env, &guest).await, (1, 1));
    let buckets: i64 =
        sqlx::query_scalar(r#"SELECT COUNT(*) FROM "OcrPageBucket" WHERE "userId" = $1"#)
            .bind(GUEST_OWNER_USER_ID)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(buckets, 0, "a guest job never touches a page balance");
    let read = guest_call(
        &env,
        &guest,
        "GET",
        &format!("/api/ocr/v1/jobs/{job}"),
        Payload::Empty,
    )
    .await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert_eq!(read.body["id"], job.as_str());
    let usage = guest_call(&env, &guest, "GET", "/api/ocr/v1/usage", Payload::Empty).await;
    assert_eq!(usage.body["monthlyAllowance"]["used"], 1);
    // A canceled guest job returns its free run.
    let canceled = guest_call(
        &env,
        &guest,
        "POST",
        &format!("/api/ocr/v1/jobs/{job}/cancel"),
        Payload::Empty,
    )
    .await;
    assert_eq!(canceled.status, StatusCode::OK, "{}", canceled.body);
    assert_eq!(used(&env, &guest).await, (0, 0));
}

#[tokio::test]
async fn a_16_page_guest_job_fails_with_sign_up_required_before_any_engine_work() {
    let Some(env) = setup().await else { return };
    let guest = checked(&env, &address()).await;
    let job = guest_job(&env, &guest).await;
    assert_eq!(
        admit(&env, &job, 16).await,
        Admitted::Refused("sign_up_required".into())
    );
    let pages: i64 = sqlx::query_scalar(r#"SELECT COUNT(*) FROM "OcrPage" WHERE "jobId" = $1"#)
        .bind(&job)
        .fetch_one(&env.pool)
        .await
        .unwrap();
    assert_eq!(pages, 0, "no page reaches the engine");
    assert_eq!(used(&env, &guest).await, (0, 0));
    let read = guest_call(
        &env,
        &guest,
        "GET",
        &format!("/api/ocr/v1/jobs/{job}"),
        Payload::Empty,
    )
    .await;
    assert_eq!(read.body["status"], "failed");
    assert_eq!(read.body["error"]["code"], "sign_up_required");
}

#[tokio::test]
async fn the_101st_guest_job_and_a_full_network_are_refused() {
    let Some(env) = setup().await else { return };
    let guest = checked(&env, &address()).await;
    fill(&env, &guest.id, &network_of(&env, &address()), 99).await;
    // The 100th is admitted and runs free.
    let hundredth = guest_job(&env, &guest).await;
    assert!(matches!(
        admit(&env, &hundredth, 1).await,
        Admitted::Ready { .. }
    ));
    assert_eq!(used(&env, &guest).await, (100, 1));
    let refused = guest_submit(&env, &guest, json!({})).await;
    assert_eq!(
        refused.status,
        StatusCode::PAYMENT_REQUIRED,
        "{}",
        refused.body
    );
    assert_eq!(refused.body["error"]["code"], "sign_up_required");
    assert_eq!(refused.body["error"]["reason"], "allowance_used");
    // A job admitted while one was left fails at intake when the month
    // filled up meanwhile (intake decides, under the guest's lock).
    let other = checked(&env, &address()).await;
    let late = guest_job(&env, &other).await;
    fill(&env, &other.id, &network_of(&env, &address()), 100).await;
    assert_eq!(
        admit(&env, &late, 1).await,
        Admitted::Refused("sign_up_required".into())
    );
    // The network cap: a new cookie on a full network is refused, another
    // network is not.
    let ip = address();
    fill(
        &env,
        &studio_guest::new_guest_id(),
        &network_of(&env, &ip),
        100,
    )
    .await;
    let neighbour = checked(&env, &ip).await;
    let refused = guest_submit(&env, &neighbour, json!({})).await;
    assert_eq!(
        refused.status,
        StatusCode::PAYMENT_REQUIRED,
        "{}",
        refused.body
    );
    assert_eq!(refused.body["error"]["reason"], "network_allowance_used");
    let usage = guest_call(&env, &neighbour, "GET", "/api/ocr/v1/usage", Payload::Empty).await;
    assert_eq!(usage.body["monthlyAllowance"]["remaining"], 0);
    let elsewhere = checked(&env, &address()).await;
    guest_job(&env, &elsewhere).await;
}

#[tokio::test]
async fn a_guest_job_needs_a_human_check() {
    let Some(env) = setup().await else { return };
    let guest = visit(&env, &address()).await;
    let refused = guest_submit(&env, &guest, json!({})).await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(refused.body["error"]["code"], "human_check_required");
    // No Origin is refused too while the check is on.
    let bare = env
        .call_as(
            "POST",
            "/api/ocr/v1/jobs",
            &guest.ip,
            &[
                ("cookie", guest.cookie.clone()),
                ("idempotency-key", unique("guest")),
            ],
            Payload::Upload {
                options: json!({}),
                name: "scan.pdf",
                bytes: PDF,
            },
        )
        .await;
    assert_eq!(bare.status, StatusCode::FORBIDDEN);
    let jobs: i64 = sqlx::query_scalar(r#"SELECT COUNT(*) FROM "OcrJob" WHERE "guestId" = $1"#)
        .bind(&guest.id)
        .fetch_one(&env.pool)
        .await
        .unwrap();
    assert_eq!(jobs, 0);
    // A pass within the hour is enough; an older one is not.
    studio_guest::remember_human_check(&env.pool, &guest.id)
        .await
        .unwrap();
    guest_job(&env, &guest).await;
    sqlx::query(r#"UPDATE "StudioGuest" SET "humanCheckedAt" = now() - interval '61 minutes' WHERE id = $1"#)
        .bind(&guest.id)
        .execute(&env.pool)
        .await
        .unwrap();
    let stale = guest_submit(&env, &guest, json!({})).await;
    assert_eq!(stale.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn guests_and_people_see_only_their_own_jobs() {
    let Some(env) = setup().await else { return };
    let owner = checked(&env, &address()).await;
    let stranger = checked(&env, &address()).await;
    let job = guest_job(&env, &owner).await;
    for (method, path) in [
        ("GET", format!("/api/ocr/v1/jobs/{job}")),
        ("GET", format!("/api/ocr/v1/jobs/{job}/result")),
        ("POST", format!("/api/ocr/v1/jobs/{job}/cancel")),
    ] {
        let by_guest = guest_call(&env, &stranger, method, &path, Payload::Empty).await;
        assert_eq!(by_guest.status, StatusCode::NOT_FOUND, "{method} {path}");
        assert_eq!(by_guest.body["error"]["code"], "job_not_found");
        let by_person = env
            .call(
                method,
                &path,
                Auth::Session,
                Some(&unique("p")),
                Payload::Empty,
            )
            .await;
        assert_eq!(by_person.status, StatusCode::NOT_FOUND, "{method} {path}");
    }
    // A session wins over a guest cookie: the job is the person's.
    let mine = env
        .call_as(
            "POST",
            "/api/ocr/v1/jobs",
            &owner.ip,
            &[
                ("cookie", format!("{}; {}", env.cookie, owner.cookie)),
                ("idempotency-key", unique("mine")),
            ],
            Payload::Upload {
                options: json!({}),
                name: "scan.pdf",
                bytes: PDF,
            },
        )
        .await;
    assert_eq!(mine.status, StatusCode::ACCEPTED, "{}", mine.body);
    assert!(mine.headers.get("set-cookie").is_none());
    let mine = mine.body["id"].as_str().unwrap().to_owned();
    let row = lifecycle::load_job(&env.pool, &env.user, &mine)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.guest_id, None);
    let by_guest = guest_call(
        &env,
        &owner,
        "GET",
        &format!("/api/ocr/v1/jobs/{mine}"),
        Payload::Empty,
    )
    .await;
    assert_eq!(by_guest.status, StatusCode::NOT_FOUND);
    let usage = env
        .call_as(
            "GET",
            "/api/ocr/v1/usage",
            &owner.ip,
            &[("cookie", format!("{}; {}", env.cookie, owner.cookie))],
            Payload::Empty,
        )
        .await;
    assert_eq!(usage.body["viewer"], "user");
}

#[tokio::test]
async fn every_other_ocr_route_stays_sign_in_only() {
    let Some(env) = setup().await else { return };
    let guest = checked(&env, &address()).await;
    let job = guest_job(&env, &guest).await;
    for (method, path, payload) in [
        ("GET", "/api/ocr/v1/jobs".to_owned(), Payload::Empty),
        ("DELETE", format!("/api/ocr/v1/jobs/{job}"), Payload::Empty),
        (
            "GET",
            format!("/api/ocr/v1/jobs/{job}/pages/1/image"),
            Payload::Empty,
        ),
        (
            "PATCH",
            format!("/api/ocr/v1/jobs/{job}/documents/0/fields"),
            Payload::Json(json!({ "fields": [] })),
        ),
        (
            "POST",
            "/api/ocr/v1/detect".to_owned(),
            Payload::Upload {
                options: json!({}),
                name: "scan.pdf",
                bytes: PDF,
            },
        ),
        ("GET", "/api/ocr/v1/templates".to_owned(), Payload::Empty),
        ("GET", "/api/ocr/v1/webhooks".to_owned(), Payload::Empty),
        ("GET", "/api/ocr/v1/keys".to_owned(), Payload::Empty),
        ("GET", "/api/ocr/v1/settings".to_owned(), Payload::Empty),
        ("GET", "/api/ocr/v1/consent".to_owned(), Payload::Empty),
        (
            "GET",
            "/api/ocr/v1/billing/tiers".to_owned(),
            Payload::Empty,
        ),
        ("GET", "/api/ocr/v1/billing/plan".to_owned(), Payload::Empty),
    ] {
        let reply = guest_call(&env, &guest, method, &path, payload).await;
        assert_eq!(
            reply.status,
            StatusCode::UNAUTHORIZED,
            "{method} {path}: {}",
            reply.body
        );
        assert_eq!(reply.body["error"]["code"], "invalid_api_key");
    }
    let by_day = guest_call(
        &env,
        &guest,
        "GET",
        "/api/ocr/v1/usage?by=day",
        Payload::Empty,
    )
    .await;
    assert_eq!(by_day.status, StatusCode::FORBIDDEN);
    // Sign-in features are refused as options too.
    for options in [
        json!({ "save_history": true }),
        json!({ "webhook_url": "https://example.test/hook" }),
        // QF-4741 (WF-88): guests read at standard quality at most.
        json!({ "quality": "high" }),
        // QF-4742 (WF-26): a server-side fetch is a sign-in feature.
        json!({ "url": "https://example.test/a.pdf" }),
    ] {
        let reply = guest_submit(&env, &guest, options.clone()).await;
        assert_eq!(
            reply.status,
            StatusCode::FORBIDDEN,
            "{options}: {}",
            reply.body
        );
    }
    // A bearer token is never a guest.
    let keyed = env
        .call_as(
            "GET",
            "/api/ocr/v1/usage",
            &guest.ip,
            &[
                ("cookie", guest.cookie.clone()),
                ("authorization", "Bearer ocr_live_nope".into()),
            ],
            Payload::Empty,
        )
        .await;
    assert_eq!(keyed.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn guest_uploads_are_capped_at_the_free_plan_file_limit() {
    enforce_human_check();
    let plan_cap = wf_ocr::allowance::browser_max_upload_bytes();
    let mut config = config();
    config.limits.max_upload_bytes = plan_cap + 2 * 1024 * 1024;
    let Some(env) = env_with(true, config).await else {
        return;
    };
    let guest = checked(&env, &address()).await;
    let usage = guest_call(&env, &guest, "GET", "/api/ocr/v1/usage", Payload::Empty).await;
    assert_eq!(usage.body["upload"]["maxBytes"], plan_cap);
    let mut big = PDF.to_vec();
    big.resize(plan_cap + 1, b' ');
    let refused = guest_call(
        &env,
        &guest,
        "POST",
        "/api/ocr/v1/jobs",
        Payload::Upload {
            options: json!({}),
            name: "big.pdf",
            bytes: &big,
        },
    )
    .await;
    assert_eq!(
        refused.status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "{}",
        refused.body
    );
    assert_eq!(refused.body["error"]["code"], "file_too_large");
}

#[tokio::test]
async fn api_keys_never_touch_the_guest_allowance() {
    let Some(env) = setup().await else { return };
    // The signed-in visit that makes the key also grants the free pages.
    let (_, key) = env.key("live").await;
    // A key job that also carries a guest cookie is the key's job.
    let guest = checked(&env, &address()).await;
    let reply = env
        .call_as(
            "POST",
            "/api/ocr/v1/jobs",
            &guest.ip,
            &[
                ("cookie", guest.cookie.clone()),
                ("authorization", format!("Bearer {key}")),
                ("idempotency-key", unique("k")),
            ],
            Payload::Upload {
                options: json!({}),
                name: "scan.pdf",
                bytes: PDF,
            },
        )
        .await;
    // Admitted or refused for pages, never a guest's job.
    let jobs: i64 = sqlx::query_scalar(r#"SELECT COUNT(*) FROM "OcrJob" WHERE "guestId" = $1"#)
        .bind(&guest.id)
        .fetch_one(&env.pool)
        .await
        .unwrap();
    assert_eq!(jobs, 0, "{}", reply.body);
    if reply.status == StatusCode::ACCEPTED {
        let job = reply.body["id"].as_str().unwrap().to_owned();
        let row = lifecycle::load_job(&env.pool, &env.user, &job)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.channel.as_str(), "api");
        admit(&env, &job, 2).await;
        let free: i64 = sqlx::query_scalar(
            r#"SELECT (SELECT COUNT(*) FROM "OcrGuestFreeRun" WHERE "jobId" = $1)
                    + (SELECT COUNT(*) FROM "OcrMonthlyFreeRun" WHERE "jobId" = $1)"#,
        )
        .bind(&job)
        .fetch_one(&env.pool)
        .await
        .unwrap();
        assert_eq!(free, 0);
    } else {
        assert_eq!(reply.status, StatusCode::PAYMENT_REQUIRED, "{}", reply.body);
        assert_eq!(reply.body["error"]["code"], "insufficient_pages");
    }
    assert_eq!(used(&env, &guest).await, (0, 0));
}

#[tokio::test]
async fn a_guest_cannot_accept_the_processing_agreement_so_its_jobs_ask_it_to_sign_up() {
    enforce_human_check();
    let mut config = config();
    config.agreement = Some(std::sync::Arc::new(
        wf_ocr::consent::Agreement::new(
            "2026-11-01",
            "Test agreement text.",
            "Test acceptance line.",
        )
        .unwrap(),
    ));
    let Some(env) = env_with(true, config).await else {
        return;
    };
    let guest = checked(&env, &address()).await;
    let refused = guest_submit(&env, &guest, json!({})).await;
    assert_eq!(
        refused.status,
        StatusCode::PAYMENT_REQUIRED,
        "{}",
        refused.body
    );
    assert_eq!(refused.body["error"]["code"], "sign_up_required");
    assert_eq!(refused.body["error"]["reason"], "agreement_required");
}
