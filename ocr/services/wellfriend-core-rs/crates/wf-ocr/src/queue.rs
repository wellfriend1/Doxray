//! OCR's own lease queue (`OcrPageTask`, plan §10, architecture §15.2):
//! tasks are leased with `FOR UPDATE SKIP LOCKED`, renewed by a heartbeat and
//! re-leased by another worker when a lease expires (crash recovery). A task
//! runs at least once; the ledger makes its outcome exactly-once
//! ([`crate::lifecycle`]). Nothing is leased while `WELLFRIEND_OCR_ENABLED` is
//! off. Which runnable tasks a lease takes is [`crate::fairness`]'s policy
//! (pages per minute, the 25 % fair share, the free lane, the free tier's
//! daily cost cap, spend reviews; architecture §13.5, §15.2, §16).
//!
//! **One clock: the database's.** Every time this queue decides on is set and
//! compared on [`DB_NOW`], never on a worker's clock: a lease's expiry (set,
//! renewed, taken over, failed as exhausted), when a queued task is due (its
//! `availableAt`, a retry's backoff, a batch poll's wait), the pages-per-minute
//! window (`firstLeasedAt`) and the free tier's UTC day ([`crate::spend`]).
//! Workers whose clocks disagree cannot take a lease another worker is still
//! renewing (a worker minutes ahead used to see every live lease as
//! expired), keep a dead worker's lease alive, run a retry before its
//! backoff, start more pages a minute than the limit or move the free day.
//! The `now` these functions take only stamps `updatedAt`.

use std::time::Duration;

use chrono::NaiveDateTime;
use serde_json::Value;
use sqlx::{PgPool, Row};

use crate::config::OcrConfig;
use crate::error::ApiResult;
use crate::fairness::{self, Candidate, Snapshot, UserState};
use crate::secrets::{self, Sealed};

#[derive(Clone, Debug, PartialEq)]
pub struct LeasedTask {
    pub id: String,
    pub job_id: String,
    pub user_id: String,
    pub page_no: i64,
    pub stage: String,
    pub attempts: i64,
    pub payload: Value,
    /// The person had never paid when the task was leased (the free lane):
    /// its AI cost counts against the free tier's daily cap
    /// ([`crate::spend::record`]).
    pub free: bool,
}

/// The database's clock, as the naive UTC the queue's columns hold: what
/// every lease expiry, due time, pages-per-minute window and free-tier day is
/// set from and compared with (`statement_timestamp()`, so a statement that
/// waited for the lease lock reads the time it ran).
#[cfg(not(feature = "test-clock"))]
pub const DB_NOW: &str = "(statement_timestamp() AT TIME ZONE 'UTC')";

/// Test builds only (the `test-clock` feature, enabled by the test crates'
/// dev-dependencies, never by a service binary): the database's clock moved
/// by the session's `wf_ocr.clock_offset` ([`test_clock`]), so a test can run
/// on a day of its own and step through minutes and days. Unset, it is the
/// database's clock.
#[cfg(feature = "test-clock")]
pub const DB_NOW: &str = "(statement_timestamp() AT TIME ZONE 'UTC' \
    + COALESCE(NULLIF(current_setting('wf_ocr.clock_offset', true), '')::interval, interval '0'))";

/// The database's UTC day (`date`), as `OcrSpendDay.day` holds it.
pub fn db_today() -> String {
    format!("({DB_NOW})::date")
}

/// `DB_NOW` plus `seconds` (an SQL expression bound as `float8`): a lease's
/// expiry, a due time after a delay.
pub fn db_after(seconds: &str) -> String {
    format!("({DB_NOW} + make_interval(secs => {seconds}::float8))")
}

/// A lease length or a delay in seconds, for [`db_after`] (one beyond any
/// timestamp is five minutes, as before).
pub fn seconds(duration: Duration) -> f64 {
    let seconds = duration.as_secs_f64();
    if seconds <= 1e9 { seconds } else { 300.0 }
}

/// The database's clock now ([`DB_NOW`]): the `now` a sweeper pass runs on,
/// so its windows (stuck jobs, retention, expiries, purges) are the
/// database's whatever the clock of the worker running it says.
pub async fn db_now<'e, E>(executor: E) -> ApiResult<NaiveDateTime>
where
    E: sqlx::PgExecutor<'e>,
{
    Ok(sqlx::query_scalar(&format!("SELECT {DB_NOW}"))
        .fetch_one(executor)
        .await?)
}

