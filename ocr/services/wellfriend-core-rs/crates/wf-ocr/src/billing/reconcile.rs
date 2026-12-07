//! The hourly reconciliation of pending top-ups (architecture §19.5,
//! "Webhook never arrives"): a top-up still `pending` 15 minutes after it
//! was created is checked with the payment provider, at most once an hour,
//! by the OCR worker's sweepers ([`crate::sweepers::run_once`]).
//!
//! | The provider says | Effect |
//! |---|---|
//! | the checkout's payment `succeeded` and matches the top-up | credited through the webhook's own path ([`super::events::credit_top_up`]): `paid`, `TOPUP` + `TOPUP_BONUS` once (the ledger keys `topup:{id}` make a webhook arriving later a no-op) |
//! | it succeeded but does not match (amount, currency, product, person) | left `pending` and logged for review, as the webhook does |
//! | the payment `failed` or was `cancelled` | `failed` |
//! | no payment after 24 hours (the checkout was abandoned) | `failed` (`checkout_expired`) |
//! | anything else, or the provider cannot be reached | left `pending`; asked again an hour later |
//!
//! Only OCR's own top-ups are looked at, with OCR's own key; nothing runs
//! while payments are not configured.

use chrono::NaiveDateTime;
use sqlx::PgPool;

use super::config::PaymentsConfig;
use super::events::{self, Retry, text};
use super::provider;
use super::records::{self, Outcome, TopUpRow};

/// How old a pending top-up is before the provider is asked about it.
pub const PENDING_AFTER_MINUTES: i64 = 15;
/// How often one top-up is asked about.
pub const RECHECK_EVERY_MINUTES: i64 = 60;
/// A checkout with no payment after this long was abandoned.
pub const ABANDONED_AFTER_HOURS: i64 = 24;

/// What one reconciliation pass did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    pub checked: usize,
    pub credited: usize,
    pub failed: usize,
    pub still_pending: usize,
    pub review: usize,
    /// The provider or the database could not answer; asked again later.
    pub errors: usize,
}

/// One pass over at most `limit` pending top-ups that are due.
pub async fn pending_top_ups(
    pool: &PgPool,
    payments: &PaymentsConfig,
    now: NaiveDateTime,
    limit: i64,
) -> Result<ReconcileReport, sqlx::Error> {
    pending_top_ups_for(pool, payments, None, now, limit).await
}

/// [`pending_top_ups`] for one person's top-ups only (`user_id`).
pub async fn pending_top_ups_for(
    pool: &PgPool,
    payments: &PaymentsConfig,
    user_id: Option<&str>,
    now: NaiveDateTime,
    limit: i64,
) -> Result<ReconcileReport, sqlx::Error> {
    let mut report = ReconcileReport::default();
    if !payments.api_ready() {
        return Ok(report);
    }
    // Claimed for this hour first, so a pass that dies half way does not
    // ask the provider about the same top-ups again at once.
    let due: Vec<String> = sqlx::query_scalar(
        r#"UPDATE "OcrTopUp" t SET "reconciledAt" = $1
           FROM (SELECT id FROM "OcrTopUp"
                 WHERE status = 'pending' AND "createdAt" <= $2 AND ("reconciledAt" IS NULL OR "reconciledAt" <= $3)
                   AND ($5::text IS NULL OR "userId" = $5)
                 ORDER BY "createdAt", id LIMIT $4 FOR UPDATE SKIP LOCKED) picked
           WHERE t.id = picked.id RETURNING t.id"#,
    )
    .bind(now)
    .bind(now - chrono::Duration::minutes(PENDING_AFTER_MINUTES))
    .bind(now - chrono::Duration::minutes(RECHECK_EVERY_MINUTES))
    .bind(limit)
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    for id in due {
        let Some(top_up) = records::top_up(pool, &id).await? else {
            continue;
        };
        report.checked += 1;
        match one(pool, payments, &top_up, now).await {
            Ok(Verdict::Credited) => report.credited += 1,
            Ok(Verdict::Failed) => report.failed += 1,
            Ok(Verdict::Pending) => report.still_pending += 1,
            Ok(Verdict::Review) => report.review += 1,
            Err(error) => {
                tracing::warn!(top_up = %top_up.id, error = %error, "a pending OCR top-up could not be reconciled now");
                report.errors += 1;
            }
        }
    }
    Ok(report)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    Credited,
    Failed,
    Pending,
    Review,
}

async fn one(
    pool: &PgPool,
    payments: &PaymentsConfig,
    top_up: &TopUpRow,
    now: NaiveDateTime,
) -> Result<Verdict, Retry> {
    let abandoned = top_up.created_at <= now - chrono::Duration::hours(ABANDONED_AFTER_HOURS);
    let Some(session) = top_up.provider_checkout_id.as_deref() else {
        // The checkout never opened: nothing can be paid.
        if abandoned {
            events::fail_pending_top_up(pool, &top_up.id, "checkout_not_opened", now).await?;
            return Ok(Verdict::Failed);
        }
        return Ok(Verdict::Pending);
    };
    let checkout = provider::retrieve_checkout_session(payments, session).await?;
    let Some(payment_id) = text(&checkout, "payment_id").map(str::to_owned) else {
        if abandoned {
            events::fail_pending_top_up(pool, &top_up.id, "checkout_expired", now).await?;
            return Ok(Verdict::Failed);
        }
        return Ok(Verdict::Pending);
    };
    let payment = provider::retrieve_payment(payments, &payment_id).await?;
    match text(&payment, "status") {
        Some("succeeded") => match events::check_payment(top_up, &payment, payments)? {
            Ok(()) => {
                let handled =
                    events::credit_top_up(pool, top_up, &payment_id, &payment, now).await?;
                Ok(match handled.outcome {
                    Outcome::Processed => Verdict::Credited,
                    _ => Verdict::Review,
                })
            }
            Err(reason) => {
                tracing::error!(top_up = %top_up.id, reason, "a reconciled OCR top-up payment does not match; held for review");
                Ok(Verdict::Review)
            }
        },
        Some(status @ ("failed" | "cancelled")) => {
            let code = text(&payment, "error_code").unwrap_or(match status {
                "failed" => "payment.failed",
                _ => "payment.cancelled",
            });
            events::fail_pending_top_up(pool, &top_up.id, code, now).await?;
            Ok(Verdict::Failed)
        }
        _ => Ok(Verdict::Pending),
    }
}
