//! Applying a verified payment event (architecture §3.6, §3.7, §19.5).
//!
//! | Event | OCR's when | Effect |
//! |---|---|---|
//! | `payment.succeeded` | `metadata.ocr_topup_id` | re-fetch the payment and trust that copy; brand (when set), product, status, amount and currency must match; then, once, `paid` + `TOPUP` (base) + `TOPUP_BONUS` (bonus), and any deficit is repaid first |
//! | `payment.failed`, `payment.cancelled` | `metadata.ocr_topup_id` | a pending top-up becomes `failed` |
//! | `payment.succeeded` | `metadata.ocr_plan_id` | re-fetch the payment; record it once as the plan's (`OcrPlanPayment`, [`super::plan_payments`]) so a refund or chargeback can reverse its period |
//! | `subscription.*` | `metadata.ocr_plan_id` | re-fetch the subscription; record its status and period; while active, the period's 5,000 browser pages (one `GRANT` per period, expiring at the period end), and a refund or chargeback of its payment recorded before the grant is reversed in the same transaction |
//! | `refund.succeeded` | the payment is an OCR top-up | `REVERSAL` of base and bonus in proportion to the refunded total (exact at a full refund) |
//! | `dispute.opened`, `.challenged` | the payment is an OCR top-up | `disputed`: the account is restricted while it is open |
//! | `dispute.lost`, `.accepted` | the payment is an OCR top-up | chargeback: `REVERSAL` of everything not yet reversed; `charged_back` |
//! | `dispute.won`, `.cancelled`, `.expired` | the payment is an OCR top-up | the dispute closes and the earlier status returns |
//!
//! Refunds and disputes of a recorded plan payment reverse the browser pages
//! of the period it paid for the same way ([`super::plan_payments`]).
//!
//! A dispute's events may arrive in any order (`dispute.won` before
//! `dispute.opened`): each dispute keeps its latest step, and the payment
//! follows the state of all its disputes ([`super::disputes`]).
//!
//! Anything else — a Wellfriend order (`wf_*` metadata), a payment of
//! another product, an unknown event type — is acknowledged and ignored.
//! A reversal may take back pages already used: the top-up bucket then holds
//! a deficit, the account is restricted (`402 account_restricted` on new
//! jobs), and the next top-up repays the deficit before anything else.

use chrono::{DateTime, NaiveDateTime};
use serde_json::Value;
use sqlx::{PgConnection, PgPool};

use super::config::PaymentsConfig;
use super::disputes;
use super::plan_payments;
use super::pricing::reversed_for_refund;
use super::provider::{self, ProviderError};
use super::records::{self, Outcome, Subject, TopUpRow, TopUpStatus};
use crate::ledger::db::{self as ledger, Account, Credit};
use crate::ledger::{BucketChannel, EntryType, LedgerError, Source};

/// How an event was settled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handled {
    pub outcome: Outcome,
    pub reason: Option<String>,
    pub subject: Subject,
}

impl Handled {
    pub(super) fn new(outcome: Outcome, reason: impl Into<String>, subject: Subject) -> Self {
        Handled {
            outcome,
            reason: Some(reason.into()),
            subject,
        }
    }

    fn ignored(reason: &str) -> Self {
        Handled::new(Outcome::Ignored, reason, Subject::default())
    }
}

/// Why an event could not be settled now (the provider redelivers it).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Retry {
    #[error("billing_not_configured")]
    NotConfigured,
    #[error("{0}")]
    Later(String),
}

impl From<sqlx::Error> for Retry {
    fn from(error: sqlx::Error) -> Self {
        Retry::Later(format!("database: {error}"))
    }
}

impl From<LedgerError> for Retry {
    fn from(error: LedgerError) -> Self {
        Retry::Later(format!("ledger: {error}"))
    }
}

impl From<ProviderError> for Retry {
    fn from(error: ProviderError) -> Self {
        match error {
            ProviderError::NotConfigured => Retry::NotConfigured,
            other => Retry::Later(other.to_string()),
        }
    }
}

pub(super) fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
}

/// An `ocr_*` metadata value (the only thing that makes a payment OCR's).
pub(super) fn ocr_metadata<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get("metadata")
        .and_then(|metadata| text(metadata, key))
}

