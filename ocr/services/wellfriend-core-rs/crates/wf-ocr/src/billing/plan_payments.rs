//! Browser-plan payments and what a refund or chargeback of one does
//! (architecture §3.7): the period pages the payment paid for are reversed
//! exactly like a top-up's (`REVERSAL`), and pages already used leave the
//! plan bucket in deficit while the account is restricted, until top-up
//! pages repay it.
//!
//! | Event | Effect |
//! |---|---|
//! | `payment.succeeded` with `metadata.ocr_plan_id` | re-fetch the payment; if it is this plan's (person, product, brand, status), record it once (`OcrPlanPayment`), and apply the succeeded refunds and the disputes that copy already lists (their events may have arrived first and been ignored). Its pages still come with the subscription events. |
//! | `refund.succeeded` of a recorded plan payment | `REVERSAL` of the period's pages in proportion to the refunded total (all of them at a full refund), at most what the bucket still holds |
//! | `dispute.opened`, `.challenged` | `disputed`: the account is restricted while it is open |
//! | `dispute.lost`, `.accepted` | chargeback: `REVERSAL` of every period page not yet reversed; `charged_back` |
//! | `dispute.won`, `.cancelled`, `.expired` | the earlier status returns |
//!
//! Disputes follow their latest step whatever order their events arrive in
//! ([`super::disputes`]).
//!
//! A payment of a second browser plan of the same person (one that was
//! granted no pages because another plan holds the period) is refunded in
//! full automatically, once ([`refund_duplicate`]); only a refund call that
//! fails is held for a person.
//!
//! A payment is matched to the plan bucket of the period it paid for: the
//! plan's bucket whose period starts within a day of the payment (a plan is
//! charged when each period starts). Only payments recorded from OCR's own
//! `payment.succeeded` events are matched, so a refund or dispute of a
//! payment that is not OCR's is never looked up at the provider.
//!
//! A refund or a lost dispute can arrive before the subscription event that
//! grants the period: it is recorded on the payment (refunded amount and
//! refund id, or `charged_back`) with nothing reversed yet, and the grant
//! applies it in its own transaction ([`apply_recorded_tx`]) with the same
//! ledger keys the refund and dispute paths use, so the period's pages are
//! never usable in between and never reversed twice.

use chrono::NaiveDateTime;
use serde_json::Value;
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, PgPool, Row};

use super::config::PaymentsConfig;
use super::disputes;
use super::events::{Handled, Retry, date, ocr_metadata, settle_account, text};
use super::pricing::reversed_for_refund;
use super::provider;
use super::records::{Outcome, PlanRow, Subject};
use crate::ledger::Source;
use crate::ledger::db::{self as ledger, Account};

/// How far a period start may be from the payment that paid for it.
pub const PERIOD_MATCH_HOURS: i64 = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanPaymentStatus {
    Paid,
    Refunded,
    Disputed,
    ChargedBack,
}

impl PlanPaymentStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            PlanPaymentStatus::Paid => "paid",
            PlanPaymentStatus::Refunded => "refunded",
            PlanPaymentStatus::Disputed => "disputed",
            PlanPaymentStatus::ChargedBack => "charged_back",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "paid" => PlanPaymentStatus::Paid,
            "refunded" => PlanPaymentStatus::Refunded,
            "disputed" => PlanPaymentStatus::Disputed,
            "charged_back" => PlanPaymentStatus::ChargedBack,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanPaymentRow {
    pub id: String,
    pub user_id: String,
    pub plan_id: String,
    pub provider_payment_id: String,
    pub status: PlanPaymentStatus,
    pub amount_minor: i64,
    pub currency: String,
    pub paid_at: NaiveDateTime,
    pub period_ref: Option<String>,
    pub refunded_minor: i64,
    pub pages_reversed: i64,
    pub provider_refund_ids: Vec<String>,
    pub status_before_dispute: Option<PlanPaymentStatus>,
}

const COLUMNS: &str = r#"id, "userId", "planId", "providerPaymentId", status, "amountMinor", currency, "paidAt", "periodRef",
  "refundedMinor", "pagesReversed", "providerRefundIds", "statusBeforeDispute""#;