/// The lock every lease takes for its transaction, so the limits are read
/// and applied by one worker at a time and never overshot by two.
pub const LEASE_LOCK: &str = "wellfriend-ocr-lease";

/// Leases up to `limit` runnable tasks (queued and due, or leased with an
/// expired lease and attempts left), chosen by [`crate::fairness::select`]:
/// pages per minute, the fair share, the free lane, the free tier's daily
/// cost cap and spend reviews. A task those hold back waits; none fails.
pub async fn lease(
    pool: &PgPool,
    config: &OcrConfig,
    worker: &str,
    limit: i64,
    lease: Duration,
    now: NaiveDateTime,
) -> ApiResult<Vec<LeasedTask>> {
    lease_from(pool, config, worker, None, limit, lease, now).await
}

/// [`lease`] restricted to one job: a worker that runs a synchronous
/// `/detect` job inline leases its tasks directly. The same limits apply
/// (the fair share cannot bind: only one person's tasks are candidates).
pub async fn lease_job(
    pool: &PgPool,
    config: &OcrConfig,
    worker: &str,
    job_id: &str,
    limit: i64,
    lease: Duration,
    now: NaiveDateTime,
) -> ApiResult<Vec<LeasedTask>> {
    lease_from(pool, config, worker, Some(job_id), limit, lease, now).await
}

/// Runnable on the database's clock: queued and due, or leased with an
/// expired lease.
fn runnable() -> String {
    format!(
        r#"((status = 'queued' AND "availableAt" <= {DB_NOW}) OR (status = 'leased' AND "leaseExpiresAt" <= {DB_NOW}))
    AND attempts < "maxAttempts""#
    )
}

async fn lease_from(
    pool: &PgPool,
    config: &OcrConfig,
    worker: &str,
    job_id: Option<&str>,
    limit: i64,
    lease: Duration,
    now: NaiveDateTime,
) -> ApiResult<Vec<LeasedTask>> {
    if !config.enabled || limit <= 0 {
        return Ok(Vec::new());
    }
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(LEASE_LOCK)
        .execute(&mut *tx)
        .await?;
    let candidates = candidates(&mut tx, job_id, limit).await?;
    if candidates.is_empty() {
        tx.commit().await?;
        return Ok(Vec::new());
    }
    let snapshot = snapshot(&mut tx, config, &candidates).await?;
    let picked = fairness::select(
        &candidates,
        &snapshot,
        &config.queue,
        usize::try_from(limit).unwrap_or(0),
    );
    if picked.is_empty() {
        tx.commit().await?;
        return Ok(Vec::new());
    }
    let ids: Vec<String> = picked.iter().map(|&i| candidates[i].id.clone()).collect();
    let rows = sqlx::query(&format!(
        r#"UPDATE "OcrPageTask" t SET status = 'leased', "leaseOwner" = $2, "leaseExpiresAt" = {until}, "heartbeatAt" = {DB_NOW},
             "firstLeasedAt" = COALESCE(t."firstLeasedAt", {DB_NOW}), attempts = t.attempts + 1, "updatedAt" = $1
           FROM (SELECT id FROM "OcrPageTask" WHERE id = ANY($4) AND {runnable} FOR UPDATE SKIP LOCKED) picked
           WHERE t.id = picked.id
           RETURNING t.id, t."jobId", t."userId", t."pageNo", t.stage, t.attempts, t.payload"#,
        until = db_after("$3"),
        runnable = runnable(),
    ))
    .bind(now)
    .bind(worker)
    .bind(seconds(lease))
    .bind(&ids)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tasks: Vec<LeasedTask> = rows
        .iter()
        .map(|row| {
            let mut task = leased(row);
            task.free = !snapshot.user(&task.user_id).paid;
            task
        })
        .collect();
    tasks.sort_by_key(|task| ids.iter().position(|id| *id == task.id));
    Ok(tasks)
}

