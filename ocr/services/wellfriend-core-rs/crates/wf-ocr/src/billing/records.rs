//! The purchase records: `OcrTopUpTier`, `OcrTopUp`, `OcrPlanSubscription`
//! and `OcrBillingEvent`, and their JSON. OCR tables only (architecture
//! §2.2): never `PaymentOrder`, `PaymentTransaction` or `BillingSubscription`.

use chrono::NaiveDateTime;
use serde_json::{Value, json};
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, PgPool, Row};
use wf_foundation::ids::row_id;
use wf_foundation::time::{iso, iso_opt};

use super::config::PaymentMode;
use super::pricing::{Quote, Tier, TierTable};

/// The active tiers. An empty or invalid table answers `None` (purchases
/// are then refused as not configured, never priced wrongly).
pub async fn tier_table(pool: &PgPool) -> Result<Option<TierTable>, sqlx::Error> {
    let rows: Vec<(i32, i32)> = sqlx::query_as(
        r#"SELECT "minUsd", pages FROM "OcrTopUpTier" WHERE active ORDER BY "minUsd""#,
    )
    .fetch_all(pool)
    .await?;
    let tiers = rows
        .into_iter()
        .map(|(min_usd, pages)| Tier {
            min_usd: i64::from(min_usd),
            pages: i64::from(pages),
        })
        .collect();
    Ok(match TierTable::new(tiers) {
        Ok(table) => Some(table),
        Err(problem) => {
            tracing::error!(
                problem,
                "the OCR top-up tier table is invalid; top-ups are off"
            );
            None
        }
    })
}

// ---------------------------------------------------------------------------
// Top-ups

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TopUpStatus {
    Pending,
    Paid,
    Failed,
    Refunded,
    Disputed,
    ChargedBack,
}

