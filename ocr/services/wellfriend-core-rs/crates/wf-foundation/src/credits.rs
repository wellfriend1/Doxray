//! The account credit wallet shared by the crates that charge credits outside
//! the billing desk (QF-3240): the balance (granted minus held), a once-only
//! charge, and the shared OCR price (`shared/pricing/credit-prices.json`).

use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime};
use serde_json::Value;
use sqlx::PgConnection;

const PRICES: &str = include_str!("../../../../../shared/pricing/credit-prices.json");

/// Credits for `pages` OCR pages: baseCredits + ceil(extraPageFactor x
/// baseCredits x max(0, pages - includedPages)), the shared `ocr` rule.
pub fn ocr_credits(pages: i64) -> i64 {
    let prices: Value = serde_json::from_str(PRICES).unwrap_or_default();
    let rule = &prices["ocr"];
    let base = rule["baseCredits"].as_i64().unwrap_or(5);
    let included = rule["includedPages"].as_i64().unwrap_or(15);
    let factor = rule["extraPageFactor"].as_f64().unwrap_or(0.7);
    let extra = (pages - included).max(0) as f64;
    base + (factor * base as f64 * extra - 1e-9).ceil().max(0.0) as i64
}

/// The shared OCR price rule: (base credits, included pages, extra-page
/// factor). Customer credits never depend on the AI model (QF-6400).
pub fn ocr_price_rule() -> (i64, i64, f64) {
    let prices: Value = serde_json::from_str(PRICES).unwrap_or_default();
    let rule = &prices["ocr"];
    (
        rule["baseCredits"].as_i64().unwrap_or(5),
        rule["includedPages"].as_i64().unwrap_or(15),
        rule["extraPageFactor"].as_f64().unwrap_or(0.7),
    )
}

/// The lowest value of one credit in US dollars (the price table's margin
/// floor, `aiEngine.marginGuard.minimumCreditValueUsd`).
pub fn minimum_credit_value_usd() -> f64 {
    let prices: Value = serde_json::from_str(PRICES).unwrap_or_default();
    prices["aiEngine"]["marginGuard"]["minimumCreditValueUsd"]
        .as_f64()
        .unwrap_or(0.0)
}

/// The credits `user_id` can spend now (granted minus held).
pub async fn balance(conn: &mut PgConnection, user_id: &str) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        r#"SELECT (COALESCE((SELECT SUM(amount) FROM "CreditLedger" WHERE "userId"=$1),0)
                 - COALESCE((SELECT SUM("reservedCredits") FROM "CreditReservation" WHERE "userId"=$1 AND status='reserved' AND "expiresAt">NOW()),0))::bigint"#,
    )
    .bind(user_id)
    .fetch_one(&mut *conn)
    .await
}

/// Charges `credits` once under `idempotency_key` (a replay charges nothing).
pub async fn charge_once(
    conn: &mut PgConnection,
    user_id: &str,
    credits: i64,
    reason: &str,
    idempotency_key: &str,
    metadata: Value,
) -> Result<i64, sqlx::Error> {
    if credits <= 0 {
        return Ok(0);
    }
    sqlx::query(
        r#"INSERT INTO "CreditLedger" (id,"userId",type,amount,"reasonCode","idempotencyKey",metadata,"createdAt") VALUES ($1,$2,'charge',$3,$6,$4,$5::jsonb,NOW()) ON CONFLICT ("idempotencyKey") DO NOTHING"#,
    )
    .bind(format!("credit_{}", crate::ids::row_id()))
    .bind(user_id)
    .bind(-(i32::try_from(credits).unwrap_or(i32::MAX)))
    .bind(idempotency_key)
    .bind(metadata.to_string())
    .bind(reason)
    .execute(&mut *conn)
    .await?;
    Ok(credits)
}