pub(super) fn date(value: &Value, key: &str) -> Option<NaiveDateTime> {
    DateTime::parse_from_rfc3339(text(value, key)?)
        .ok()
        .map(|at| at.naive_utc())
}

fn top_up_subject(top_up: &TopUpRow) -> Subject {
    Subject {
        user_id: Some(top_up.user_id.clone()),
        top_up_id: Some(top_up.id.clone()),
        plan_id: None,
    }
}

/// Settles one verified event. `event_id` keys the ledger entries it writes;
/// `occurred_at` is when the provider says it happened (the envelope's
/// `timestamp`), which orders dispute events that arrive out of order.
pub async fn handle(
    pool: &PgPool,
    payments: &PaymentsConfig,
    event_id: &str,
    event_type: &str,
    data: &Value,
    occurred_at: NaiveDateTime,
    now: NaiveDateTime,
) -> Result<Handled, Retry> {
    match event_type {
        "payment.succeeded" | "payment.failed" | "payment.cancelled" | "payment.processing" => {
            payment(pool, payments, event_type, data, now).await
        }
        _ if event_type.starts_with("subscription.") => {
            subscription(pool, payments, data, now).await
        }
        "refund.succeeded" | "refund.failed" => refund(pool, event_type, data, now).await,
        _ if event_type.starts_with("dispute.") => {
            dispute(pool, event_id, event_type, data, occurred_at, now).await
        }
        _ => Ok(Handled::ignored("not an OCR event type")),
    }
}

/// Repays deficits from top-up pages and restricts the account while a
/// deficit remains or a dispute is open. Returns whether it is restricted.
pub async fn settle_account(
    conn: &mut PgConnection,
    account: &Account,
    trigger: &str,
    now: NaiveDateTime,
) -> Result<bool, Retry> {
    let (_, deficit) = ledger::repay_deficits_tx(conn, account, trigger, now).await?;
    let disputed: bool = sqlx::query_scalar(
        r#"SELECT EXISTS (SELECT 1 FROM "OcrTopUp" WHERE "userId" = $1 AND status = 'disputed')
             OR EXISTS (SELECT 1 FROM "OcrPlanPayment" WHERE "userId" = $1 AND status = 'disputed')"#,
    )
    .bind(&account.user_id)
    .fetch_one(&mut *conn)
    .await?;
    let restricted = deficit || disputed;
    ledger::set_restricted_tx(conn, account, restricted, now).await?;
    Ok(restricted)
}

// ---------------------------------------------------------------------------
// Payments

async fn payment(
    pool: &PgPool,
    payments: &PaymentsConfig,
    event_type: &str,
    data: &Value,
    now: NaiveDateTime,
) -> Result<Handled, Retry> {
    let Some(top_up_id) = ocr_metadata(data, "ocr_topup_id") else {
        if let Some(plan_id) = ocr_metadata(data, "ocr_plan_id") {
            // A confirmed plan payment is recorded, so a refund or chargeback
            // of it can reverse the period it paid for (§3.7).
            if event_type == "payment.succeeded"
                && let Some(plan) = records::plan(pool, plan_id).await?
            {
                return plan_payments::record(pool, payments, &plan, data, now).await;
            }
            let subject = Subject {
                plan_id: Some(plan_id.to_owned()),
                ..Subject::default()
            };
            return Ok(Handled::new(
                Outcome::Ignored,
                "a plan payment: its pages come with the subscription events",
                subject,
            ));
        }
        return Ok(Handled::ignored("not an OCR payment"));
    };
    let Some(top_up) = records::top_up(pool, top_up_id).await? else {
        return Ok(Handled::ignored("no such OCR top-up"));
    };
    let subject = top_up_subject(&top_up);
    match event_type {
        "payment.succeeded" => {
            let Some(payment_id) = text(data, "payment_id") else {
                return Ok(Handled::new(Outcome::Review, "no payment id", subject));
            };
            let payment = provider::retrieve_payment(payments, payment_id).await?;
            if let Err(reason) = check_payment(&top_up, &payment, payments)? {
                tracing::error!(top_up = %top_up.id, reason, "an OCR top-up payment does not match; held for review");
                return Ok(Handled::new(Outcome::Review, reason, subject));
            }
            credit_top_up(pool, &top_up, payment_id, &payment, now).await
        }
        "payment.failed" | "payment.cancelled" => {
            let code = text(data, "error_code").unwrap_or(event_type);
            fail_pending_top_up(pool, &top_up.id, code, now).await?;
            Ok(Handled::new(Outcome::Processed, "payment failed", subject))
        }
        _ => Ok(Handled::new(
            Outcome::Processed,
            "payment processing",
            subject,
        )),
    }
}