impl TopUpStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            TopUpStatus::Pending => "pending",
            TopUpStatus::Paid => "paid",
            TopUpStatus::Failed => "failed",
            TopUpStatus::Refunded => "refunded",
            TopUpStatus::Disputed => "disputed",
            TopUpStatus::ChargedBack => "charged_back",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        [
            TopUpStatus::Pending,
            TopUpStatus::Paid,
            TopUpStatus::Failed,
            TopUpStatus::Refunded,
            TopUpStatus::Disputed,
            TopUpStatus::ChargedBack,
        ]
        .into_iter()
        .find(|status| status.as_str() == value)
    }

    /// Whether the payment was confirmed (its pages were credited).
    pub fn credited(self) -> bool {
        !matches!(self, TopUpStatus::Pending | TopUpStatus::Failed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TopUpRow {
    pub id: String,
    pub user_id: String,
    pub status: TopUpStatus,
    pub mode: String,
    pub tier: Tier,
    pub usd_amount: i64,
    pub amount_minor: i64,
    pub currency: String,
    pub base_pages: i64,
    pub bonus_pages: i64,
    pub idempotency_key: String,
    pub provider_checkout_id: Option<String>,
    pub provider_payment_id: Option<String>,
    pub refunded_minor: i64,
    pub base_pages_reversed: i64,
    pub bonus_pages_reversed: i64,
    pub provider_refund_ids: Vec<String>,
    pub status_before_dispute: Option<TopUpStatus>,
    pub failure_code: Option<String>,
    pub paid_at: Option<NaiveDateTime>,
    pub failed_at: Option<NaiveDateTime>,
    pub refunded_at: Option<NaiveDateTime>,
    pub disputed_at: Option<NaiveDateTime>,
    pub created_at: NaiveDateTime,
}

const TOP_UP_COLUMNS: &str = r#"id, "userId", status, mode, "tierMinUsd", "tierPages", "usdAmount", "amountMinor", currency, "basePages",
  "bonusPages", "idempotencyKey", "providerCheckoutId", "providerPaymentId", "refundedMinor", "basePagesReversed",
  "bonusPagesReversed", "providerRefundIds", "statusBeforeDispute", "failureCode", "paidAt", "failedAt", "refundedAt",
  "disputedAt", "createdAt""#;

fn int(row: &PgRow, column: &str) -> i64 {
    i64::from(row.get::<i32, _>(column))
}

fn top_up_row(row: &PgRow) -> TopUpRow {
    TopUpRow {
        id: row.get("id"),
        user_id: row.get("userId"),
        status: TopUpStatus::parse(&row.get::<String, _>("status")).unwrap_or(TopUpStatus::Failed),
        mode: row.get("mode"),
        tier: Tier {
            min_usd: int(row, "tierMinUsd"),
            pages: int(row, "tierPages"),
        },
        usd_amount: int(row, "usdAmount"),
        amount_minor: int(row, "amountMinor"),
        currency: row.get("currency"),
        base_pages: int(row, "basePages"),
        bonus_pages: int(row, "bonusPages"),
        idempotency_key: row.get("idempotencyKey"),
        provider_checkout_id: row.get("providerCheckoutId"),
        provider_payment_id: row.get("providerPaymentId"),
        refunded_minor: int(row, "refundedMinor"),
        base_pages_reversed: int(row, "basePagesReversed"),
        bonus_pages_reversed: int(row, "bonusPagesReversed"),
        provider_refund_ids: row
            .get::<Option<Vec<String>>, _>("providerRefundIds")
            .unwrap_or_default(),
        status_before_dispute: row
            .get::<Option<String>, _>("statusBeforeDispute")
            .as_deref()
            .and_then(TopUpStatus::parse),
        failure_code: row.get("failureCode"),
        paid_at: row.get("paidAt"),
        failed_at: row.get("failedAt"),
        refunded_at: row.get("refundedAt"),
        disputed_at: row.get("disputedAt"),
        created_at: row.get("createdAt"),
    }
}

/// The public form of a top-up (no provider identifiers).
pub fn top_up_json(top_up: &TopUpRow) -> Value {
    json!({
        "id": top_up.id,
        "object": "ocr.top_up",
        "status": top_up.status.as_str(),
        "amount_usd": top_up.usd_amount,
        "amount_minor": top_up.amount_minor,
        "currency": top_up.currency,
        "pages": top_up.base_pages + top_up.bonus_pages,
        "base_pages": top_up.base_pages,
        "bonus_pages": top_up.bonus_pages,
        "tier": { "min_usd": top_up.tier.min_usd, "pages": top_up.tier.pages },
        "refunded_minor": top_up.refunded_minor,
        "pages_reversed": top_up.base_pages_reversed + top_up.bonus_pages_reversed,
        "test": top_up.mode == "test",
        "created_at": iso(top_up.created_at),
        "paid_at": iso_opt(top_up.paid_at),
        "refunded_at": iso_opt(top_up.refunded_at),
        "disputed_at": iso_opt(top_up.disputed_at),
    })
}

/// What a top-up's checkout charges: USD cents (`usd × 100`), or the local
/// table's fixed price of the USD amount in another currency. Pages always
/// come from the USD [`Quote`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Charge {
    pub currency: String,
    pub amount_minor: i64,
}

impl Charge {
    pub fn usd(quote: &Quote) -> Self {
        Charge {
            currency: "USD".into(),
            amount_minor: quote.amount_minor(),
        }
    }
}

/// A pending top-up for `(user, key)`: created now, or the one an earlier
/// attempt with the same key left before its checkout opened.
pub async fn insert_top_up(
    pool: &PgPool,
    user_id: &str,
    key: &str,
    quote: &Quote,
    charge: &Charge,
    mode: PaymentMode,
) -> Result<TopUpRow, sqlx::Error> {
    // Created on the database's clock: the reconciliation sweeper compares
    // it ([`super::reconcile`]: pending after 15 minutes, abandoned after a
    // day) on that clock, whatever the clock of the API server that took the
    // request says.
    let inserted = sqlx::query(&format!(
        r#"INSERT INTO "OcrTopUp" (id, "userId", mode, "tierMinUsd", "tierPages", "usdAmount", "amountMinor", currency,
             "basePages", "bonusPages", "idempotencyKey", "createdAt", "updatedAt")
           VALUES ($1, $2, $3, $4, $5, $6, $7, $11, $8, $9, $10, {db_now}, {db_now})
           ON CONFLICT ("userId", "idempotencyKey") DO NOTHING RETURNING {TOP_UP_COLUMNS}"#,
        db_now = crate::queue::DB_NOW,
    ))
    .bind(row_id())
    .bind(user_id)
    .bind(mode.as_str())
    .bind(quote.tier.min_usd as i32)
    .bind(quote.tier.pages as i32)
    .bind(quote.usd as i32)
    .bind(charge.amount_minor as i32)
    .bind(quote.base_pages as i32)
    .bind(quote.bonus_pages as i32)
    .bind(key)
    .bind(&charge.currency)
    .fetch_optional(pool)
    .await?;
    if let Some(row) = inserted {
        return Ok(top_up_row(&row));
    }
    let row = sqlx::query(&format!(
        r#"SELECT {TOP_UP_COLUMNS} FROM "OcrTopUp" WHERE "userId" = $1 AND "idempotencyKey" = $2"#
    ))
    .bind(user_id)
    .bind(key)
    .fetch_one(pool)
    .await?;
    Ok(top_up_row(&row))
}