/// [`charge_once`] for a charge made inside an organisation (r54, QF-4155):
/// `user_id` is the organisation's account the resolver chose, and the row
/// carries the organisation and the member who acted, like every pooled
/// charge (QF-2232).
#[allow(clippy::too_many_arguments)]
pub async fn charge_once_in_organisation(
    conn: &mut PgConnection,
    user_id: &str,
    credits: i64,
    reason: &str,
    idempotency_key: &str,
    metadata: Value,
    organisation_id: &str,
    actor_user_id: &str,
) -> Result<i64, sqlx::Error> {
    if credits <= 0 {
        return Ok(0);
    }
    sqlx::query(
        r#"INSERT INTO "CreditLedger" (id,"userId",type,amount,"reasonCode","idempotencyKey",metadata,"organisationId","actorUserId","createdAt")
           VALUES ($1,$2,'charge',$3,$6,$4,$5::jsonb,$7,$8,NOW()) ON CONFLICT ("idempotencyKey") DO NOTHING"#,
    )
    .bind(format!("credit_{}", crate::ids::row_id()))
    .bind(user_id)
    .bind(-(i32::try_from(credits).unwrap_or(i32::MAX)))
    .bind(idempotency_key)
    .bind(metadata.to_string())
    .bind(reason)
    .bind(organisation_id)
    .bind(actor_user_id)
    .execute(&mut *conn)
    .await?;
    Ok(credits)
}

/// The account a settled organisation charge falls back to when the resolver
/// can no longer choose one (the pool emptied by another job, or the member
/// left while their job ran): a Team organisation's pool account, else the
/// primary owner (r54, QF-4155).
pub async fn organisation_fallback_account(
    conn: &mut PgConnection,
    organisation_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        r#"SELECT COALESCE(
             (SELECT b."accountUserId" FROM "OrganisationBalanceAccount" b
               WHERE b."organisationId" = $1 AND b.kind = 'pool' LIMIT 1),
             (SELECT "ownerUserId" FROM "Organisation" WHERE id = $1))"#,
    )
    .bind(organisation_id)
    .fetch_one(&mut *conn)
    .await
}

/// The credit rule every credit spender uses (tools-go `AvailableCreditsTx`)
/// under the `wellfriend_credit_reservation` lock, for the pool resolver.
pub struct PoolCredits;

#[crate::org_billing::async_trait]
impl crate::org_billing::PoolBalance for PoolCredits {
    async fn lock(&self, conn: &mut PgConnection, user_id: &str) -> Result<(), sqlx::Error> {
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtext('wellfriend_credit_reservation'), hashtext($1))",
        )
        .bind(user_id)
        .execute(&mut *conn)
        .await?;
        // QF-6204: an organisation balance account's monthly credits (a Team seat's allowance, the pool's) are
        // made spendable under its credit lock before its balance is read, as tools-go does for every pool
        // account, so the member's seat, then shared seats, then the pool pay before any pack is needed.
        ensure_organisation_account_credits(conn, user_id, crate::time::now()).await
    }

    async fn remaining(
        &self,
        conn: &mut PgConnection,
        user_id: &str,
    ) -> Result<Option<i64>, sqlx::Error> {
        Ok(Some(balance(conn, user_id).await?))
    }
}

// ---- Monthly renewing credits of an organisation balance account (QF-6204) -----------------

/// The `BenefitGrantBucket` source of the monthly renewing credit grant (tools-go
/// `db.DeveloperMonthlyCreditSource`).
pub const MONTHLY_CREDIT_SOURCE: &str = "developer_tier_monthly";

/// Go `t.AddDate(0, -months, 0)`: the day is kept and an overflow rolls into the next month.
fn go_add_months(at: NaiveDateTime, months: i32) -> NaiveDateTime {
    let total = at.year() * 12 + at.month0() as i32 + months;
    let (year, month0) = (total.div_euclid(12), total.rem_euclid(12) as u32);
    let first = NaiveDate::from_ymd_opt(year, month0 + 1, 1).expect("valid month");
    (first + Duration::days(i64::from(at.day()) - 1)).and_time(at.time())
}