/// Each person's first `limit` runnable tasks (in queue order: due time,
/// earlier per priority step, then page and id), page starts and the rest
/// apart, so a person's pages held by their minute never hide their other
/// work. These are what [`fairness::select`] chooses from.
///
/// Queued tasks are read through the partial index
/// `OcrPageTask_queued_lease_idx` (`status = 'queued'`, by person, page
/// start, priority, due time): a recursive skip-scan finds each (person, page
/// start, priority) group and takes its first `limit` due tasks in index
/// order, so a lease reads a few rows per person instead of ranking every
/// queued task (a 95,000-task backlog took 220 ms per lease with an on-disk
/// sort, under the lease lock). Within one priority the queue order is the
/// due time's, so the union of each group's first `limit` holds each
/// person's first `limit` overall; those are ranked exactly as before.
/// Expired leases are few and read directly. A lease for one job reads that
/// job's tasks only.
pub async fn candidates(
    conn: &mut sqlx::PgConnection,
    job_id: Option<&str>,
    limit: i64,
) -> ApiResult<Vec<Candidate>> {
    let mut found = owner_candidates(&mut *conn, job_id, limit).await?;
    if !found.iter().any(|c| c.user_id == GUEST_OWNER_USER_ID) {
        return Ok(found);
    }
    // QF-4741 (security assessment 2026-11-10 WF-88): every guest job has
    // the guest owner's user id, so the queue reads guests by their own
    // queue identity ([`queue_identity`]): each guest gets its own first
    // `limit` tasks, pages per minute and fair share.
    found.retain(|c| c.user_id != GUEST_OWNER_USER_ID);
    found.extend(guest_candidates(&mut *conn, job_id, limit).await?);
    Ok(found)
}

/// The guest owner's user id: every Studio guest's job carries it.
pub use wf_foundation::studio_guest::GUEST_OWNER_USER_ID;

/// The person the queue's limits are kept for (QF-4741): a task's user id,
/// or for a guest's task (the guest owner's user id) `guest:` and the
/// guest's id, so one guest's work never counts against every other guest.
pub fn queue_identity(user_id: &str, guest_id: Option<&str>, job_id: &str) -> String {
    if user_id == GUEST_OWNER_USER_ID {
        format!("guest:{}", guest_id.unwrap_or(job_id))
    } else {
        user_id.to_owned()
    }
}

/// [`queue_identity`] as SQL over an `OcrPageTask` row `t` and its job `j`
/// (joined only for the guest owner's tasks; `guest` is the bind holding
/// [`GUEST_OWNER_USER_ID`]).
fn identity_sql(guest: &str) -> String {
    format!(
        r#"CASE WHEN t."userId" = {guest} THEN 'guest:' || COALESCE(j."guestId", t."jobId") ELSE t."userId" END"#
    )
}

/// The guest owner's runnable tasks, each guest's first `limit` (page starts
/// and the rest apart), ranked as [`owner_candidates`] ranks a person's.
async fn guest_candidates(
    conn: &mut sqlx::PgConnection,
    job_id: Option<&str>,
    limit: i64,
) -> ApiResult<Vec<Candidate>> {
    let rows = sqlx::query(&format!(
        r#"SELECT id, "userId", stage, priority, "pageNo", "availableAt", started FROM (
             SELECT t.id, {identity} AS "userId", t.stage, t.priority, t."pageNo", t."availableAt", t."firstLeasedAt" IS NOT NULL AS started,
               ROW_NUMBER() OVER (PARTITION BY {identity}, (t.stage = 'page' AND t."firstLeasedAt" IS NULL)
                 ORDER BY t."availableAt" - make_interval(secs => t.priority * $2::float8), t."pageNo", t.id) AS n
             FROM (SELECT * FROM "OcrPageTask" WHERE "userId" = $4 AND ($3::text IS NULL OR "jobId" = $3) AND {runnable}) t
             LEFT JOIN "OcrJob" j ON j.id = t."jobId") ranked
           WHERE n <= $1"#,
        identity = identity_sql("$4"),
        runnable = runnable(),
    ))
    .bind(limit)
    .bind(fairness::PRIORITY_STEP_SECONDS as f64)
    .bind(job_id)
    .bind(GUEST_OWNER_USER_ID)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .iter()
        .map(|row| Candidate {
            id: row.get("id"),
            user_id: row.get("userId"),
            stage: row.get("stage"),
            priority: row.get("priority"),
            page_no: row.get("pageNo"),
            available_at: row.get("availableAt"),
            started: row.get("started"),
        })
        .collect())
}

