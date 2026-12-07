//! The monthly browser allowance (architecture §3.8): on the browser channel
//! (a signed-in session at `/dashboard/ocr`), every person gets
//! [`FREE_RUNS_PER_MONTH`] free runs per UTC month, a run being free when it
//! has at most [`FREE_RUN_MAX_PAGES`] pages. Any other browser run (more
//! pages, or the month's free runs used up) is charged in full from the page
//! balance, exactly as before; the API channel never uses the allowance.
//!
//! | Step | What happens |
//! |---|---|
//! | intake counted the pages ([`crate::lifecycle::admit_pages`]) | [`take_tx`]: a free run when the job is a browser job of ≤ 15 pages and the month has one left; otherwise the pages are reserved |
//! | the job fails or is canceled | [`return_tx`]: the free run is returned, once |
//! | `GET /usage`, `/api/studio/v1/allowance` | [`monthly_allowance`] |
//!
//! A free run is one `OcrMonthlyFreeRun` row keyed by its job; the month is
//! the database's UTC month (`YYYY-MM`, [`crate::queue::DB_NOW`]) when the
//! run was admitted, so the count starts again on the 1st with no sweeper.
//! The run is taken under the page account's row lock, the same lock every
//! reservation takes, so two runs admitted together cannot both take the last
//! free run. No page leaves a bucket for a free run, and the one-time free
//! grant (§3.1) is untouched: its pages pay for the runs the allowance does
//! not cover.
//!
//! Guests (§3.9, `wf_foundation::studio_guest`) have their own free runs:
//! [`FREE_RUNS_PER_MONTH`] per guest and as many per network per UTC month,
//! one `OcrGuestFreeRun` row per run naming both. A guest job is free only
//! when both have one left and it has at most [`FREE_RUN_MAX_PAGES`] pages
//! ([`take_guest_tx`], under transaction-scoped advisory locks on the guest
//! and then its network, the guest counterpart of the page account's row
//! lock); otherwise intake fails it with `sign_up_required`. No guest job
//! ever reserves pages.

use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};

use crate::ledger::LedgerError;
use crate::ledger::db as ledger;

/// Free browser runs per person per UTC month.
pub const FREE_RUNS_PER_MONTH: i64 = 100;
/// A run is free only when it has at most this many pages.
pub const FREE_RUN_MAX_PAGES: i64 = 15;
/// The browser upload cap for a person on no developer plan, or a signed-out
/// visitor: QF-5913, the FREE plan's per-file limit (100 MB) from the one plan
/// table; a developer plan (D1, D2, D3, or a timed grant of one) keeps the
/// API's own cap. Neither is ever above the OCR service's own cap (`api_max`).
pub fn browser_max_upload_bytes() -> usize {
    usize::try_from(wf_foundation::upload_limits::plan_max_file_bytes("FREE")).unwrap_or(usize::MAX)
}

/// The database's UTC month, `YYYY-MM`.
fn db_month() -> String {
    format!("to_char({}, 'YYYY-MM')", crate::queue::DB_NOW)
}

/// The allowance of one month.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonthlyAllowance {
    /// `YYYY-MM`, UTC.
    pub month: String,
    pub free_runs: i64,
    pub used: i64,
    pub remaining: i64,
    pub free_page_limit: i64,
}

impl MonthlyAllowance {
    /// `{ month, freeRuns, used, remaining, freePageLimit }`.
    pub fn to_json(&self) -> Value {
        json!({
            "month": self.month,
            "freeRuns": self.free_runs,
            "used": self.used,
            "remaining": self.remaining,
            "freePageLimit": self.free_page_limit,
        })
    }
}

impl MonthlyAllowance {
    /// QF-3244: the allowance every customer surface reports while OCR is
    /// billed in plan credits (QF-3240, the production default): a
    /// credit-billed job takes no free run, so there is none to offer.
    pub fn withdrawn(month: impl Into<String>) -> Self {
        MonthlyAllowance { month: month.into(), free_runs: 0, used: 0, remaining: 0, free_page_limit: 0 }
    }
}