fn row(row: &PgRow) -> PlanPaymentRow {
    PlanPaymentRow {
        id: row.get("id"),
        user_id: row.get("userId"),
        plan_id: row.get("planId"),
        provider_payment_id: row.get("providerPaymentId"),
        status: PlanPaymentStatus::parse(&row.get::<String, _>("status"))
            .unwrap_or(PlanPaymentStatus::Paid),
        amount_minor: i64::from(row.get::<i32, _>("amountMinor")),
        currency: row.get("currency"),
        paid_at: row.get("paidAt"),
        period_ref: row.get("periodRef"),
        refunded_minor: i64::from(row.get::<i32, _>("refundedMinor")),
        pages_reversed: i64::from(row.get::<i32, _>("pagesReversed")),
        provider_refund_ids: row
            .get::<Option<Vec<String>>, _>("providerRefundIds")
            .unwrap_or_default(),
        status_before_dispute: row
            .get::<Option<String>, _>("statusBeforeDispute")
            .as_deref()
            .and_then(PlanPaymentStatus::parse),
    }
}

/// A recorded plan payment by the provider's payment id.
pub async fn by_payment(
    pool: &PgPool,
    payment_id: &str,
) -> Result<Option<PlanPaymentRow>, sqlx::Error> {
    Ok(sqlx::query(&format!(
        r#"SELECT {COLUMNS} FROM "OcrPlanPayment" WHERE "providerPaymentId" = $1"#
    ))
    .bind(payment_id)
    .fetch_optional(pool)
    .await?
    .as_ref()
    .map(row))
}

async fn lock(conn: &mut PgConnection, id: &str) -> Result<Option<PlanPaymentRow>, sqlx::Error> {
    Ok(sqlx::query(&format!(
        r#"SELECT {COLUMNS} FROM "OcrPlanPayment" WHERE id = $1 FOR UPDATE"#
    ))
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?
    .as_ref()
    .map(row))
}

fn subject(payment: &PlanPaymentRow) -> Subject {
    Subject {
        user_id: Some(payment.user_id.clone()),
        top_up_id: None,
        plan_id: Some(payment.plan_id.clone()),
    }
}

/// `payment.succeeded` of a browser plan: the authoritative payment must be
/// this plan's; it is recorded once (its pages come with the subscription
/// events).
pub async fn record(
    pool: &PgPool,
    payments: &PaymentsConfig,
    plan: &PlanRow,
    data: &Value,
    now: NaiveDateTime,
) -> Result<Handled, Retry> {
    let subject = Subject {
        user_id: Some(plan.user_id.clone()),
        top_up_id: None,
        plan_id: Some(plan.id.clone()),
    };
    let Some(payment_id) = text(data, "payment_id") else {
        return Ok(Handled::new(Outcome::Review, "no payment id", subject));
    };
    let Some(product) = payments.plan_product.as_deref() else {
        return Err(Retry::NotConfigured);
    };
    let payment = provider::retrieve_payment(payments, payment_id).await?;
    let in_cart = payment
        .get("product_cart")
        .and_then(Value::as_array)
        .is_some_and(|cart| {
            cart.iter()
                .any(|item| text(item, "product_id") == Some(product))
        });
    let brand_ok = payments
        .brand_id
        .as_deref()
        .is_none_or(|brand| text(&payment, "brand_id") == Some(brand));
    if ocr_metadata(&payment, "ocr_plan_id") != Some(plan.id.as_str())
        || ocr_metadata(&payment, "ocr_user_id") != Some(plan.user_id.as_str())
        || !in_cart
        || !brand_ok
    {
        tracing::error!(plan = %plan.id, "an OCR plan payment does not match its plan; held for review");
        return Ok(Handled::new(
            Outcome::Review,
            "the payment does not match the plan",
            subject,
        ));
    }
    if text(&payment, "status") != Some("succeeded") {
        return Err(Retry::Later("the payment has not succeeded yet".into()));
    }
    let amount = payment
        .get("total_amount")
        .and_then(Value::as_i64)
        .filter(|a| *a > 0)
        .and_then(|a| i32::try_from(a).ok());
    let Some(amount) = amount else {
        return Ok(Handled::new(
            Outcome::Review,
            "the plan payment has no positive amount",
            subject,
        ));
    };
    let currency = text(&payment, "currency")
        .unwrap_or("USD")
        .to_ascii_uppercase();
    let paid_at = date(&payment, "created_at").unwrap_or(now);
    let inserted = sqlx::query(
        r#"INSERT INTO "OcrPlanPayment" (id, "userId", "planId", "providerPaymentId", "providerSubscriptionId", status, "amountMinor",
             currency, "paidAt", "createdAt", "updatedAt")
           VALUES ($1, $2, $3, $4, $5, 'paid', $6, $7, $8, $9, $9)
           ON CONFLICT ("providerPaymentId") DO NOTHING"#,
    )
    .bind(format!("ocrplanpay_{}", wf_foundation::ids::row_id()))
    .bind(&plan.user_id)
    .bind(&plan.id)
    .bind(payment_id)
    .bind(text(&payment, "subscription_id"))
    .bind(amount)
    .bind(&currency)
    .bind(paid_at)
    .bind(now)
    .execute(pool)
    .await?
    .rows_affected();
    let mut reason = if inserted == 1 {
        "plan payment recorded; its pages come with the subscription events".to_owned()
    } else {
        "plan payment already recorded".to_owned()
    };
    if let Some(applied) = apply_listed(pool, payment_id, &payment, now).await? {
        reason = format!("{reason}; {applied}");
    }
    // The payment of a second browser plan (its subscription event may have
    // come first): refunded in full, as the subscription event does.
    let duplicate =
        super::events::duplicate_plan(&mut *pool.acquire().await?, &plan.user_id, &plan.id).await?;
    if let Some(kept) = duplicate {
        let (refunded, notes) = refund_duplicate_plan(pool, payments, &plan.id, now).await?;
        return Ok(Handled::new(
            if refunded {
                Outcome::Processed
            } else {
                Outcome::Review
            },
            format!(
                "{reason}; a second browser plan of this person (plan {kept} holds the period): {notes}"
            ),
            subject,
        ));
    }
    Ok(Handled::new(Outcome::Processed, reason, subject))
}