/// tools-go `DeveloperMonthlyCreditWindow(at, paidUntil)`: the grant window of `at` and when it expires. Without
/// a paid end (or one already past) it is the UTC calendar month; with one, whole months counted back from it.
pub fn monthly_credit_window(at: NaiveDateTime, paid_until: Option<NaiveDateTime>) -> (String, NaiveDateTime) {
    match paid_until.filter(|end| *end > at) {
        Some(mut end) => {
            for _ in 0..1200 {
                let earlier = go_add_months(end, -1);
                if earlier <= at {
                    break;
                }
                end = earlier;
            }
            (format!("w{}", end.format("%Y-%m-%dT%H:%M:%SZ")), end)
        }
        None => {
            let start = NaiveDate::from_ymd_opt(at.year(), at.month(), 1).expect("valid month");
            let next = go_add_months(start.and_hms_opt(0, 0, 0).expect("midnight"), 1);
            (format!("{:04}-{:02}", at.year(), at.month()), next)
        }
    }
}

/// tools-go `DeveloperMonthlyCreditBucketID(user, period)`: deterministic, so the grant is idempotent.
pub fn monthly_credit_bucket_id(user_id: &str, period: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = hex::encode(Sha256::digest(format!("{user_id}:{period}").as_bytes()));
    format!("benefit_devmonthly_{}", &digest[..40])
}

/// tools-go `CustomPlanMonthlyCredits(perPeriod, interval)`: a yearly plan's credits are spread over twelve months.
pub fn custom_plan_monthly_credits(per_period: i64, interval: &str) -> i64 {
    if per_period < 0 {
        return 0;
    }
    let monthly = if interval.trim().eq_ignore_ascii_case("year") { per_period / 12 } else { per_period };
    monthly.min(i64::from(i32::MAX))
}

