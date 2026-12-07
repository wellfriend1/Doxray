//! PDF editing sessions (QF-7160) as one entitlement shared by the editor
//! (`wf_platform_server::studio::editor_sessions`, which counts them) and the
//! private Admin (QF-7410: `wf_support` Customer 360 shows a customer's month
//! and resets it).
//!
//! A FREE account and a guest get [`FREE_SESSIONS_PER_MONTH`] sessions per
//! UTC calendar month; every paid plan is unlimited. A signed-in user's count
//! is their `StudioAllowance` row on channel [`CHANNEL`] for the month; the
//! session windows are `PdfEditorSession` rows.

use chrono::{DateTime, Datelike, NaiveDateTime, TimeZone, Utc};
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};

/// The monthly allowance channel of PDF editing sessions.
pub const CHANNEL: &str = "pdf-editor";
/// Free editing sessions per UTC month (FREE accounts and guests alike).
pub const FREE_SESSIONS_PER_MONTH: i64 = 12;
/// How long one session lasts: the same document opened again within it is the same session.
pub const SESSION_MINUTES: i64 = 60;

/// The allowance month of an instant: its UTC `YYYY-MM`.
pub fn month_of(at: DateTime<Utc>) -> String {
    at.format("%Y-%m").to_string()
}

/// The first instant of the month after `at` (when the count renews).
pub fn renews_at(at: DateTime<Utc>) -> DateTime<Utc> {
    let (year, month) = if at.month() == 12 { (at.year() + 1, 1) } else { (at.year(), at.month() + 1) };
    Utc.with_ymd_and_hms(year, month, 1, 0, 0, 0).single().unwrap_or(at)
}

/// Why a customer's sessions are unlimited, if they are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Basis {
    /// The personal plan is a paid developer tier (a purchase, a timed grant or a custom plan's tier).
    PaidPlan(String),
    /// A live Team seat: unlimited while the customer works in that organisation.
    TeamSeat(Vec<String>),
    /// FREE: the monthly allowance applies.
    Free,
}

/// One customer's editing sessions this month, as the Admin shows it.
#[derive(Debug, Clone)]
pub struct Allowance {
    pub month: String,
    pub used: i64,
    pub basis: Basis,
    /// Session windows still open now.
    pub running: i64,
    /// The last session this month.
    pub last_started_at: Option<NaiveDateTime>,
    pub renews_at: DateTime<Utc>,
}

impl Allowance {
    /// Unlimited in the customer's own workspace (a paid personal plan).
    pub fn unlimited(&self) -> bool {
        matches!(self.basis, Basis::PaidPlan(_))
    }

    pub fn remaining(&self) -> Option<i64> {
        (!self.unlimited()).then(|| (FREE_SESSIONS_PER_MONTH - self.used).max(0))
    }

    pub fn basis_text(&self) -> String {
        match &self.basis {
            Basis::PaidPlan(tier) => format!("Unlimited: paid plan ({tier})"),
            Basis::TeamSeat(organisations) => format!(
                "{FREE_SESSIONS_PER_MONTH} a month in their own workspace; unlimited while working in {} (Team seat)",
                organisations.join(", ")
            ),
            Basis::Free => format!("{FREE_SESSIONS_PER_MONTH} a month (free plan)"),
        }
    }

    pub fn json(&self) -> Value {
        json!({
            "month": self.month,
            "used": self.used,
            "limit": if self.unlimited() { Value::Null } else { json!(FREE_SESSIONS_PER_MONTH) },
            "remaining": self.remaining(),
            "unlimited": self.unlimited(),
            "basis": self.basis_text(),
            "running": self.running,
            "lastStartedAt": self.last_started_at.map(crate::time::iso),
            "renewsAt": self.renews_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        })
    }
}