/// Applies what the provider's authoritative payment already lists against
/// a recorded plan payment: each succeeded refund not yet applied, exactly
/// as its own `refund.succeeded` would (same ledger key, recorded refund
/// id), and each dispute's status ([`disputes::record_tx`]). Their events
/// may have reached OCR before `payment.succeeded` recorded the payment,
/// when OCR could not tell the payment was its own and ignored them.
async fn apply_listed(
    pool: &PgPool,
    payment_id: &str,
    payment: &Value,
    now: NaiveDateTime,
) -> Result<Option<String>, Retry> {
    let refunds: Vec<(&str, Option<i64>, Option<&str>)> = payment
        .get("refunds")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|refund| text(refund, "status") == Some("succeeded"))
        .filter_map(|refund| {
            let amount = refund.get("amount").and_then(Value::as_i64);
            amount.is_none_or(|a| a > 0).then_some((
                text(refund, "refund_id")?,
                amount,
                text(refund, "currency"),
            ))
        })
        .collect();
    let listed_disputes = disputes::listed(payment, payment_id);
    if refunds.is_empty() && listed_disputes.is_empty() {
        return Ok(None);
    }
    let Some(row) = by_payment(pool, payment_id).await? else {
        return Ok(None);
    };
    let mut tx = pool.begin().await?;
    let account = ledger::lock_account(&mut tx, &row.user_id, now).await?;
    let Some(mut current) = lock(&mut tx, &row.id).await? else {
        return Ok(None);
    };
    let mut trigger = None;
    let (mut applied, mut reversed) = (0, 0);
    for (refund_id, amount, currency) in refunds {
        if current.provider_refund_ids.iter().any(|id| id == refund_id)
            || currency.is_some_and(|c| !c.eq_ignore_ascii_case(&current.currency))
        {
            continue;
        }
        reversed += apply_refund_tx(&mut tx, &account, &mut current, refund_id, amount, now)
            .await?
            .0;
        applied += 1;
        trigger = Some(refund_key(&current.id, refund_id));
    }
    let mut step = None;
    for (dispute_id, listed, status) in &listed_disputes {
        step = Some(
            disputes::record_tx(
                &mut tx,
                &current.user_id,
                payment_id,
                dispute_id,
                *listed,
                status,
                now,
                now,
            )
            .await?,
        );
    }
    let mut notes = Vec::new();
    if applied > 0 {
        notes.push(format!(
            "{applied} listed refunds applied ({reversed} pages reversed)"
        ));
    }
    if let Some(step) = step {
        let event_key = format!("dispute-listed:{}:{}", current.id, step.as_str());
        let (reason, key) =
            apply_dispute_tx(&mut tx, &account, &mut current, step, &event_key, now).await?;
        notes.push(format!("listed disputes: {reason}"));
        trigger = Some(key);
    }
    if let Some(trigger) = trigger {
        settle_account(&mut tx, &account, &trigger, now).await?;
    }
    tx.commit().await?;
    Ok((!notes.is_empty()).then(|| notes.join("; ")))
}

// ---------------------------------------------------------------------------
// A second plan of the same person

/// The `metadata.ocr_refund_reason` of the refunds OCR makes itself.
pub const DUPLICATE_REFUND_REASON: &str = "duplicate_plan";
/// The refund's `reason` (the provider may show it to the person).
const DUPLICATE_REFUND_TEXT: &str =
    "A second Wellfriend OCR browser plan subscription: refunded in full.";

