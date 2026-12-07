//! The OCR sweepers (architecture §15.3, §15.5). Each is one bounded pass a
//! scheduler (the OCR worker) calls; all are safe to run concurrently and
//! again.
//!
//! | sweeper | does |
//! |---|---|
//! | [`expire_buckets`] | expires pages whose bucket reached its expiry |
//! | [`release_stuck_reservations`] | releases reservations past their TTL or of finished jobs |
//! | [`fail_stuck_jobs`] | fails jobs with no progress for 30 minutes (48 h for batch), releasing their pages and refunding charged ones |
//! | [`fail_exhausted_tasks`] | settles tasks that ran out of attempts |
//! | [`retention`] | deletes inputs (24 h) and results (24 h / 30 days) — only under `ocr/` |
//! | [`purge_job_metadata`] | deletes finished jobs' metadata rows after 13 months (§15.5); the ledger stays |
//! | [`purge_model_calls`] | deletes model-call metrics after 13 months, as their jobs |
//! | [`purge_engine_status`] | deletes the engine-status row of a worker that stopped reporting a day ago |
//! | [`crate::webhooks::deliver_due`] | sends due webhook deliveries |
//! | [`crate::idempotency::sweep`] | forgets idempotency keys after 24 hours |
//! | [`reconcile_top_ups`] | asks the payment provider about top-ups still pending after 15 minutes, once an hour each (§19.5) |
//! | [`reconcile_ledger`] | checks each page account's ledger invariants once a day (§3.4) and alerts on a mismatch, never correcting it (§19.5) |
//! | [`crate::spend::hold_free_reservations`] | while the free tier's daily cost cap holds free work, keeps the held jobs' reservations open until the next UTC day (§16) |
//! | [`crate::spend::review_spend`] | pauses for review an account whose AI cost per page runs above 3× its mode's average, and alerts (§16) |
//! | [`crate::monitoring::review_quality`] | pages once per model per UTC day when its check-pass rate drops 2 points or more below its trailing 7-day baseline (§17.4) |

use chrono::NaiveDateTime;
use ocr_core::OcrErrorCode;
use sqlx::Row;
use wf_foundation::AppState;

use crate::billing::reconcile::ReconcileReport;
use crate::config::OcrConfig;
use crate::error::{ApiResult, OcrApiError};
use crate::ledger::db as ledger;
use crate::{idempotency, jobs, lifecycle, queue, store, webhooks};

const BATCH: i64 = 200;
pub const STUCK_JOB_MINUTES: i64 = 30;
/// The stuck-job limit of a batch job (architecture §15.3).
pub const STUCK_BATCH_JOB_HOURS: i64 = 48;
/// How often each page account's ledger is reconciled (architecture §3.4:
/// nightly).
pub const RECONCILE_LEDGER_HOURS: i64 = 24;

fn ledger_error(error: crate::ledger::LedgerError) -> OcrApiError {
    OcrApiError::internal(format!("ledger: {error}"))
}

pub async fn expire_buckets(state: &AppState, now: NaiveDateTime) -> ApiResult<usize> {
    ledger::expire_due(&state.pool, now, BATCH)
        .await
        .map_err(ledger_error)
}

pub async fn release_stuck_reservations(state: &AppState, now: NaiveDateTime) -> ApiResult<usize> {
    ledger::release_stuck(&state.pool, now, BATCH)
        .await
        .map_err(ledger_error)
}