/// The person's allowance this UTC month (the database's clock): free runs
/// taken and not returned, and those left.
pub async fn monthly_allowance(
    pool: &PgPool,
    user_id: &str,
) -> Result<MonthlyAllowance, sqlx::Error> {
    let (month, used): (String, i64) = sqlx::query_as(&format!(
        r#"SELECT m.month, (SELECT COUNT(*) FROM "OcrMonthlyFreeRun" r
                             WHERE r."userId" = $1 AND r.month = m.month AND r."returnedAt" IS NULL)
           FROM (SELECT {} AS month) m"#,
        db_month()
    ))
    .bind(user_id)
    .fetch_one(pool)
    .await?;
    Ok(MonthlyAllowance {
        month,
        free_runs: FREE_RUNS_PER_MONTH,
        used,
        remaining: (FREE_RUNS_PER_MONTH - used).max(0),
        free_page_limit: FREE_RUN_MAX_PAGES,
    })
}

/// The pages a browser job can spend now: `GET /usage` `available.browser`,
/// for other crates' summaries (the Studio allowance).
pub async fn browser_pages_available(pool: &PgPool, user_id: &str) -> Result<i64, LedgerError> {
    let (account, current) = ledger::account_at(pool, user_id).await?;
    let buckets = ledger::buckets(pool, user_id).await?;
    let views: Vec<_> = buckets.iter().map(|bucket| bucket.view.clone()).collect();
    let overflow = account.as_ref().is_none_or(|account| account.overflow);
    Ok(crate::ledger::available_for(
        &views,
        crate::ledger::Channel::Browser,
        overflow,
        current,
    ))
}

/// The browser upload cap: the API's own (`api_max`) for a developer plan,
/// otherwise at most [`browser_max_upload_bytes`].
pub fn browser_upload_cap(api_max: usize, developer_plan: bool) -> usize {
    if developer_plan {
        api_max
    } else {
        api_max.min(browser_max_upload_bytes())
    }
}

/// Takes a free run for a browser job of `pages` pages, under the page
/// account's row lock (taken here; the caller holds the job's lock, the
/// ledger's lock order). `false`: the job is charged instead (more than
/// [`FREE_RUN_MAX_PAGES`] pages, the month's free runs used up, or a
/// restricted account, which the reservation then refuses). A job takes at
/// most one free run.
pub async fn take_tx(
    conn: &mut PgConnection,
    user_id: &str,
    job_id: &str,
    pages: i64,
    now: chrono::NaiveDateTime,
) -> Result<bool, LedgerError> {
    if !(1..=FREE_RUN_MAX_PAGES).contains(&pages) {
        return Ok(false);
    }
    let account = ledger::lock_account(conn, user_id, now).await?;
    if account.restricted {
        return Ok(false);
    }
    let taken = sqlx::query(&format!(
        r#"INSERT INTO "OcrMonthlyFreeRun" (id, "userId", month, "jobId", pages, "createdAt")
           SELECT $1, $2, m.month, $3, $4, $5 FROM (SELECT {} AS month) m
           WHERE (SELECT COUNT(*) FROM "OcrMonthlyFreeRun" r
                  WHERE r."userId" = $2 AND r.month = m.month AND r."returnedAt" IS NULL) < $6
           ON CONFLICT ("jobId") DO NOTHING"#,
        db_month()
    ))
    .bind(wf_foundation::ids::row_id())
    .bind(user_id)
    .bind(job_id)
    .bind(pages as i32)
    .bind(now)
    .bind(FREE_RUNS_PER_MONTH)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    Ok(taken == 1)
}

/// Whether the job runs on a free run (a person's or a guest's, taken and
/// not returned).
pub async fn is_free_run(conn: &mut PgConnection, job_id: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        r#"SELECT EXISTS (SELECT 1 FROM "OcrMonthlyFreeRun" WHERE "jobId" = $1 AND "returnedAt" IS NULL)
               OR EXISTS (SELECT 1 FROM "OcrGuestFreeRun" WHERE "jobId" = $1 AND "returnedAt" IS NULL)"#,
    )
    .bind(job_id)
    .fetch_one(conn)
    .await
}

/// Returns a failed or canceled job's free run (a person's or a guest's) to
/// its month. Idempotent: `true` only the first time.
pub async fn return_tx(
    conn: &mut PgConnection,
    job_id: &str,
    now: chrono::NaiveDateTime,
) -> Result<bool, sqlx::Error> {
    let person = sqlx::query(
        r#"UPDATE "OcrMonthlyFreeRun" SET "returnedAt" = $2 WHERE "jobId" = $1 AND "returnedAt" IS NULL"#,
    )
    .bind(job_id)
    .bind(now)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    let guest = sqlx::query(
        r#"UPDATE "OcrGuestFreeRun" SET "returnedAt" = $2 WHERE "jobId" = $1 AND "returnedAt" IS NULL"#,
    )
    .bind(job_id)
    .bind(now)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    Ok(person + guest == 1)
}