/// What [`refund_duplicate`] did about one payment of a duplicate plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DuplicateRefund {
    /// Refunded and recorded on the payment now (refund id, `refunded`).
    Refunded(String),
    /// The provider accepted the refund; its `refund.succeeded` records it.
    Requested(String),
    /// Nothing sent: already refunded, a refund is listed at the provider,
    /// or the payment is disputed.
    Nothing(&'static str),
    /// The refund call failed: the payment is held for a person.
    Failed(String),
}

/// The recorded payments of `plan_id` that no refund or dispute has touched.
pub async fn unrefunded_of_plan(
    pool: &PgPool,
    plan_id: &str,
) -> Result<Vec<PlanPaymentRow>, sqlx::Error> {
    Ok(sqlx::query(&format!(
        r#"SELECT {COLUMNS} FROM "OcrPlanPayment"
           WHERE "planId" = $1 AND status = 'paid' AND "refundedMinor" = 0
           ORDER BY "paidAt", id"#
    ))
    .bind(plan_id)
    .fetch_all(pool)
    .await?
    .iter()
    .map(row)
    .collect())
}

/// Refunds in full one payment of a second browser plan of the same person
/// (it was granted no pages), once: under a per-payment lock, nothing is
/// sent when the payment already records a refund or a dispute, or when
/// the provider's copy already lists a refund that has not failed (a
/// refund an earlier attempt made before it could record it); otherwise
/// `POST /refunds` is sent once. A refund the provider completes at once
/// is recorded on the payment like its `refund.succeeded` would be (same
/// refund id, same `REVERSAL` key; no pages are reversed, the plan held
/// none). A failed refund call is answered as [`DuplicateRefund::Failed`]
/// for a person to refund; a failed read retries the event.
pub async fn refund_duplicate(
    pool: &PgPool,
    payments: &PaymentsConfig,
    payment_row_id: &str,
    now: NaiveDateTime,
) -> Result<DuplicateRefund, Retry> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('ocr-plan-refund:' || $1))")
        .bind(payment_row_id)
        .execute(&mut *tx)
        .await?;
    let Some(payment) = sqlx::query(&format!(
        r#"SELECT {COLUMNS} FROM "OcrPlanPayment" WHERE id = $1"#
    ))
    .bind(payment_row_id)
    .fetch_optional(&mut *tx)
    .await?
    .as_ref()
    .map(row) else {
        return Ok(DuplicateRefund::Nothing("no such plan payment"));
    };
    if payment.status != PlanPaymentStatus::Paid
        || payment.refunded_minor > 0
        || !payment.provider_refund_ids.is_empty()
    {
        return Ok(DuplicateRefund::Nothing(
            "the payment is already refunded or disputed",
        ));
    }
    let authoritative = provider::retrieve_payment(payments, &payment.provider_payment_id).await?;
    let listed = authoritative
        .get("refunds")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|refund| !matches!(text(refund, "status"), Some("failed" | "cancelled")))
        .find_map(|refund| {
            Some((
                text(refund, "refund_id")?.to_owned(),
                text(refund, "status") == Some("succeeded"),
                refund.get("amount").and_then(Value::as_i64),
            ))
        });
    let (refund_id, succeeded, amount) = match listed {
        Some(listed) => listed,
        None => {
            let metadata = serde_json::json!({
                "ocr_plan_payment_id": payment.id,
                "ocr_user_id": payment.user_id,
                "ocr_refund_reason": DUPLICATE_REFUND_REASON,
            });
            match provider::create_refund(
                payments,
                &payment.provider_payment_id,
                DUPLICATE_REFUND_TEXT,
                &metadata,
            )
            .await
            {
                Ok(answer) => (
                    text(&answer, "refund_id").unwrap_or_default().to_owned(),
                    text(&answer, "status") == Some("succeeded"),
                    answer.get("amount").and_then(Value::as_i64),
                ),
                Err(error) => {
                    tracing::error!(payment = %payment.id, %error, "the refund of a second OCR plan payment failed; held for a person");
                    return Ok(DuplicateRefund::Failed(error.to_string()));
                }
            }
        }
    };
    if !succeeded {
        tx.commit().await?;
        return Ok(DuplicateRefund::Requested(refund_id));
    }
    let account = ledger::lock_account(&mut tx, &payment.user_id, now).await?;
    let Some(mut current) = lock(&mut tx, &payment.id).await? else {
        return Ok(DuplicateRefund::Nothing("no such plan payment"));
    };
    if !current.provider_refund_ids.contains(&refund_id) {
        let (_, granted) = apply_refund_tx(
            &mut tx,
            &account,
            &mut current,
            &refund_id,
            amount.filter(|a| *a > 0),
            now,
        )
        .await?;
        if granted {
            settle_account(&mut tx, &account, &refund_key(&current.id, &refund_id), now).await?;
        }
    }
    tx.commit().await?;
    Ok(DuplicateRefund::Refunded(refund_id))
}

