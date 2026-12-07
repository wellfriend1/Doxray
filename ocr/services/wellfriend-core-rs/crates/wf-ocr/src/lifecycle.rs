//! The job lifecycle (architecture §15.1) and the functions the OCR worker
//! calls to move a job along. The API only creates jobs (one `intake` task
//! each) and cancels them; the worker leases tasks ([`crate::queue`]), counts
//! pages at intake ([`admit_pages`], which is when pages are reserved), settles
//! each page ([`page_done`] / [`page_failed`]) and finishes the job
//! ([`finish`]).
//!
//! ```text
//! queued ──► running ──► completed | partially_completed | failed
//!    │          │
//!    └──────────┴──► canceled / failed     (every open page released)
//! ```
//!
//! Terminal states never change again. Reaching one releases every page the
//! reservation still holds, in the same transaction. A job canceled with
//! `POST /jobs/{id}/cancel` ([`cancel`]) keeps the pages already done
//! (charged) and gets a result covering them from its finalize task
//! ([`finish_canceled`]); `DELETE /jobs/{id}` cancels and deletes instead.
//!
//! A browser job of at most 15 pages may run on one of the month's free runs
//! ([`crate::allowance`]) instead of a reservation: its pages are never
//! charged, and a job that fails or is canceled returns its free run.
//!
//! A guest's job (§3.9, [`JobRow::guest_id`]) runs only on a guest free run
//! ([`allowance::take_guest_tx`]); one that cannot fails at admission with
//! `sign_up_required`. It never reserves pages.

use chrono::NaiveDateTime;
use ocr_core::OcrErrorCode;
use serde_json::Value;
use sqlx::{PgConnection, PgPool, Row};

use crate::ledger::{Channel, LedgerError, db as ledger};
use crate::{allowance, webhooks};

/// What a running job's progress (`OcrJob.updatedAt`) is stamped with: the
/// database's clock ([`crate::queue::DB_NOW`]), the one the stuck-job
/// sweeper compares it with, so a worker whose clock runs behind does not
/// make its own live job look stuck (nor one ahead keep a stuck job alive).
const PROGRESS_NOW: &str = crate::queue::DB_NOW;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum JobStatus {
    Queued,
    Running,
    Completed,
    PartiallyCompleted,
    Failed,
    Canceled,
}

impl JobStatus {
    pub const ALL: [JobStatus; 6] = [
        JobStatus::Queued,
        JobStatus::Running,
        JobStatus::Completed,
        JobStatus::PartiallyCompleted,
        JobStatus::Failed,
        JobStatus::Canceled,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            JobStatus::Queued => "queued",
            JobStatus::Running => "running",
            JobStatus::Completed => "completed",
            JobStatus::PartiallyCompleted => "partially_completed",
            JobStatus::Failed => "failed",
            JobStatus::Canceled => "canceled",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        JobStatus::ALL
            .into_iter()
            .find(|status| status.as_str() == value)
    }

    pub fn terminal(self) -> bool {
        !matches!(self, JobStatus::Queued | JobStatus::Running)
    }

    /// The only moves the state machine allows.
    pub fn can_transition(self, to: JobStatus) -> bool {
        matches!(
            (self, to),
            (
                JobStatus::Queued,
                JobStatus::Running | JobStatus::Failed | JobStatus::Canceled
            ) | (
                JobStatus::Running,
                JobStatus::Completed
                    | JobStatus::PartiallyCompleted
                    | JobStatus::Failed
                    | JobStatus::Canceled
            )
        )
    }