/// A guest's and its network's free runs this UTC month (the database's
/// clock): `(month, the guest's, the network's)`.
pub async fn guest_used(
    pool: &PgPool,
    guest_id: &str,
    network_key: &str,
) -> Result<(String, i64, i64), sqlx::Error> {
    sqlx::query_as(&format!(
        r#"SELECT m.month,
             (SELECT COUNT(*) FROM "OcrGuestFreeRun" r WHERE r."guestId" = $1 AND r.month = m.month AND r."returnedAt" IS NULL),
             (SELECT COUNT(*) FROM "OcrGuestFreeRun" r WHERE r."networkKey" = $2 AND r.month = m.month AND r."returnedAt" IS NULL)
           FROM (SELECT {} AS month) m"#,
        db_month()
    ))
    .bind(guest_id)
    .bind(network_key)
    .fetch_one(pool)
    .await
}

/// A guest's allowance this UTC month: the free runs left are the fewer of
/// the guest's own and its network's.
pub async fn guest_monthly_allowance(
    pool: &PgPool,
    guest_id: &str,
    network_key: &str,
) -> Result<MonthlyAllowance, sqlx::Error> {
    let (month, guest, network) = guest_used(pool, guest_id, network_key).await?;
    let used = guest.max(network).min(FREE_RUNS_PER_MONTH);
    Ok(MonthlyAllowance {
        month,
        free_runs: FREE_RUNS_PER_MONTH,
        used,
        remaining: FREE_RUNS_PER_MONTH - used,
        free_page_limit: FREE_RUN_MAX_PAGES,
    })
}

/// Takes a free run for a guest's job of `pages` pages, under
/// transaction-scoped advisory locks on the guest and then on its network
/// (the caller holds the job's lock; nothing locks a guest after a
/// network). `false`: the job cannot run free (more than
/// [`FREE_RUN_MAX_PAGES`] pages, or the guest's or the network's free runs
/// used up) and intake fails it with `sign_up_required`.
pub async fn take_guest_tx(
    conn: &mut PgConnection,
    guest_id: &str,
    network_key: &str,
    job_id: &str,
    pages: i64,
    now: chrono::NaiveDateTime,
) -> Result<bool, sqlx::Error> {
    if !(1..=FREE_RUN_MAX_PAGES).contains(&pages) {
        return Ok(false);
    }
    for subject in [
        format!("guest:{guest_id}"),
        format!("network:{network_key}"),
    ] {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('wellfriend:ocr-guest-allowance:' || $1, 0))")
            .bind(subject)
            .execute(&mut *conn)
            .await?;
    }
    let taken = sqlx::query(&format!(
        r#"INSERT INTO "OcrGuestFreeRun" (id, "guestId", "networkKey", month, "jobId", pages, "createdAt")
           SELECT $1, $2, $3, m.month, $4, $5, $6 FROM (SELECT {} AS month) m
           WHERE (SELECT COUNT(*) FROM "OcrGuestFreeRun" r
                  WHERE r."guestId" = $2 AND r.month = m.month AND r."returnedAt" IS NULL) < $7
             AND (SELECT COUNT(*) FROM "OcrGuestFreeRun" r
                  WHERE r."networkKey" = $3 AND r.month = m.month AND r."returnedAt" IS NULL) < $7
           ON CONFLICT ("jobId") DO NOTHING"#,
        db_month()
    ))
    .bind(wf_foundation::ids::row_id())
    .bind(guest_id)
    .bind(network_key)
    .bind(job_id)
    .bind(pages as i32)
    .bind(now)
    .bind(FREE_RUNS_PER_MONTH)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    Ok(taken == 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn developer_plans_keep_the_api_cap_and_everyone_else_gets_the_free_limit() {
        let api = 300 * 1024 * 1024;
        assert_eq!(browser_upload_cap(api, true), api);
        assert_eq!(browser_upload_cap(api, false), 100 * 1024 * 1024);
        assert_eq!(
            browser_upload_cap(10 * 1024 * 1024, false),
            10 * 1024 * 1024
        );
        let allowance = MonthlyAllowance {
            month: "2026-11".into(),
            free_runs: 100,
            used: 3,
            remaining: 97,
            free_page_limit: 15,
        };
        assert_eq!(
            allowance.to_json(),
            json!({ "month": "2026-11", "freeRuns": 100, "used": 3, "remaining": 97, "freePageLimit": 15 })
        );
    }
}