/// Jobs with no progress for 30 minutes (48 hours for a batch job, whose
/// pages wait on the provider's batch) fail, release their pages and refund
/// any page already charged. Progress is the job's `updatedAt`: every
/// settled page stamps it, and a long intake stamps it as it goes
/// ([`lifecycle::progress`]). Both the stamps and these windows are on the
/// database's clock ([`queue::DB_NOW`]), never the sweeping worker's (`now`
/// only stamps what the failure writes).
///
/// A job still waiting for its first turn is not stuck: a queued job whose
/// intake, or a running job whose page task, has never been leased waits on
/// the queue's limits (pages per minute, the fair share, the free tier's
/// daily cost cap, a spend review; [`crate::fairness`]), which hold tasks
/// and never fail them. It fails only once its reservation has expired, or,
/// with none, [`crate::spend::WAIT_LIMIT_HOURS`] after it was created.
///
/// A finalize a worker holds under a live lease (live on the database's
/// clock, as every lease is: [`queue::DB_NOW`]) is progress too: it
/// assembles, extracts and renders the whole job in one task (an Extract
/// job of hundreds of pages takes longer than 30 minutes) and settles no
/// page meanwhile, while its worker renews the lease. It is still bounded by
/// the job's reservation. (Intake stamps progress itself.)
///
/// A job whose reservation has run out fails whatever its progress
/// (architecture §15.3: the reservation's TTL is the job's). The
/// stuck-reservation sweeper would otherwise release the pages of a job that
/// is still running, and every page read after that could be neither
/// charged nor released.
pub async fn fail_stuck_jobs(state: &AppState, now: NaiveDateTime) -> ApiResult<usize> {
    let stuck: Vec<String> = sqlx::query_scalar(&format!(
        r#"SELECT j.id FROM "OcrJob" j WHERE j.status IN ('queued','running')
             AND (EXISTS (SELECT 1 FROM "OcrReservation" r WHERE r."jobId" = j.id AND r.status = 'OPEN' AND r."expiresAt" <= {db_now})
                  OR (j."updatedAt" <= {db_now} - CASE WHEN j.options->>'batch' = 'true' THEN make_interval(hours => $3) ELSE make_interval(mins => $1) END
                      AND ((NOT EXISTS (SELECT 1 FROM "OcrPageTask" t
                                        WHERE t."jobId" = j.id AND t.status = 'queued' AND t."firstLeasedAt" IS NULL
                                          AND (t.stage = 'page' OR (t.stage = 'intake' AND j.status = 'queued')))
                            AND NOT EXISTS (SELECT 1 FROM "OcrPageTask" t
                                            WHERE t."jobId" = j.id AND t.stage = 'finalize' AND t.status = 'leased'
                                              AND t."leaseExpiresAt" > {db_now}))
                           OR (NOT EXISTS (SELECT 1 FROM "OcrReservation" r WHERE r."jobId" = j.id AND r.status = 'OPEN')
                               AND j."createdAt" <= {db_now} - make_interval(hours => $4)))))
           ORDER BY j."updatedAt" LIMIT $2"#,
        db_now = queue::DB_NOW,
    ))
    .bind(STUCK_JOB_MINUTES as i32)
    .bind(BATCH)
    .bind(STUCK_BATCH_JOB_HOURS as i32)
    .bind(crate::spend::WAIT_LIMIT_HOURS as i32)
    .fetch_all(&state.pool)
    .await?;
    for id in &stuck {
        lifecycle::fail(&state.pool, id, OcrErrorCode::EngineTimeout.as_str(), now)
            .await
            .map_err(OcrApiError::internal)?;
    }
    Ok(stuck.len())
}