/// A pending top-up whose payment failed (or was never made) becomes
/// `failed`; anything else is left as it is. Returns whether it changed.
pub(super) async fn fail_pending_top_up(
    pool: &PgPool,
    id: &str,
    code: &str,
    now: NaiveDateTime,
) -> Result<bool, sqlx::Error> {
    Ok(sqlx::query(
        r#"UPDATE "OcrTopUp" SET status = 'failed', "failureCode" = $2, "failedAt" = $3, "updatedAt" = $3
           WHERE id = $1 AND status = 'pending'"#,
    )
    .bind(id)
    .bind(code.chars().take(80).collect::<String>())
    .bind(now)
    .execute(pool)
    .await?
    .rows_affected()
        == 1)
}

/// The authoritative payment against the pending top-up: `Ok(Err(reason))`
/// holds it for review; `Err` retries (not succeeded yet).
pub(super) fn check_payment(
    top_up: &TopUpRow,
    payment: &Value,
    payments: &PaymentsConfig,
) -> Result<Result<(), &'static str>, Retry> {
    if ocr_metadata(payment, "ocr_topup_id") != Some(top_up.id.as_str())
        || ocr_metadata(payment, "ocr_user_id") != Some(top_up.user_id.as_str())
    {
        return Ok(Err("the payment's metadata names another top-up or person"));
    }
    if let Some(brand) = payments.brand_id.as_deref()
        && text(payment, "brand_id") != Some(brand)
    {
        return Ok(Err("the payment belongs to another brand"));
    }
    let Some(product) = payments.top_up_product_for(&top_up.currency) else {
        if top_up.currency.eq_ignore_ascii_case("USD") {
            return Err(Retry::NotConfigured);
        }
        // The local table no longer names this currency's product.
        return Ok(Err(
            "no top-up product is configured for the top-up's currency",
        ));
    };
    let in_cart = payment
        .get("product_cart")
        .and_then(Value::as_array)
        .is_some_and(|cart| {
            cart.iter()
                .any(|item| text(item, "product_id") == Some(product))
        });
    if !in_cart {
        return Ok(Err("the payment is not for the OCR top-up product"));
    }
    if text(payment, "status") != Some("succeeded") {
        return Err(Retry::Later("the payment has not succeeded yet".into()));
    }
    let amount = payment.get("total_amount").and_then(Value::as_i64);
    let currency = text(payment, "currency").map(str::to_ascii_uppercase);
    if amount != Some(top_up.amount_minor) || currency.as_deref() != Some(top_up.currency.as_str())
    {
        return Ok(Err("the paid amount or currency differs from the top-up"));
    }
    Ok(Ok(()))
}

