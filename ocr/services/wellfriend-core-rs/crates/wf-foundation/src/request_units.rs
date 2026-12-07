//! The request-unit account of one user: the developer plan's included
//! units, what was used and what was purchased, and the per-account lock
//! every request-unit reservation takes. The developer API's metering
//! (`wf_platform_server::metering`) and the consumer PDF compressor
//! (`wf_documents::tools::compressor`) both spend through it, so they agree
//! on the balance and serialize on the same lock.

use sqlx::PgConnection;

use crate::org_billing::PoolBalance;

/// The request units a plan includes: a custom plan's own number (QF-2246),
/// otherwise the effective tier's (a Team seat is D3 through the `team_seat`
/// plan source, QF-2242).
pub fn included_units(access: &crate::plan::PlanAccess) -> i64 {
    access.custom_plan.as_ref().map_or_else(
        || developer_base_limit(&access.developer_plan),
        |plan| plan.request_units_per_period,
    )
}

pub fn developer_base_limit(tier: &str) -> i64 {
    match tier.trim().to_uppercase().as_str() {
        "D1" => 500,
        "D2" => 1000,
        "D3" => 1500,
        _ => 100,
    }
}

/// The request-unit account of one user: its quota lock and the units it can
/// still spend (`None` for a banned, suspended or deactivated account).
pub struct RequestUnitBalance;

impl RequestUnitBalance {
    /// The Go tools service's request-unit lock key for the same account.
    pub fn go_lock_key(user_id: &str) -> String {
        format!("wellfriend:developer-api:{user_id}")
    }

    /// The per-account lock of every request-unit reservation. QF-4606
    /// (WF-46): it first takes the Go admission's lock for the account, so a
    /// Rust and a Go reservation of one account never run side by side (always
    /// in this order; Go takes only its own key).
    pub async fn lock_account(conn: &mut PgConnection, user_id: &str) -> Result<(), sqlx::Error> {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(Self::go_lock_key(user_id))
            .execute(&mut *conn)
            .await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(format!("developer-api-quota:{user_id}"))
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// `(included units, used, purchased)`. The included units follow the
    /// effective plan (`crate::plan`: purchased, timed grant, Team seat,
    /// custom plan); a plan that needs reconciliation falls back to the
    /// stored tier.
    pub async fn account(
        conn: &mut PgConnection,
        user_id: &str,
    ) -> Result<Option<(i64, i64, i64)>, sqlx::Error> {
        let Some(tier) = sqlx::query_scalar::<_, String>(
            r#"SELECT COALESCE("developerPlan",'FREE') FROM "User" WHERE id=$1 AND banned=FALSE AND suspended=FALSE AND deactivated=FALSE"#,
        )
        .bind(user_id)
        .fetch_optional(&mut *conn)
        .await?
        else {
            return Ok(None);
        };
        let base =
            match crate::plan::read_timed_plan_access_tx(&mut *conn, user_id, crate::time::now())
                .await
            {
                Ok(access) => included_units(&access),
                Err(crate::plan::PlanError::Database(error)) => return Err(error),
                Err(_) => developer_base_limit(&tier),
            };
        let used: i64 = sqlx::query_scalar(
            r#"SELECT COALESCE(SUM("usageUnits"),0)::bigint FROM "ApiUsageEvent" WHERE "userId"=$1 AND "countsAgainstQuota"=TRUE AND status IN ('accepted','succeeded','failed')"#,
        )
        .bind(user_id)
        .fetch_one(&mut *conn)
        .await?;
        let purchased: i64 = sqlx::query_scalar(
            r#"SELECT COALESCE(SUM(units),0)::bigint FROM "DeveloperApiAddonPurchase" WHERE "userId"=$1 AND "paymentStatus" IN ('paid','granted') AND ("expiresAt" IS NULL OR "expiresAt">NOW())"#,
        )
        .bind(user_id)
        .fetch_one(&mut *conn)
        .await?;
        Ok(Some((base, used, purchased)))
    }

    /// The units the account can still spend.
    pub async fn remaining_of(
        conn: &mut PgConnection,
        user_id: &str,
    ) -> Result<Option<i64>, sqlx::Error> {
        Ok(Self::account(conn, user_id)
            .await?
            .map(|(base, used, purchased)| base + purchased - used))
    }
}

#[crate::org_billing::async_trait]
impl PoolBalance for RequestUnitBalance {
    async fn lock(&self, conn: &mut PgConnection, user_id: &str) -> Result<(), sqlx::Error> {
        Self::lock_account(conn, user_id).await
    }

    async fn remaining(
        &self,
        conn: &mut PgConnection,
        user_id: &str,
    ) -> Result<Option<i64>, sqlx::Error> {
        Self::remaining_of(conn, user_id).await
    }
}