/// [`candidates`] by the tasks' user ids (the guest owner's tasks as one person).
async fn owner_candidates(
    conn: &mut sqlx::PgConnection,
    job_id: Option<&str>,
    limit: i64,
) -> ApiResult<Vec<Candidate>> {
    let runnable = match job_id {
        Some(_) => format!(
            r#"SELECT id, "userId", stage, priority, "pageNo", "availableAt", "firstLeasedAt" FROM "OcrPageTask"
               WHERE "jobId" = $3 AND {runnable}"#,
            runnable = runnable(),
        ),
        None => format!(
            r#"WITH RECURSIVE grp(u, s, p) AS (
                 (SELECT "userId", (stage = 'page' AND "firstLeasedAt" IS NULL), priority FROM "OcrPageTask"
                  WHERE status = 'queued'
                  ORDER BY "userId", (stage = 'page' AND "firstLeasedAt" IS NULL), priority LIMIT 1)
                 UNION ALL
                 SELECT n.u, n.s, n.p FROM grp g CROSS JOIN LATERAL (
                   SELECT "userId" AS u, (stage = 'page' AND "firstLeasedAt" IS NULL) AS s, priority AS p FROM "OcrPageTask"
                   WHERE status = 'queued'
                     AND ("userId", (stage = 'page' AND "firstLeasedAt" IS NULL), priority) > (g.u, g.s, g.p)
                   ORDER BY "userId", (stage = 'page' AND "firstLeasedAt" IS NULL), priority LIMIT 1) n)
               SELECT t.* FROM grp g CROSS JOIN LATERAL (
                 SELECT id, "userId", stage, priority, "pageNo", "availableAt", "firstLeasedAt" FROM "OcrPageTask"
                 WHERE status = 'queued' AND "userId" = g.u AND (stage = 'page' AND "firstLeasedAt" IS NULL) = g.s
                   AND priority = g.p AND "availableAt" <= {DB_NOW} AND attempts < "maxAttempts"
                 ORDER BY "availableAt", "pageNo", id LIMIT $1) t
               UNION ALL
               SELECT id, "userId", stage, priority, "pageNo", "availableAt", "firstLeasedAt" FROM "OcrPageTask"
               WHERE status = 'leased' AND "leaseExpiresAt" <= {DB_NOW} AND attempts < "maxAttempts" AND $3::text IS NULL"#,
        ),
    };
    let rows = sqlx::query(&format!(
        r#"SELECT id, "userId", stage, priority, "pageNo", "availableAt", started FROM (
             SELECT id, "userId", stage, priority, "pageNo", "availableAt", "firstLeasedAt" IS NOT NULL AS started,
               ROW_NUMBER() OVER (PARTITION BY "userId", (stage = 'page' AND "firstLeasedAt" IS NULL)
                 ORDER BY "availableAt" - make_interval(secs => priority * $2::float8), "pageNo", id) AS n
             FROM ({runnable}) runnable) ranked
           WHERE n <= $1"#
    ))
    .bind(limit)
    .bind(fairness::PRIORITY_STEP_SECONDS as f64)
    .bind(job_id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .iter()
        .map(|row| Candidate {
            id: row.get("id"),
            user_id: row.get("userId"),
            stage: row.get("stage"),
            priority: row.get("priority"),
            page_no: row.get("pageNo"),
            available_at: row.get("availableAt"),
            started: row.get("started"),
        })
        .collect())
}