pub async fn set_top_up_checkout(
    pool: &PgPool,
    id: &str,
    session_id: &str,
    now: NaiveDateTime,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"UPDATE "OcrTopUp" SET "providerCheckoutId" = $2, "updatedAt" = $3 WHERE id = $1"#,
    )
    .bind(id)
    .bind(session_id)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(())
}

/// A top-up whose checkout never opened has nothing to keep.
pub async fn discard_unopened_top_up(pool: &PgPool, id: &str) {
    if let Err(error) = sqlx::query(
        r#"DELETE FROM "OcrTopUp" WHERE id = $1 AND status = 'pending' AND "providerCheckoutId" IS NULL"#,
    )
    .bind(id)
    .execute(pool)
    .await
    {
        tracing::warn!(%error, "an unopened OCR top-up was not discarded");
    }
}

pub async fn top_up(pool: &PgPool, id: &str) -> Result<Option<TopUpRow>, sqlx::Error> {
    Ok(sqlx::query(&format!(
        r#"SELECT {TOP_UP_COLUMNS} FROM "OcrTopUp" WHERE id = $1"#
    ))
    .bind(id)
    .fetch_optional(pool)
    .await?
    .as_ref()
    .map(top_up_row))
}

/// The top-up row, locked for this transaction (after the account lock).
pub async fn lock_top_up(
    conn: &mut PgConnection,
    id: &str,
) -> Result<Option<TopUpRow>, sqlx::Error> {
    Ok(sqlx::query(&format!(
        r#"SELECT {TOP_UP_COLUMNS} FROM "OcrTopUp" WHERE id = $1 FOR UPDATE"#
    ))
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?
    .as_ref()
    .map(top_up_row))
}

pub async fn top_up_by_payment(
    pool: &PgPool,
    payment_id: &str,
) -> Result<Option<TopUpRow>, sqlx::Error> {
    Ok(sqlx::query(&format!(
        r#"SELECT {TOP_UP_COLUMNS} FROM "OcrTopUp" WHERE "providerPaymentId" = $1"#
    ))
    .bind(payment_id)
    .fetch_optional(pool)
    .await?
    .as_ref()
    .map(top_up_row))
}

/// One page of a person's top-ups, newest first, after the cursor top-up.
pub async fn list_top_ups(
    pool: &PgPool,
    user_id: &str,
    limit: i64,
    after: Option<&str>,
) -> Result<Vec<TopUpRow>, sqlx::Error> {
    let rows = sqlx::query(&format!(
        r#"SELECT {TOP_UP_COLUMNS} FROM "OcrTopUp" t WHERE "userId" = $1
             AND ($2::text IS NULL OR ("createdAt", id) < (SELECT "createdAt", id FROM "OcrTopUp" c WHERE c.id = $2 AND c."userId" = $1))
           ORDER BY "createdAt" DESC, id DESC LIMIT $3"#
    ))
    .bind(user_id)
    .bind(after)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows.iter().map(top_up_row).collect())
}

// ---------------------------------------------------------------------------
// Browser plan

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanRow {
    pub id: String,
    pub user_id: String,
    pub status: String,
    pub mode: String,
    pub provider_subscription_id: Option<String>,
    pub pages_per_period: i64,
    pub current_period_start: Option<NaiveDateTime>,
    pub current_period_end: Option<NaiveDateTime>,
    pub next_renewal_at: Option<NaiveDateTime>,
    pub cancel_at_period_end: bool,
    pub cancelled_at: Option<NaiveDateTime>,
    pub created_at: NaiveDateTime,
}

