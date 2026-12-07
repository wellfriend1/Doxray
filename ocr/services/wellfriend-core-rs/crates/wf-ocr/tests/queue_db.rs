//! The lease queue's limits on a real database (architecture §13.5, §15.2,
//! §16): pages per minute, the fair share, the free tier's daily cost cap,
//! spend alerts and the free grant's identity signals. The policy itself is
//! property-tested in `src/fairness.rs`.
//!
//! The lease reads every runnable task, so these tests run one at a time
//! and first set aside whatever an earlier test binary left runnable. Each
//! test runs on a UTC day of its own far in the future, so spend rows of
//! other runs never count: the queue decides on the database's clock
//! (`queue::DB_NOW`), so each moves its pool's database clock there
//! ([`common::TestClock`]) before every step.

mod common;

use std::sync::Arc;
use std::time::Duration;

use chrono::{NaiveDate, NaiveDateTime};
use sqlx::PgPool;
use wf_ocr::OcrConfig;
use wf_ocr::ledger::db::{self as ledger, Credit};
use wf_ocr::ledger::{BucketChannel, EntryType, Source};
use wf_ocr::{lifecycle, queue, spend, sweepers};

use common::TestClock;

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const LEASE: Duration = Duration::from_secs(300);

/// QF-9220: these tests check the lane mechanism (10 pages a minute and five
/// minutes behind without a purchase, no per-person bound), which the
/// defaults no longer use: free and paid OCR run alike. The new defaults are
/// checked by `free_and_paid_pages_start_alike_and_one_person_holds_at_most_twelve`.
fn lanes_config() -> OcrConfig {
    let mut config = common::config();
    config.queue.pages_per_minute_free = 10;
    config.queue.free_lane_promotion = Duration::from_secs(5 * 60);
    config.queue.max_leases_per_person = i64::MAX;
    config
}

/// A day of its own for each test (and each run), far from real time.
fn day_base(test: i64) -> NaiveDateTime {
    let run = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        % 50_000) as i64;
    NaiveDate::from_ymd_opt(2100, 1, 1)
        .unwrap()
        .and_hms_opt(12, 0, 0)
        .unwrap()
        + chrono::Duration::days(run * 100 + test * 10)
}

/// No task or unfinished job of another test is left while this one runs.
async fn isolate(pool: &PgPool) {
    sqlx::query(
        r#"UPDATE "OcrPageTask" SET status = 'canceled', "leaseOwner" = NULL, "leaseExpiresAt" = NULL
           WHERE status IN ('queued','leased')"#,
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(r#"UPDATE "OcrJob" SET status = 'canceled' WHERE status IN ('queued','running')"#)
        .execute(pool)
        .await
        .unwrap();
}

/// A running job with `pages` queued page tasks, due at `at`.
async fn job(pool: &PgPool, user: &str, pages: i32, at: NaiveDateTime) -> String {
    let id = common::unique("ocrjob_q");
    sqlx::query(
        r#"INSERT INTO "OcrJob" (id, "userId", channel, mode, engine, status, options, "pageCount", "inputExpiresAt", "retentionExpiresAt",
             "createdAt", "updatedAt")
           VALUES ($1, $2, 'api', 'read', 'read-v1', 'running', '{}'::jsonb, $3, $4, $4, $4, $4)"#,
    )
    .bind(&id)
    .bind(user)
    .bind(pages)
    .bind(at)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO "OcrPageTask" (id, "jobId", "userId", "pageNo", stage, status, attempts, "maxAttempts", priority, "availableAt", payload,
             "createdAt", "updatedAt")
           SELECT $1 || '-' || n, $1, $2, n, 'page', 'queued', 0, 5, 1, $3, '{}'::jsonb, $3, $3 FROM generate_series(1, $4) AS n"#,
    )
    .bind(&id)
    .bind(user)
    .bind(at)
    .bind(pages)
    .execute(pool)
    .await
    .unwrap();
    id
}

/// A confirmed top-up: the person is in the paid lane.
async fn pay(pool: &PgPool, user: &str, at: NaiveDateTime) {
    let reference = common::unique("topup_");
    let key = format!("test-topup:{reference}");
    ledger::credit(
        pool,
        user,
        &Credit {
            source: Source::Topup,
            channel: BucketChannel::Api,
            source_ref: &reference,
            pages: 1_000,
            expires_at: None,
            kind: EntryType::Topup,
            key: &key,
            reason: None,
        },
        at,
    )
    .await
    .unwrap();
}

/// A lease at `at` on the database's clock.
async fn lease(
    pool: &PgPool,
    clock: &TestClock,
    config: &OcrConfig,
    limit: i64,
    at: NaiveDateTime,
) -> Vec<queue::LeasedTask> {
    clock.set(pool, at).await;
    queue::lease(pool, config, "worker-q", limit, LEASE, at)
        .await
        .unwrap()
}

/// Finishes every task leased so far (the slots free up).
async fn complete(pool: &PgPool, tasks: &[queue::LeasedTask], at: NaiveDateTime) {
    for task in tasks {
        assert!(
            queue::complete(pool, &task.id, "worker-q", at)
                .await
                .unwrap()
        );
    }
}