/// Tasks out of attempts: a page task fails its page; an intake or finalize
/// task fails the job.
pub async fn fail_exhausted_tasks(state: &AppState, now: NaiveDateTime) -> ApiResult<usize> {
    let tasks = queue::exhausted(&state.pool, now, BATCH).await?;
    for (job, page, stage) in &tasks {
        if stage == "page" {
            lifecycle::page_failed(&state.pool, job, *page, OcrErrorCode::EngineTimeout, now)
                .await
                .map_err(OcrApiError::internal)?;
        } else {
            lifecycle::fail(&state.pool, job, OcrErrorCode::EngineTimeout.as_str(), now)
                .await
                .map_err(OcrApiError::internal)?;
        }
    }
    Ok(tasks.len())
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RetentionReport {
    pub jobs: usize,
    pub inputs: usize,
    pub objects: usize,
}

/// Retention (architecture §15.5): results past their retention lose every
/// object under `ocr/{userId}/{jobId}/`; uploads of finished jobs lose
/// `input/`, `pages/` and the worker's stage checkpoints (`stages/`: page
/// images and model responses) after 24 hours, with the checkpoints' index
/// rows (`OcrStageCheckpoint`), which would otherwise outlive their objects
/// until the 13-month purge. Job metadata and the ledger stay.
pub async fn retention(state: &AppState, now: NaiveDateTime) -> ApiResult<RetentionReport> {
    let mut report = RetentionReport::default();
    let expired = sqlx::query(
        r#"SELECT id, "userId" FROM "OcrJob" WHERE "contentDeletedAt" IS NULL AND "retentionExpiresAt" <= $1
           ORDER BY "retentionExpiresAt" LIMIT $2"#,
    )
    .bind(now)
    .bind(BATCH)
    .fetch_all(&state.pool)
    .await?;
    for row in &expired {
        let (id, user): (String, String) = (row.get("id"), row.get("userId"));
        report.objects += jobs::delete_content(state, &user, &id, now).await?;
        report.jobs += 1;
    }
    let inputs = sqlx::query(
        r#"SELECT id, "userId" FROM "OcrJob" WHERE "inputKey" IS NOT NULL AND "inputExpiresAt" <= $1
             AND status IN ('completed','partially_completed','failed','canceled')
           ORDER BY "inputExpiresAt" LIMIT $2"#,
    )
    .bind(now)
    .bind(BATCH)
    .fetch_all(&state.pool)
    .await?;
    for row in &inputs {
        let (id, user): (String, String) = (row.get("id"), row.get("userId"));
        let prefix = store::job_prefix(&user, &id)?;
        if let Ok(storage) = state.storage() {
            for part in ["input/", "pages/", "stages/"] {
                report.objects +=
                    store::delete_prefix(storage.as_ref(), &format!("{prefix}{part}"))
                        .await
                        .map_err(|error| OcrApiError::internal(format!("retention: {error}")))?;
            }
        }
        sqlx::query(r#"DELETE FROM "OcrStageCheckpoint" WHERE "jobId" = $1"#)
            .bind(&id)
            .execute(&state.pool)
            .await?;
        sqlx::query(r#"UPDATE "OcrJob" SET "inputKey" = NULL, "updatedAt" = $2 WHERE id = $1"#)
            .bind(&id)
            .bind(now)
            .execute(&state.pool)
            .await?;
        sqlx::query(r#"UPDATE "OcrPageTask" SET payload = '{}'::jsonb, "updatedAt" = $2 WHERE "jobId" = $1 AND payload <> '{}'::jsonb"#)
            .bind(&id)
            .bind(now)
            .execute(&state.pool)
            .await?;
        report.inputs += 1;
    }
    Ok(report)
}

/// Job metadata (counts, status, no content) is kept 13 months
/// (architecture §15.5): older finished jobs are deleted with their pages,
/// tasks and deliveries ([`crate::erasure::purge_job_metadata`]). The ledger
/// keeps its entries.
pub async fn purge_job_metadata(state: &AppState, now: NaiveDateTime) -> ApiResult<u64> {
    crate::erasure::purge_job_metadata(
        &state.pool,
        state.storage().ok().map(|storage| storage.as_ref()),
        now,
        BATCH,
    )
    .await
    .map_err(|error| OcrApiError::internal(format!("job metadata purge: {error}")))
}

/// Model-call metrics (`OcrModelCall`, architecture §17.4) are job metadata
/// too: rows older than [`crate::erasure::JOB_METADATA_MONTHS`] are deleted
/// (oldest first, a bounded batch per pass), as their jobs are. The
/// monitoring page reads at most 90 days.
pub async fn purge_model_calls(state: &AppState, now: NaiveDateTime) -> ApiResult<u64> {
    let cutoff = now
        .checked_sub_months(chrono::Months::new(crate::erasure::JOB_METADATA_MONTHS))
        .unwrap_or(now);
    Ok(sqlx::query(
        r#"DELETE FROM "OcrModelCall" WHERE id IN (
             SELECT id FROM "OcrModelCall" WHERE "createdAt" <= $1 ORDER BY "createdAt" LIMIT $2)"#,
    )
    .bind(cutoff)
    .bind(BATCH * 25)
    .execute(&state.pool)
    .await?
    .rows_affected())
}

/// How long a worker's `OcrEngineStatus` row outlives its last report.
pub const ENGINE_STATUS_RETENTION_HOURS: i64 = 24;

/// Engine-status rows (`OcrEngineStatus`, one per worker id) of workers that
/// stopped reporting [`ENGINE_STATUS_RETENTION_HOURS`] ago. A running worker
/// reports every [`crate::monitoring::STATUS_EVERY_SECONDS`], and its default
/// id is per process (`ocr-worker-<pid>`, a lease owner must be unique), so
/// every start added a row nothing deleted. The monitoring reads (`/health`'s
/// `degraded`, the Admin dashboard, the route editor) show only reports from
/// the last [`crate::monitoring::STATUS_FRESH_SECONDS`]; a day is far past
/// that and past any clock skew between workers.
pub async fn purge_engine_status(state: &AppState, now: NaiveDateTime) -> ApiResult<u64> {
    Ok(sqlx::query(
        r#"DELETE FROM "OcrEngineStatus" WHERE "workerId" IN (
             SELECT "workerId" FROM "OcrEngineStatus" WHERE "reportedAt" <= $1 ORDER BY "reportedAt" LIMIT $2)"#,
    )
    .bind(now - chrono::Duration::hours(ENGINE_STATUS_RETENTION_HOURS))
    .bind(BATCH)
    .execute(&state.pool)
    .await?
    .rows_affected())
}

/// One pass of [`reconcile_ledger`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LedgerReconcileReport {
    /// Accounts checked in this pass.
    pub accounts: usize,
    /// `(account id, broken invariants)` of each account that failed a check.
    pub mismatches: Vec<(String, Vec<String>)>,
}

/// The ledger invariants of architecture §3.4, for every page account once
/// every [`RECONCILE_LEDGER_HOURS`] (accounts never checked first, then the
/// longest unchecked; a bounded batch per pass): bucket counters against
/// their entries, reservations, single settlement, refunds
/// ([`ledger::reconcile`]) and every top-up entry against its confirmed
/// purchase ([`ledger::unconfirmed_top_up_entries`]). A mismatch is logged
/// as an error for the on-call alert and left as it is: correcting it is an
/// admin `ADJUST` with a reason (§19.5). The check stamps
/// `OcrPageAccount.reconciledAt` only, never `updatedAt`.
pub async fn reconcile_ledger(
    state: &AppState,
    now: NaiveDateTime,
) -> ApiResult<LedgerReconcileReport> {
    let due: Vec<(String, String)> = sqlx::query_as(
        r#"SELECT id, "userId" FROM "OcrPageAccount"
           WHERE "reconciledAt" IS NULL OR "reconciledAt" <= $1
           ORDER BY "reconciledAt" NULLS FIRST, id LIMIT $2"#,
    )
    .bind(now - chrono::Duration::hours(RECONCILE_LEDGER_HOURS))
    .bind(BATCH)
    .fetch_all(&state.pool)
    .await?;
    let mut report = LedgerReconcileReport::default();
    for (account, user) in due {
        let mut broken = ledger::reconcile(&state.pool, &user)
            .await
            .map_err(ledger_error)?;
        broken.extend(
            ledger::unconfirmed_top_up_entries(&state.pool, &user)
                .await
                .map_err(ledger_error)?,
        );
        sqlx::query(r#"UPDATE "OcrPageAccount" SET "reconciledAt" = $2 WHERE id = $1"#)
            .bind(&account)
            .bind(now)
            .execute(&state.pool)
            .await?;
        report.accounts += 1;
        if !broken.is_empty() {
            tracing::error!(
                target: "ocr_ledger_reconcile",
                account = %account,
                problems = broken.len(),
                details = %broken.join("; "),
                "OCR ledger reconciliation found a mismatch; nothing was corrected"
            );
            report.mismatches.push((account, broken));
        }
    }
    Ok(report)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MaintenanceReport {
    pub buckets_expired: usize,
    pub reservations_released: usize,
    pub jobs_failed: usize,
    pub tasks_exhausted: usize,
    pub retention: RetentionReport,
    pub webhooks: webhooks::DeliveryReport,
    pub idempotency_keys: u64,
    pub top_ups: ReconcileReport,
    pub ledger: LedgerReconcileReport,
    /// Reservations kept open while the free tier's cap holds their jobs.
    pub free_reservations_held: u64,
    /// Accounts the spend alert paused for review in this pass.
    pub spend_alerts: usize,
    /// Job rows past the 13-month metadata retention, deleted (§15.5).
    pub jobs_purged: u64,
    /// Model-call rows past the same 13 months, deleted.
    pub model_calls_purged: u64,
    /// Engine-status rows of workers gone a day, deleted.
    pub engine_status_purged: u64,
    /// Models the check-pass alert paged for in this pass.
    pub quality_alerts: usize,
}

/// Pending top-ups whose payment event has not arrived
/// ([`crate::billing::reconcile`]). Nothing runs while payments are not
/// configured.
pub async fn reconcile_top_ups(
    state: &AppState,
    config: &OcrConfig,
    now: NaiveDateTime,
) -> ApiResult<ReconcileReport> {
    Ok(
        crate::billing::reconcile::pending_top_ups(&state.pool, &config.payments, now, BATCH)
            .await?,
    )
}

/// One pass of every sweeper at `now`: the OCR worker passes the database's
/// clock ([`queue::db_now`]), so retention, expiries and purges are decided
/// on it whatever the sweeping worker's clock says. Does nothing while OCR is
/// off.
pub async fn run_once(
    state: &AppState,
    config: &OcrConfig,
    sender: &dyn webhooks::Sender,
    now: NaiveDateTime,
) -> ApiResult<MaintenanceReport> {
    if !config.enabled {
        return Ok(MaintenanceReport::default());
    }
    // Before the stuck-job and stuck-reservation sweepers, so a job the free
    // tier's cap holds keeps its reservation.
    let free_reservations_held =
        crate::spend::hold_free_reservations(&state.pool, config, now).await?;
    Ok(MaintenanceReport {
        free_reservations_held,
        buckets_expired: expire_buckets(state, now).await?,
        tasks_exhausted: fail_exhausted_tasks(state, now).await?,
        jobs_failed: fail_stuck_jobs(state, now).await?,
        reservations_released: release_stuck_reservations(state, now).await?,
        retention: retention(state, now).await?,
        jobs_purged: purge_job_metadata(state, now).await?,
        model_calls_purged: purge_model_calls(state, now).await?,
        engine_status_purged: purge_engine_status(state, now).await?,
        webhooks: webhooks::deliver_due(state, config, sender, now, BATCH).await?,
        idempotency_keys: idempotency::sweep(&state.pool, now).await?,
        top_ups: reconcile_top_ups(state, config, now).await?,
        ledger: reconcile_ledger(state, now).await?,
        spend_alerts: crate::spend::review_spend(&state.pool, now).await?.len(),
        quality_alerts: crate::monitoring::review_quality(&state.pool, now)
            .await?
            .len(),
    })
}