/// `paid`, then `TOPUP` and `TOPUP_BONUS`, once (architecture §3.4
/// invariant 4: every `TOPUP` entry has exactly one confirmed top-up).
///
/// `payment` is the provider's authoritative copy. A refund it already lists
/// is applied in the same transaction, exactly as its own `refund.succeeded`
/// event would (same ledger keys, recorded refund id): that event may have
/// arrived before the payment was credited, when OCR could not yet tell the
/// payment was its own and ignored it.
pub(super) async fn credit_top_up(
    pool: &PgPool,
    top_up: &TopUpRow,
    payment_id: &str,
    payment: &Value,
    now: NaiveDateTime,
) -> Result<Handled, Retry> {
    let subject = top_up_subject(top_up);
    let mut tx = pool.begin().await?;
    let account = ledger::lock_account(&mut tx, &top_up.user_id, now).await?;
    let Some(current) = records::lock_top_up(&mut tx, &top_up.id).await? else {
        return Ok(Handled::ignored("no such OCR top-up"));
    };
    if current.status.credited() {
        let same = current.provider_payment_id.as_deref() == Some(payment_id);
        return Ok(if same {
            Handled::new(Outcome::Processed, "already credited", subject)
        } else {
            tracing::error!(top_up = %current.id, "a second payment for one OCR top-up; held for review");
            Handled::new(
                Outcome::Review,
                "a second payment for a credited top-up",
                subject,
            )
        });
    }
    sqlx::query(
        r#"UPDATE "OcrTopUp" SET status = 'paid', "providerPaymentId" = $2, "paidAt" = $3, "failureCode" = NULL, "updatedAt" = $3
           WHERE id = $1"#,
    )
    .bind(&current.id)
    .bind(payment_id)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    let base_key = format!("topup:{}", current.id);
    let base = Credit {
        source: Source::Topup,
        channel: BucketChannel::Both,
        source_ref: &current.id,
        pages: current.base_pages,
        expires_at: None,
        kind: EntryType::Topup,
        key: &base_key,
        reason: None,
    };
    ledger::credit_tx(&mut tx, &current.user_id, &base, now).await?;
    if current.bonus_pages > 0 {
        let bonus_key = format!("topup-bonus:{}", current.id);
        let bonus = Credit {
            source: Source::TopupBonus,
            kind: EntryType::TopupBonus,
            pages: current.bonus_pages,
            key: &bonus_key,
            ..base.clone()
        };
        ledger::credit_tx(&mut tx, &current.user_id, &bonus, now).await?;
    }
    let mut current = current;
    current.status = TopUpStatus::Paid;
    current.provider_payment_id = Some(payment_id.to_owned());
    let mut reversed = 0;
    for listed in payment
        .get("refunds")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(refund_id) = text(listed, "refund_id") else {
            continue;
        };
        let amount = listed.get("amount").and_then(Value::as_i64);
        if text(listed, "status") != Some("succeeded")
            || current.provider_refund_ids.iter().any(|id| id == refund_id)
            || amount.is_some_and(|a| a <= 0)
            || text(listed, "currency").is_some_and(|c| !c.eq_ignore_ascii_case(&current.currency))
        {
            continue;
        }
        reversed +=
            apply_refund_tx(&mut tx, &account, &mut current, refund_id, amount, now).await?;
    }
    settle_account(&mut tx, &account, &base_key, now).await?;
    tx.commit().await?;
    Ok(Handled::new(
        Outcome::Processed,
        if reversed > 0 {
            format!("credited; {reversed} pages reversed for a refund listed on the payment")
        } else {
            "credited".to_owned()
        },
        subject,
    ))
}

// ---------------------------------------------------------------------------
// The browser plan