/// Refunds every recorded payment of `plan_id`, a second browser plan of
/// the person (another plan holds the period), that no refund or dispute has
/// touched ([`refund_duplicate`]). Returns whether nothing failed, and a
/// summary for the billing event.
pub async fn refund_duplicate_plan(
    pool: &PgPool,
    payments: &PaymentsConfig,
    plan_id: &str,
    now: NaiveDateTime,
) -> Result<(bool, String), Retry> {
    let mut notes = Vec::new();
    let mut refunded = true;
    for payment in unrefunded_of_plan(pool, plan_id).await? {
        let paid = &payment.provider_payment_id;
        notes.push(
            match refund_duplicate(pool, payments, &payment.id, now).await? {
                DuplicateRefund::Refunded(id) => format!("payment {paid} refunded ({id})"),
                DuplicateRefund::Requested(id) => {
                    format!("payment {paid}: refund {id} requested")
                }
                DuplicateRefund::Nothing(why) => format!("payment {paid}: {why}"),
                DuplicateRefund::Failed(error) => {
                    refunded = false;
                    format!("payment {paid}: the refund failed ({error}); refund it by hand")
                }
            },
        );
    }
    if notes.is_empty() {
        notes.push(
            "no recorded payment awaits a refund (a payment recorded later is refunded when it is)"
                .to_owned(),
        );
    }
    Ok((refunded, notes.join("; ")))
}

/// The plan bucket of the period `payment` paid for: (sourceRef, pages
/// granted, pages the bucket holds now). The period is named by its start in
/// the bucket's `sourceRef` (`{planId}:{start}`); the nearest start within
/// [`PERIOD_MATCH_HOURS`] of the payment wins.
async fn period(
    conn: &mut PgConnection,
    account: &Account,
    payment: &PlanPaymentRow,
) -> Result<Option<(String, i64, i64)>, Retry> {
    let rows = sqlx::query(
        r#"SELECT b."sourceRef", b."pagesTotal",
                  COALESCE((SELECT SUM(e.pages) FROM "OcrLedgerEntry" e WHERE e."bucketId" = b.id AND e.type = 'GRANT'), 0)::bigint AS granted
           FROM "OcrPageBucket" b
           WHERE b."accountId" = $1 AND b.source = 'plan' AND starts_with(b."sourceRef", $2)"#,
    )
    .bind(&account.id)
    .bind(format!("{}:", payment.plan_id))
    .fetch_all(&mut *conn)
    .await?;
    let window = chrono::Duration::hours(PERIOD_MATCH_HOURS);
    let mut best: Option<(chrono::Duration, String, i64, i64)> = None;
    for row in &rows {
        let source_ref: String = row.get("sourceRef");
        if payment
            .period_ref
            .as_deref()
            .is_some_and(|known| known != source_ref)
        {
            continue;
        }
        let Some(start) = source_ref
            .strip_prefix(&format!("{}:", payment.plan_id))
            .and_then(|iso| chrono::DateTime::parse_from_rfc3339(iso).ok())
            .map(|at| at.naive_utc())
        else {
            continue;
        };
        let distance = (start - payment.paid_at).abs();
        if distance > window || best.as_ref().is_some_and(|(d, ..)| *d <= distance) {
            continue;
        }
        best = Some((
            distance,
            source_ref,
            row.get::<i64, _>("granted"),
            i64::from(row.get::<i32, _>("pagesTotal")),
        ));
    }
    Ok(best.map(|(_, source_ref, granted, total)| (source_ref, granted, total)))
}

/// Reverses the period's pages up to `target` (never less than already
/// reversed, never more than the bucket still holds: pages that expired
/// with the period are gone already). Returns the new reversed total.
#[allow(clippy::too_many_arguments)]
async fn reverse_to(
    conn: &mut PgConnection,
    account: &Account,
    payment: &PlanPaymentRow,
    source_ref: &str,
    holds: i64,
    target: i64,
    key: &str,
    reason: &str,
    now: NaiveDateTime,
) -> Result<i64, Retry> {
    let pages = (target - payment.pages_reversed).min(holds);
    if pages > 0 {
        ledger::reverse_tx(
            conn,
            account,
            Source::Plan,
            source_ref,
            pages,
            key,
            reason,
            now,
        )
        .await?;
        return Ok(payment.pages_reversed + pages);
    }
    Ok(payment.pages_reversed)
}