/// tools-go `lockCreditAccountTx`: the account row lock every credit spender and grant takes, through
/// `wellfriend_lock_credit_account` where the role may only read `"User"`, else directly.
async fn lock_credit_account(conn: &mut PgConnection, user_id: &str) -> Result<bool, sqlx::Error> {
    let via_function: bool = sqlx::query_scalar(
        "SELECT to_regprocedure('wellfriend_lock_credit_account(text)') IS NOT NULL
            AND has_function_privilege('wellfriend_lock_credit_account(text)', 'EXECUTE')",
    )
    .fetch_one(&mut *conn)
    .await?;
    if via_function {
        return sqlx::query_scalar("SELECT wellfriend_lock_credit_account($1)")
            .bind(user_id)
            .fetch_one(&mut *conn)
            .await;
    }
    Ok(sqlx::query(r#"SELECT 1 FROM "User" WHERE id = $1 FOR NO KEY UPDATE"#)
        .bind(user_id)
        .fetch_optional(&mut *conn)
        .await?
        .is_some())
}

async fn ledger_balance(conn: &mut PgConnection, user_id: &str) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(r#"SELECT COALESCE(SUM(amount), 0)::bigint FROM "CreditLedger" WHERE "userId" = $1"#)
        .bind(user_id)
        .fetch_one(&mut *conn)
        .await
}

/// tools-go `EnsureDeveloperMonthlyCreditsWindowTx`: under the account's credit lock (taken by the caller),
/// sweeps the unused remainder of expired monthly grants and grants this window's `allowance` once, never while
/// an earlier grant of the source is still unexpired. Byte-compatible with the Go writer: the same bucket ids,
/// sources, ledger types and idempotency keys, so whichever service spends first grants and the other sees it.
pub async fn ensure_monthly_credits_window(
    conn: &mut PgConnection,
    user_id: &str,
    tier: &str,
    allowance: i64,
    at: NaiveDateTime,
    paid_until: Option<NaiveDateTime>,
) -> Result<(), sqlx::Error> {
    sqlx::query(r#"SELECT id FROM "BenefitGrantBucket" WHERE "userId" = $1 AND "benefitType" = 'credits' ORDER BY "createdAt", id FOR UPDATE"#)
        .bind(user_id)
        .execute(&mut *conn)
        .await?;
    let expired: Vec<(String, i32, i32, i32)> = sqlx::query_as(
        r#"SELECT id, "remainingUnits", "consumedUnits", "reversedUnits" FROM "BenefitGrantBucket"
           WHERE "userId" = $1 AND "benefitType" = 'credits' AND source = $2 AND status = 'active' AND "expiresAt" <= $3
           ORDER BY "createdAt", id"#,
    )
    .bind(user_id)
    .bind(MONTHLY_CREDIT_SOURCE)
    .bind(at)
    .fetch_all(&mut *conn)
    .await?;
    for (id, remaining, consumed, reversed) in expired {
        if remaining > 0 {
            let balance = ledger_balance(conn, user_id).await?;
            // A legacy negative balance is never pushed further down by expiry.
            let debit = i64::from(remaining).min(balance.max(0));
            if debit > 0 {
                sqlx::query(
                    r#"INSERT INTO "CreditLedger" (id, "userId", type, amount, "balanceAfter", "reasonCode", "idempotencyKey", metadata, "createdAt")
                       VALUES ($1, $2, 'developer_monthly_expiry', $3, $4, $5, $6, $7::jsonb, date_trunc('milliseconds', clock_timestamp()))"#,
                )
                .bind(format!("credit_{}", crate::ids::row_id()))
                .bind(user_id)
                .bind(-(debit as i32))
                .bind((balance - debit) as i32)
                .bind(MONTHLY_CREDIT_SOURCE)
                .bind(format!("developer-monthly-expiry:{id}"))
                .bind(serde_json::json!({ "bucketId": id, "expiredCredits": remaining }).to_string())
                .execute(&mut *conn)
                .await?;
            }
        }
        let changed = sqlx::query(
            r#"UPDATE "BenefitGrantBucket" SET "remainingUnits" = 0, "reversedUnits" = "reversedUnits" + $2, status = 'expired',
                 "updatedAt" = GREATEST(date_trunc('milliseconds', clock_timestamp()), "updatedAt" + interval '1 millisecond')
               WHERE id = $1 AND status = 'active' AND "remainingUnits" = $2 AND "consumedUnits" = $3 AND "reversedUnits" = $4"#,
        )
        .bind(&id)
        .bind(remaining)
        .bind(consumed)
        .bind(reversed)
        .execute(&mut *conn)
        .await?;
        if changed.rows_affected() != 1 {
            return Err(sqlx::Error::Protocol("benefit bucket changed or expired".into()));
        }
    }
    if allowance <= 0 {
        return Ok(());
    }
    let allowance = allowance.min(i64::from(i32::MAX)) as i32;
    let (period, expires_at) = monthly_credit_window(at, paid_until);
    let id = monthly_credit_bucket_id(user_id, &period);
    let exists: bool = sqlx::query_scalar(
        r#"SELECT EXISTS (SELECT 1 FROM "BenefitGrantBucket" WHERE id = $1
             OR ("userId" = $2 AND "benefitType" = 'credits' AND source = $3 AND "expiresAt" > $4))"#,
    )
    .bind(&id)
    .bind(user_id)
    .bind(MONTHLY_CREDIT_SOURCE)
    .bind(at)
    .fetch_one(&mut *conn)
    .await?;
    if exists {
        return Ok(());
    }
    let balance = ledger_balance(conn, user_id).await?;
    sqlx::query(
        r#"INSERT INTO "BenefitGrantBucket" (id, "userId", "orderId", "orderItemId", "benefitType", "totalUnits", "remainingUnits", source, "expiresAt", metadata, "createdAt", "updatedAt")
           VALUES ($1, $2, NULL, NULL, 'credits', $3, $3, $4, $5, $6::jsonb, date_trunc('milliseconds', clock_timestamp()), date_trunc('milliseconds', clock_timestamp()))"#,
    )
    .bind(&id)
    .bind(user_id)
    .bind(allowance)
    .bind(MONTHLY_CREDIT_SOURCE)
    .bind(expires_at)
    .bind(serde_json::json!({ "tier": tier, "period": period }).to_string())
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        r#"INSERT INTO "CreditLedger" (id, "userId", type, amount, "balanceAfter", "reasonCode", "idempotencyKey", metadata, "createdAt")
           VALUES ($1, $2, 'developer_monthly_grant', $3, $4, $5, $6, $7::jsonb, date_trunc('milliseconds', clock_timestamp()))"#,
    )
    .bind(format!("credit_{}", crate::ids::row_id()))
    .bind(user_id)
    .bind(allowance)
    .bind((balance + i64::from(allowance)).min(i64::from(i32::MAX)) as i32)
    .bind(MONTHLY_CREDIT_SOURCE)
    .bind(format!("developer-monthly-grant:{user_id}:{period}"))
    .bind(serde_json::json!({ "bucketId": id, "tier": tier, "period": period }).to_string())
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// QF-6204: makes this month's credits of an organisation balance account spendable, as tools-go's credit
/// spenders do before they read a pool account's balance (`SelectOrganisationCreditSubjectTx` grants each
/// account's renewing credits under its credit lock). A Team seat account gets its seat's allowance (D3's,
/// 5,000 credits a month) and the pool account the pool's, both from `wellfriend_custom_plan_limits`; without
/// this, a seat that no tools-go job had touched this month read as empty and an OCR job in the organisation was
/// refused until a pack was bought. A person's account is left to its own spenders: nothing is granted here.
pub async fn ensure_organisation_account_credits(
    conn: &mut PgConnection,
    user_id: &str,
    at: NaiveDateTime,
) -> Result<(), sqlx::Error> {
    let kind: Option<String> = sqlx::query_scalar(r#"SELECT "accountKind" FROM "User" WHERE id = $1"#)
        .bind(user_id)
        .fetch_optional(&mut *conn)
        .await?;
    if kind.as_deref() != Some("organisation_balance") {
        return Ok(());
    }
    let Some(plan) = crate::custom_plan::for_user(conn, user_id).await? else {
        return Ok(());
    };
    if !lock_credit_account(conn, user_id).await? {
        return Ok(());
    }
    let interval: String = sqlx::query_scalar("SELECT wellfriend_custom_plan_credit_interval($1)")
        .bind(&plan.custom_plan_id)
        .fetch_one(&mut *conn)
        .await?;
    let allowance = custom_plan_monthly_credits(plan.credits_per_period, &interval);
    ensure_monthly_credits_window(conn, user_id, &plan.base_tier, allowance, at, plan.ends_at).await
}

/// The monthly renewing credits of a built-in developer tier: `monthlyRenewingCredits` in
/// `wf-developer/src/developer_catalog.json` (FREE 50, D1 500, D2 1,500, D3 4,000). wf-developer's catalog tests
/// keep the two equal (QF-8640).
pub fn tier_monthly_renewing_credits(tier: &str) -> i64 {
    match tier.trim().to_ascii_uppercase().as_str() {
        "D1" => 500,
        "D2" => 1_500,
        "D3" => 4_000,
        _ => 50,
    }
}

fn normalised_tier(tier: &str) -> &'static str {
    match tier.trim().to_ascii_uppercase().as_str() {
        "D1" => "D1",
        "D2" => "D2",
        "D3" => "D3",
        _ => "FREE",
    }
}

/// tools-go `ensureAccountMonthlyCreditsTx` (QF-8640): under the account's credit lock, makes this window's renewing
/// credits of the account's effective tier (purchased, an active timed admin grant, or an attached custom plan)
/// spendable, so a Rust spender (OCR) reads the same balance a Go spender would. Byte-compatible and idempotent:
/// it calls the same window writer, so whichever service spends first grants and the other sees it. Call it inside
/// the spender's transaction, before the balance is read.
pub async fn ensure_account_monthly_credits(
    conn: &mut PgConnection,
    user_id: &str,
    at: NaiveDateTime,
) -> Result<(), sqlx::Error> {
    if !lock_credit_account(conn, user_id).await? {
        return Ok(());
    }
    let access = match crate::plan::read_timed_plan_access_tx(conn, user_id, at).await {
        Ok(access) => access,
        Err(crate::plan::PlanError::Database(error)) => return Err(error),
        // An account whose plan needs reconciliation is not granted anything here; the Go path refuses it too.
        Err(_) => return Ok(()),
    };
    let tier = normalised_tier(&access.developer_plan);
    let mut allowance = tier_monthly_renewing_credits(tier);
    // tools-go `paidAccessEnd`: a paid tier's months count back from the end of what was paid for (a timed grant's end,
    // else the account's paid period); FREE renews by calendar month.
    let mut paid_until: Option<NaiveDateTime> = None;
    if tier != "FREE" {
        let grant_end: Option<NaiveDateTime> = sqlx::query_scalar(
            r#"SELECT "endsAt" FROM "UserPlanOverride"
               WHERE "userId" = $1 AND id LIKE 'timed\_plan\_%' AND active = true AND "revokedAt" IS NULL
                 AND "startsAt" <= $2 AND "endsAt" > $2
               ORDER BY "startsAt" DESC, "createdAt" DESC, id DESC LIMIT 1"#,
        )
        .bind(user_id)
        .bind(at)
        .fetch_optional(&mut *conn)
        .await?;
        paid_until = match grant_end {
            Some(end) => Some(end),
            None => sqlx::query_scalar::<_, Option<NaiveDateTime>>(r#"SELECT "planExpiresAt" FROM "User" WHERE id = $1"#)
                .bind(user_id)
                .fetch_one(&mut *conn)
                .await?,
        };
    }
    if let Some(custom) = access.custom_plan.as_ref() {
        let interval: String = sqlx::query_scalar("SELECT wellfriend_custom_plan_credit_interval($1)")
            .bind(&custom.custom_plan_id)
            .fetch_one(&mut *conn)
            .await?;
        allowance = custom_plan_monthly_credits(custom.credits_per_period, &interval);
        paid_until = custom.ends_at;
    }
    ensure_monthly_credits_window(conn, user_id, tier, allowance, at, paid_until).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S").unwrap()
    }

    /// QF-6204: the grant window, bucket id and yearly split match tools-go (`developer_monthly_credits_mock_test.go`).
    #[test]
    fn the_monthly_grant_window_matches_tools_go() {
        let paid = at("2026-12-20T10:00:00");
        let (late, end) = monthly_credit_window(at("2026-11-25T08:00:00"), Some(paid));
        let (next, _) = monthly_credit_window(at("2026-12-02T08:00:00"), Some(paid));
        assert_eq!(late, next, "a one-month purchase has one window");
        assert_eq!(late, "w2026-12-20T10:00:00Z");
        assert_eq!(end, paid);
        let year = at("2027-11-20T10:00:00");
        let mut seen = std::collections::BTreeSet::new();
        let mut day = at("2026-11-20T11:00:00");
        while day < year {
            seen.insert(monthly_credit_window(day, Some(year)).0);
            day += Duration::days(1);
        }
        assert_eq!(seen.len(), 12, "a paid year has 12 grant windows");
        let (label, expires) = monthly_credit_window(at("2026-10-14T09:30:00"), None);
        assert_eq!((label.as_str(), expires), ("2026-10", at("2026-11-01T00:00:00")));
        assert_eq!(monthly_credit_window(at("2026-12-31T23:00:00"), None).1, at("2027-01-01T00:00:00"));
        // Go AddDate rolls an overflowing day into the next month.
        assert_eq!(go_add_months(at("2026-03-31T00:00:00"), -1), at("2026-03-03T00:00:00"));
        assert_eq!(custom_plan_monthly_credits(12000, "year"), 1000);
        assert_eq!(custom_plan_monthly_credits(5000, "month"), 5000);
        assert_ne!(monthly_credit_bucket_id("u", "2026-10"), monthly_credit_bucket_id("u", "2026-11"));
        assert!(monthly_credit_bucket_id("u", "2026-10").starts_with("benefit_devmonthly_"));
        assert_eq!(monthly_credit_bucket_id("u", "2026-10").len(), "benefit_devmonthly_".len() + 40);
    }

    #[test]
    fn ocr_is_priced_by_the_shared_credit_rule() {
        let fixture: Value = serde_json::from_str(include_str!("../../../../../shared/pricing/ocr-credit-examples.fixture.json")).unwrap();
        for example in fixture["examples"].as_array().unwrap() {
            assert_eq!(ocr_credits(example["pages"].as_i64().unwrap()), example["credits"].as_i64().unwrap());
        }
    }
}