/// What [`fairness::select`] needs: each candidate person's lane, review
/// and holdings, every live lease, and whether the free tier's cap is reached.
async fn snapshot(
    conn: &mut sqlx::PgConnection,
    config: &OcrConfig,
    candidates: &[Candidate],
) -> ApiResult<Snapshot> {
    let mut users: Vec<String> = candidates.iter().map(|c| c.user_id.clone()).collect();
    users.sort();
    users.dedup();
    let mut snapshot = Snapshot::default();
    let rows = sqlx::query(
        r#"SELECT u."userId",
             wellfriend_ocr_paid_lane(u."userId") AS paid,
             EXISTS (SELECT 1 FROM "OcrPageAccount" a WHERE a."userId" = u."userId" AND a."spendReviewAt" IS NOT NULL) AS review
           FROM UNNEST($1::text[]) AS u("userId")"#,
    )
    .bind(&users)
    .fetch_all(&mut *conn)
    .await?;
    for row in &rows {
        snapshot.users.insert(
            row.get("userId"),
            UserState {
                paid: row.get("paid"),
                under_review: row.get("review"),
                ..UserState::default()
            },
        );
    }
    // Live leases and page starts by queue identity (QF-4741): each guest apart.
    let live = sqlx::query(&format!(
        r#"SELECT {identity} AS "userId", COUNT(*) AS n
           FROM "OcrPageTask" t LEFT JOIN "OcrJob" j ON t."userId" = $1 AND j.id = t."jobId"
           WHERE t.status = 'leased' AND t."leaseExpiresAt" > {DB_NOW} GROUP BY 1"#,
        identity = identity_sql("$1"),
    ))
    .bind(GUEST_OWNER_USER_ID)
    .fetch_all(&mut *conn)
    .await?;
    for row in &live {
        let n: i64 = row.get("n");
        snapshot.live_leases += n;
        if let Some(user) = snapshot.users.get_mut(row.get::<&str, _>("userId")) {
            user.live_leases = n;
        }
    }
    // The minute is the database's, as `firstLeasedAt` is.
    let started = sqlx::query(&format!(
        r#"SELECT "userId", COUNT(*) AS n FROM (
             SELECT {identity} AS "userId"
             FROM "OcrPageTask" t LEFT JOIN "OcrJob" j ON t."userId" = $2 AND j.id = t."jobId"
             WHERE t.stage = 'page' AND t."firstLeasedAt" > {DB_NOW} - interval '1 minute'
               AND (t."userId" = ANY($1) OR t."userId" = $2)) s
           WHERE "userId" = ANY($1) GROUP BY "userId""#,
        identity = identity_sql("$2"),
    ))
    .bind(&users)
    .bind(GUEST_OWNER_USER_ID)
    .fetch_all(&mut *conn)
    .await?;
    for row in &started {
        if let Some(user) = snapshot.users.get_mut(row.get::<&str, _>("userId")) {
            user.pages_last_minute = row.get("n");
        }
    }
    snapshot.free_cap_reached = crate::spend::free_cap_reached(&mut *conn, &config.queue).await?;
    Ok(snapshot)
}

fn leased(row: &sqlx::postgres::PgRow) -> LeasedTask {
    LeasedTask {
        id: row.get("id"),
        job_id: row.get("jobId"),
        user_id: row.get("userId"),
        page_no: i64::from(row.get::<i32, _>("pageNo")),
        stage: row.get("stage"),
        attempts: i64::from(row.get::<i32, _>("attempts")),
        payload: row.get("payload"),
        free: false,
    }
}

/// Renews a lease the worker still holds, `lease` from the database's
/// clock (never `now`, the worker's: a worker whose clock runs behind would
/// otherwise renew a lease into the past); `false` if it lost it.
pub async fn heartbeat(
    pool: &PgPool,
    task_id: &str,
    worker: &str,
    lease: Duration,
    now: NaiveDateTime,
) -> ApiResult<bool> {
    Ok(sqlx::query(&format!(
        r#"UPDATE "OcrPageTask" SET "leaseExpiresAt" = {until}, "heartbeatAt" = {DB_NOW}, "updatedAt" = $4
           WHERE id = $1 AND "leaseOwner" = $2 AND status = 'leased'"#,
        until = db_after("$3"),
    ))
    .bind(task_id)
    .bind(worker)
    .bind(seconds(lease))
    .bind(now)
    .execute(pool)
    .await?
    .rows_affected()
        == 1)
}

/// The task is done; its payload (and any file password in it) is cleared.
pub async fn complete(
    pool: &PgPool,
    task_id: &str,
    worker: &str,
    now: NaiveDateTime,
) -> ApiResult<bool> {
    Ok(sqlx::query(
        r#"UPDATE "OcrPageTask" SET status = 'succeeded', "leaseOwner" = NULL, "leaseExpiresAt" = NULL, payload = '{}'::jsonb, "updatedAt" = $3
           WHERE id = $1 AND "leaseOwner" = $2 AND status = 'leased'"#,
    )
    .bind(task_id)
    .bind(worker)
    .bind(now)
    .execute(pool)
    .await?
    .rows_affected()
        == 1)
}