/// The basis of `user_id`'s entitlement at `at`.
pub async fn basis(conn: &mut PgConnection, user_id: &str, at: NaiveDateTime) -> Result<Basis, sqlx::Error> {
    use crate::plan::{PlanError, developer_plan_rank, read_timed_plan_access_tx};
    let tier = match read_timed_plan_access_tx(conn, user_id, at).await {
        Ok(access) => access.developer_plan,
        Err(PlanError::Database(error)) => return Err(error),
        // A plan awaiting reconciliation keeps its stored tier (as the editor does).
        Err(_) => sqlx::query_scalar::<_, String>(r#"SELECT COALESCE("developerPlan",'FREE') FROM "User" WHERE id=$1"#)
            .bind(user_id)
            .fetch_optional(&mut *conn)
            .await?
            .unwrap_or_else(|| "FREE".into()),
    };
    if developer_plan_rank(&tier) > 0 {
        return Ok(Basis::PaidPlan(tier.to_ascii_uppercase()));
    }
    let seats: Vec<String> = sqlx::query_scalar(&format!(
        r#"SELECT COALESCE(NULLIF(x.name, ''), x."publicId", x.id) FROM "Organisation" x
             JOIN "Membership" m ON m."organisationId" = x.id AND m."userId" = $1
           WHERE {} ORDER BY 1 LIMIT 10"#,
        crate::team_plan::LIVE_SEAT_SQL
    ))
    .bind(user_id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(if seats.is_empty() { Basis::Free } else { Basis::TeamSeat(seats) })
}

/// `user_id`'s editing sessions in the month of `now`.
pub async fn allowance(conn: &mut PgConnection, user_id: &str, now: DateTime<Utc>) -> Result<Allowance, sqlx::Error> {
    let month = month_of(now);
    let used: Option<i32> = sqlx::query_scalar(r#"SELECT used FROM "StudioAllowance" WHERE "userId"=$1 AND channel=$2 AND month=$3"#)
        .bind(user_id)
        .bind(CHANNEL)
        .bind(&month)
        .fetch_optional(&mut *conn)
        .await?;
    let windows = sqlx::query(
        r#"SELECT COUNT(*) FILTER (WHERE "expiresAt" > $3) AS running, MAX("startedAt") AS last
             FROM "PdfEditorSession" WHERE "userId"=$1 AND "guestId" IS NULL AND month=$2"#,
    )
    .bind(user_id)
    .bind(&month)
    .bind(now.naive_utc())
    .fetch_one(&mut *conn)
    .await?;
    Ok(Allowance {
        month,
        used: i64::from(used.unwrap_or(0)),
        basis: basis(conn, user_id, now.naive_utc()).await?,
        running: windows.get::<i64, _>("running"),
        last_started_at: windows.get("last"),
        renews_at: renews_at(now),
    })
}

/// QF-7410: gives `user_id` the month's sessions back (the Admin reset): the month's count is set to zero and its
/// session windows stop counting. Returns the count before. The caller audits it in the same transaction.
pub async fn reset_month(conn: &mut PgConnection, user_id: &str, month: &str) -> Result<i64, sqlx::Error> {
    let before: Option<i32> = sqlx::query_scalar(
        r#"SELECT used FROM "StudioAllowance" WHERE "userId"=$1 AND channel=$2 AND month=$3 FOR UPDATE"#,
    )
    .bind(user_id)
    .bind(CHANNEL)
    .bind(month)
    .fetch_optional(&mut *conn)
    .await?;
    sqlx::query(r#"UPDATE "StudioAllowance" SET used=0, "updatedAt"=NOW() WHERE "userId"=$1 AND channel=$2 AND month=$3"#)
        .bind(user_id)
        .bind(CHANNEL)
        .bind(month)
        .execute(&mut *conn)
        .await?;
    sqlx::query(r#"UPDATE "PdfEditorSession" SET counted=false WHERE "userId"=$1 AND "guestId" IS NULL AND month=$2 AND counted"#)
        .bind(user_id)
        .bind(month)
        .execute(&mut *conn)
        .await?;
    Ok(i64::from(before.unwrap_or(0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allowance(used: i64, basis: Basis) -> Allowance {
        Allowance { month: "2026-11".into(), used, basis, running: 0, last_started_at: None, renews_at: renews_at("2026-11-20T10:00:00Z".parse().unwrap()) }
    }

    #[test]
    fn qf7410_the_admin_view_says_what_applies() {
        let free = allowance(5, Basis::Free);
        assert_eq!(free.remaining(), Some(7));
        assert_eq!(free.json()["limit"], 12);
        assert_eq!(free.basis_text(), "12 a month (free plan)");
        let paid = allowance(40, Basis::PaidPlan("D2".into()));
        assert!(paid.unlimited() && paid.remaining().is_none());
        assert_eq!(paid.json()["limit"], Value::Null);
        let seat = allowance(12, Basis::TeamSeat(vec!["Acme".into()]));
        assert_eq!(seat.remaining(), Some(0), "a seat is unlimited only inside its organisation");
        assert!(seat.basis_text().contains("unlimited while working in Acme"));
        assert_eq!(free.json()["renewsAt"], "2026-12-01T00:00:00Z");
    }

    #[test]
    fn qf7160_the_count_renews_on_the_first_of_the_next_utc_month() {
        let at = |text: &str| text.parse::<DateTime<Utc>>().unwrap();
        assert_eq!(renews_at(at("2026-11-30T23:59:59Z")), at("2026-12-01T00:00:00Z"));
        assert_eq!(renews_at(at("2026-12-15T10:00:00Z")), at("2027-01-01T00:00:00Z"));
        assert_eq!(month_of(at("2026-11-30T23:59:59Z")), "2026-11");
    }
}