const PLAN_COLUMNS: &str = r#"id, "userId", status, mode, "providerSubscriptionId", "pagesPerPeriod", "currentPeriodStart",
  "currentPeriodEnd", "nextRenewalAt", "cancelAtPeriodEnd", "cancelledAt", "createdAt""#;

fn plan_row(row: &PgRow) -> PlanRow {
    PlanRow {
        id: row.get("id"),
        user_id: row.get("userId"),
        status: row.get("status"),
        mode: row.get("mode"),
        provider_subscription_id: row.get("providerSubscriptionId"),
        pages_per_period: int(row, "pagesPerPeriod"),
        current_period_start: row.get("currentPeriodStart"),
        current_period_end: row.get("currentPeriodEnd"),
        next_renewal_at: row.get("nextRenewalAt"),
        cancel_at_period_end: row.get("cancelAtPeriodEnd"),
        cancelled_at: row.get("cancelledAt"),
        created_at: row.get("createdAt"),
    }
}

pub fn plan_json(plan: &PlanRow) -> Value {
    json!({
        "id": plan.id,
        "object": "ocr.plan",
        "status": plan.status,
        "pages_per_period": plan.pages_per_period,
        "current_period_start": iso_opt(plan.current_period_start),
        "current_period_end": iso_opt(plan.current_period_end),
        "next_renewal_at": iso_opt(plan.next_renewal_at),
        "cancel_at_period_end": plan.cancel_at_period_end,
        "cancelled_at": iso_opt(plan.cancelled_at),
        "test": plan.mode == "test",
        "created_at": iso(plan.created_at),
    })
}

/// The plan that counts for a person: an active (or on-hold) subscription,
/// else the newest one.
pub async fn current_plan(pool: &PgPool, user_id: &str) -> Result<Option<PlanRow>, sqlx::Error> {
    Ok(sqlx::query(&format!(
        r#"SELECT {PLAN_COLUMNS} FROM "OcrPlanSubscription" WHERE "userId" = $1
           ORDER BY (status IN ('active','on_hold')) DESC, "createdAt" DESC, id DESC LIMIT 1"#
    ))
    .bind(user_id)
    .fetch_optional(pool)
    .await?
    .as_ref()
    .map(plan_row))
}

pub async fn plan(pool: &PgPool, id: &str) -> Result<Option<PlanRow>, sqlx::Error> {
    Ok(sqlx::query(&format!(
        r#"SELECT {PLAN_COLUMNS} FROM "OcrPlanSubscription" WHERE id = $1"#
    ))
    .bind(id)
    .fetch_optional(pool)
    .await?
    .as_ref()
    .map(plan_row))
}

pub async fn lock_plan(conn: &mut PgConnection, id: &str) -> Result<Option<PlanRow>, sqlx::Error> {
    Ok(sqlx::query(&format!(
        r#"SELECT {PLAN_COLUMNS} FROM "OcrPlanSubscription" WHERE id = $1 FOR UPDATE"#
    ))
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?
    .as_ref()
    .map(plan_row))
}

pub async fn insert_plan(
    pool: &PgPool,
    user_id: &str,
    key: &str,
    mode: PaymentMode,
    pages_per_period: i64,
) -> Result<PlanRow, sqlx::Error> {
    let inserted = sqlx::query(&format!(
        r#"INSERT INTO "OcrPlanSubscription" (id, "userId", mode, "idempotencyKey", "pagesPerPeriod", "createdAt", "updatedAt")
           VALUES ($1, $2, $3, $4, $5, {db_now}, {db_now})
           ON CONFLICT ("userId", "idempotencyKey") DO NOTHING RETURNING {PLAN_COLUMNS}"#,
        db_now = crate::queue::DB_NOW,
    ))
    .bind(row_id())
    .bind(user_id)
    .bind(mode.as_str())
    .bind(key)
    .bind(pages_per_period as i32)
    .fetch_optional(pool)
    .await?;
    if let Some(row) = inserted {
        return Ok(plan_row(&row));
    }
    let row = sqlx::query(&format!(
        r#"SELECT {PLAN_COLUMNS} FROM "OcrPlanSubscription" WHERE "userId" = $1 AND "idempotencyKey" = $2"#
    ))
    .bind(user_id)
    .bind(key)
    .fetch_one(pool)
    .await?;
    Ok(plan_row(&row))
}