/// A retryable failure: the task runs again `delay` from now on the
/// database's clock, unless it has no attempts left, in which case it fails
/// for good (the caller then fails the page or the job through the
/// lifecycle). Returns whether it will retry.
pub async fn retry(
    pool: &PgPool,
    task_id: &str,
    worker: &str,
    code: &str,
    delay: Duration,
    now: NaiveDateTime,
) -> ApiResult<bool> {
    let row = sqlx::query(&format!(
        r#"UPDATE "OcrPageTask" SET
             status = CASE WHEN attempts < "maxAttempts" THEN 'queued' ELSE 'failed' END,
             "availableAt" = {due}, "leaseOwner" = NULL, "leaseExpiresAt" = NULL, "lastErrorCode" = $3, "updatedAt" = $5
           WHERE id = $1 AND "leaseOwner" = $2 AND status = 'leased' RETURNING status"#,
        due = db_after("$4"),
    ))
    .bind(task_id)
    .bind(worker)
    .bind(code)
    .bind(seconds(delay))
    .bind(now)
    .fetch_optional(pool)
    .await?;
    Ok(row.is_some_and(|row| row.get::<String, _>("status") == "queued"))
}

/// Hands a leased task back on a graceful shutdown: queued again at once
/// with the attempt this lease took given back. A shutdown is not a failure
/// of the task (five rolling restarts during one page used to exhaust it);
/// a crash still spends the attempt, because its lease runs out instead.
/// Returns whether this worker still held the lease.
pub async fn hand_back(
    pool: &PgPool,
    task_id: &str,
    worker: &str,
    now: NaiveDateTime,
) -> ApiResult<bool> {
    Ok(sqlx::query(&format!(
        r#"UPDATE "OcrPageTask" SET status = 'queued', "availableAt" = {DB_NOW}, "leaseOwner" = NULL, "leaseExpiresAt" = NULL,
             attempts = GREATEST(attempts - 1, 0), "lastErrorCode" = 'worker_shutdown', "updatedAt" = $3
           WHERE id = $1 AND "leaseOwner" = $2 AND status = 'leased'"#,
    ))
    .bind(task_id)
    .bind(worker)
    .bind(now)
    .execute(pool)
    .await?
    .rows_affected()
        == 1)
}

/// Tasks whose last lease expired (on the database's clock) with no
/// attempts left: failed for good. Returns (job, page, stage) of each, for
/// the lifecycle to settle.
pub async fn exhausted(
    pool: &PgPool,
    now: NaiveDateTime,
    limit: i64,
) -> ApiResult<Vec<(String, i64, String)>> {
    let rows = sqlx::query(&format!(
        r#"UPDATE "OcrPageTask" t SET status = 'failed', "leaseOwner" = NULL, "leaseExpiresAt" = NULL, "lastErrorCode" = 'engine_timeout',
             payload = '{{}}'::jsonb, "updatedAt" = $1
           FROM (SELECT id FROM "OcrPageTask" WHERE status = 'leased' AND "leaseExpiresAt" <= {DB_NOW} AND attempts >= "maxAttempts"
                 LIMIT $2 FOR UPDATE SKIP LOCKED) picked
           WHERE t.id = picked.id RETURNING t."jobId", t."pageNo", t.stage"#,
    ))
    .bind(now)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|row| {
            (
                row.get("jobId"),
                i64::from(row.get::<i32, _>("pageNo")),
                row.get("stage"),
            )
        })
        .collect())
}

/// Queues the `finalize` task of every running job whose pages are all
/// settled (`job_id` narrows it to one job): the worker assembles the result,
/// renders the outputs and calls [`crate::lifecycle::finish`] from it, so a
/// worker that dies between the last page and the finish leaves a task another
/// worker re-leases. Idempotent (one finalize task per job). Returns how many
/// tasks were queued now.
pub async fn enqueue_finalize(
    pool: &PgPool,
    job_id: Option<&str>,
    now: NaiveDateTime,
    limit: i64,
) -> ApiResult<u64> {
    Ok(sqlx::query(&format!(
        r#"INSERT INTO "OcrPageTask" (id, "jobId", "userId", "pageNo", stage, status, attempts, "maxAttempts", priority, "availableAt", payload,
             "createdAt", "updatedAt")
           SELECT 'ocrtask_' || $1 || '-' || j.id, j.id, j."userId", 0, 'finalize', 'queued', 0, 5, CASE WHEN j.channel = 'api' THEN 1 ELSE 0 END,
             {DB_NOW}, '{{}}'::jsonb, $3, $3
           FROM "OcrJob" j
           WHERE j.status = 'running' AND j."pageCount" IS NOT NULL AND j."pagesDone" + j."pagesFailed" >= j."pageCount"
             AND ($2::text IS NULL OR j.id = $2)
             AND NOT EXISTS (SELECT 1 FROM "OcrPageTask" f WHERE f."jobId" = j.id AND f.stage = 'finalize')
           ORDER BY j."updatedAt" LIMIT $4
           ON CONFLICT ("jobId", stage, "pageNo") DO NOTHING"#,
    ))
    .bind(wf_foundation::ids::row_id())
    .bind(job_id)
    .bind(now)
    .bind(limit)
    .execute(pool)
    .await?
    .rows_affected())
}