/// `refund.succeeded` of a recorded plan payment.
pub async fn refund(
    pool: &PgPool,
    payment: &PlanPaymentRow,
    event_type: &str,
    data: &Value,
    now: NaiveDateTime,
) -> Result<Handled, Retry> {
    let subject = subject(payment);
    if event_type != "refund.succeeded" || text(data, "status").is_some_and(|s| s != "succeeded") {
        if ocr_metadata(data, "ocr_refund_reason") == Some(DUPLICATE_REFUND_REASON)
            && (event_type == "refund.failed"
                || matches!(text(data, "status"), Some("failed" | "cancelled")))
        {
            tracing::error!(payment = %payment.id, "the refund of a second OCR plan payment failed; held for a person");
            return Ok(Handled::new(
                Outcome::Review,
                "the automatic refund of a second browser plan's payment failed; refund it by hand",
                subject,
            ));
        }
        return Ok(Handled::new(
            Outcome::Processed,
            "refund not completed; nothing reversed",
            subject,
        ));
    }
    let Some(refund_id) = text(data, "refund_id") else {
        return Ok(Handled::new(Outcome::Review, "no refund id", subject));
    };
    if text(data, "currency").is_some_and(|c| !c.eq_ignore_ascii_case(&payment.currency)) {
        return Ok(Handled::new(
            Outcome::Review,
            "the refund currency differs from the plan payment",
            subject,
        ));
    }
    let amount = data.get("amount").and_then(Value::as_i64);
    if amount.is_some_and(|a| a <= 0) {
        return Ok(Handled::new(
            Outcome::Review,
            "the refund amount is not positive",
            subject,
        ));
    }
    let mut tx = pool.begin().await?;
    let account = ledger::lock_account(&mut tx, &payment.user_id, now).await?;
    let Some(current) = lock(&mut tx, &payment.id).await? else {
        return Ok(Handled::new(
            Outcome::Ignored,
            "no such plan payment",
            Subject::default(),
        ));
    };
    if current.provider_refund_ids.iter().any(|id| id == refund_id) {
        return Ok(Handled::new(
            Outcome::Processed,
            "refund already applied",
            subject,
        ));
    }
    let mut current = current;
    let (reversed, granted) =
        apply_refund_tx(&mut tx, &account, &mut current, refund_id, amount, now).await?;
    if !granted {
        tx.commit().await?;
        return Ok(Handled::new(
            Outcome::Processed,
            "plan refund recorded; its period's pages are reversed when the period is granted",
            subject,
        ));
    }
    let restricted =
        settle_account(&mut tx, &account, &refund_key(&current.id, refund_id), now).await?;
    tx.commit().await?;
    Ok(Handled::new(
        Outcome::Processed,
        format!(
            "plan refund reversed {reversed} pages{}",
            if restricted {
                "; account restricted"
            } else {
                ""
            }
        ),
        subject,
    ))
}

/// Applies one succeeded refund of a recorded plan payment (account and
/// payment row locked): the refunded total and refund id are recorded, and
/// when the period is granted its pages are reversed in proportion (a
/// refund without an amount refunds what is left); otherwise the grant
/// reverses them ([`apply_recorded_tx`]). `current` is updated to match the
/// row. Returns (pages reversed now, whether the period is granted).
async fn apply_refund_tx(
    conn: &mut PgConnection,
    account: &Account,
    current: &mut PlanPaymentRow,
    refund_id: &str,
    amount: Option<i64>,
    now: NaiveDateTime,
) -> Result<(i64, bool), Retry> {
    let refunded = current
        .refunded_minor
        .saturating_add(amount.unwrap_or(current.amount_minor - current.refunded_minor))
        .min(current.amount_minor);
    let fully = refunded >= current.amount_minor;
    let period = period(conn, account, current).await?;
    let (reversed, source_ref) = match &period {
        Some((source_ref, granted, holds)) => {
            let target = reversed_for_refund(*granted, refunded, current.amount_minor);
            let reversed = reverse_to(
                conn,
                account,
                current,
                source_ref,
                *holds,
                target,
                &refund_key(&current.id, refund_id),
                "refund",
                now,
            )
            .await?;
            (reversed, Some(source_ref.as_str()))
        }
        None => (current.pages_reversed, None),
    };
    sqlx::query(
        r#"UPDATE "OcrPlanPayment" SET "refundedMinor" = $2, "pagesReversed" = $3, "periodRef" = COALESCE($4, "periodRef"),
             "providerRefundIds" = array_append(COALESCE("providerRefundIds", ARRAY[]::text[]), $5),
             status = CASE WHEN $6 AND status = 'paid' THEN 'refunded' ELSE status END,
             "statusBeforeDispute" = CASE WHEN $6 AND "statusBeforeDispute" = 'paid' THEN 'refunded' ELSE "statusBeforeDispute" END,
             "updatedAt" = $7
           WHERE id = $1"#,
    )
    .bind(&current.id)
    .bind(refunded as i32)
    .bind(reversed as i32)
    .bind(source_ref)
    .bind(refund_id)
    .bind(fully)
    .bind(now)
    .execute(&mut *conn)
    .await?;
    let now_reversed = reversed - current.pages_reversed;
    current.refunded_minor = refunded;
    current.pages_reversed = reversed;
    if let Some(source_ref) = source_ref {
        current.period_ref = Some(source_ref.to_owned());
    }
    current.provider_refund_ids.push(refund_id.to_owned());
    if fully && current.status == PlanPaymentStatus::Paid {
        current.status = PlanPaymentStatus::Refunded;
    }
    if fully && current.status_before_dispute == Some(PlanPaymentStatus::Paid) {
        current.status_before_dispute = Some(PlanPaymentStatus::Refunded);
    }
    Ok((now_reversed, period.is_some()))
}