async fn subscription(
    pool: &PgPool,
    payments: &PaymentsConfig,
    data: &Value,
    now: NaiveDateTime,
) -> Result<Handled, Retry> {
    let Some(plan_id) = ocr_metadata(data, "ocr_plan_id") else {
        return Ok(Handled::ignored("not an OCR subscription"));
    };
    let Some(plan) = records::plan(pool, plan_id).await? else {
        return Ok(Handled::ignored("no such OCR plan"));
    };
    let subject = Subject {
        user_id: Some(plan.user_id.clone()),
        top_up_id: None,
        plan_id: Some(plan.id.clone()),
    };
    let Some(subscription_id) = text(data, "subscription_id") else {
        return Ok(Handled::new(Outcome::Review, "no subscription id", subject));
    };
    let Some(product) = payments.plan_product.as_deref() else {
        return Err(Retry::NotConfigured);
    };
    let authoritative = provider::retrieve_subscription(payments, subscription_id).await?;
    if ocr_metadata(&authoritative, "ocr_plan_id") != Some(plan.id.as_str())
        || ocr_metadata(&authoritative, "ocr_user_id") != Some(plan.user_id.as_str())
        || text(&authoritative, "product_id") != Some(product)
        || plan
            .provider_subscription_id
            .as_deref()
            .is_some_and(|known| known != subscription_id)
    {
        tracing::error!(plan = %plan.id, "an OCR plan subscription does not match; held for review");
        return Ok(Handled::new(
            Outcome::Review,
            "the subscription does not match the plan",
            subject,
        ));
    }
    let status = match text(&authoritative, "status") {
        Some(status @ ("pending" | "active" | "on_hold" | "cancelled" | "expired" | "failed")) => {
            status
        }
        _ => plan.status.as_str(),
    }
    .to_owned();
    let start = date(&authoritative, "previous_billing_date");
    let end = date(&authoritative, "next_billing_date");
    let cancelling = authoritative.get("cancel_at_next_billing_date") == Some(&Value::Bool(true));
    let renews = status == "active" && !cancelling;
    let mut tx = pool.begin().await?;
    let account = ledger::lock_account(&mut tx, &plan.user_id, now).await?;
    records::lock_plan(&mut tx, &plan.id).await?;
    sqlx::query(
        r#"UPDATE "OcrPlanSubscription" SET "providerSubscriptionId" = $2, status = $3, "currentPeriodStart" = COALESCE($4, "currentPeriodStart"),
             "currentPeriodEnd" = COALESCE($5, "currentPeriodEnd"), "nextRenewalAt" = $6, "cancelAtPeriodEnd" = $7,
             "cancelledAt" = CASE WHEN $3 IN ('cancelled','expired') THEN COALESCE("cancelledAt", $8) ELSE "cancelledAt" END,
             "amountMinor" = COALESCE($9, "amountMinor"), currency = COALESCE($10, currency), "updatedAt" = $8
           WHERE id = $1"#,
    )
    .bind(&plan.id)
    .bind(subscription_id)
    .bind(&status)
    .bind(start)
    .bind(end)
    .bind(if renews { end } else { None })
    .bind(cancelling || matches!(status.as_str(), "cancelled" | "expired"))
    .bind(now)
    .bind(
        authoritative
            .get("recurring_pre_tax_amount")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok()),
    )
    .bind(text(&authoritative, "currency").map(str::to_ascii_uppercase))
    .execute(&mut *tx)
    .await?;
    // A person has one browser plan. A second subscription that was paid
    // anyway (two checkouts opened before one checkout per person was
    // enforced, or a checkout older than its reuse window) gets no pages:
    // it is cancelled at the provider now (at the period end when the
    // provider refuses that) and its recorded payments are refunded in full
    // once ([`plan_payments::refund_duplicate_plan`]); a payment recorded
    // later is refunded when it is. Only a refund call that fails is held
    // for a person. The plan already holding a granted period is kept.
    if let Some(kept) = duplicate_plan(&mut tx, &plan.user_id, &plan.id).await? {
        let live = matches!(status.as_str(), "active" | "on_hold");
        if live {
            sqlx::query(
                r#"UPDATE "OcrPlanSubscription" SET "cancelAtPeriodEnd" = true, "nextRenewalAt" = NULL, "updatedAt" = $2 WHERE id = $1"#,
            )
            .bind(&plan.id)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        let mut cancelled = "";
        if live && !cancelling {
            cancelled = match provider::cancel_now(payments, subscription_id).await {
                Ok(_) => "cancelled at the provider",
                Err(error) => {
                    tracing::warn!(plan = %plan.id, %error, "a second OCR plan subscription could not be cancelled now; cancelling at its period end");
                    provider::cancel_at_period_end(payments, subscription_id).await?;
                    "its renewal cancelled at the provider"
                }
            };
        }
        let (refunded, notes) =
            plan_payments::refund_duplicate_plan(pool, payments, &plan.id, now).await?;
        tracing::warn!(plan = %plan.id, kept = %kept, refunded, "a second OCR browser plan subscription; no pages granted, cancelled and refunded");
        return Ok(Handled::new(
            if refunded {
                Outcome::Processed
            } else {
                Outcome::Review
            },
            format!(
                "a second browser plan subscription for this person (plan {kept} holds the period): no pages granted{}; {notes}",
                if cancelled.is_empty() {
                    String::new()
                } else {
                    format!(", {cancelled}")
                }
            ),
            subject,
        ));
    }
    // While the subscription is active, its current period's pages: once per
    // period, browser only, expiring at the period end (architecture §3.1).
    let mut reason = format!("plan {status}");
    if let (true, Some(start), Some(end)) = (status == "active", start, end)
        && start < end
        && end > now
    {
        let period = wf_foundation::time::iso(start);
        let source_ref = format!("{}:{period}", plan.id);
        let key = format!("plan:{}:{period}", plan.id);
        let grant = Credit {
            source: Source::Plan,
            channel: BucketChannel::Browser,
            source_ref: &source_ref,
            pages: plan.pages_per_period,
            expires_at: Some(end),
            kind: EntryType::Grant,
            key: &key,
            reason: None,
        };
        let applied = ledger::credit_tx(&mut tx, &account.user_id, &grant, now).await?;
        reason = if applied.applied() {
            format!("plan {status}: period pages granted")
        } else {
            format!("plan {status}: period pages already granted")
        };
        // A refund or chargeback of this period's payment that arrived
        // before the grant is applied now, in the same transaction (§3.7).
        let reversed = plan_payments::apply_recorded_tx(&mut tx, &account, &plan.id, now).await?;
        if reversed > 0 {
            reason = format!(
                "{reason}; {reversed} pages reversed for a refund or chargeback recorded earlier"
            );
        }
    }
    tx.commit().await?;
    Ok(Handled::new(Outcome::Processed, reason, subject))
}

