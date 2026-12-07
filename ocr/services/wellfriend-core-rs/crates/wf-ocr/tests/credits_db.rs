//! OCR billed in plan credits (QF-3240): no OCR plan, page allowance or page
//! pack. With credit billing on (the production default) a job needs credits,
//! holds no OCR pages, is charged once for the pages it delivered, and the
//! plan and page-pack checkouts answer `410 ocr_product_withdrawn`.
//!
//! Skipped without `WF_CORE_TEST_DATABASE_URL`.

mod common;

use axum::http::StatusCode;
use common::{Auth, Payload, env_with, unique};
use serde_json::json;
use wf_foundation::time::now;
use wf_ocr::lifecycle::{self, Admitted, JobStatus};

const PDF: &[u8] = b"%PDF-1.7\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n";

fn credit_config() -> wf_ocr::OcrConfig {
    let mut config = common::config();
    config.credit_billing = true;
    config
}

async fn grant(pool: &sqlx::PgPool, user: &str, credits: i32) {
    sqlx::query(r#"INSERT INTO "CreditLedger" (id,"userId",type,amount,"reasonCode","idempotencyKey","createdAt") VALUES ($1,$2,'grant',$3,'test_grant',$4,NOW())"#)
        .bind(unique("credit"))
        .bind(user)
        .bind(credits)
        .bind(unique("grant"))
        .execute(pool)
        .await
        .unwrap();
}

/// QF-8640: a FREE account is granted this month's 50 included credits before its balance is read; the "no credits"
/// step starts from an empty balance, so it drains them first.
async fn drain_monthly_grant(pool: &sqlx::PgPool, user: &str) {
    let mut conn = pool.acquire().await.unwrap();
    let at: chrono::NaiveDateTime = sqlx::query_scalar("SELECT (now() AT TIME ZONE 'UTC')").fetch_one(&mut *conn).await.unwrap();
    wf_foundation::credits::ensure_account_monthly_credits(&mut conn, user, at).await.unwrap();
    let granted = wf_foundation::credits::tier_monthly_renewing_credits("FREE") as i32;
    sqlx::query(r#"INSERT INTO "CreditLedger" (id,"userId",type,amount,"reasonCode","idempotencyKey","createdAt") VALUES ($1,$2,'charge',$3,'test_drain',$4,NOW())"#)
        .bind(unique("credit"))
        .bind(user)
        .bind(-granted)
        .bind(unique("drain"))
        .execute(&mut *conn)
        .await
        .unwrap();
}

async fn ocr_charges(pool: &sqlx::PgPool, user: &str) -> Vec<i32> {
    sqlx::query_scalar(r#"SELECT amount FROM "CreditLedger" WHERE "userId"=$1 AND "reasonCode"='ocr' ORDER BY "createdAt""#)
        .bind(user)
        .fetch_all(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_credit_billed_job_needs_credits_holds_no_pages_and_is_charged_once() {
    let Some(env) = env_with(false, credit_config()).await else { return };
    let (_, key) = env.key("live").await;
    let payload = || Payload::Upload { options: json!({}), name: "a.pdf", bytes: PDF };
    drain_monthly_grant(&env.pool, &env.user).await;
    // No credits: refused before anything is stored, with what it needs.
    let refused = env.call("POST", "/api/ocr/v1/jobs", Auth::Key(&key), Some(&unique("job")), payload()).await;
    assert_eq!(refused.status, StatusCode::PAYMENT_REQUIRED, "{}", refused.body);
    assert_eq!(refused.body["error"]["code"], "insufficient_credits");
    assert_eq!(refused.body["error"]["credits_needed"], 5);
    assert!(env.storage.keys().is_empty());

    // Credits from the plan: accepted, marked credit-billed; intake holds no page.
    grant(&env.pool, &env.user, 30).await;
    let accepted = env.call("POST", "/api/ocr/v1/jobs", Auth::Key(&key), Some(&unique("job")), payload()).await;
    assert_eq!(accepted.status, StatusCode::ACCEPTED, "{}", accepted.body);
    let job = accepted.body["id"].as_str().unwrap().to_owned();
    let billing: Option<String> = sqlx::query_scalar(r#"SELECT options->>'billing' FROM "OcrJob" WHERE id=$1"#).bind(&job).fetch_one(&env.pool).await.unwrap();
    assert_eq!(billing.as_deref(), Some("credits"));
    let at = now();
    let admitted = lifecycle::admit_pages(&env.pool, &job, 3, 2000, at + chrono::Duration::hours(6), at).await.unwrap();
    assert!(matches!(admitted, Admitted::Ready { reservation_id: None, .. }), "{admitted:?}");
    let held: i64 = sqlx::query_scalar(r#"SELECT COUNT(*) FROM "OcrReservation" WHERE "jobId"=$1"#).bind(&job).fetch_one(&env.pool).await.unwrap();
    assert_eq!(held, 0, "a credit-billed job holds no OCR pages");

    // Two pages are read and one is blank: the read pages are charged, the blank one is not.
    let read = lifecycle::PageResult { kind: Some("text".into()), result_key: None, checkpoint_hash: None, image_sha256: None };
    for (page, end) in [(1, lifecycle::PageEnd::Succeeded), (2, lifecycle::PageEnd::Succeeded), (3, lifecycle::PageEnd::Blank)] {
        lifecycle::page_done(&env.pool, &job, page, end, &read, now()).await.unwrap();
    }
    let (charged, free): (i32, i32) = sqlx::query_as(r#"SELECT "pagesCharged","pagesFree" FROM "OcrJob" WHERE id=$1"#).bind(&job).fetch_one(&env.pool).await.unwrap();
    assert_eq!((charged, free), (2, 1));
    // It finishes: one charge of the shared price, never twice.
    let status = lifecycle::finish(&env.pool, &job, None, now()).await.unwrap();
    assert_eq!(status, JobStatus::Completed);
    lifecycle::finish(&env.pool, &job, None, now()).await.unwrap();
    assert_eq!(ocr_charges(&env.pool, &env.user).await, vec![-5]);
    // Its read pages count as this month's use, though no OCR page was held.
    let usage = env.call("GET", "/api/ocr/v1/usage", Auth::Key(&key), None, Payload::Empty).await;
    assert_eq!(usage.body["pages_used_this_month"], 2, "{}", usage.body);
    // QF-3244: usage reports pages read, never a page balance, bucket or free run.
    for gone in ["available", "buckets", "overflow", "restricted", "monthlyAllowance"] {
        assert!(usage.body.get(gone).is_none(), "{gone}: {}", usage.body);
    }
    assert_eq!(usage.body["billing"], "credits");

    // A job whose counted pages cost more than the credits left fails at intake, uncharged.
    let large = env.call("POST", "/api/ocr/v1/jobs", Auth::Key(&key), Some(&unique("job")), payload()).await;
    assert_eq!(large.status, StatusCode::ACCEPTED, "{}", large.body);
    let large = large.body["id"].as_str().unwrap().to_owned();
    let refused = lifecycle::admit_pages(&env.pool, &large, 200, 2000, at + chrono::Duration::hours(6), at).await.unwrap();
    assert_eq!(refused, Admitted::Refused("insufficient_credits".into()));
    assert_eq!(ocr_charges(&env.pool, &env.user).await, vec![-5]);
}

#[tokio::test]
async fn ocr_plans_and_page_packs_are_not_for_sale() {
    let Some(env) = env_with(true, credit_config()).await else { return };
    for (path, body) in [("/api/ocr/v1/billing/top-ups", json!({"amount_usd": 10})), ("/api/ocr/v1/billing/plan", json!({}))] {
        let reply = env.call("POST", path, Auth::Session, Some(&unique("buy")), Payload::Json(body)).await;
        assert_eq!(reply.status, StatusCode::GONE, "{path}: {}", reply.body);
        assert_eq!(reply.body["error"]["code"], "ocr_product_withdrawn");
    }
    // QF-3244: no page price table either.
    let tiers = env.call("GET", "/api/ocr/v1/billing/tiers", Auth::Session, None, Payload::Empty).await;
    assert_eq!(tiers.status, StatusCode::GONE, "{}", tiers.body);
    assert_eq!(tiers.body["error"]["code"], "ocr_product_withdrawn");
}

/// r54 (QF-4155): an OCR job admitted in a Team organisation is charged to the
/// organisation's accounts with the organisation and the member on the row,
/// never to the member; a personal job is charged personally; a job whose
/// member left while it ran still settles on the organisation.
#[tokio::test]
async fn an_organisation_ocr_job_is_charged_to_the_organisation_never_personally() {
    let Some(env) = env_with(false, credit_config()).await else { return };
    let pool = &env.pool;
    let exec = |sql: &'static str, binds: Vec<String>| async move {
        let mut query = sqlx::query(sql);
        for bind in binds {
            query = query.bind(bind);
        }
        query.execute(pool).await.unwrap();
    };
    let owner = unique("u");
    exec(r#"INSERT INTO "User" (id, email, "updatedAt") VALUES ($1, $1 || '@example.invalid', now())"#, vec![owner.clone()]).await;
    let org = unique("org");
    exec(r#"INSERT INTO "Organisation" (id, "publicId", name, kind, "ownerUserId", status, "planKind", "createdAt", "updatedAt")
            VALUES ($1, $1, 'OCR Team', 'shared', $2, 'active', 'team', now(), now())"#, vec![org.clone(), owner.clone()]).await;
    for (user, role) in [(owner.clone(), "owner"), (env.user.clone(), "member")] {
        exec(r#"INSERT INTO "Membership" (id, "organisationId", "userId", status, "membershipRole", "policyRevision", "createdAt", "updatedAt")
                VALUES ($1, $2, $3, 'active', $4, 'organisation-tenancy-v1', now(), now())"#, vec![unique("m"), org.clone(), user, role.to_owned()]).await;
    }
    exec(r#"INSERT INTO "OrganisationTeamPlan" (id, "organisationId", "buyerUserId", status, seats, currency, "listUnitMinor", "discountPercent", "unitPriceMinor", "currentPeriodStart", "currentPeriodEnd", "updatedAt")
            VALUES ($1, $2, $3, 'active', 3, 'INR', 139900, 10, 125900, now(), now() + interval '30 days', now())"#, vec![unique("tp"), org.clone(), owner.clone()]).await;
    sqlx::query("SELECT wellfriend_ensure_team_balance_accounts($1)").bind(&org).execute(pool).await.unwrap();
    let pooled: String = sqlx::query_scalar(r#"SELECT "accountUserId" FROM "OrganisationBalanceAccount" WHERE "organisationId" = $1 AND kind = 'pool'"#)
        .bind(&org)
        .fetch_one(pool)
        .await
        .unwrap();
    grant(pool, &pooled, 100).await;
    grant(pool, &env.user, 100).await;

    let charge = |job: &'static str, organisation: Option<String>| {
        let user = env.user.clone();
        async move {
            let mut tx = pool.begin().await.unwrap();
            let charged = wf_ocr::credits::charge_job(&mut tx, job, &user, 3, organisation.as_deref()).await.unwrap();
            tx.commit().await.unwrap();
            charged
        }
    };
    let job_a = Box::leak(unique("ocrjob_").into_boxed_str());
    assert_eq!(charge(job_a, Some(org.clone())).await, wf_ocr::credits::ocr_credits(3));
    assert_eq!(ocr_charges(pool, &env.user).await, Vec::<i32>::new(), "the member's personal credits are untouched");
    let row: (i32, Option<String>, Option<String>) = sqlx::query_as(
        r#"SELECT amount, "organisationId", "actorUserId" FROM "CreditLedger" WHERE "userId" = $1 AND "reasonCode" = 'ocr'"#,
    )
    .bind(&pooled)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(row, (-(wf_ocr::credits::ocr_credits(3) as i32), Some(org.clone()), Some(env.user.clone())), "the pool pays, attributed");
    // The same job settles once.
    assert_eq!(charge(job_a, Some(org.clone())).await, wf_ocr::credits::ocr_credits(3));
    assert_eq!(ocr_charges(pool, &pooled).await.len(), 1);
    // A personal job is charged personally.
    let job_b = Box::leak(unique("ocrjob_").into_boxed_str());
    charge(job_b, None).await;
    assert_eq!(ocr_charges(pool, &env.user).await, vec![-(wf_ocr::credits::ocr_credits(3) as i32)]);
    // The member leaves while a job runs: it still settles on the organisation.
    sqlx::query(r#"UPDATE "Membership" SET status = 'removed', "removedAt" = now() WHERE "organisationId" = $1 AND "userId" = $2"#)
        .bind(&org)
        .bind(&env.user)
        .execute(pool)
        .await
        .unwrap();
    let job_c = Box::leak(unique("ocrjob_").into_boxed_str());
    charge(job_c, Some(org.clone())).await;
    assert_eq!(ocr_charges(pool, &pooled).await.len(), 2, "a job that ran settles on the organisation");
    assert_eq!(ocr_charges(pool, &env.user).await.len(), 1, "never on the member");
    // New organisation work from the removed member is refused.
    let mut tx = pool.begin().await.unwrap();
    assert!(matches!(
        wf_ocr::credits::organisation_payer(&mut tx, &org, &env.user, 5).await,
        Err(wf_foundation::org_billing::BillingSubjectError::AccessDenied)
    ));
}
