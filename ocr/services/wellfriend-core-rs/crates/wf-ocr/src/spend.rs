//! AI cost per person (architecture §16): the worker records what each page
//! and each document step cost ([`record`], `OcrSpendDay`, per UTC day, mode
//! and lane), and two guards read it.
//!
//! - **The free tier's daily cost cap.** Once the free lane's cost of the
//!   UTC day reaches `WELLFRIEND_OCR_FREE_DAILY_COST_CAP_USD`
//!   ([`crate::config::QueueLimits`]), the lease holds free intake and page
//!   tasks until the next UTC day ([`crate::fairness`]); paid tasks never
//!   wait for it. Unset, there is no cap. While it holds, the sweepers keep
//!   the held jobs' reservations open until the next day
//!   ([`hold_free_reservations`]), and the stuck-job sweeper leaves a job
//!   whose tasks wait for their first turn alone.
//! - **Spend alerts.** An account whose AI cost per page over the last
//!   [`ALERT_WINDOW_DAYS`] days runs above [`ALERT_FACTOR`] × its mode's
//!   average (with at least [`ALERT_MIN_PAGES`] pages) is paused for review:
//!   `OcrPageAccount.spendReviewAt` is set, an error is logged for the
//!   on-call alert, and the lease runs none of its tasks until an admin
//!   clears it ([`clear_review`]); its jobs keep their reservations meanwhile
//!   and fail, releasing every page, if the review outlasts them.
//!
//! Every day here is the database's UTC day ([`crate::queue::DB_NOW`]): a
//! cost is recorded on it, the cap and the alert's window read it, and a held
//! reservation lasts until the database's next day, so a worker whose clock
//! is hours off neither moves spend to another day nor lifts or keeps the cap
//! early.
//!
//! Costs are internal and never shown to users or named in responses.

use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use sqlx::{PgConnection, PgPool, Row};

use crate::config::{OcrConfig, QueueLimits};
use crate::error::ApiResult;
use crate::ledger::db as ledger;
use crate::queue::{DB_NOW, db_today};

/// Cost per page above this multiple of the mode's average pauses the account.
pub const ALERT_FACTOR: f64 = 3.0;
/// The days of spend the alert compares.
pub const ALERT_WINDOW_DAYS: i64 = 7;
/// Fewer pages than this in the window are too few to judge.
pub const ALERT_MIN_PAGES: i64 = 20;
/// The longest a job waits for its first turn before the stuck-job sweeper
/// fails it anyway (architecture §15.3's batch limit).
pub const WAIT_LIMIT_HOURS: i64 = 48;

/// The UTC day of `now`.
pub fn day(now: NaiveDateTime) -> NaiveDate {
    now.date()
}

/// The start of the next UTC day.
pub fn next_day(now: NaiveDateTime) -> NaiveDateTime {
    now.date()
        .succ_opt()
        .unwrap_or(now.date())
        .and_time(NaiveTime::MIN)
}

/// Adds a page's or a document step's AI cost to the person's day (the
/// database's UTC day; `now` stamps the row). `pages` counts pages the engine
/// read (0 for a document step).
pub async fn record(
    pool: &PgPool,
    user_id: &str,
    mode: &str,
    free: bool,
    pages: i64,
    cost_micro_usd: u64,
    now: NaiveDateTime,
) -> ApiResult<()> {
    if pages <= 0 && cost_micro_usd == 0 {
        return Ok(());
    }
    sqlx::query(&format!(
        r#"INSERT INTO "OcrSpendDay" (id, "userId", day, mode, free, pages, "costMicroUsd", "createdAt", "updatedAt")
           VALUES ($1, $2, {today}, $3, $4, $5, $6, $7, $7)
           ON CONFLICT (day, "userId", mode, free) DO UPDATE SET pages = "OcrSpendDay".pages + EXCLUDED.pages,
             "costMicroUsd" = "OcrSpendDay"."costMicroUsd" + EXCLUDED."costMicroUsd", "updatedAt" = EXCLUDED."updatedAt""#,
        today = db_today(),
    ))
    .bind(format!("ocrspend_{}", wf_foundation::ids::row_id()))
    .bind(user_id)
    .bind(mode)
    .bind(free)
    .bind(i32::try_from(pages.max(0)).unwrap_or(i32::MAX))
    .bind(i64::try_from(cost_micro_usd).unwrap_or(i64::MAX))
    .bind(now)
    .execute(pool)
    .await?;
    Ok(())
}