/// Another active (or on-hold) plan of the person that holds a granted
/// period, when `plan_id` has none itself: `plan_id` is then a duplicate.
pub(super) async fn duplicate_plan(
    conn: &mut PgConnection,
    user_id: &str,
    plan_id: &str,
) -> Result<Option<String>, Retry> {
    Ok(sqlx::query_scalar(
        r#"WITH account AS (SELECT id FROM "OcrPageAccount" WHERE "userId" = $1)
           SELECT p.id FROM "OcrPlanSubscription" p
           WHERE p."userId" = $1 AND p.id <> $2 AND p.status IN ('active','on_hold')
             AND EXISTS (SELECT 1 FROM "OcrPageBucket" b
                         WHERE b."accountId" = (SELECT id FROM account) AND b.source = 'plan' AND starts_with(b."sourceRef", p.id || ':'))
             AND NOT EXISTS (SELECT 1 FROM "OcrPageBucket" b
                             WHERE b."accountId" = (SELECT id FROM account) AND b.source = 'plan' AND starts_with(b."sourceRef", $2 || ':'))
           ORDER BY p."createdAt", p.id LIMIT 1"#,
    )
    .bind(user_id)
    .bind(plan_id)
    .fetch_optional(&mut *conn)
    .await?)
}

// ---------------------------------------------------------------------------
// Refunds and disputes

/// Reverses the top-up's pages up to `base_target` / `bonus_target` (never
/// less than already reversed) and returns the totals reversed.
async fn reverse_to(
    conn: &mut PgConnection,
    account: &Account,
    top_up: &TopUpRow,
    (base_target, bonus_target): (i64, i64),
    key: &str,
    reason: &str,
    now: NaiveDateTime,
) -> Result<(i64, i64), Retry> {
    let base_target = base_target.clamp(top_up.base_pages_reversed, top_up.base_pages);
    let bonus_target = bonus_target.clamp(top_up.bonus_pages_reversed, top_up.bonus_pages);
    for (source, target, done, part) in [
        (
            Source::Topup,
            base_target,
            top_up.base_pages_reversed,
            "base",
        ),
        (
            Source::TopupBonus,
            bonus_target,
            top_up.bonus_pages_reversed,
            "bonus",
        ),
    ] {
        if target > done {
            ledger::reverse_tx(
                conn,
                account,
                source,
                &top_up.id,
                target - done,
                &format!("{key}:{part}"),
                reason,
                now,
            )
            .await?;
        }
    }
    Ok((base_target, bonus_target))
}