pub async fn set_plan_checkout(
    pool: &PgPool,
    id: &str,
    session_id: &str,
    url: &str,
    now: NaiveDateTime,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"UPDATE "OcrPlanSubscription" SET "providerCheckoutId" = $2, "providerCheckoutUrl" = $3, "updatedAt" = $4 WHERE id = $1"#,
    )
    .bind(id)
    .bind(session_id)
    .bind(url)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(())
}

/// How long a plan checkout stays open for reuse: the hosted checkout of a
/// top-up counts as abandoned after the same 24 hours
/// ([`super::reconcile`]).
pub const PLAN_CHECKOUT_REUSE_HOURS: i64 = 24;
/// A plan row without a checkout yet is another request opening one, for
/// at most this long (the provider call times out after 30 s); older, its
/// request failed.
pub const PLAN_CHECKOUT_OPENING_SECONDS: i64 = 120;

/// What `POST /billing/plan` may do for a person.
#[derive(Debug)]
pub enum PlanCheckout {
    /// A new plan row: open its checkout.
    Create(PlanRow),
    /// The person's open plan checkout and its URL: answer with it.
    Reuse(PlanRow, String),
    /// Another request is opening the person's plan checkout right now.
    Opening,
    /// The person has an active (or on-hold, or paid-and-starting) plan.
    Active,
}

/// One open plan checkout per person: under a per-person lock, an active
/// plan refuses, a checkout opened within [`PLAN_CHECKOUT_REUSE_HOURS`] is
/// reused, one being opened answers [`PlanCheckout::Opening`], and only
/// otherwise is a new plan row inserted. Two concurrent requests (two tabs,
/// a double click with two keys) can no longer open two checkouts that are
/// both paid. The plan rows' `createdAt` is set and compared on the
/// database's clock ([`crate::queue::DB_NOW`]), so API servers whose clocks
/// disagree reuse and refuse alike.
pub async fn open_plan_checkout(
    pool: &PgPool,
    user_id: &str,
    key: &str,
    mode: PaymentMode,
    pages_per_period: i64,
) -> Result<PlanCheckout, sqlx::Error> {
    let db_now = crate::queue::DB_NOW;
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('ocr-plan-checkout:' || $1))")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    let rows = sqlx::query(&format!(
        r#"SELECT {PLAN_COLUMNS}, "providerCheckoutUrl", "createdAt" > {db_now} - make_interval(secs => $3) AS opening
           FROM "OcrPlanSubscription"
           WHERE "userId" = $1 AND (status IN ('active','on_hold')
              OR (status = 'pending' AND ("providerSubscriptionId" IS NOT NULL OR "createdAt" > {db_now} - make_interval(hours => $2))))
           ORDER BY "createdAt" DESC, id DESC"#
    ))
    .bind(user_id)
    .bind(PLAN_CHECKOUT_REUSE_HOURS as i32)
    .bind(PLAN_CHECKOUT_OPENING_SECONDS as f64)
    .fetch_all(&mut *tx)
    .await?;
    for row in &rows {
        let plan = plan_row(row);
        if plan.status != "pending" || plan.provider_subscription_id.is_some() {
            return Ok(PlanCheckout::Active);
        }
    }
    for row in &rows {
        let plan = plan_row(row);
        if let Some(url) = row.get::<Option<String>, _>("providerCheckoutUrl") {
            return Ok(PlanCheckout::Reuse(plan, url));
        }
        if row.get::<bool, _>("opening") {
            return Ok(PlanCheckout::Opening);
        }
    }
    let inserted = sqlx::query(&format!(
        r#"INSERT INTO "OcrPlanSubscription" (id, "userId", mode, "idempotencyKey", "pagesPerPeriod", "createdAt", "updatedAt")
           VALUES ($1, $2, $3, $4, $5, {db_now}, {db_now})
           ON CONFLICT ("userId", "idempotencyKey") DO NOTHING RETURNING {PLAN_COLUMNS}"#
    ))
    .bind(row_id())
    .bind(user_id)
    .bind(mode.as_str())
    .bind(key)
    .bind(pages_per_period as i32)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    match inserted {
        Some(row) => Ok(PlanCheckout::Create(plan_row(&row))),
        // The key made a plan before (a retry after its claim was
        // released): `insert_plan` answers that row.
        None => Ok(PlanCheckout::Create(
            insert_plan(pool, user_id, key, mode, pages_per_period).await?,
        )),
    }
}