/// The free lane's AI cost so far on the database's UTC day, in micro-USD.
pub async fn free_spend_today(conn: &mut PgConnection) -> ApiResult<i64> {
    Ok(sqlx::query_scalar(&format!(
        r#"SELECT COALESCE(SUM("costMicroUsd"), 0)::bigint FROM "OcrSpendDay" WHERE day = {today} AND free"#,
        today = db_today(),
    ))
    .fetch_one(&mut *conn)
    .await?)
}

/// Whether the free tier's daily cap is reached (never without a cap).
pub async fn free_cap_reached(conn: &mut PgConnection, limits: &QueueLimits) -> ApiResult<bool> {
    let Some(cap) = limits.free_daily_cost_cap_micro_usd else {
        return Ok(false);
    };
    let spent = free_spend_today(conn).await?;
    Ok(u64::try_from(spent).unwrap_or(0) >= cap)
}

/// While the free tier's cap holds free work, every running free job with
/// held intake or page tasks keeps its reservation open until the
/// database's next UTC day plus the reservation's lifetime (never past [`WAIT_LIMIT_HOURS`] from
/// the job's creation, and never shortened), so the stuck-reservation
/// sweeper does not release pages a held job will still read. Returns the
/// reservations extended.
pub async fn hold_free_reservations(
    pool: &PgPool,
    config: &OcrConfig,
    now: NaiveDateTime,
) -> ApiResult<u64> {
    let mut conn = pool.acquire().await?;
    if !free_cap_reached(&mut conn, &config.queue).await? {
        return Ok(0);
    }
    let ttl = chrono::Duration::from_std(config.limits.reservation_ttl)
        .unwrap_or(chrono::Duration::hours(6));
    let until = format!(
        "(date_trunc('day', {DB_NOW}) + interval '1 day' + make_interval(secs => $2::float8))"
    );
    Ok(sqlx::query(&format!(
        r#"UPDATE "OcrReservation" r SET "expiresAt" = LEAST({until}, j."createdAt" + make_interval(hours => $3)), "updatedAt" = $1
           FROM "OcrJob" j
           WHERE j.id = r."jobId" AND r.status = 'OPEN' AND j.status IN ('queued','running')
             AND r."expiresAt" < LEAST({until}, j."createdAt" + make_interval(hours => $3))
             AND NOT wellfriend_ocr_paid_lane(j."userId")
             AND EXISTS (SELECT 1 FROM "OcrPageTask" t WHERE t."jobId" = j.id AND t.status = 'queued' AND t.stage IN ('intake','page'))"#,
    ))
    .bind(now)
    .bind(ttl.num_seconds() as f64)
    .bind(WAIT_LIMIT_HOURS as i32)
    .execute(&mut *conn)
    .await?
    .rows_affected())
}

/// One account the spend alert paused.
#[derive(Clone, Debug, PartialEq)]
pub struct SpendAlert {
    pub user_id: String,
    pub mode: String,
    pub pages: i64,
    pub cost_per_page_micro_usd: f64,
    pub mode_average_micro_usd: f64,
}

impl SpendAlert {
    fn note(&self) -> String {
        format!(
            "{} mode: {:.0} micro-USD per page over {} pages, {:.1}x the mode's average of {:.0} (last {} days)",
            self.mode,
            self.cost_per_page_micro_usd,
            self.pages,
            self.cost_per_page_micro_usd / self.mode_average_micro_usd.max(f64::MIN_POSITIVE),
            self.mode_average_micro_usd,
            ALERT_WINDOW_DAYS
        )
    }
}