/// Applies one succeeded refund of a credited top-up: the pages of the
/// total refunded so far are reversed in proportion (a refund without an
/// amount refunds what is left), the refund id is recorded, and `current`
/// is updated to match the row. Returns the pages reversed now.
async fn apply_refund_tx(
    conn: &mut PgConnection,
    account: &Account,
    current: &mut TopUpRow,
    refund_id: &str,
    amount: Option<i64>,
    now: NaiveDateTime,
) -> Result<i64, Retry> {
    let refunded = current
        .refunded_minor
        .saturating_add(amount.unwrap_or(current.amount_minor - current.refunded_minor))
        .min(current.amount_minor);
    // Keyed by the top-up too: a ledger key is unique across every person.
    let key = format!("reversal:refund:{}:{refund_id}", current.id);
    let targets = (
        reversed_for_refund(current.base_pages, refunded, current.amount_minor),
        reversed_for_refund(current.bonus_pages, refunded, current.amount_minor),
    );
    let (base, bonus) = reverse_to(conn, account, current, targets, &key, "refund", now).await?;
    let fully = refunded >= current.amount_minor;
    sqlx::query(
        r#"UPDATE "OcrTopUp" SET "refundedMinor" = $2, "basePagesReversed" = $3, "bonusPagesReversed" = $4,
             "providerRefundIds" = array_append(COALESCE("providerRefundIds", ARRAY[]::text[]), $5),
             status = CASE WHEN $6 AND status = 'paid' THEN 'refunded' ELSE status END,
             "statusBeforeDispute" = CASE WHEN $6 AND "statusBeforeDispute" = 'paid' THEN 'refunded' ELSE "statusBeforeDispute" END,
             "refundedAt" = $7, "updatedAt" = $7
           WHERE id = $1"#,
    )
    .bind(&current.id)
    .bind(refunded as i32)
    .bind(base as i32)
    .bind(bonus as i32)
    .bind(refund_id)
    .bind(fully)
    .bind(now)
    .execute(&mut *conn)
    .await?;
    let reversed = base - current.base_pages_reversed + bonus - current.bonus_pages_reversed;
    current.refunded_minor = refunded;
    current.base_pages_reversed = base;
    current.bonus_pages_reversed = bonus;
    current.provider_refund_ids.push(refund_id.to_owned());
    if fully && current.status == TopUpStatus::Paid {
        current.status = TopUpStatus::Refunded;
    }
    if fully && current.status_before_dispute == Some(TopUpStatus::Paid) {
        current.status_before_dispute = Some(TopUpStatus::Refunded);
    }
    Ok(reversed)
}