/// The file password an intake task carries, decrypted for intake only.
pub async fn intake_password(config: &OcrConfig, task: &LeasedTask) -> ApiResult<Option<String>> {
    let Some(sealed) = task.payload.get("password").and_then(Sealed::from_json) else {
        return Ok(None);
    };
    let bytes = secrets::open(
        config.key_service.as_deref(),
        &secrets::context("file-password", &task.user_id, &task.job_id),
        &sealed,
    )
    .await?;
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

/// Test builds only (the `test-clock` feature): moves [`DB_NOW`] for the
/// connections of one pool, so a database test can put the queue on a day of
/// its own (spend rows of other runs never count) and step through minutes
/// and days, the way the database's clock would. Production SQL never reads
/// the setting: without the feature, [`DB_NOW`] is the database's clock.
#[cfg(feature = "test-clock")]
pub mod test_clock {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};

    use chrono::NaiveDateTime;
    use sqlx::PgPool;
    use sqlx::postgres::PgPoolOptions;

    /// The session setting [`super::DB_NOW`] adds in test builds.
    pub const SETTING: &str = "wf_ocr.clock_offset";

    /// Never set: connections keep the real clock and nothing is sent (tests
    /// that count statements see none of the clock's).
    const UNSET: i64 = i64::MIN;

    /// One pool's offset from the database's real clock, in microseconds.
    #[derive(Clone, Debug)]
    pub struct TestClock(Arc<AtomicI64>);

    impl Default for TestClock {
        fn default() -> Self {
            TestClock(Arc::new(AtomicI64::new(UNSET)))
        }
    }

    async fn apply(conn: &mut sqlx::PgConnection, micros: i64) -> Result<(), sqlx::Error> {
        if micros == UNSET {
            return Ok(());
        }
        sqlx::query("SELECT set_config($1, $2, false)")
            .bind(SETTING)
            .bind(format!("{micros} microseconds"))
            .execute(conn)
            .await
            .map(|_| ())
    }

    impl TestClock {
        /// `options` with every connection set to this clock's offset when
        /// opened and each time it is handed out.
        pub fn install(&self, options: PgPoolOptions) -> PgPoolOptions {
            let (opened, acquired) = (self.0.clone(), self.0.clone());
            options
                .after_connect(move |conn, _| {
                    let micros = opened.load(Ordering::SeqCst);
                    Box::pin(async move { apply(conn, micros).await })
                })
                .before_acquire(move |conn, _| {
                    let micros = acquired.load(Ordering::SeqCst);
                    Box::pin(async move { apply(conn, micros).await.map(|()| true) })
                })
        }

        /// Moves the clock so the database's `now` reads `at` (and runs on
        /// from there) for connections acquired from now on.
        pub async fn set(&self, pool: &PgPool, at: NaiveDateTime) {
            let real: NaiveDateTime =
                sqlx::query_scalar("SELECT statement_timestamp() AT TIME ZONE 'UTC'")
                    .fetch_one(pool)
                    .await
                    .expect("the test database answers");
            let offset = (at - real).num_microseconds().unwrap_or(i64::MAX);
            assert_ne!(offset, UNSET, "a clock within reach of the database's");
            self.0.store(offset, Ordering::SeqCst);
        }

        /// Runs the database's clock `by` ahead of the real one (behind when
        /// negative), for connections acquired from now on: for a test whose
        /// clock is a plain function.
        pub fn shift(&self, by: chrono::Duration) {
            let offset = by.num_microseconds().unwrap_or(i64::MAX);
            assert_ne!(offset, UNSET, "a clock within reach of the database's");
            self.0.store(offset, Ordering::SeqCst);
        }

        /// Back to the database's real clock.
        pub fn reset(&self) {
            self.0.store(0, Ordering::SeqCst);
        }
    }
}