/// The spend alert (architecture §16): pauses for review every account not
/// already paused whose cost per page in a mode over the last
/// [`ALERT_WINDOW_DAYS`] days of the database's clock (since its last
/// cleared review, from the day after) is above [`ALERT_FACTOR`] × that mode's average over all accounts,
/// with at least [`ALERT_MIN_PAGES`] pages. Each is logged as an error for the
/// on-call alert. Safe to run on every sweep.
pub async fn review_spend(pool: &PgPool, now: NaiveDateTime) -> ApiResult<Vec<SpendAlert>> {
    let rows = sqlx::query(&format!(
        r#"WITH bounds AS (SELECT {today} - $1::int AS since, {today} AS until),
           average AS (
             SELECT mode, SUM("costMicroUsd")::float8 / NULLIF(SUM(pages), 0) AS per_page
             FROM "OcrSpendDay", bounds WHERE day BETWEEN bounds.since AND bounds.until GROUP BY mode),
           per_account AS (
             SELECT s."userId", s.mode, SUM(s.pages)::bigint AS pages, SUM(s."costMicroUsd")::float8 AS cost
             FROM bounds, "OcrSpendDay" s LEFT JOIN "OcrPageAccount" a ON a."userId" = s."userId"
             WHERE s.day BETWEEN bounds.since AND bounds.until AND (a."spendReviewClearedAt" IS NULL OR s.day > a."spendReviewClearedAt"::date)
               AND (a."spendReviewAt" IS NULL)
               -- QF-4741 (WF-88): the guest owner is every guest at once, so it is
               -- never paused (that would stop every guest). Guests run on the free
               -- lane under the free tier's daily cost cap, at standard quality at most.
               AND s."userId" <> $4
             GROUP BY s."userId", s.mode)
           SELECT c."userId", c.mode, c.pages, c.cost / c.pages AS per_page, m.per_page AS average
           FROM per_account c JOIN average m ON m.mode = c.mode
           WHERE c.pages >= $2 AND m.per_page > 0 AND c.cost / c.pages > $3 * m.per_page
           ORDER BY c."userId", c.mode"#,
        today = db_today(),
    ))
    .bind((ALERT_WINDOW_DAYS - 1) as i32)
    .bind(ALERT_MIN_PAGES)
    .bind(ALERT_FACTOR)
    .bind(wf_foundation::studio_guest::GUEST_OWNER_USER_ID)
    .fetch_all(pool)
    .await?;
    let mut alerts = Vec::new();
    for row in &rows {
        let alert = SpendAlert {
            user_id: row.get("userId"),
            mode: row.get("mode"),
            pages: row.get("pages"),
            cost_per_page_micro_usd: row.get("per_page"),
            mode_average_micro_usd: row.get("average"),
        };
        if alerts
            .iter()
            .any(|a: &SpendAlert| a.user_id == alert.user_id)
        {
            continue;
        }
        let mut tx = pool.begin().await?;
        let account = ledger::lock_account(&mut tx, &alert.user_id, now)
            .await
            .map_err(|error| crate::error::OcrApiError::internal(format!("ledger: {error}")))?;
        let paused = sqlx::query(
            r#"UPDATE "OcrPageAccount" SET "spendReviewAt" = $2, "spendReviewNote" = $3, "updatedAt" = $2
               WHERE id = $1 AND "spendReviewAt" IS NULL"#,
        )
        .bind(&account.id)
        .bind(now)
        .bind(alert.note())
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        tx.commit().await?;
        if paused {
            tracing::error!(
                target: "ocr_spend_alert",
                account = %account.id,
                mode = %alert.mode,
                pages = alert.pages,
                cost_per_page_micro_usd = alert.cost_per_page_micro_usd,
                mode_average_micro_usd = alert.mode_average_micro_usd,
                "OCR account paused for review: AI cost per page above {ALERT_FACTOR}x its mode's average"
            );
            alerts.push(alert);
        }
    }
    Ok(alerts)
}

/// Ends a spend review (an admin's decision): the account's tasks lease
/// again, and the alert measures only spend from the day after. Returns
/// whether a review was open.
pub async fn clear_review(pool: &PgPool, user_id: &str, now: NaiveDateTime) -> ApiResult<bool> {
    let mut conn = pool.acquire().await?;
    clear_review_in(&mut conn, user_id, now).await
}