/// The ledger key of a plan refund's `REVERSAL` (one per provider refund).
fn refund_key(payment_id: &str, refund_id: &str) -> String {
    format!("reversal:plan-refund:{payment_id}:{refund_id}")
}

/// The ledger key of a plan chargeback's `REVERSAL` (one per payment).
fn chargeback_key(payment_id: &str) -> String {
    format!("reversal:plan-chargeback:{payment_id}")
}

/// Called in the transaction that grants a plan period (the account locked):
/// every payment of `plan_id` whose refund or chargeback was recorded before
/// its period was granted, and whose period is now granted, has its pages
/// reversed now — in proportion to the refunded total, or all of them for a
/// chargeback — under the key the refund (its latest refund id) or dispute
/// path would have used. Returns the pages reversed.
pub async fn apply_recorded_tx(
    conn: &mut PgConnection,
    account: &Account,
    plan_id: &str,
    now: NaiveDateTime,
) -> Result<i64, Retry> {
    let ids: Vec<String> = sqlx::query_scalar(
        r#"SELECT id FROM "OcrPlanPayment"
           WHERE "planId" = $1 AND "periodRef" IS NULL AND ("refundedMinor" > 0 OR status = 'charged_back')
           ORDER BY "paidAt", id"#,
    )
    .bind(plan_id)
    .fetch_all(&mut *conn)
    .await?;
    let mut total = 0;
    for id in ids {
        let Some(payment) = lock(conn, &id).await? else {
            continue;
        };
        let Some((source_ref, granted, holds)) = period(conn, account, &payment).await? else {
            continue; // another period's payment, not granted yet
        };
        let (target, key, reason) = if payment.status == PlanPaymentStatus::ChargedBack {
            (granted, chargeback_key(&payment.id), "chargeback")
        } else {
            let Some(last) = payment.provider_refund_ids.last() else {
                continue;
            };
            (
                reversed_for_refund(granted, payment.refunded_minor, payment.amount_minor),
                refund_key(&payment.id, last),
                "refund",
            )
        };
        let reversed = reverse_to(
            conn,
            account,
            &payment,
            &source_ref,
            holds,
            target,
            &key,
            reason,
            now,
        )
        .await?;
        sqlx::query(
            r#"UPDATE "OcrPlanPayment" SET "pagesReversed" = $2, "periodRef" = $3, "updatedAt" = $4 WHERE id = $1"#,
        )
        .bind(&payment.id)
        .bind(reversed as i32)
        .bind(&source_ref)
        .bind(now)
        .execute(&mut *conn)
        .await?;
        settle_account(conn, account, &key, now).await?;
        total += reversed - payment.pages_reversed;
    }
    Ok(total)
}