async fn refund(
    pool: &PgPool,
    event_type: &str,
    data: &Value,
    now: NaiveDateTime,
) -> Result<Handled, Retry> {
    let top_up = match text(data, "payment_id") {
        Some(payment_id) => records::top_up_by_payment(pool, payment_id).await?,
        None => None,
    };
    let Some(top_up) = top_up else {
        if let Some(payment_id) = text(data, "payment_id")
            && let Some(plan_payment) = plan_payments::by_payment(pool, payment_id).await?
        {
            return plan_payments::refund(pool, &plan_payment, event_type, data, now).await;
        }
        return Ok(Handled::ignored("not an OCR payment"));
    };
    let subject = top_up_subject(&top_up);
    if event_type != "refund.succeeded" || text(data, "status").is_some_and(|s| s != "succeeded") {
        return Ok(Handled::new(
            Outcome::Processed,
            "refund not completed; nothing reversed",
            subject,
        ));
    }
    let Some(refund_id) = text(data, "refund_id") else {
        return Ok(Handled::new(Outcome::Review, "no refund id", subject));
    };
    if text(data, "currency").is_some_and(|c| !c.eq_ignore_ascii_case(&top_up.currency)) {
        return Ok(Handled::new(
            Outcome::Review,
            "the refund currency differs from the top-up",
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
    let account = ledger::lock_account(&mut tx, &top_up.user_id, now).await?;
    let Some(current) = records::lock_top_up(&mut tx, &top_up.id).await? else {
        return Ok(Handled::ignored("no such OCR top-up"));
    };
    if current.provider_refund_ids.iter().any(|id| id == refund_id) {
        return Ok(Handled::new(
            Outcome::Processed,
            "refund already applied",
            subject,
        ));
    }
    if !current.status.credited() {
        return Ok(Handled::new(
            Outcome::Review,
            "a refund of a top-up that was never credited",
            subject,
        ));
    }
    let mut current = current;
    let reversed = apply_refund_tx(&mut tx, &account, &mut current, refund_id, amount, now).await?;
    let key = format!("reversal:refund:{}:{refund_id}", current.id);
    let restricted = settle_account(&mut tx, &account, &key, now).await?;
    tx.commit().await?;
    Ok(Handled::new(
        Outcome::Processed,
        format!(
            "refund reversed {reversed} pages{}",
            if restricted {
                "; account restricted"
            } else {
                ""
            }
        ),
        subject,
    ))
}

async fn dispute(
    pool: &PgPool,
    event_id: &str,
    event_type: &str,
    data: &Value,
    occurred_at: NaiveDateTime,
    now: NaiveDateTime,
) -> Result<Handled, Retry> {
    let top_up = match text(data, "payment_id") {
        Some(payment_id) => records::top_up_by_payment(pool, payment_id).await?,
        None => None,
    };
    let Some(top_up) = top_up else {
        if let Some(payment_id) = text(data, "payment_id")
            && let Some(plan_payment) = plan_payments::by_payment(pool, payment_id).await?
        {
            return plan_payments::dispute(
                pool,
                &plan_payment,
                event_id,
                event_type,
                data,
                occurred_at,
                now,
            )
            .await;
        }
        return Ok(Handled::ignored("not an OCR payment"));
    };
    let subject = top_up_subject(&top_up);
    let Some(announced) = disputes::Step::of_event(event_type) else {
        return Ok(Handled::new(
            Outcome::Ignored,
            "a dispute event OCR does not act on",
            subject,
        ));
    };
    let mut tx = pool.begin().await?;
    let account = ledger::lock_account(&mut tx, &top_up.user_id, now).await?;
    let Some(current) = records::lock_top_up(&mut tx, &top_up.id).await? else {
        return Ok(Handled::ignored("no such OCR top-up"));
    };
    if !current.status.credited() {
        return Ok(Handled::new(
            Outcome::Review,
            "a dispute of a top-up that was never credited",
            subject,
        ));
    }
    // The payment's state over all its disputes, whatever order their
    // events arrive in: a late `dispute.opened` after `dispute.won` leaves
    // the dispute closed.
    let payment_id = current.provider_payment_id.clone().unwrap_or_default();
    let step = disputes::record_tx(
        &mut tx,
        &current.user_id,
        &payment_id,
        &disputes::dispute_id(data, &payment_id),
        announced,
        event_type,
        occurred_at,
        now,
    )
    .await?;
    let key = format!("dispute:{event_id}");
    let reason = match step {
        disputes::Step::Open => {
            if !matches!(
                current.status,
                TopUpStatus::Disputed | TopUpStatus::ChargedBack
            ) {
                sqlx::query(
                    r#"UPDATE "OcrTopUp" SET "statusBeforeDispute" = status, status = 'disputed', "disputedAt" = $2, "updatedAt" = $2
                       WHERE id = $1"#,
                )
                .bind(&current.id)
                .bind(now)
                .execute(&mut *tx)
                .await?;
            }
            "dispute open"
        }
        disputes::Step::Lost => {
            // A chargeback takes back everything not yet reversed (§3.7).
            let key = format!("reversal:chargeback:{}", current.id);
            let targets = (current.base_pages, current.bonus_pages);
            let (base, bonus) = reverse_to(
                &mut tx,
                &account,
                &current,
                targets,
                &key,
                "chargeback",
                now,
            )
            .await?;
            sqlx::query(
                r#"UPDATE "OcrTopUp" SET status = 'charged_back', "basePagesReversed" = $2, "bonusPagesReversed" = $3,
                     "disputedAt" = COALESCE("disputedAt", $4), "updatedAt" = $4 WHERE id = $1"#,
            )
            .bind(&current.id)
            .bind(base as i32)
            .bind(bonus as i32)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            "chargeback: every remaining page reversed"
        }
        disputes::Step::Closed => {
            if current.status == TopUpStatus::Disputed {
                let back = current.status_before_dispute.unwrap_or(TopUpStatus::Paid);
                sqlx::query(
                    r#"UPDATE "OcrTopUp" SET status = $2, "statusBeforeDispute" = NULL, "updatedAt" = $3 WHERE id = $1"#,
                )
                .bind(&current.id)
                .bind(back.as_str())
                .bind(now)
                .execute(&mut *tx)
                .await?;
            }
            "dispute closed"
        }
    };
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