async fn statuses(pool: &PgPool, job: &str) -> Vec<String> {
    sqlx::query_scalar(r#"SELECT status FROM "OcrPageTask" WHERE "jobId" = $1 ORDER BY "pageNo""#)
        .bind(job)
        .fetch_all(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn pages_per_minute_make_tasks_wait_and_never_fail_them() {
    let Some((pool, clock)) = common::clocked_pool().await else {
        return;
    };
    let _serial = SERIAL.lock().await;
    isolate(&pool).await;
    let config = lanes_config();
    let t0 = day_base(0);
    let (free, paid) = (common::unique("qfree_"), common::unique("qpaid_"));
    pay(&pool, &paid, t0).await;
    let free_job = job(&pool, &free, 15, t0).await;
    let paid_job = job(&pool, &paid, 40, t0).await;
    let first = lease(&pool, &clock, &config, 200, t0).await;
    let count = |tasks: &[queue::LeasedTask], user: &str| {
        tasks.iter().filter(|t| t.user_id == user).count()
    };
    assert_eq!(
        count(&first, &free),
        10,
        "10 pages a minute without a purchase"
    );
    assert_eq!(count(&first, &paid), 40, "300 a minute with one");
    assert!(
        first.iter().all(|t| t.free == (t.user_id == free)),
        "the lane travels with the task"
    );
    complete(&pool, &first, t0).await;
    // The same minute: the rest wait, still queued, attempts untouched.
    let again = lease(
        &pool,
        &clock,
        &config,
        200,
        t0 + chrono::Duration::seconds(30),
    )
    .await;
    assert!(again.is_empty(), "{again:?}");
    let waiting = statuses(&pool, &free_job).await;
    assert_eq!(waiting.iter().filter(|s| *s == "queued").count(), 5);
    assert!(!waiting.iter().any(|s| s == "failed"));
    // A minute later the next pages start.
    let later = lease(
        &pool,
        &clock,
        &config,
        200,
        t0 + chrono::Duration::seconds(61),
    )
    .await;
    assert_eq!(count(&later, &free), 5);
    complete(&pool, &later, t0).await;
    assert!(
        statuses(&pool, &paid_job)
            .await
            .iter()
            .all(|s| s == "succeeded")
    );
}

#[tokio::test]
async fn a_retried_page_does_not_count_twice_against_the_minute() {
    let Some((pool, clock)) = common::clocked_pool().await else {
        return;
    };
    let _serial = SERIAL.lock().await;
    isolate(&pool).await;
    let config = lanes_config();
    let t0 = day_base(1);
    let free = common::unique("qfree_");
    job(&pool, &free, 12, t0).await;
    let first = lease(&pool, &clock, &config, 50, t0).await;
    assert_eq!(first.len(), 10);
    // Two of them fail and are retried at once; they were already counted.
    for task in &first[..2] {
        assert!(
            queue::retry(
                &pool,
                &task.id,
                "worker-q",
                "engine_unavailable",
                Duration::ZERO,
                t0
            )
            .await
            .unwrap()
        );
    }
    let retried = lease(
        &pool,
        &clock,
        &config,
        50,
        t0 + chrono::Duration::seconds(1),
    )
    .await;
    let mut ids: Vec<&str> = retried.iter().map(|t| t.id.as_str()).collect();
    ids.sort();
    let mut expected: Vec<&str> = first[..2].iter().map(|t| t.id.as_str()).collect();
    expected.sort();
    assert_eq!(ids, expected, "the retries run; the two new pages wait");
}

#[tokio::test]
async fn nobody_takes_more_than_a_quarter_of_the_pool_while_others_wait() {
    let Some((pool, clock)) = common::clocked_pool().await else {
        return;
    };
    let _serial = SERIAL.lock().await;
    isolate(&pool).await;
    let config = lanes_config();
    let t0 = day_base(2);
    let (big, small_a, small_b) = (
        common::unique("qbig_"),
        common::unique("qsmall_"),
        common::unique("qsmall_"),
    );
    for user in [&big, &small_a, &small_b] {
        pay(&pool, user, t0).await;
    }
    // The big queue was there first.
    job(&pool, &big, 30, t0 - chrono::Duration::minutes(10)).await;
    job(&pool, &small_a, 3, t0).await;
    job(&pool, &small_b, 3, t0).await;
    // Pool of 8: a quarter is 2 each, then the slots go round.
    let leased = lease(&pool, &clock, &config, 8, t0).await;
    let count = |user: &str| leased.iter().filter(|t| t.user_id == user).count();
    assert_eq!(leased.len(), 8);
    assert_eq!(
        (count(&big), count(&small_a), count(&small_b)),
        (3, 3, 2),
        "{leased:?}"
    );
    // With 8 live leases, the next lease of 4 (pool 12, a quarter 3): the
    // big queue already holds 3, so the small ones' last task goes first.
    let next = lease(&pool, &clock, &config, 4, t0 + chrono::Duration::seconds(1)).await;
    assert_eq!(next[0].user_id, small_b, "{next:?}");
    assert_eq!(
        next.len(),
        4,
        "work-conserving: the rest go to the big queue"
    );
}

#[tokio::test]
async fn the_free_tier_cap_holds_free_work_until_the_next_utc_day_and_never_paid_work() {
    let mut config = lanes_config();
    config.queue.free_daily_cost_cap_micro_usd = Some(2_000_000);
    let Some(env) = common::env_with(true, config.clone()).await else {
        return;
    };
    let (pool, clock, state) = (env.pool.clone(), env.clock.clone(), env.state.clone());
    let _serial = SERIAL.lock().await;
    isolate(&pool).await;
    let t0 = day_base(3);
    // The spend below is the database's day: the test's own.
    clock.set(&pool, t0).await;
    let (free, paid) = (common::unique("qfree_"), common::unique("qpaid_"));
    pay(&pool, &paid, t0).await;
    let free_job = job(&pool, &free, 3, t0).await;
    job(&pool, &paid, 3, t0).await;
    // Free usage today: $1.50, then $0.50 more reaches the $2 cap.
    spend::record(
        &pool,
        &common::unique("qother_"),
        "read",
        true,
        10,
        1_500_000,
        t0,
    )
    .await
    .unwrap();
    let before = lease(&pool, &clock, &config, 1, t0).await;
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].user_id, paid, "the paid lane first");
    complete(&pool, &before, t0).await;
    spend::record(
        &pool,
        &common::unique("qother_"),
        "extract",
        true,
        2,
        500_000,
        t0,
    )
    .await
    .unwrap();
    // Paid spend never counts.
    spend::record(&pool, &paid, "read", false, 100, 90_000_000, t0)
        .await
        .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    assert_eq!(spend::free_spend_today(&mut conn).await.unwrap(), 2_000_000);
    drop(conn);
    let capped = lease(
        &pool,
        &clock,
        &config,
        10,
        t0 + chrono::Duration::minutes(2),
    )
    .await;
    assert!(capped.iter().all(|t| t.user_id == paid), "{capped:?}");
    complete(&pool, &capped, t0).await;
    // The held job keeps its reservation past its usual lifetime, and the
    // stuck-job sweeper leaves it alone: its pages wait for their first turn.
    let reservation = common::unique("ocrres_q");
    let mut tx = pool.begin().await.unwrap();
    let account = ledger::lock_account(&mut tx, &free, t0).await.unwrap();
    sqlx::query(
        r#"INSERT INTO "OcrReservation" (id, "accountId", "userId", "jobId", channel, pages, split, status, "expiresAt", "createdAt", "updatedAt")
           VALUES ($1, $2, $3, $4, 'api', 3, '[]'::jsonb, 'OPEN', $5, $6, $6)"#,
    )
    .bind(&reservation)
    .bind(&account.id)
    .bind(&free)
    .bind(&free_job)
    .bind(t0 + chrono::Duration::hours(6))
    .bind(t0)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let late = t0 + chrono::Duration::hours(5);
    clock.set(&pool, late).await;
    assert_eq!(
        spend::hold_free_reservations(&pool, &config, late)
            .await
            .unwrap(),
        1
    );
    let expires: NaiveDateTime =
        sqlx::query_scalar(r#"SELECT "expiresAt" FROM "OcrReservation" WHERE id = $1"#)
            .bind(&reservation)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(expires, spend::next_day(late) + chrono::Duration::hours(6));
    sweepers::fail_stuck_jobs(&state, late).await.unwrap();
    let status: String = sqlx::query_scalar(r#"SELECT status FROM "OcrJob" WHERE id = $1"#)
        .bind(&free_job)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "running", "a held job is waiting, not stuck");
    // The next UTC day the free pages run.
    let tomorrow = spend::next_day(t0) + chrono::Duration::minutes(1);
    let resumed = lease(&pool, &clock, &config, 10, tomorrow).await;
    assert_eq!(resumed.iter().filter(|t| t.user_id == free).count(), 3);
    // Without a cap there is never a hold.
    let mut uncapped = config.clone();
    uncapped.queue.free_daily_cost_cap_micro_usd = None;
    let mut conn = pool.acquire().await.unwrap();
    assert!(
        !spend::free_cap_reached(&mut conn, &uncapped.queue)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn a_job_waiting_for_its_first_turn_fails_only_when_its_reservation_runs_out() {
    let Some(env) = common::env(true).await else {
        return;
    };
    let (pool, clock, state) = (env.pool.clone(), env.clock.clone(), env.state.clone());
    let _serial = SERIAL.lock().await;
    isolate(&pool).await;
    let t0 = day_base(4);
    let user = common::unique("qwait_");
    let waiting = job(&pool, &user, 2, t0).await;
    let created = t0;
    // No progress for an hour, pages never leased, no reservation: waiting.
    clock.set(&pool, created + chrono::Duration::hours(1)).await;
    sweepers::fail_stuck_jobs(&state, created + chrono::Duration::hours(1))
        .await
        .unwrap();
    let status = |job: String| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, String>(r#"SELECT status FROM "OcrJob" WHERE id = $1"#)
                .bind(job)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    assert_eq!(status(waiting.clone()).await, "running");
    // A job whose pages ran and then stopped is stuck after 30 minutes.
    let started = job(&pool, &user, 1, t0).await;
    sqlx::query(r#"UPDATE "OcrPageTask" SET "firstLeasedAt" = $2, status = 'queued', attempts = 1 WHERE "jobId" = $1"#)
        .bind(&started)
        .bind(t0)
        .execute(&pool)
        .await
        .unwrap();
    sweepers::fail_stuck_jobs(&state, created + chrono::Duration::hours(1))
        .await
        .unwrap();
    assert_eq!(status(started).await, "failed");
    // Waiting is bounded: 48 hours without a reservation.
    clock
        .set(&pool, created + chrono::Duration::hours(49))
        .await;
    sweepers::fail_stuck_jobs(&state, created + chrono::Duration::hours(49))
        .await
        .unwrap();
    assert_eq!(status(waiting).await, "failed");
}

#[tokio::test]
async fn an_account_spending_over_three_times_its_mode_average_is_paused_for_review() {
    let Some((pool, clock)) = common::clocked_pool().await else {
        return;
    };
    let _serial = SERIAL.lock().await;
    isolate(&pool).await;
    let config = lanes_config();
    let t0 = day_base(5);
    let normal: Vec<String> = (0..4).map(|_| common::unique("qnormal_")).collect();
    let costly = common::unique("qcostly_");
    let few = common::unique("qfew_");
    clock.set(&pool, t0).await;
    for user in &normal {
        spend::record(&pool, user, "read", false, 100, 100 * 2_000, t0)
            .await
            .unwrap();
    }
    // 25,000 per page against a read average of about 5,000: over 3x.
    clock.set(&pool, t0 - chrono::Duration::days(2)).await;
    spend::record(
        &pool,
        &costly,
        "read",
        false,
        40,
        40 * 25_000,
        t0 - chrono::Duration::days(2),
    )
    .await
    .unwrap();
    // Too few pages to judge.
    clock.set(&pool, t0).await;
    spend::record(&pool, &few, "read", true, 5, 5 * 90_000, t0)
        .await
        .unwrap();
    // Extract is its own mode: the same cost per page there is ordinary.
    spend::record(&pool, &normal[0], "extract", false, 50, 50 * 25_000, t0)
        .await
        .unwrap();
    let alerts = spend::review_spend(&pool, t0).await.unwrap();
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert_eq!(
        (alerts[0].user_id.as_str(), alerts[0].mode.as_str()),
        (costly.as_str(), "read")
    );
    assert!(
        spend::review_spend(&pool, t0).await.unwrap().is_empty(),
        "paused once"
    );
    let note: Option<String> = sqlx::query_scalar(
        r#"SELECT "spendReviewNote" FROM "OcrPageAccount" WHERE "userId" = $1 AND "spendReviewAt" IS NOT NULL"#,
    )
    .bind(&costly)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(note.unwrap().contains("read mode"));
    // Paused: none of its tasks lease; other people's run.
    job(&pool, &costly, 2, t0).await;
    job(&pool, &normal[1], 2, t0).await;
    let leased = lease(&pool, &clock, &config, 10, t0).await;
    assert!(
        !leased.is_empty() && leased.iter().all(|t| t.user_id == normal[1]),
        "{leased:?}"
    );
    // An admin clears it: its tasks run, and only later spend is measured.
    assert!(spend::clear_review(&pool, &costly, t0).await.unwrap());
    assert!(!spend::clear_review(&pool, &costly, t0).await.unwrap());
    let resumed = lease(
        &pool,
        &clock,
        &config,
        10,
        t0 + chrono::Duration::seconds(5),
    )
    .await;
    assert_eq!(resumed.iter().filter(|t| t.user_id == costly).count(), 2);
    assert!(spend::review_spend(&pool, t0).await.unwrap().is_empty());
}

#[tokio::test]
async fn one_free_grant_per_google_account_and_none_for_a_disposable_domain() {
    let Some(_pool) = common::pool().await else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let mut config = lanes_config();
    config.disposable_domains = Some(Arc::new(wf_ocr::config::DisposableDomains::parse(
        "mailinator.test\n",
    )));
    let google = common::unique("google-sub-");
    let link = |env: &common::Env, subject: String| {
        let pool = env.pool.clone();
        let user = env.user.clone();
        async move {
            // The deletion guard wants the provider's verified address on file
            // before a Google account is linked (as sign-in records it).
            sqlx::query(
                r#"INSERT INTO "OAuthVerifiedDeletionEmail" ("providerId", "accountId", "emailHash") VALUES ('google', $1, $2)
                   ON CONFLICT DO NOTHING"#,
            )
            .bind(&subject)
            .bind(common::unique("hash_"))
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                r#"INSERT INTO "account" (id, "accountId", "providerId", "userId", "createdAt", "updatedAt")
                   VALUES ($1, $2, 'google', $3, now(), now())"#,
            )
            .bind(common::unique("acc_"))
            .bind(subject)
            .bind(user)
            .execute(&pool)
            .await
            .unwrap();
        }
    };
    // The first person signs in with Google and is granted.
    let first = common::env_with(true, config.clone()).await.unwrap();
    link(&first, google.clone()).await;
    let now = wf_foundation::time::now();
    use wf_ocr::free_grant::{Visit, on_visit};
    assert_eq!(
        on_visit(&first.pool, &config, &first.user, &first.email, true, now)
            .await
            .unwrap(),
        Visit::Granted
    );
    assert_eq!(
        on_visit(&first.pool, &config, &first.user, &first.email, true, now)
            .await
            .unwrap(),
        Visit::AlreadyGranted
    );
    // A new account (another address) with the same Google account: none.
    let second = common::env_with(true, config.clone()).await.unwrap();
    link(&second, google.clone()).await;
    assert_eq!(
        on_visit(
            &second.pool,
            &config,
            &second.user,
            &second.email,
            true,
            now
        )
        .await
        .unwrap(),
        Visit::Refused
    );
    assert!(
        ledger::buckets(&second.pool, &second.user)
            .await
            .unwrap()
            .is_empty()
    );
    // A disposable address gets none; the same person elsewhere would.
    let third = common::env_with(true, config.clone()).await.unwrap();
    let disposable = format!("{}@inbox.mailinator.test", third.user);
    assert_eq!(
        on_visit(&third.pool, &config, &third.user, &disposable, true, now)
            .await
            .unwrap(),
        Visit::Refused
    );
    assert_eq!(
        on_visit(&third.pool, &config, &third.user, &third.email, true, now)
            .await
            .unwrap(),
        Visit::Granted
    );
    // A Google account linked after the grant is recorded on the next visit,
    // so a later account with it gets nothing.
    let late_google = common::unique("google-sub-");
    link(&third, late_google.clone()).await;
    assert_eq!(
        on_visit(&third.pool, &config, &third.user, &third.email, true, now)
            .await
            .unwrap(),
        Visit::AlreadyGranted
    );
    let recorded: Option<String> =
        sqlx::query_scalar(r#"SELECT "googleSubHash" FROM "OcrFreeGrant" WHERE "userId" = $1"#)
            .bind(&third.user)
            .fetch_one(&third.pool)
            .await
            .unwrap();
    assert_eq!(recorded, Some(ledger::google_subject_hash(&late_google)));
    let fourth = common::env_with(true, config.clone()).await.unwrap();
    link(&fourth, late_google).await;
    assert_eq!(
        on_visit(
            &fourth.pool,
            &config,
            &fourth.user,
            &fourth.email,
            true,
            now
        )
        .await
        .unwrap(),
        Visit::Refused
    );
    // A verified phone holds one grant too (no source supplies it yet).
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let signals = ledger::GrantSignals {
        google_subject: None,
        phone: Some(format!("+1 555 {:07}", nanos % 10_000_000)),
    };
    let fifth = common::env_with(true, config.clone()).await.unwrap();
    let sixth = common::env_with(true, config.clone()).await.unwrap();
    assert!(
        ledger::grant_free_with(&fifth.pool, &fifth.user, &fifth.email, true, &signals, now)
            .await
            .unwrap()
    );
    assert!(
        !ledger::grant_free_with(&sixth.pool, &sixth.user, &sixth.email, true, &signals, now)
            .await
            .unwrap()
    );
    // Unverified addresses get nothing, whatever the other signals.
    let seventh = common::env_with(false, config.clone()).await.unwrap();
    assert_eq!(
        on_visit(
            &seventh.pool,
            &config,
            &seventh.user,
            &seventh.email,
            false,
            now
        )
        .await
        .unwrap(),
        Visit::Refused
    );
}

/// A queued job admitted through the lifecycle at `at` (free API pages,
/// reservation until `at + ttl`): its pages, page tasks and reservation.
async fn admitted(
    pool: &PgPool,
    user: &str,
    pages: i64,
    at: NaiveDateTime,
    ttl: chrono::Duration,
) -> String {
    assert!(
        ledger::grant_free(pool, user, &format!("{user}@example.test"), true, at)
            .await
            .unwrap()
    );
    let id = common::unique("ocrjob_q");
    sqlx::query(
        r#"INSERT INTO "OcrJob" (id, "userId", channel, mode, engine, status, options, "inputExpiresAt", "retentionExpiresAt",
             "createdAt", "updatedAt")
           VALUES ($1, $2, 'api', 'read', 'read-v1', 'queued', '{}'::jsonb, $3, $3, $3, $3)"#,
    )
    .bind(&id)
    .bind(user)
    .bind(at)
    .execute(pool)
    .await
    .unwrap();
    let admitted = lifecycle::admit_pages(pool, &id, pages, 2_000, at + ttl, at)
        .await
        .unwrap();
    assert!(matches!(admitted, lifecycle::Admitted::Ready { .. }));
    id
}

fn page_result() -> lifecycle::PageResult {
    lifecycle::PageResult {
        kind: Some("scanned".into()),
        ..lifecycle::PageResult::default()
    }
}

async fn job_status(pool: &PgPool, job: &str) -> String {
    sqlx::query_scalar(r#"SELECT status FROM "OcrJob" WHERE id = $1"#)
        .bind(job)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// A job still reading pages when its reservation runs out (architecture
/// §15.3) used to keep running on a released reservation: the
/// stuck-reservation sweeper closed it, and every later page could be
/// neither charged nor released (`ReservationClosed`), until the job failed
/// hours later. It now fails at once, every page refunded, and a page that
/// finishes afterwards is discarded cleanly.
#[tokio::test]
async fn a_running_job_whose_reservation_runs_out_fails_instead_of_running_on_a_closed_reservation()
{
    let Some(env) = common::env(true).await else {
        return;
    };
    let (pool, clock, state) = (env.pool.clone(), env.clock.clone(), env.state.clone());
    let _serial = SERIAL.lock().await;
    isolate(&pool).await;
    let t0 = day_base(6);
    clock.set(&pool, t0).await;
    let user = common::unique("qttl_");
    let job = admitted(&pool, &user, 3, t0, chrono::Duration::hours(6)).await;
    // Page 1 is read ten minutes before the reservation's end: progress.
    let late = t0 + chrono::Duration::minutes(350);
    clock.set(&pool, late).await;
    lifecycle::page_done(
        &pool,
        &job,
        1,
        lifecycle::PageEnd::Succeeded,
        &page_result(),
        late,
    )
    .await
    .unwrap();
    // Page 1's task is done, page 2 is being read, page 3 waits its turn.
    sqlx::query(
        r#"UPDATE "OcrPageTask" SET status = CASE "pageNo" WHEN 1 THEN 'succeeded' ELSE 'leased' END,
             "firstLeasedAt" = $2, "leaseOwner" = 'worker-q', "leaseExpiresAt" = $3, attempts = 1
           WHERE "jobId" = $1 AND stage = 'page' AND "pageNo" IN (1, 2)"#,
    )
    .bind(&job)
    .bind(late)
    .bind(late + chrono::Duration::minutes(30))
    .execute(&pool)
    .await
    .unwrap();
    let past = t0 + chrono::Duration::minutes(361);
    clock.set(&pool, past).await;
    sweepers::fail_stuck_jobs(&state, past).await.unwrap();
    sweepers::release_stuck_reservations(&state, past)
        .await
        .unwrap();
    assert_eq!(job_status(&pool, &job).await, "failed");
    // The page that was in flight finishes: discarded, never an error.
    assert_eq!(
        lifecycle::page_done(
            &pool,
            &job,
            2,
            lifecycle::PageEnd::Succeeded,
            &page_result(),
            past
        )
        .await
        .unwrap(),
        lifecycle::Settled::JobClosed
    );
    let free_api = ledger::buckets(&pool, &user)
        .await
        .unwrap()
        .into_iter()
        .find(|b| b.view.source == Source::FreeApi)
        .unwrap()
        .view;
    assert_eq!(
        (free_api.used, free_api.reserved),
        (0, 0),
        "the read page is refunded and the rest released"
    );
    assert_eq!(
        ledger::reconcile(&pool, &user).await.unwrap(),
        Vec::<String>::new()
    );
}

/// A finalize a worker holds under a live lease (assembling, extracting and
/// rendering a long job, settling no page meanwhile) is progress: the
/// stuck-job sweeper leaves its job alone, and fails it once the lease is no
/// longer renewed.
#[tokio::test]
async fn a_finalize_held_under_a_live_lease_keeps_the_stuck_job_sweeper_away() {
    let Some(env) = common::env(true).await else {
        return;
    };
    let (pool, clock, state) = (env.pool.clone(), env.clock.clone(), env.state.clone());
    let _serial = SERIAL.lock().await;
    isolate(&pool).await;
    let config = lanes_config();
    let t0 = day_base(7);
    clock.set(&pool, t0).await;
    let user = common::unique("qlive_");
    let job = admitted(&pool, &user, 2, t0, chrono::Duration::hours(6)).await;
    for page in [1, 2] {
        lifecycle::page_done(
            &pool,
            &job,
            page,
            lifecycle::PageEnd::Succeeded,
            &page_result(),
            t0,
        )
        .await
        .unwrap();
    }
    sqlx::query(
        r#"UPDATE "OcrPageTask" SET status = 'succeeded', "firstLeasedAt" = $2, attempts = 1 WHERE "jobId" = $1 AND stage = 'page'"#,
    )
    .bind(&job)
    .bind(t0)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        queue::enqueue_finalize(&pool, Some(&job), t0, 1)
            .await
            .unwrap(),
        1
    );
    let finalize = queue::lease_job(&pool, &config, "worker-q", &job, 1, LEASE, t0)
        .await
        .unwrap();
    assert_eq!(finalize.len(), 1);
    // Forty minutes in, the finalize's worker is still renewing its lease.
    let renewed = t0 + chrono::Duration::minutes(38);
    clock.set(&pool, renewed).await;
    assert!(
        queue::heartbeat(&pool, &finalize[0].id, "worker-q", LEASE, renewed)
            .await
            .unwrap()
    );
    clock.set(&pool, t0 + chrono::Duration::minutes(40)).await;
    sweepers::fail_stuck_jobs(&state, t0 + chrono::Duration::minutes(40))
        .await
        .unwrap();
    assert_eq!(
        job_status(&pool, &job).await,
        "running",
        "the finalize is running"
    );
    // The worker died: its lease ran out (on the database's clock, which
    // every lease runs on) and nothing moved for 30 minutes.
    sqlx::query(
        r#"UPDATE "OcrPageTask" SET "leaseExpiresAt" = $2 - interval '1 second' WHERE id = $1"#,
    )
    .bind(&finalize[0].id)
    .bind(t0 + chrono::Duration::minutes(50))
    .execute(&pool)
    .await
    .unwrap();
    clock.set(&pool, t0 + chrono::Duration::minutes(50)).await;
    sweepers::fail_stuck_jobs(&state, t0 + chrono::Duration::minutes(50))
        .await
        .unwrap();
    assert_eq!(job_status(&pool, &job).await, "failed");
    assert_eq!(
        ledger::reconcile(&pool, &user).await.unwrap(),
        Vec::<String>::new()
    );
}

/// Leases run on the database's clock, whatever clock each worker has. A
/// worker whose clock runs hours ahead used to see every live lease as
/// expired and take it (and its sweeper failed tasks still being read); a
/// worker whose clock runs behind leased and renewed into the past, so
/// anyone could take its tasks, or into the far future, so a dead worker's
/// task waited hours. Here each call carries a clock two hours off.
#[tokio::test]
async fn leases_expire_on_the_database_clock_whatever_each_worker_clock_says() {
    let Some(pool) = common::pool().await else {
        return;
    };
    let _serial = SERIAL.lock().await;
    isolate(&pool).await;
    let config = lanes_config();
    let real = wf_foundation::time::now();
    let (behind, ahead) = (
        real - chrono::Duration::hours(2),
        real + chrono::Duration::hours(2),
    );
    let user = common::unique("qskew_");
    pay(&pool, &user, real).await;
    // Queued long enough ago to be due on every clock here.
    let job = job(&pool, &user, 2, real - chrono::Duration::hours(3)).await;
    let leased = queue::lease_job(&pool, &config, "worker-behind", &job, 2, LEASE, behind)
        .await
        .unwrap();
    assert_eq!(leased.len(), 2);
    let (last_try, renewed) = (&leased[0].id, &leased[1].id);

    // Live leases stay with their worker, on any other worker's clock.
    for (thief, clock) in [
        ("worker-ahead", ahead),
        ("worker-true", real),
        ("worker-behind-2", behind),
    ] {
        assert!(
            queue::lease_job(&pool, &config, thief, &job, 2, LEASE, clock)
                .await
                .unwrap()
                .is_empty(),
            "{thief} takes a live lease"
        );
    }
    let mut conn = pool.acquire().await.unwrap();
    assert!(
        queue::candidates(&mut conn, Some(&job), 10)
            .await
            .unwrap()
            .is_empty(),
        "no live lease is a candidate"
    );
    drop(conn);
    // A sweeper whose clock runs ahead leaves a live task on its last attempt alone.
    sqlx::query(r#"UPDATE "OcrPageTask" SET attempts = "maxAttempts" WHERE id = $1"#)
        .bind(last_try)
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        !queue::exhausted(&pool, ahead, 1_000)
            .await
            .unwrap()
            .iter()
            .any(|(j, _, _)| *j == job),
        "a live lease is never failed as exhausted"
    );
    // A heartbeat from a clock behind still renews from the database's now.
    assert!(
        queue::heartbeat(&pool, renewed, "worker-behind", LEASE, behind)
            .await
            .unwrap()
    );
    assert!(
        queue::lease_job(&pool, &config, "worker-ahead", &job, 2, LEASE, ahead)
            .await
            .unwrap()
            .is_empty()
    );

    // Expiry: both leases renewed for one second (one from a clock ahead,
    // which used to keep it alive for two more hours), then let run out.
    let second = Duration::from_secs(1);
    assert!(
        queue::heartbeat(&pool, last_try, "worker-behind", second, behind)
            .await
            .unwrap()
    );
    assert!(
        queue::heartbeat(&pool, renewed, "worker-behind", second, ahead)
            .await
            .unwrap()
    );
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    // The exhausted-task sweeper settles the last try, on a clock behind.
    assert_eq!(
        queue::exhausted(&pool, behind, 1_000)
            .await
            .unwrap()
            .into_iter()
            .filter(|(j, _, _)| *j == job)
            .count(),
        1
    );
    // Another worker re-leases the other, on a clock behind too.
    let retaken = queue::lease_job(&pool, &config, "worker-behind-2", &job, 2, LEASE, behind)
        .await
        .unwrap();
    assert_eq!(
        retaken.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
        [renewed.as_str()]
    );
    assert_eq!(
        retaken[0].attempts, 2,
        "the expired lease spent its attempt"
    );
    isolate(&pool).await;
}

/// Every other queue decision runs on the database's clock too (QF-2434 left
/// them on the caller's): when a task is due after a retry's backoff or a
/// shutdown's hand-back, the pages-per-minute window and the free tier's UTC
/// day. A worker whose clock ran hours behind its peers retried at once,
/// handed back tasks due hours ago and saw new tasks as not due; one ahead
/// held a retried or handed-back task for hours from its peers, started a
/// free person's next pages in the same minute (the window was its own
/// minute, the stamps a peer's) and recorded free spend on the next UTC day,
/// so the cap did not hold today. Here two workers take turns, one in sync
/// and one whose clock is 13 or 5 hours either side (each order, each on a
/// database day of its own): every decision is the one in-sync workers make.
#[tokio::test]
async fn due_times_retries_the_minute_and_the_free_day_ignore_the_worker_clock() {
    let mut config = lanes_config();
    config.queue.free_daily_cost_cap_micro_usd = Some(1_000_000);
    let Some((pool, clock)) = common::clocked_pool().await else {
        return;
    };
    let _serial = SERIAL.lock().await;
    isolate(&pool).await;
    let runs = [-13_i64, -5, 5, 13]
        .into_iter()
        .flat_map(|hours| [(hours, true), (hours, false)])
        .chain([(0, true)]);
    for (run, (skew_hours, skewed_first)) in runs.enumerate() {
        // Worker A makes the odd steps, worker B the even ones; one of them
        // runs `skew_hours` off.
        let off = chrono::Duration::hours(skew_hours);
        let (a, b) = if skewed_first {
            (off, chrono::Duration::zero())
        } else {
            (chrono::Duration::zero(), off)
        };
        let case = format!(
            "worker {} {skew_hours} hours off",
            if skewed_first { "A" } else { "B" }
        );
        // The database's noon of a day of this run's own.
        let t0 = day_base(9 + run as i64);
        let at = |seconds: i64| t0 + chrono::Duration::seconds(seconds);
        // A lease at `seconds` on the database's clock, from a worker whose
        // clock is `skew` off it.
        let lease_at = |seconds: i64, skew: chrono::Duration| {
            let (pool, clock, config) = (&pool, &clock, &config);
            async move {
                clock.set(pool, at(seconds)).await;
                queue::lease(pool, config, "worker-q", 50, LEASE, at(seconds) + skew)
                    .await
                    .unwrap()
            }
        };
        let mut decisions = Vec::new();
        let free = common::unique("qskewfree_");
        job(&pool, &free, 15, at(-60)).await;
        // Ten pages a minute without a purchase.
        let first = lease_at(0, a).await;
        assert_eq!(first.len(), 10, "{case}: the first lease");
        decisions.push(first.len());
        // One fails and retries after two minutes; the rest finish.
        assert!(
            queue::retry(
                &pool,
                &first[0].id,
                "worker-q",
                "engine_unavailable",
                Duration::from_secs(120),
                at(1) + a
            )
            .await
            .unwrap()
        );
        complete(&pool, &first[1..], at(1) + a).await;
        // Still the same minute, and the retry is not due.
        decisions.push(lease_at(30, b).await.len());
        // The next minute: the five other pages; the retry still waits.
        let next = lease_at(61, a).await;
        decisions.push(next.len());
        assert!(next.iter().all(|t| t.id != first[0].id), "{case}: {next:?}");
        complete(&pool, &next, at(62) + a).await;
        // Its backoff over, the retry runs (it does not count again).
        let retried = lease_at(125, b).await;
        decisions.push(retried.len());
        // A shutdown hands it back: due at once, for any worker.
        if let Some(task) = retried.first() {
            assert!(
                queue::hand_back(&pool, &task.id, "worker-q", at(126) + a)
                    .await
                    .unwrap()
            );
        }
        let again = lease_at(127, b).await;
        decisions.push(again.len());
        complete(&pool, &again, at(128) + b).await;
        // The free tier's cap: today's free spend (on the database's day)
        // reaches it, so free work waits for the database's next day.
        clock.set(&pool, at(130)).await;
        spend::record(
            &pool,
            &common::unique("qskewspend_"),
            "read",
            true,
            10,
            1_000_000,
            at(130) + a,
        )
        .await
        .unwrap();
        let capped = common::unique("qskewcap_");
        job(&pool, &capped, 3, at(131)).await;
        decisions.push(lease_at(135, b).await.len());
        let tomorrow = spend::next_day(t0) + chrono::Duration::minutes(1);
        clock.set(&pool, tomorrow).await;
        let resumed = queue::lease(&pool, &config, "worker-q", 50, LEASE, tomorrow + a)
            .await
            .unwrap();
        decisions.push(resumed.len());
        complete(&pool, &resumed, tomorrow + a).await;
        assert_eq!(decisions, [10, 0, 5, 1, 1, 0, 3], "{case}");
        isolate(&pool).await;
    }
    clock.reset();
}

/// The ranking the lease used before it read candidates through the
/// queued-task index: every runnable task, ranked per person and page start
/// (a lease expired on the database's clock, as every lease is).
const EVERY_RUNNABLE_RANKED: &str = r#"SELECT id FROM (
     SELECT id, ROW_NUMBER() OVER (PARTITION BY "userId", (stage = 'page' AND "firstLeasedAt" IS NULL)
       ORDER BY "availableAt" - make_interval(secs => priority * $3::float8), "pageNo", id) AS n
     FROM "OcrPageTask"
     WHERE ((status = 'queued' AND "availableAt" <= $1) OR (status = 'leased' AND "leaseExpiresAt" <= $1))
       AND attempts < "maxAttempts" AND ($4::text IS NULL OR "jobId" = $4)) runnable
   WHERE n <= $2 ORDER BY id"#;

/// The lease reads each person's first tasks through the queued-task index
/// (a skip-scan per person, page start and priority) instead of ranking the
/// whole queue (220 ms with an on-disk sort at 95,000 queued tasks). On
/// random queues its candidates are exactly the ones the full ranking picks.
#[tokio::test]
async fn lease_candidates_read_through_the_index_match_ranking_every_runnable_task() {
    let Some((pool, clock)) = common::clocked_pool().await else {
        return;
    };
    let _serial = SERIAL.lock().await;
    isolate(&pool).await;
    let t0 = day_base(8);
    // The database's clock reads t0 (and runs on by the test's few seconds).
    clock.set(&pool, t0).await;
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    // Leases end around the database's clock (t0), at least a minute either
    // side of it, so none expires while the test runs.
    let users: Vec<String> = (0..6).map(|_| common::unique("qcand_")).collect();
    let mut jobs = Vec::new();
    for user in &users {
        for _ in 0..2 {
            jobs.push((job(&pool, user, 0, t0).await, user.clone()));
        }
    }
    for n in 1..=400 {
        let (job_id, user) = &jobs[next(jobs.len() as u64) as usize];
        let stage = ["page", "page", "page", "page", "intake", "finalize"][next(6) as usize];
        let status = [
            "queued",
            "queued",
            "queued",
            "queued",
            "leased",
            "succeeded",
        ][next(6) as usize];
        let first_leased = (next(5) < 2).then(|| t0 - chrono::Duration::minutes(10));
        let lease_ends = (status == "leased").then(|| {
            let seconds = 60 + next(240) as i64;
            t0 + chrono::Duration::seconds(if next(2) == 0 { -seconds } else { seconds })
        });
        let available = t0 + chrono::Duration::seconds(next(3_600) as i64 - 3_000);
        sqlx::query(
            r#"INSERT INTO "OcrPageTask" (id, "jobId", "userId", "pageNo", stage, status, attempts, "maxAttempts", priority, "availableAt",
                 "firstLeasedAt", "leaseOwner", "leaseExpiresAt", payload, "createdAt", "updatedAt")
               VALUES ($1, $2, $3, $4, $5, $6, $7, 5, $8, $9, $10, $11, $12, '{}'::jsonb, $9, $9)"#,
        )
        .bind(common::unique("ocrtask_qc"))
        .bind(job_id)
        .bind(user)
        .bind(n)
        .bind(stage)
        .bind(status)
        .bind([0, 0, 1, 2, 5][next(5) as usize])
        .bind(next(3) as i32)
        .bind(available)
        .bind(first_leased)
        .bind(lease_ends.map(|_| "worker-q"))
        .bind(lease_ends)
        .execute(&pool)
        .await
        .unwrap();
    }
    let mut conn = pool.acquire().await.unwrap();
    for limit in [1, 2, 4, 7, 50] {
        for job_id in [None, Some(jobs[3].0.as_str())] {
            let mut read: Vec<String> = queue::candidates(&mut conn, job_id, limit)
                .await
                .unwrap()
                .into_iter()
                .map(|c| c.id)
                .collect();
            read.sort();
            let ranked: Vec<String> = sqlx::query_scalar(EVERY_RUNNABLE_RANKED)
                .bind(t0)
                .bind(limit)
                .bind(wf_ocr::fairness::PRIORITY_STEP_SECONDS as f64)
                .bind(job_id)
                .fetch_all(&mut *conn)
                .await
                .unwrap();
            assert!(!ranked.is_empty());
            assert_eq!(read, ranked, "limit {limit}, job {job_id:?}");
        }
    }
    drop(conn);
    isolate(&pool).await;
}

/// Counts the statements sqlx runs on each thread (`sqlx::query` events).
/// Installed once as the process's subscriber (a thread-scoped one can miss
/// events whose callsites other tests' threads registered first); each test
/// reads its own thread's count with [`queries_on_this_thread`].
struct QueryCounter(std::sync::Mutex<std::collections::HashMap<std::thread::ThreadId, usize>>);

static QUERY_COUNTER: std::sync::OnceLock<&'static QueryCounter> = std::sync::OnceLock::new();

/// Starts counting this thread's statements from zero.
fn count_queries() {
    let counter = QUERY_COUNTER.get_or_init(|| {
        let counter: &'static QueryCounter = Box::leak(Box::new(QueryCounter(Default::default())));
        tracing::subscriber::set_global_default(Forward(counter))
            .expect("the only subscriber of this test binary");
        counter
    });
    queries_on_this_thread_of(counter);
}

/// The statements this thread ran since the last call (or [`count_queries`]).
fn queries_on_this_thread() -> usize {
    queries_on_this_thread_of(QUERY_COUNTER.get().expect("count_queries first"))
}

fn queries_on_this_thread_of(counter: &QueryCounter) -> usize {
    counter
        .0
        .lock()
        .unwrap()
        .remove(&std::thread::current().id())
        .unwrap_or(0)
}

/// The installed subscriber: forwards to the leaked [`QueryCounter`].
struct Forward(&'static QueryCounter);

impl tracing::Subscriber for Forward {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.target() == "sqlx::query"
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        if event.metadata().target() == "sqlx::query" {
            *self
                .0
                .0
                .lock()
                .unwrap()
                .entry(std::thread::current().id())
                .or_default() += 1;
        }
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test]
async fn a_refused_person_costs_one_query_until_the_refusal_is_rechecked() {
    use wf_ocr::free_grant::{REFUSAL_RECHECK_MINUTES, Visit, on_visit};
    let Some(_pool) = common::pool().await else {
        return;
    };
    let config = lanes_config();
    let holder = common::env_with(true, config.clone()).await.unwrap();
    let now = wf_foundation::time::now();
    assert_eq!(
        on_visit(
            &holder.pool,
            &config,
            &holder.user,
            &holder.email,
            true,
            now
        )
        .await
        .unwrap(),
        Visit::Granted
    );
    // Another account signs in with the address that already holds a grant.
    let other = common::env_with(true, config.clone()).await.unwrap();
    count_queries();
    let queries = |visit: Visit| (visit, queries_on_this_thread());
    let visit = |email: String, at: NaiveDateTime| {
        let (pool, user, config) = (other.pool.clone(), other.user.clone(), config.clone());
        async move {
            on_visit(&pool, &config, &user, &email, true, at)
                .await
                .unwrap()
        }
    };
    // The refusal is stamped and compared on the database's clock: it is
    // made `minutes` old there, as time passing would (moving the test clock
    // would add its own statement to every request counted here).
    let refused_ago = |minutes: i64| {
        let (pool, user) = (other.pool.clone(), other.user.clone());
        async move {
            sqlx::query(
                r#"UPDATE "OcrPageAccount" SET "freeGrantRefusedAt" = (statement_timestamp() AT TIME ZONE 'UTC') - make_interval(mins => $2)
                   WHERE "userId" = $1"#,
            )
            .bind(user)
            .bind(minutes as i32)
            .execute(&pool)
            .await
            .unwrap();
            queries_on_this_thread();
        }
    };
    let (first, checked) = queries(visit(holder.email.clone(), now).await);
    assert_eq!(first, Visit::Refused);
    assert!(
        checked >= 4,
        "the first visit runs the whole check: {checked}"
    );
    // Every later request within the window: one read.
    for minutes in [0, 1, REFUSAL_RECHECK_MINUTES - 1] {
        refused_ago(minutes).await;
        let at = now + chrono::Duration::minutes(minutes);
        assert_eq!(
            queries(visit(holder.email.clone(), at).await),
            (Visit::Refused, 1),
            "{minutes} minutes later"
        );
    }
    // After the window the check runs again (still refused).
    refused_ago(REFUSAL_RECHECK_MINUTES + 1).await;
    let later = now + chrono::Duration::minutes(REFUSAL_RECHECK_MINUTES + 1);
    let (again, rechecked) = queries(visit(holder.email.clone(), later).await);
    assert_eq!(again, Visit::Refused);
    assert!(rechecked >= 4, "{rechecked}");
    // A refusal is for the address it was made for: another verified
    // address is checked at once.
    assert_eq!(visit(other.email.clone(), later).await, Visit::Granted);
}

/// Links a Google sign-in account to the person, as sign-in records it.
async fn link_google(env: &common::Env, subject: &str) {
    sqlx::query(
        r#"INSERT INTO "OAuthVerifiedDeletionEmail" ("providerId", "accountId", "emailHash") VALUES ('google', $1, $2)
           ON CONFLICT DO NOTHING"#,
    )
    .bind(subject)
    .bind(common::unique("hash_"))
    .execute(&env.pool)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO "account" (id, "accountId", "providerId", "userId", "createdAt", "updatedAt")
           VALUES ($1, $2, 'google', $3, now(), now())"#,
    )
    .bind(common::unique("acc_"))
    .bind(subject)
    .bind(&env.user)
    .execute(&env.pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn a_granted_person_without_google_costs_one_statement_and_a_later_link_is_caught() {
    use wf_ocr::free_grant::{Visit, on_visit};
    let Some(_pool) = common::pool().await else {
        return;
    };
    let config = lanes_config();
    let person = common::env_with(true, config.clone()).await.unwrap();
    let now = wf_foundation::time::now();
    let visit = || {
        on_visit(
            &person.pool,
            &config,
            &person.user,
            &person.email,
            true,
            now,
        )
    };
    assert_eq!(visit().await.unwrap(), Visit::Granted);
    count_queries();
    let statements = |visit: Visit| (visit, queries_on_this_thread());
    // Granted, no Google account: one statement per request (two before).
    for _ in 0..3 {
        assert_eq!(
            statements(visit().await.unwrap()),
            (Visit::AlreadyGranted, 1)
        );
    }
    // A Google account linked later is caught on the very next request and
    // recorded on the grant, so no other account gets a grant with it.
    let subject = common::unique("google-sub-");
    link_google(&person, &subject).await;
    queries_on_this_thread();
    assert_eq!(
        statements(visit().await.unwrap()),
        (Visit::AlreadyGranted, 2)
    );
    let recorded: Option<String> =
        sqlx::query_scalar(r#"SELECT "googleSubHash" FROM "OcrFreeGrant" WHERE "userId" = $1"#)
            .bind(&person.user)
            .fetch_one(&person.pool)
            .await
            .unwrap();
    assert_eq!(recorded, Some(ledger::google_subject_hash(&subject)));
    queries_on_this_thread();
    assert_eq!(
        statements(visit().await.unwrap()),
        (Visit::AlreadyGranted, 1)
    );
    let other = common::env_with(true, config.clone()).await.unwrap();
    link_google(&other, &subject).await;
    assert_eq!(
        on_visit(&other.pool, &config, &other.user, &other.email, true, now)
            .await
            .unwrap(),
        Visit::Refused
    );
    assert!(
        ledger::buckets(&other.pool, &other.user)
            .await
            .unwrap()
            .is_empty()
    );
}

/// What one API server's job, key and dedupe window did on the database's
/// timeline (hours after the job was created there).
#[derive(Debug, PartialEq)]
struct SkewedServer {
    /// The job's `createdAt` within a minute of the database's clock.
    created_on_the_database_clock: bool,
    /// `updatedAt`, `inputExpiresAt` and `retentionExpiresAt` after `createdAt`.
    stamps_after_creation: (i64, i64, i64),
    /// The same request with its key at 23 h and at 25 h: replayed?
    replayed: (bool, bool),
    /// `GET /jobs/{id}`'s `result.expired` at 23 h and at 25 h.
    expired: (bool, bool),
    /// The retention sweeper deleted the job's content by 23 h, by 25 h.
    content_deleted: (bool, bool),
    /// A page the worker settled is reused at 23 h, at 25 h.
    reused: (bool, bool),
    /// The never-leased job's status after the stuck-job sweeper at 47 h, 49 h.
    waiting: (String, String),
}

/// Every time an API server (or a worker) writes for another process to
/// compare later is set on the database's clock (`queue::DB_NOW`): a job's
/// `createdAt` (the 48-hour wait limit), `updatedAt`, `inputExpiresAt` and
/// `retentionExpiresAt` (retention), an `Idempotency-Key`'s expiry and lease,
/// and a settled page's dedupe window. An API server 5 hours behind or ahead
/// of the database (the router runs on the real clock; the test moves the
/// database's) behaves exactly as one in sync: the stamps, the key's replay,
/// the result's expiry, retention, dedupe and the wait limit all fall at the
/// same database time. On the previous code the skewed servers stamped their
/// own clock: replays ran 5 hours long or short, retention and the wait limit
/// moved by 5 hours, and the dedupe window with the worker's clock.
#[tokio::test]
async fn an_api_server_hours_off_creates_jobs_keys_and_dedupe_windows_on_the_database_clock() {
    use axum::http::StatusCode;
    use common::{Auth, Payload};
    use serde_json::json;
    let Some(env) = common::env(true).await else {
        return;
    };
    let (pool, clock, state) = (env.pool.clone(), env.clock.clone(), env.state.clone());
    let _serial = SERIAL.lock().await;
    let hours = chrono::Duration::hours;
    let minutes = chrono::Duration::minutes;
    const PDF: &[u8] = b"%PDF-1.7\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n";
    let post = |key: String| {
        let env = &env;
        async move {
            let reply = env
                .call(
                    "POST",
                    "/api/ocr/v1/jobs",
                    Auth::Session,
                    Some(&key),
                    Payload::Upload {
                        options: json!({ "save_history": false }),
                        name: "scan.pdf",
                        bytes: PDF,
                    },
                )
                .await;
            assert_eq!(reply.status, StatusCode::ACCEPTED, "{}", reply.body);
            let replayed = reply
                .headers
                .get("idempotent-replayed")
                .is_some_and(|value| value == "true");
            (reply.body["id"].as_str().unwrap().to_owned(), replayed)
        }
    };
    let expired = |id: String| {
        let env = &env;
        async move {
            let reply = env
                .call(
                    "GET",
                    &format!("/api/ocr/v1/jobs/{id}"),
                    Auth::Session,
                    None,
                    Payload::Empty,
                )
                .await;
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
            reply.body["result"]["expired"].as_bool().unwrap()
        }
    };
    let deleted = |id: String| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, Option<NaiveDateTime>>(
                r#"SELECT "contentDeletedAt" FROM "OcrJob" WHERE id = $1"#,
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap()
            .is_some()
        }
    };
    // Retention passes at `at` until `job` is gone or nothing else is due
    // (rows other test binaries left are swept too, a batch at a time).
    let sweep = |job: String, at: NaiveDateTime| {
        let (state, pool, clock) = (state.clone(), pool.clone(), clock.clone());
        let deleted = &deleted;
        async move {
            clock.set(&pool, at).await;
            for _ in 0..200 {
                if deleted(job.clone()).await {
                    break;
                }
                if sweepers::retention(&state, at).await.unwrap().jobs == 0 {
                    break;
                }
            }
            deleted(job).await
        }
    };
    let status = |job: String| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, String>(r#"SELECT status FROM "OcrJob" WHERE id = $1"#)
                .bind(job)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    let mut seen = Vec::new();
    // The database's clock minus the API server's: in sync, the server 5
    // hours behind, the server 5 hours ahead.
    for skew in [0, 5, -5] {
        isolate(&pool).await;
        let server = wf_foundation::time::now();
        let created_at = server + hours(skew);
        clock.set(&pool, created_at).await;
        let key = common::unique("skew-key-");
        let (job, first) = post(key.clone()).await;
        assert!(!first);
        let (created, updated, input, retention): (
            NaiveDateTime,
            NaiveDateTime,
            NaiveDateTime,
            NaiveDateTime,
        ) = sqlx::query_as(
            r#"SELECT "createdAt", "updatedAt", "inputExpiresAt", "retentionExpiresAt" FROM "OcrJob" WHERE id = $1"#,
        )
        .bind(&job)
        .fetch_one(&pool)
        .await
        .unwrap();
        let created_on_the_database_clock = (created - created_at).num_seconds().abs() < 60;
        // A page of another job, settled by a worker on the server's clock.
        let (read, _) = post(common::unique("skew-read-")).await;
        let admitted =
            lifecycle::admit_pages(&pool, &read, 1, 10, created_at + hours(6), created_at)
                .await
                .unwrap();
        assert!(
            matches!(admitted, lifecycle::Admitted::Ready { pages: 1, .. }),
            "{admitted:?}"
        );
        let result = lifecycle::PageResult {
            kind: Some("scanned".into()),
            result_key: Some(format!(
                "ocr/{}/{read}/stages/1/page-{}",
                env.user,
                "ab".repeat(32)
            )),
            ..lifecycle::PageResult::default()
        };
        lifecycle::page_done(
            &pool,
            &read,
            1,
            lifecycle::PageEnd::Succeeded,
            &result,
            server,
        )
        .await
        .unwrap();
        let hash = common::unique("skew-hash-");
        wf_ocr::dedupe::record(&pool, &read, 1, &hash)
            .await
            .unwrap();
        let reused = |at: NaiveDateTime| {
            let (pool, clock, user, hash) =
                (pool.clone(), clock.clone(), env.user.clone(), hash.clone());
            async move {
                clock.set(&pool, at).await;
                wf_ocr::dedupe::find(&pool, &user, &hash, "ocrjob_other", 1)
                    .await
                    .unwrap()
                    .is_some()
            }
        };
        let mut outcome = SkewedServer {
            created_on_the_database_clock,
            stamps_after_creation: (
                (updated - created).num_minutes(),
                (input - created).num_minutes(),
                (retention - created).num_minutes(),
            ),
            replayed: (false, false),
            expired: (false, false),
            content_deleted: (false, false),
            reused: (false, false),
            waiting: (String::new(), String::new()),
        };
        // 30 minutes on (inside the one-hour retention, QF-5950, and the 24-hour key and page-reuse windows): the key
        // replays, the result is kept, the page reused.
        outcome.reused.0 = reused(created_at + minutes(30)).await;
        let (again, replayed) = post(key.clone()).await;
        outcome.replayed.0 = replayed && again == job;
        outcome.expired.0 = expired(job.clone()).await;
        outcome.content_deleted.0 = sweep(job.clone(), created_at + minutes(30)).await;
        // 25 hours on: past retention (one hour) and past the 24-hour key and page-reuse windows: the key is forgotten,
        // the result gone, no reuse.
        outcome.reused.1 = reused(created_at + hours(25)).await;
        let (again, replayed) = post(key.clone()).await;
        outcome.replayed.1 = replayed || again == job;
        outcome.expired.1 = expired(job.clone()).await;
        outcome.content_deleted.1 = sweep(job.clone(), created_at + hours(25)).await;
        // The job never had a turn: it waits until 48 hours after creation.
        for (at, slot) in [(47, 0), (49, 1)] {
            clock.set(&pool, created_at + hours(at)).await;
            sweepers::fail_stuck_jobs(&state, created_at + hours(at))
                .await
                .unwrap();
            let now = status(job.clone()).await;
            if slot == 0 {
                outcome.waiting.0 = now;
            } else {
                outcome.waiting.1 = now;
            }
        }
        seen.push((skew, outcome));
    }
    clock.reset();
    let in_sync = SkewedServer {
        created_on_the_database_clock: true,
        stamps_after_creation: (0, 60, 60),
        replayed: (true, false),
        expired: (false, true),
        content_deleted: (false, true),
        reused: (true, false),
        waiting: ("queued".into(), "failed".into()),
    };
    let expected: Vec<(i64, &SkewedServer)> = [0, 5, -5]
        .into_iter()
        .map(|skew| (skew, &in_sync))
        .collect();
    let seen: Vec<(i64, &SkewedServer)> = seen
        .iter()
        .map(|(skew, outcome)| (*skew, outcome))
        .collect();
    assert_eq!(
        seen, expected,
        "(the database's clock minus the server's, what it did)"
    );
}

/// A running guest job (the guest owner's user id, the guest's own id) with
/// `pages` queued page tasks, due at `at`.
async fn guest_job(pool: &PgPool, guest: &str, pages: i32, at: NaiveDateTime) -> String {
    let id = job(pool, wf_foundation::studio_guest::GUEST_OWNER_USER_ID, pages, at).await;
    sqlx::query(r#"UPDATE "OcrJob" SET "guestId" = $2 WHERE id = $1"#)
        .bind(&id)
        .bind(guest)
        .execute(pool)
        .await
        .unwrap();
    id
}

/// QF-4741 (security assessment 2026-11-10 WF-88): every guest job carries
/// the guest owner's user id, yet each guest is its own person to the
/// queue: one guest's long backlog never holds another guest's first page,
/// and the guest owner (every guest at once) is never paused by the
/// account spend alert.
#[tokio::test]
async fn each_guest_is_its_own_person_to_the_queue_and_the_guest_owner_is_never_paused() {
    let Some((pool, clock)) = common::clocked_pool().await else {
        return;
    };
    let _serial = SERIAL.lock().await;
    isolate(&pool).await;
    let config = lanes_config();
    let t0 = day_base(9);
    let busy = common::unique("gbusy");
    let other = common::unique("gother");
    let busy_job = guest_job(&pool, &busy, 30, t0 - chrono::Duration::minutes(10)).await;
    let other_job = guest_job(&pool, &other, 2, t0).await;
    let leased = lease(&pool, &clock, &config, 4, t0).await;
    assert!(
        leased.iter().any(|t| t.job_id == other_job),
        "the second guest's page leases beside the first guest's backlog: {leased:?}"
    );
    assert!(leased.iter().any(|t| t.job_id == busy_job));
    // Tasks keep the guest owner's user id for the lifecycle.
    assert!(
        leased
            .iter()
            .all(|t| t.user_id == wf_foundation::studio_guest::GUEST_OWNER_USER_ID)
    );
    complete(&pool, &leased, t0).await;
    isolate(&pool).await;

    // The spend alert: the guest owner's cost per page is far above the
    // mode's average, but it is never paused.
    let normal: Vec<String> = (0..4).map(|_| common::unique("gnormal_")).collect();
    for user in &normal {
        spend::record(&pool, user, "read", false, 100, 100 * 2_000, t0)
            .await
            .unwrap();
    }
    spend::record(
        &pool,
        wf_foundation::studio_guest::GUEST_OWNER_USER_ID,
        "read",
        true,
        40,
        40 * 25_000,
        t0,
    )
    .await
    .unwrap();
    let alerts = spend::review_spend(&pool, t0).await.unwrap();
    assert!(
        alerts
            .iter()
            .all(|a| a.user_id != wf_foundation::studio_guest::GUEST_OWNER_USER_ID),
        "{alerts:?}"
    );
}

/// QF-9220/QF-9221: with the default limits a person who never paid starts
/// pages as a paying person does, and one person holds at most twelve leases
/// (the rest of the pool stays for others).
#[tokio::test]
async fn free_and_paid_pages_start_alike_and_one_person_holds_at_most_twelve() {
    let Some((pool, clock)) = common::clocked_pool().await else {
        return;
    };
    let _serial = SERIAL.lock().await;
    isolate(&pool).await;
    let config = common::config();
    let t0 = day_base(9);
    let (free, paid) = (common::unique("qfree_"), common::unique("qpaid_"));
    pay(&pool, &paid, t0).await;
    job(&pool, &free, 52, t0).await;
    job(&pool, &paid, 52, t0).await;
    let first = lease(&pool, &clock, &config, 16, t0).await;
    let count = |tasks: &[queue::LeasedTask], user: &str| {
        tasks.iter().filter(|t| t.user_id == user).count()
    };
    assert_eq!(first.len(), 16);
    assert_eq!((count(&first, &free), count(&first, &paid)), (8, 8), "{first:?}");
    // Alone in the queue, one person still holds at most twelve.
    complete(&pool, &first, t0).await;
    sqlx::query(r#"UPDATE "OcrPageTask" SET status = 'canceled' WHERE "userId" = $1 AND status = 'queued'"#)
        .bind(&paid)
        .execute(&pool)
        .await
        .unwrap();
    let alone = lease(&pool, &clock, &config, 16, t0 + chrono::Duration::seconds(5)).await;
    assert_eq!(count(&alone, &free), 12, "{alone:?}");
    // Ten seconds later the free person's next pages start: no minute's hold.
    complete(&pool, &alone, t0).await;
    let next = lease(&pool, &clock, &config, 16, t0 + chrono::Duration::seconds(10)).await;
    assert_eq!(count(&next, &free), 12, "300 pages a minute for everyone: {next:?}");
}