/// A dispute of a recorded plan payment. The payment's state comes from
/// all of its disputes ([`disputes::record_tx`]), so events delivered out
/// of order (won before opened) settle as the final one says.
pub async fn dispute(
    pool: &PgPool,
    payment: &PlanPaymentRow,
    event_id: &str,
    event_type: &str,
    data: &Value,
    occurred_at: NaiveDateTime,
    now: NaiveDateTime,
) -> Result<Handled, Retry> {
    let subject = subject(payment);
    let Some(announced) = disputes::Step::of_event(event_type) else {
        return Ok(Handled::new(
            Outcome::Ignored,
            "a dispute event OCR does not act on",
            subject,
        ));
    };
    let mut tx = pool.begin().await?;
    let account = ledger::lock_account(&mut tx, &payment.user_id, now).await?;
    let Some(mut current) = lock(&mut tx, &payment.id).await? else {
        return Ok(Handled::new(
            Outcome::Ignored,
            "no such plan payment",
            Subject::default(),
        ));
    };
    let step = disputes::record_tx(
        &mut tx,
        &current.user_id,
        &current.provider_payment_id,
        &disputes::dispute_id(data, &current.provider_payment_id),
        announced,
        event_type,
        occurred_at,
        now,
    )
    .await?;
    let (reason, key) = apply_dispute_tx(
        &mut tx,
        &account,
        &mut current,
        step,
        &format!("dispute:{event_id}"),
        now,
    )
    .await?;
    let restricted = settle_account(&mut tx, &account, &key, now).await?;
    tx.commit().await?;
    Ok(Handled::new(
        Outcome::Processed,
        format!(
            "{reason}; account {}",
            if restricted {
                "restricted"
            } else {
                "not restricted"
            }
        ),
        subject,
    ))
}

/// Brings a plan payment (account and row locked) to its disputes' state:
/// `disputed` while one is open, a chargeback once one is lost (every period
/// page not yet reversed; recorded for the grant when the period is not
/// granted yet), the earlier status once they are closed. Returns the reason
/// and the key that settles the account (`event_key`, or the chargeback's).
async fn apply_dispute_tx(
    conn: &mut PgConnection,
    account: &Account,
    current: &mut PlanPaymentRow,
    step: disputes::Step,
    event_key: &str,
    now: NaiveDateTime,
) -> Result<(&'static str, String), Retry> {
    Ok(match step {
        disputes::Step::Open => {
            if !matches!(
                current.status,
                PlanPaymentStatus::Disputed | PlanPaymentStatus::ChargedBack
            ) {
                sqlx::query(
                    r#"UPDATE "OcrPlanPayment" SET "statusBeforeDispute" = status, status = 'disputed', "updatedAt" = $2 WHERE id = $1"#,
                )
                .bind(&current.id)
                .bind(now)
                .execute(&mut *conn)
                .await?;
                current.status_before_dispute = Some(current.status);
                current.status = PlanPaymentStatus::Disputed;
            }
            ("plan dispute open", event_key.to_owned())
        }
        disputes::Step::Lost => {
            let key = chargeback_key(&current.id);
            let Some((source_ref, granted, holds)) = period(conn, account, current).await? else {
                // The period is not granted yet: the chargeback is recorded,
                // and the grant reverses every one of its pages
                // ([`apply_recorded_tx`]).
                sqlx::query(
                    r#"UPDATE "OcrPlanPayment" SET status = 'charged_back', "updatedAt" = $2 WHERE id = $1"#,
                )
                .bind(&current.id)
                .bind(now)
                .execute(&mut *conn)
                .await?;
                current.status = PlanPaymentStatus::ChargedBack;
                return Ok((
                    "plan chargeback recorded; its period's pages are reversed when the period is granted",
                    key,
                ));
            };
            // A chargeback takes back every period page not yet reversed (§3.7).
            let reversed = reverse_to(
                conn,
                account,
                current,
                &source_ref,
                holds,
                granted,
                &key,
                "chargeback",
                now,
            )
            .await?;
            sqlx::query(
                r#"UPDATE "OcrPlanPayment" SET status = 'charged_back', "pagesReversed" = $2, "periodRef" = $3, "updatedAt" = $4 WHERE id = $1"#,
            )
            .bind(&current.id)
            .bind(reversed as i32)
            .bind(&source_ref)
            .bind(now)
            .execute(&mut *conn)
            .await?;
            current.status = PlanPaymentStatus::ChargedBack;
            current.pages_reversed = reversed;
            current.period_ref = Some(source_ref);
            ("plan chargeback: every remaining period page reversed", key)
        }
        disputes::Step::Closed => {
            if current.status == PlanPaymentStatus::Disputed {
                let back = current
                    .status_before_dispute
                    .unwrap_or(PlanPaymentStatus::Paid);
                sqlx::query(
                    r#"UPDATE "OcrPlanPayment" SET status = $2, "statusBeforeDispute" = NULL, "updatedAt" = $3 WHERE id = $1"#,
                )
                .bind(&current.id)
                .bind(back.as_str())
                .bind(now)
                .execute(&mut *conn)
                .await?;
                current.status = back;
                current.status_before_dispute = None;
            }
            ("plan dispute closed", event_key.to_owned())
        }
    })
}