pub async fn discard_unopened_plan(pool: &PgPool, id: &str) {
    if let Err(error) = sqlx::query(
        r#"DELETE FROM "OcrPlanSubscription" WHERE id = $1 AND status = 'pending' AND "providerCheckoutId" IS NULL"#,
    )
    .bind(id)
    .execute(pool)
    .await
    {
        tracing::warn!(%error, "an unopened OCR plan was not discarded");
    }
}

pub async fn mark_plan_cancelling(
    pool: &PgPool,
    id: &str,
    now: NaiveDateTime,
) -> Result<PlanRow, sqlx::Error> {
    let row = sqlx::query(&format!(
        r#"UPDATE "OcrPlanSubscription" SET "cancelAtPeriodEnd" = true, "nextRenewalAt" = NULL,
             status = CASE WHEN "providerSubscriptionId" IS NULL THEN 'cancelled' ELSE status END,
             "cancelledAt" = CASE WHEN "providerSubscriptionId" IS NULL THEN $2 ELSE "cancelledAt" END,
             "updatedAt" = $2
           WHERE id = $1 RETURNING {PLAN_COLUMNS}"#
    ))
    .bind(id)
    .bind(now)
    .fetch_one(pool)
    .await?;
    Ok(plan_row(&row))
}

// ---------------------------------------------------------------------------
// Inbound payment events

/// What happened to an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Processed,
    Ignored,
    Failed,
    /// Not applied and held for a person to look at (an amount mismatch).
    Review,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Processed => "processed",
            Outcome::Ignored => "ignored",
            Outcome::Failed => "failed",
            Outcome::Review => "review",
        }
    }
}

/// Records a verified event once per provider event id. `Some(outcome)` when
/// it was already settled (a redelivery); `None` when it should run now (new,
/// or an earlier attempt failed).
pub async fn record_event(
    pool: &PgPool,
    event_id: &str,
    event_type: &str,
    payload_sha256: &str,
    now: NaiveDateTime,
) -> Result<Option<String>, sqlx::Error> {
    let inserted: Option<String> = sqlx::query_scalar(
        r#"INSERT INTO "OcrBillingEvent" (id, "providerEventId", type, "payloadSha256", "receivedAt")
           VALUES ($1, $2, $3, $4, $5) ON CONFLICT ("providerEventId") DO NOTHING RETURNING id"#,
    )
    .bind(row_id())
    .bind(event_id)
    .bind(event_type)
    .bind(payload_sha256)
    .bind(now)
    .fetch_optional(pool)
    .await?;
    if inserted.is_some() {
        return Ok(None);
    }
    let outcome: String =
        sqlx::query_scalar(r#"SELECT outcome FROM "OcrBillingEvent" WHERE "providerEventId" = $1"#)
            .bind(event_id)
            .fetch_one(pool)
            .await?;
    Ok(matches!(outcome.as_str(), "processed" | "ignored" | "review").then_some(outcome))
}

/// The subject an event turned out to concern.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Subject {
    pub user_id: Option<String>,
    pub top_up_id: Option<String>,
    pub plan_id: Option<String>,
}

pub async fn finish_event(
    pool: &PgPool,
    event_id: &str,
    outcome: Outcome,
    reason: Option<&str>,
    subject: &Subject,
    now: NaiveDateTime,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"UPDATE "OcrBillingEvent" SET outcome = $2, reason = $3, "userId" = COALESCE($4, "userId"),
             "topUpId" = COALESCE($5, "topUpId"), "planId" = COALESCE($6, "planId"), "processedAt" = $7
           WHERE "providerEventId" = $1"#,
    )
    .bind(event_id)
    .bind(outcome.as_str())
    .bind(reason)
    .bind(subject.user_id.as_deref())
    .bind(subject.top_up_id.as_deref())
    .bind(subject.plan_id.as_deref())
    .bind(now)
    .execute(pool)
    .await?;
    Ok(())
}