/// [`clear_review`] inside the caller's transaction (the private Admin
/// command records its receipt and audit row in the same one). The clearing
/// is stamped on the database's clock: [`review_spend`] measures from the
/// database's day after it, whatever the admin server's clock says (`now`
/// stamps `updatedAt` only).
pub async fn clear_review_in(
    conn: &mut PgConnection,
    user_id: &str,
    now: NaiveDateTime,
) -> ApiResult<bool> {
    let cleared = sqlx::query(&format!(
        r#"UPDATE "OcrPageAccount" SET "spendReviewAt" = NULL, "spendReviewNote" = NULL, "spendReviewClearedAt" = {DB_NOW}, "updatedAt" = $2
           WHERE "userId" = $1 AND "spendReviewAt" IS NOT NULL"#,
    ))
    .bind(user_id)
    .bind(now)
    .execute(&mut *conn)
    .await?
    .rows_affected()
        == 1;
    if cleared {
        tracing::info!(target: "ocr_spend_alert", "OCR spend review cleared");
    }
    Ok(cleared)
}

/// One account's spend review, open or recently cleared.
#[derive(Clone, Debug, PartialEq)]
pub struct SpendReview {
    pub user_id: String,
    /// When the alert paused it (none once cleared).
    pub paused_at: Option<NaiveDateTime>,
    pub note: Option<String>,
    pub cleared_at: Option<NaiveDateTime>,
}

/// The open review of `user_id`, locked for the caller's transaction.
pub async fn open_review_in(
    conn: &mut PgConnection,
    user_id: &str,
) -> ApiResult<Option<SpendReview>> {
    let row = sqlx::query(
        r#"SELECT "userId", "spendReviewAt", "spendReviewNote", "spendReviewClearedAt" FROM "OcrPageAccount"
           WHERE "userId" = $1 AND "spendReviewAt" IS NOT NULL FOR UPDATE"#,
    )
    .bind(user_id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row.map(|row| review_of(&row)))
}

fn review_of(row: &sqlx::postgres::PgRow) -> SpendReview {
    SpendReview {
        user_id: row.get("userId"),
        paused_at: row.get("spendReviewAt"),
        note: row.get("spendReviewNote"),
        cleared_at: row.get("spendReviewClearedAt"),
    }
}

/// Every account paused for review, oldest pause first, then those cleared
/// since `cleared_since`, newest first (the private Admin list; at most 200
/// of each).
pub async fn reviews(
    pool: &PgPool,
    cleared_since: NaiveDateTime,
) -> ApiResult<(Vec<SpendReview>, Vec<SpendReview>)> {
    let open = sqlx::query(
        r#"SELECT "userId", "spendReviewAt", "spendReviewNote", "spendReviewClearedAt" FROM "OcrPageAccount"
           WHERE "spendReviewAt" IS NOT NULL ORDER BY "spendReviewAt", "userId" LIMIT 200"#,
    )
    .fetch_all(pool)
    .await?;
    let cleared = sqlx::query(
        r#"SELECT "userId", "spendReviewAt", "spendReviewNote", "spendReviewClearedAt" FROM "OcrPageAccount"
           WHERE "spendReviewAt" IS NULL AND "spendReviewClearedAt" >= $1
           ORDER BY "spendReviewClearedAt" DESC, "userId" LIMIT 200"#,
    )
    .bind(cleared_since)
    .fetch_all(pool)
    .await?;
    Ok((
        open.iter().map(review_of).collect(),
        cleared.iter().map(review_of).collect(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_next_utc_day_starts_at_midnight() {
        let at = |s: &str| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").unwrap();
        assert_eq!(
            next_day(at("2026-11-01 13:45:00")),
            at("2026-11-02 00:00:00")
        );
        assert_eq!(
            next_day(at("2026-12-31 23:59:59")),
            at("2027-01-01 00:00:00")
        );
        assert_eq!(
            next_day(at("2026-11-01 00:00:00")),
            at("2026-11-02 00:00:00")
        );
        assert_eq!(day(at("2026-11-01 23:59:59")).to_string(), "2026-11-01");
    }
}