    /// A finished job's status from its pages: none succeeded → failed; some
    /// failed → partially completed; otherwise completed.
    pub fn finished(succeeded: i64, failed: i64) -> JobStatus {
        if succeeded == 0 {
            JobStatus::Failed
        } else if failed > 0 {
            JobStatus::PartiallyCompleted
        } else {
            JobStatus::Completed
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LifecycleError {
    #[error("job not found")]
    NotFound,
    #[error("job is {0:?}; it cannot become {1:?}")]
    Transition(JobStatus, JobStatus),
    #[error(transparent)]
    Ledger(#[from] LedgerError),
    #[error("database: {0}")]
    Database(#[from] sqlx::Error),
}

type Result<T> = std::result::Result<T, LifecycleError>;

/// The job fields the lifecycle and the API read.
#[derive(Clone, Debug, PartialEq)]
pub struct JobRow {
    pub id: String,
    pub user_id: String,
    pub api_key_id: Option<String>,
    pub channel: Channel,
    pub mode: String,
    pub engine: String,
    pub status: JobStatus,
    pub test_mode: bool,
    pub quality: String,
    pub options: Value,
    pub input_key: Option<String>,
    pub input_name: Option<String>,
    pub input_media_type: Option<String>,
    pub input_bytes: i64,
    pub page_count: Option<i64>,
    pub pages_done: i64,
    pub pages_failed: i64,
    pub pages_charged: i64,
    pub pages_free: i64,
    pub error_code: Option<String>,
    pub webhook_url: Option<String>,
    pub result_key: Option<String>,
    pub input_expires_at: NaiveDateTime,
    pub retention_expires_at: NaiveDateTime,
    pub content_deleted_at: Option<NaiveDateTime>,
    pub started_at: Option<NaiveDateTime>,
    pub completed_at: Option<NaiveDateTime>,
    pub canceled_at: Option<NaiveDateTime>,
    pub created_at: NaiveDateTime,
    /// A guest's job: the guest id (the owner is the internal guest owner).
    pub guest_id: Option<String>,
    /// A guest's job: the HMAC key of the guest's network.
    pub guest_network_key: Option<String>,
    /// QF-6400: the AI model the job was admitted on (`provider/model`, the
    /// Admin AI model switch); `None` for a test key's sample job or a job
    /// admitted before the switch existed. Never shown to customers.
    pub ai_model: Option<String>,
    /// The database's clock when the row was read ([`crate::queue::DB_NOW`]):
    /// what the API compares the job's expiries with (`retentionExpiresAt`,
    /// `inputExpiresAt`), so a server whose clock runs ahead never calls a
    /// result expired early (nor one behind serves it late). Never stored.
    pub as_of: NaiveDateTime,
}

/// The job's columns, and the database's clock as `"asOf"`
/// ([`JobRow::as_of`]): every read of a [`JobRow`] selects these.
pub fn job_columns() -> &'static str {
    static COLUMNS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    COLUMNS.get_or_init(|| {
        format!(
            r#"id, "userId", "apiKeyId", channel, mode, engine, status, "testMode", quality, options, "inputKey", "inputName",
    "inputMediaType", "inputBytes", "pageCount", "pagesDone", "pagesFailed", "pagesCharged", "pagesFree", "errorCode", "webhookUrl",
    "resultKey", "inputExpiresAt", "retentionExpiresAt", "contentDeletedAt", "startedAt", "completedAt", "canceledAt", "createdAt",
    "guestId", "guestNetworkKey", "aiModel", {} AS "asOf""#,
            crate::queue::DB_NOW
        )
    })
}

pub fn job_row(row: &sqlx::postgres::PgRow) -> JobRow {
    let channel: String = row.get("channel");
    let status: String = row.get("status");
    JobRow {
        id: row.get("id"),
        user_id: row.get("userId"),
        api_key_id: row.get("apiKeyId"),
        channel: Channel::parse(&channel).unwrap_or(Channel::Api),
        mode: row.get("mode"),
        engine: row.get("engine"),
        status: JobStatus::parse(&status).unwrap_or(JobStatus::Failed),
        test_mode: row.get("testMode"),
        quality: row.get("quality"),
        options: row.get("options"),
        input_key: row.get("inputKey"),
        input_name: row.get("inputName"),
        input_media_type: row.get("inputMediaType"),
        input_bytes: i64::from(row.get::<i32, _>("inputBytes")),
        page_count: row.get::<Option<i32>, _>("pageCount").map(i64::from),
        pages_done: i64::from(row.get::<i32, _>("pagesDone")),
        pages_failed: i64::from(row.get::<i32, _>("pagesFailed")),
        pages_charged: i64::from(row.get::<i32, _>("pagesCharged")),
        pages_free: i64::from(row.get::<i32, _>("pagesFree")),
        error_code: row.get("errorCode"),
        webhook_url: row.get("webhookUrl"),
        result_key: row.get("resultKey"),
        input_expires_at: row.get("inputExpiresAt"),
        retention_expires_at: row.get("retentionExpiresAt"),
        content_deleted_at: row.get("contentDeletedAt"),
        started_at: row.get("startedAt"),
        completed_at: row.get("completedAt"),
        canceled_at: row.get("canceledAt"),
        created_at: row.get("createdAt"),
        guest_id: row.get("guestId"),
        guest_network_key: row.get("guestNetworkKey"),
        ai_model: row.get("aiModel"),
        as_of: row.get("asOf"),
    }
}

/// A person's job, or `None` (another person's job is `None` too).
pub async fn load_job(pool: &PgPool, user_id: &str, job_id: &str) -> Result<Option<JobRow>> {
    let row = sqlx::query(&format!(
        r#"SELECT {} FROM "OcrJob" WHERE id = $1 AND "userId" = $2"#,
        job_columns()
    ))
    .bind(job_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.as_ref().map(job_row))
}

pub async fn lock_job(conn: &mut PgConnection, job_id: &str) -> Result<JobRow> {
    let row = sqlx::query(&format!(
        r#"SELECT {} FROM "OcrJob" WHERE id = $1 FOR UPDATE"#,
        job_columns()
    ))
    .bind(job_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(LifecycleError::NotFound)?;
    Ok(job_row(&row))
}

/// Moves a locked job to `to`, stamping the matching time (`now`) and its
/// progress (`updatedAt`, on the database's clock: [`PROGRESS_NOW`]).
async fn set_status(
    conn: &mut PgConnection,
    job: &mut JobRow,
    to: JobStatus,
    error_code: Option<&str>,
    now: NaiveDateTime,
) -> Result<()> {
    if job.status == to {
        return Ok(());
    }
    if !job.status.can_transition(to) {
        return Err(LifecycleError::Transition(job.status, to));
    }
    sqlx::query(&format!(
        r#"UPDATE "OcrJob" SET status = $2, "errorCode" = COALESCE($3, "errorCode"),
             "startedAt" = CASE WHEN $2 = 'running' THEN COALESCE("startedAt", $4) ELSE "startedAt" END,
             "completedAt" = CASE WHEN $2 IN ('completed','partially_completed','failed') THEN $4 ELSE "completedAt" END,
             "canceledAt" = CASE WHEN $2 = 'canceled' THEN $4 ELSE "canceledAt" END,
             "updatedAt" = {PROGRESS_NOW}
           WHERE id = $1"#,
    ))
    .bind(&job.id)
    .bind(to.as_str())
    .bind(error_code)
    .bind(now)
    .execute(&mut *conn)
    .await?;
    job.status = to;
    if error_code.is_some() {
        job.error_code = error_code.map(str::to_owned);
    }
    Ok(())
}

/// QF-4607 (WF-47): a free run goes back to its month only when no page was
/// done: a failed job, or one canceled before any page finished. A canceled
/// job with done pages keeps its free run (those pages are delivered).
fn free_run_returns(job: &JobRow) -> bool {
    match job.status {
        JobStatus::Failed => job.pages_done == 0,
        JobStatus::Canceled => job.pages_done == 0,
        _ => false,
    }
}

/// Closes a terminal job's books: releases what the reservation still holds
/// (a failed or canceled job's free run goes back to its month), stops its
/// tasks and pages, and queues its webhooks.
async fn close(conn: &mut PgConnection, job: &JobRow, now: NaiveDateTime) -> Result<()> {
    let reservation: Option<String> =
        sqlx::query_scalar(r#"SELECT id FROM "OcrReservation" WHERE "jobId" = $1"#)
            .bind(&job.id)
            .fetch_optional(&mut *conn)
            .await?;
    if let Some(reservation) = reservation {
        ledger::release_rest_tx(conn, &reservation, job.status.as_str(), now).await?;
    }
    if free_run_returns(job) {
        allowance::return_tx(conn, &job.id, now).await?;
    }
    sqlx::query(
        r#"UPDATE "OcrPageTask" SET status = 'canceled', "leaseOwner" = NULL, "leaseExpiresAt" = NULL, payload = '{}'::jsonb, "updatedAt" = $2
           WHERE "jobId" = $1 AND status IN ('queued','leased')"#,
    )
    .bind(&job.id)
    .bind(now)
    .execute(&mut *conn)
    .await?;
    let page_status = if job.status == JobStatus::Canceled {
        "canceled"
    } else {
        "failed"
    };
    sqlx::query(
        r#"UPDATE "OcrPage" SET status = $2, "errorCode" = CASE WHEN $2 = 'failed' THEN COALESCE("errorCode", 'engine_timeout') ELSE "errorCode" END,
             "updatedAt" = $3
           WHERE "jobId" = $1 AND status IN ('pending','running')"#,
    )
    .bind(&job.id)
    .bind(page_status)
    .bind(now)
    .execute(&mut *conn)
    .await?;
    let event = match job.status {
        JobStatus::Completed | JobStatus::PartiallyCompleted => Some("ocr.job.completed"),
        JobStatus::Failed => Some("ocr.job.failed"),
        _ => None,
    };
    if let Some(event) = event {
        webhooks::enqueue_job_event(conn, job, event, now).await?;
    }
    Ok(())
}

/// Intake picked the job up: queued → running. Idempotent.
pub async fn start(pool: &PgPool, job_id: &str, now: NaiveDateTime) -> Result<JobRow> {
    let mut tx = pool.begin().await?;
    let mut job = lock_job(&mut tx, job_id).await?;
    if job.status == JobStatus::Queued {
        set_status(&mut tx, &mut job, JobStatus::Running, None, now).await?;
    }
    tx.commit().await?;
    Ok(job)
}

#[derive(Clone, Debug, PartialEq)]
pub enum Admitted {
    /// Pages reserved (none for a test key), page rows and page tasks created.
    Ready {
        pages: i64,
        reservation_id: Option<String>,
    },
    /// The job failed at admission with this code; nothing is reserved.
    Refused(String),
}

/// Intake has counted `pages` pages: checks the page cap, takes one of the
/// month's free runs for a browser job of at most 15 pages
/// ([`allowance::take_tx`]) or else reserves every page (architecture §3.4,
/// §3.8: before any engine work), and creates one page row and one page task
/// per page. A shortfall fails the job with `insufficient_pages`; nothing is
/// held. Idempotent per job.
pub async fn admit_pages(
    pool: &PgPool,
    job_id: &str,
    pages: i64,
    max_pages: i64,
    reservation_expires_at: NaiveDateTime,
    now: NaiveDateTime,
) -> Result<Admitted> {
    admit(pool, job_id, pages, max_pages, reservation_expires_at, now, false).await
}

/// QF-4705 (security assessment 2026-11-10 WF-87): the admission decision
/// for `pages`, taken before intake renders and stores anything. A refusal is
/// final and committed here (the job fails with its code, nothing is
/// rendered); an admissible job is left untouched (no free run, reservation
/// or page task is taken: the transaction is rolled back) and is admitted for
/// real by [`admit_pages`] once its pages are stored.
pub async fn precheck_pages(
    pool: &PgPool,
    job_id: &str,
    pages: i64,
    max_pages: i64,
    now: NaiveDateTime,
) -> Result<Admitted> {
    admit(pool, job_id, pages, max_pages, now + chrono::Duration::hours(1), now, true).await
}

async fn admit(
    pool: &PgPool,
    job_id: &str,
    pages: i64,
    max_pages: i64,
    reservation_expires_at: NaiveDateTime,
    now: NaiveDateTime,
    dry_run: bool,
) -> Result<Admitted> {
    let mut tx = pool.begin().await?;
    let mut job = lock_job(&mut tx, job_id).await?;
    if job.status == JobStatus::Queued {
        set_status(&mut tx, &mut job, JobStatus::Running, None, now).await?;
    }
    if job.status != JobStatus::Running {
        return Err(LifecycleError::Transition(job.status, JobStatus::Running));
    }
    if let Some(counted) = job.page_count {
        let reservation: Option<String> =
            sqlx::query_scalar(r#"SELECT id FROM "OcrReservation" WHERE "jobId" = $1"#)
                .bind(job_id)
                .fetch_optional(&mut *tx)
                .await?;
        return Ok(Admitted::Ready {
            pages: counted,
            reservation_id: reservation,
        });
    }
    let refuse = |code: OcrErrorCodeOrApi| code.as_str().to_owned();
    let refusal = if pages <= 0 {
        Some(refuse(OcrErrorCodeOrApi::Engine(OcrErrorCode::FileCorrupt)))
    } else if pages > max_pages {
        Some(refuse(OcrErrorCodeOrApi::Engine(
            OcrErrorCode::TooManyPages,
        )))
    } else {
        None
    };
    let mut reservation_id = None;
    // QF-3240: a credit-billed job holds no OCR pages and takes no free run.
    let credit_billed = crate::credits::credit_billed(&job.options);
    let refusal = match refusal {
        None if credit_billed && !job.test_mode => match crate::credits::job_organisation(&job.options) {
            // r54 (QF-4155): an organisation job needs the organisation's
            // credits (seat, shared seats, pool; caps apply), never personal.
            Some(organisation) => match crate::credits::organisation_payer(&mut tx, organisation, &job.user_id, crate::credits::ocr_credits(pages)).await {
                Ok(_) => None,
                Err(wf_foundation::org_billing::BillingSubjectError::Database(error)) => return Err(error.into()),
                Err(wf_foundation::org_billing::BillingSubjectError::MemberCapReached { .. }) => Some("organisation_member_cap_reached".to_owned()),
                Err(wf_foundation::org_billing::BillingSubjectError::AccessDenied) => Some("organisation_access_denied".to_owned()),
                Err(_) => Some("insufficient_credits".to_owned()),
            },
            None => {
                // QF-8640: this month's included plan credits are granted before the balance is read.
                let at: chrono::NaiveDateTime = sqlx::query_scalar(&format!("SELECT {}", crate::queue::DB_NOW)).fetch_one(&mut *tx).await?;
                wf_foundation::credits::ensure_account_monthly_credits(&mut tx, &job.user_id, at).await?;
                let available = crate::credits::balance(&mut tx, &job.user_id).await?;
                (available < crate::credits::ocr_credits(pages)).then(|| "insufficient_credits".to_owned())
            }
        },
        other => other,
    };
    let guest = job.guest_id.clone().zip(job.guest_network_key.clone());
    let free_run = refusal.is_none()
        && !job.test_mode
        && !credit_billed
        && match &guest {
            // A guest job is free or refused: it never reserves pages.
            Some((guest_id, network_key)) => {
                allowance::take_guest_tx(&mut tx, guest_id, network_key, &job.id, pages, now)
                    .await?
            }
            None => {
                job.channel == Channel::Browser
                    && allowance::take_tx(&mut tx, &job.user_id, &job.id, pages, now).await?
            }
        };
    // QF-3164: an OCR document operation of the platform (`platform:<job>`)
    // is charged in credits by the platform; it holds no OCR pages.
    let platform_billed = platform_billed(&mut tx, &job.id).await?;
    let refusal = match refusal {
        Some(code) => Some(code),
        None if job.test_mode || free_run || platform_billed || credit_billed => None,
        None if guest.is_some() => Some(refuse(OcrErrorCodeOrApi::SignUpRequired)),
        None => match ledger::reserve_tx(
            &mut tx,
            &job.user_id,
            &job.id,
            job.channel,
            pages,
            reservation_expires_at,
            now,
        )
        .await
        {
            Ok(applied) => {
                reservation_id = Some(applied.into_value().id);
                None
            }
            Err(LedgerError::Insufficient { .. }) => {
                Some(refuse(OcrErrorCodeOrApi::InsufficientPages))
            }
            Err(LedgerError::Restricted) => Some(refuse(OcrErrorCodeOrApi::AccountRestricted)),
            Err(other) => return Err(other.into()),
        },
    };
    if let Some(code) = refusal {
        // The counted pages stay on the job, so the refusal can say how many were needed.
        sqlx::query(r#"UPDATE "OcrJob" SET "pageCount" = $2 WHERE id = $1"#)
            .bind(&job.id)
            .bind(i32::try_from(pages.max(0)).unwrap_or(i32::MAX))
            .execute(&mut *tx)
            .await?;
        job.page_count = Some(pages.max(0));
        set_status(&mut tx, &mut job, JobStatus::Failed, Some(&code), now).await?;
        close(&mut tx, &job, now).await?;
        tx.commit().await?;
        return Ok(Admitted::Refused(code));
    }
    if dry_run {
        tx.rollback().await?;
        return Ok(Admitted::Ready {
            pages,
            reservation_id: None,
        });
    }
    let numbers: Vec<i32> = (1..=pages).map(|n| n as i32).collect();
    sqlx::query(
        r#"INSERT INTO "OcrPage" (id, "jobId", "userId", "pageNo", status, charged, "createdAt", "updatedAt")
           SELECT $1 || '-' || n, $2, $3, n, 'pending', false, $5, $5 FROM UNNEST($4::int[]) AS n
           ON CONFLICT ("jobId", "pageNo") DO NOTHING"#,
    )
    .bind(format!("ocrpage_{}", wf_foundation::ids::row_id()))
    .bind(&job.id)
    .bind(&job.user_id)
    .bind(&numbers)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    sqlx::query(&format!(
        r#"INSERT INTO "OcrPageTask" (id, "jobId", "userId", "pageNo", stage, status, attempts, "maxAttempts", priority, "availableAt", payload,
             "createdAt", "updatedAt")
           SELECT $1 || '-' || n, $2, $3, n, 'page', 'queued', 0, 5, $5, {due}, '{{}}'::jsonb, $6, $6 FROM UNNEST($4::int[]) AS n
           ON CONFLICT ("jobId", stage, "pageNo") DO NOTHING"#,
        due = crate::queue::DB_NOW,
    ))
    .bind(format!("ocrtask_{}", wf_foundation::ids::row_id()))
    .bind(&job.id)
    .bind(&job.user_id)
    .bind(&numbers)
    .bind(if job.channel == Channel::Api { 1 } else { 0 })
    .bind(now)
    .execute(&mut *tx)
    .await?;
    sqlx::query(&format!(
        r#"UPDATE "OcrJob" SET "pageCount" = $2, "updatedAt" = {PROGRESS_NOW} WHERE id = $1"#
    ))
    .bind(&job.id)
    .bind(pages as i32)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Admitted::Ready {
        pages,
        reservation_id,
    })
}

/// A refusal code at admission: an engine code or one of the balance codes.
enum OcrErrorCodeOrApi {
    Engine(OcrErrorCode),
    InsufficientPages,
    AccountRestricted,
    SignUpRequired,
}

impl OcrErrorCodeOrApi {
    fn as_str(&self) -> &'static str {
        match self {
            OcrErrorCodeOrApi::Engine(code) => code.as_str(),
            OcrErrorCodeOrApi::InsufficientPages => "insufficient_pages",
            OcrErrorCodeOrApi::AccountRestricted => "account_restricted",
            OcrErrorCodeOrApi::SignUpRequired => "sign_up_required",
        }
    }
}

/// How a page ended when it did not fail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageEnd {
    /// Read: charged one page (nothing for a test key).
    Succeeded,
    /// No content: released, not charged.
    Blank,
    /// The same page within 24 hours: the stored result is reused; released.
    Duplicate,
}

impl PageEnd {
    fn status(self) -> &'static str {
        match self {
            PageEnd::Succeeded => "succeeded",
            PageEnd::Blank => "blank",
            PageEnd::Duplicate => "duplicate",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageResult {
    pub kind: Option<String>,
    pub result_key: Option<String>,
    pub checkpoint_hash: Option<String>,
    pub image_sha256: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Settled {
    /// Recorded now.
    Recorded,
    /// Already recorded (a retried task): nothing changed, nothing charged.
    AlreadyRecorded,
    /// The job is already terminal (canceled, failed): the page is discarded.
    JobClosed,
}

/// QF-3164: an OCR document operation of the platform (`platform:<job>`) is
/// charged in credits by the platform; it reserves and charges no OCR pages.
async fn platform_billed(conn: &mut PgConnection, job_id: &str) -> Result<bool> {
    Ok(sqlx::query_scalar::<_, bool>(
        r#"SELECT COALESCE("idempotencyKey" LIKE 'platform:%', false) FROM "OcrJob" WHERE id = $1"#,
    )
    .bind(job_id)
    .fetch_optional(&mut *conn)
    .await?
    .unwrap_or(false))
}

/// The reservation that pays for an admitted job's pages: `None` for a test
/// key's job or a monthly free run ([`allowance`]), whose pages are never
/// charged. Any other job without one is an error, as before.
async fn paying_reservation(conn: &mut PgConnection, job: &JobRow) -> Result<Option<String>> {
    if job.test_mode {
        return Ok(None);
    }
    let reservation: Option<String> =
        sqlx::query_scalar(r#"SELECT id FROM "OcrReservation" WHERE "jobId" = $1"#)
            .bind(&job.id)
            .fetch_optional(&mut *conn)
            .await?;
    if reservation.is_none() && (crate::credits::credit_billed(&job.options) || platform_billed(conn, &job.id).await?) {
        // QF-3164: the platform charges credits for this job; no page is held.
        return Ok(None);
    }
    if reservation.is_some() || !allowance::is_free_run(conn, &job.id).await? {
        return Ok(Some(reservation.ok_or(sqlx::Error::RowNotFound)?));
    }
    Ok(None)
}

/// Locks a page of a locked job; `None` when the page is already settled.
async fn open_page(conn: &mut PgConnection, job_id: &str, page_no: i64) -> Result<Option<String>> {
    let status: Option<String> = sqlx::query_scalar(
        r#"SELECT status FROM "OcrPage" WHERE "jobId" = $1 AND "pageNo" = $2 FOR UPDATE"#,
    )
    .bind(job_id)
    .bind(page_no as i32)
    .fetch_optional(&mut *conn)
    .await?;
    match status {
        None => Err(LifecycleError::NotFound),
        Some(status) if matches!(status.as_str(), "pending" | "running") => Ok(Some(status)),
        Some(_) => Ok(None),
    }
}

/// A page finished without failing: commit its page (succeeded) or release
/// it (blank, duplicate). Exactly once per page, whatever the retries.
pub async fn page_done(
    pool: &PgPool,
    job_id: &str,
    page_no: i64,
    end: PageEnd,
    result: &PageResult,
    now: NaiveDateTime,
) -> Result<Settled> {
    let mut tx = pool.begin().await?;
    let job = lock_job(&mut tx, job_id).await?;
    if job.status.terminal() {
        return Ok(Settled::JobClosed);
    }
    if open_page(&mut tx, job_id, page_no).await?.is_none() {
        return Ok(Settled::AlreadyRecorded);
    }
    let reservation = paying_reservation(&mut tx, &job).await?;
    // QF-3240: a credit-billed job's read pages are charged (in credits, at finish).
    let charged = end == PageEnd::Succeeded
        && (reservation.is_some() || (crate::credits::credit_billed(&job.options) && !job.test_mode));
    if let Some(reservation) = &reservation {
        if charged {
            ledger::commit_page_tx(&mut tx, reservation, page_no, now).await?;
        } else {
            ledger::release_page_tx(&mut tx, reservation, page_no, end.status(), now).await?;
        }
    }
    // On the database's clock: the dedupe window compares it
    // ([`crate::dedupe`]).
    sqlx::query(&format!(
        r#"UPDATE "OcrPage" SET status = $3, charged = $4, kind = $5, "resultKey" = $6, "checkpointHash" = $7, "imageSha256" = $8,
             "updatedAt" = {PROGRESS_NOW}
           WHERE "jobId" = $1 AND "pageNo" = $2"#,
    ))
    .bind(job_id)
    .bind(page_no as i32)
    .bind(end.status())
    .bind(charged)
    .bind(&result.kind)
    .bind(&result.result_key)
    .bind(&result.checkpoint_hash)
    .bind(&result.image_sha256)
    .execute(&mut *tx)
    .await?;
    sqlx::query(&format!(
        r#"UPDATE "OcrJob" SET "pagesDone" = "pagesDone" + 1, "pagesCharged" = "pagesCharged" + $2, "pagesFree" = "pagesFree" + $3,
             "updatedAt" = {PROGRESS_NOW}
           WHERE id = $1"#,
    ))
    .bind(job_id)
    .bind(i32::from(charged))
    .bind(i32::from(!charged))
    .execute(&mut *tx)
    .await?;
    if end == PageEnd::Succeeded {
        webhooks::enqueue_page_event(&mut tx, &job, page_no, now).await?;
    }
    tx.commit().await?;
    Ok(Settled::Recorded)
}

/// A page failed for good: its page is released, never charged.
pub async fn page_failed(
    pool: &PgPool,
    job_id: &str,
    page_no: i64,
    code: OcrErrorCode,
    now: NaiveDateTime,
) -> Result<Settled> {
    let mut tx = pool.begin().await?;
    let job = lock_job(&mut tx, job_id).await?;
    if job.status.terminal() {
        return Ok(Settled::JobClosed);
    }
    if open_page(&mut tx, job_id, page_no).await?.is_none() {
        return Ok(Settled::AlreadyRecorded);
    }
    if let Some(reservation) = paying_reservation(&mut tx, &job).await? {
        ledger::release_page_tx(&mut tx, &reservation, page_no, code.as_str(), now).await?;
    }
    sqlx::query(r#"UPDATE "OcrPage" SET status = 'failed', "errorCode" = $3, charged = false, "updatedAt" = $4 WHERE "jobId" = $1 AND "pageNo" = $2"#)
        .bind(job_id)
        .bind(page_no as i32)
        .bind(code.as_str())
        .bind(now)
        .execute(&mut *tx)
        .await?;
    sqlx::query(&format!(
        r#"UPDATE "OcrJob" SET "pagesFailed" = "pagesFailed" + 1, "updatedAt" = {PROGRESS_NOW} WHERE id = $1"#,
    ))
    .bind(job_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Settled::Recorded)
}

/// Every page is settled (or given up): the job takes its final status, any
/// page still open is failed and released, and the webhooks are queued.
pub async fn finish(
    pool: &PgPool,
    job_id: &str,
    result_key: Option<&str>,
    now: NaiveDateTime,
) -> Result<JobStatus> {
    let mut tx = pool.begin().await?;
    let mut job = lock_job(&mut tx, job_id).await?;
    if job.status.terminal() {
        return Ok(job.status);
    }
    let unsettled = job.page_count.unwrap_or(0) - job.pages_done - job.pages_failed;
    let status = JobStatus::finished(job.pages_done, job.pages_failed + unsettled.max(0));
    if job.status == JobStatus::Queued {
        set_status(&mut tx, &mut job, JobStatus::Running, None, now).await?;
    }
    let code = (status == JobStatus::Failed && job.error_code.is_none())
        .then_some(OcrErrorCode::EngineOutputInvalid.as_str());
    set_status(&mut tx, &mut job, status, code, now).await?;
    if unsettled > 0 {
        sqlx::query(r#"UPDATE "OcrJob" SET "pagesFailed" = "pagesFailed" + $2 WHERE id = $1"#)
            .bind(job_id)
            .bind(unsettled as i32)
            .execute(&mut *tx)
            .await?;
    }
    // QF-3240: a credit-billed job is charged once, for the pages it delivered.
    if crate::credits::credit_billed(&job.options) && !job.test_mode {
        crate::credits::charge_job(&mut tx, &job.id, &job.user_id, job.pages_charged, crate::credits::job_organisation(&job.options)).await?;
    }
    if let Some(key) = result_key {
        sqlx::query(r#"UPDATE "OcrJob" SET "resultKey" = $2 WHERE id = $1"#)
            .bind(job_id)
            .bind(key)
            .execute(&mut *tx)
            .await?;
    }
    close(&mut tx, &job, now).await?;
    tx.commit().await?;
    Ok(status)
}

/// The job failed as a whole (intake refused the file, the engine gave up,
/// an exhausted finalize task, the stuck-job sweeper): every page still held
/// is released, and every page already charged is refunded in the same
/// transaction ([`refund_job_tx`]), because a failed job delivers nothing
/// (architecture §15.1: `FAILED` charges no page).
pub async fn fail(
    pool: &PgPool,
    job_id: &str,
    code: &str,
    now: NaiveDateTime,
) -> Result<JobStatus> {
    let mut tx = pool.begin().await?;
    let mut job = lock_job(&mut tx, job_id).await?;
    if job.status.terminal() {
        return Ok(job.status);
    }
    set_status(&mut tx, &mut job, JobStatus::Failed, Some(code), now).await?;
    refund_job_tx(&mut tx, &job, now).await?;
    close(&mut tx, &job, now).await?;
    tx.commit().await?;
    Ok(JobStatus::Failed)
}

/// The ledger reason of a failed job's refunds.
pub const REFUND_JOB_FAILED: &str = "job_failed";

/// Reverses every COMMIT of the job exactly (one REFUND per commit, under
/// the ledger's `refund:{commit}` key, to the bucket it was charged to), and
/// marks its pages and counters uncharged. A replay refunds nothing twice.
/// Returns the pages refunded now.
pub async fn refund_job_tx(
    conn: &mut PgConnection,
    job: &JobRow,
    now: NaiveDateTime,
) -> Result<i64> {
    if job.test_mode {
        return Ok(0);
    }
    let commits: Vec<String> = sqlx::query_scalar(
        r#"SELECT c.id FROM "OcrLedgerEntry" c
           WHERE c."jobId" = $1 AND c.type = 'COMMIT'
             AND NOT EXISTS (SELECT 1 FROM "OcrLedgerEntry" r WHERE r."reversesId" = c.id AND r.type = 'REFUND')
           ORDER BY c."pageNo", c.id"#,
    )
    .bind(&job.id)
    .fetch_all(&mut *conn)
    .await?;
    let mut refunded = 0;
    for commit in &commits {
        if ledger::refund_tx(conn, commit, REFUND_JOB_FAILED, now)
            .await?
            .applied()
        {
            refunded += 1;
        }
    }
    sqlx::query(
        r#"UPDATE "OcrPage" SET charged = false, "updatedAt" = $2 WHERE "jobId" = $1 AND charged"#,
    )
    .bind(&job.id)
    .bind(now)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        r#"UPDATE "OcrJob" SET "pagesFree" = "pagesFree" + "pagesCharged", "pagesCharged" = 0, "updatedAt" = $2
           WHERE id = $1 AND "pagesCharged" > 0"#,
    )
    .bind(&job.id)
    .bind(now)
    .execute(&mut *conn)
    .await?;
    Ok(refunded)
}

/// A long intake is still making progress (another page opened, rendered or
/// stored): stamps the job's `updatedAt` on the database's clock
/// ([`PROGRESS_NOW`]), so the stuck-job sweeper (no progress for 30 minutes,
/// `crate::sweepers::fail_stuck_jobs`) never fails an intake that is moving,
/// whatever the clock of the worker running it says. Only an unfinished job
/// is touched, and its time never moves backwards. Returns whether the job is
/// still unfinished.
pub async fn progress(pool: &PgPool, job_id: &str) -> Result<bool> {
    Ok(sqlx::query(&format!(
        r#"UPDATE "OcrJob" SET "updatedAt" = GREATEST("updatedAt", {PROGRESS_NOW})
           WHERE id = $1 AND status IN ('queued','running')"#,
    ))
    .bind(job_id)
    .execute(pool)
    .await?
    .rows_affected()
        == 1)
}

/// What [`cancel`] did.
#[derive(Clone, Debug, PartialEq)]
pub struct Canceled {
    /// The job as it is now.
    pub job: JobRow,
    /// Canceled by this call (`false`: it had already finished).
    pub now: bool,
    /// Its finalize task was queued, so the result will cover the pages
    /// already done.
    pub finalizing: bool,
}

/// `POST /jobs/{id}/cancel` (architecture §13.2, §15.1): an unfinished job
/// becomes `canceled`; every page not yet done is released exactly (the
/// reservation's rest, in the same transaction) and its tasks stop; pages
/// already done stay charged and keep their results. When at least one page
/// was done, the job's `finalize` task is queued (re-queued if the cancel
/// stopped it), and the worker assembles and renders a result from those
/// pages and records it with [`finish_canceled`]: the job stays `canceled`,
/// with a result. A finished job is returned unchanged.
pub async fn cancel(pool: &PgPool, job_id: &str, now: NaiveDateTime) -> Result<Canceled> {
    let mut tx = pool.begin().await?;
    let mut job = lock_job(&mut tx, job_id).await?;
    if job.status.terminal() {
        tx.commit().await?;
        return Ok(Canceled {
            job,
            now: false,
            finalizing: false,
        });
    }
    set_status(&mut tx, &mut job, JobStatus::Canceled, None, now).await?;
    close(&mut tx, &job, now).await?;
    let finalizing = job.pages_done > 0 && job.page_count.is_some() && !job.test_mode;
    if finalizing {
        sqlx::query(&format!(
            r#"INSERT INTO "OcrPageTask" (id, "jobId", "userId", "pageNo", stage, status, attempts, "maxAttempts", priority, "availableAt", payload,
                 "createdAt", "updatedAt")
               VALUES ($1, $2, $3, 0, 'finalize', 'queued', 0, 5, $4, {due}, '{{}}'::jsonb, $5, $5)
               ON CONFLICT ("jobId", stage, "pageNo") DO UPDATE SET status = 'queued', attempts = 0, "availableAt" = {due},
                 "leaseOwner" = NULL, "leaseExpiresAt" = NULL, "lastErrorCode" = NULL, payload = '{{}}'::jsonb, "updatedAt" = $5"#,
            due = crate::queue::DB_NOW,
        ))
        .bind(format!("ocrtask_{}-{}", wf_foundation::ids::row_id(), job.id))
        .bind(&job.id)
        .bind(&job.user_id)
        .bind(if job.channel == Channel::Api { 1 } else { 0 })
        .bind(now)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(Canceled {
        job,
        now: true,
        finalizing,
    })
}

/// The worker rendered the result of a canceled job's done pages
/// ([`cancel`]): records it, and the job stays `canceled`. Nothing is
/// recorded when the job is no longer canceled, already has a result, or its
/// content was deleted meanwhile (`DELETE /jobs/{id}`); the caller then
/// removes what it stored. Returns whether the result was recorded.
pub async fn finish_canceled(
    pool: &PgPool,
    job_id: &str,
    result_key: &str,
    now: NaiveDateTime,
) -> Result<bool> {
    Ok(sqlx::query(
        r#"UPDATE "OcrJob" SET "resultKey" = $2, "updatedAt" = $3
           WHERE id = $1 AND status = 'canceled' AND "resultKey" IS NULL AND "contentDeletedAt" IS NULL"#,
    )
    .bind(job_id)
    .bind(result_key)
    .bind(now)
    .execute(pool)
    .await?
    .rows_affected()
        == 1)
}

/// Whether a canceled job's result is still being assembled (its finalize
/// task is queued or running, and nothing deleted the content).
pub async fn result_pending(pool: &PgPool, job: &JobRow) -> Result<bool> {
    if job.status != JobStatus::Canceled
        || job.result_key.is_some()
        || job.content_deleted_at.is_some()
    {
        return Ok(false);
    }
    Ok(sqlx::query_scalar(
        r#"SELECT EXISTS (SELECT 1 FROM "OcrPageTask" WHERE "jobId" = $1 AND stage = 'finalize' AND "pageNo" = 0
             AND status IN ('queued','leased'))"#,
    )
    .bind(&job.id)
    .fetch_one(pool)
    .await?)
}

/// Cancels a job that has not finished (pages done stay charged; the rest
/// are released). A finished job is returned unchanged. `DELETE /jobs/{id}`
/// uses it before deleting the job's content, so no result is assembled.
pub async fn cancel_tx(
    conn: &mut PgConnection,
    job_id: &str,
    now: NaiveDateTime,
) -> Result<JobRow> {
    let mut job = lock_job(conn, job_id).await?;
    if !job.status.terminal() {
        set_status(conn, &mut job, JobStatus::Canceled, None, now).await?;
        close(conn, &job, now).await?;
    }
    Ok(job)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_states_never_change_and_only_listed_moves_exist() {
        use JobStatus::*;
        let allowed = [
            (Queued, Running),
            (Queued, Failed),
            (Queued, Canceled),
            (Running, Completed),
            (Running, PartiallyCompleted),
            (Running, Failed),
            (Running, Canceled),
        ];
        for from in JobStatus::ALL {
            for to in JobStatus::ALL {
                assert_eq!(
                    from.can_transition(to),
                    allowed.contains(&(from, to)),
                    "{from:?} -> {to:?}"
                );
            }
            if from.terminal() {
                assert!(JobStatus::ALL.iter().all(|to| !from.can_transition(*to)));
            }
            assert_eq!(JobStatus::parse(from.as_str()), Some(from));
        }
        assert!(!Queued.terminal() && !Running.terminal() && Canceled.terminal());
    }

    #[test]
    fn a_finished_job_is_failed_partial_or_complete_by_its_pages() {
        assert_eq!(JobStatus::finished(0, 0), JobStatus::Failed);
        assert_eq!(JobStatus::finished(0, 3), JobStatus::Failed);
        assert_eq!(JobStatus::finished(2, 1), JobStatus::PartiallyCompleted);
        assert_eq!(JobStatus::finished(3, 0), JobStatus::Completed);
    }
}
