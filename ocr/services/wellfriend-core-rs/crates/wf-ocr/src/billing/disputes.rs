//! Per-dispute state (`OcrPaymentDispute`), so the provider's dispute events
//! settle the same way in whatever order they arrive.
//!
//! The provider delivers events at least once and in no guaranteed order:
//! `dispute.won` may reach OCR before the `dispute.opened` it closes. Each
//! dispute (the provider's `dispute_id`) keeps its latest step and the time
//! the provider says the event that set it happened, and a step replaces the
//! recorded one only when its event is newer or, at the same time, further
//! along (`open` < `closed` < `lost`). A late copy of an older event never
//! undoes a newer one; a dispute the provider really reopens later (a newer
//! `dispute.opened`) is open again.
//! A payment's dispute state is then read from all of its disputes: lost
//! when any was lost, open while any is open, closed otherwise.

use chrono::NaiveDateTime;
use serde_json::Value;
use sqlx::PgConnection;

use super::events::text;

/// Where a dispute stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Step {
    /// Opened or challenged: the account is restricted while it is open.
    Open,
    /// Won, cancelled or expired: the payment's earlier status returns.
    Closed,
    /// Lost or accepted: a chargeback.
    Lost,
}

impl Step {
    pub fn as_str(self) -> &'static str {
        match self {
            Step::Open => "open",
            Step::Closed => "closed",
            Step::Lost => "lost",
        }
    }

    /// The step a dispute event announces; `None` for one OCR does not act on.
    pub fn of_event(event_type: &str) -> Option<Step> {
        Some(match event_type {
            "dispute.opened" | "dispute.challenged" => Step::Open,
            "dispute.won" | "dispute.cancelled" | "dispute.expired" => Step::Closed,
            "dispute.lost" | "dispute.accepted" => Step::Lost,
            _ => return None,
        })
    }

    /// The step of a dispute's `dispute_status` as the provider lists it on
    /// a payment.
    pub fn of_status(status: &str) -> Option<Step> {
        Step::of_event(&status.replacen("dispute_", "dispute.", 1))
    }
}

/// The provider's id of the dispute an event or listing names (a dispute
/// without one stands for its payment's only dispute).
pub fn dispute_id(data: &Value, payment_id: &str) -> String {
    text(data, "dispute_id")
        .map(str::to_owned)
        .unwrap_or_else(|| format!("payment:{payment_id}"))
}

/// Records `step` of the dispute (the caller holds the payment's row lock)
/// unless what is recorded is newer (or as new and further along), and returns the
/// payment's dispute state over all its disputes.
#[allow(clippy::too_many_arguments)]
pub async fn record_tx(
    conn: &mut PgConnection,
    user_id: &str,
    payment_id: &str,
    dispute_id: &str,
    step: Step,
    provider_status: &str,
    at: NaiveDateTime,
    now: NaiveDateTime,
) -> Result<Step, sqlx::Error> {
    sqlx::query(
        r#"INSERT INTO "OcrPaymentDispute" (id, "userId", "providerDisputeId", "providerPaymentId", status, "providerStatus", "statusAt", "createdAt", "updatedAt")
           VALUES ($1, $8, $2, $3, $4, $5, $6, $7, $7)
           ON CONFLICT ("providerDisputeId") DO UPDATE
             SET status = EXCLUDED.status, "providerStatus" = EXCLUDED."providerStatus",
                 "statusAt" = EXCLUDED."statusAt", "updatedAt" = EXCLUDED."updatedAt"
           WHERE (EXCLUDED."statusAt",
                  CASE EXCLUDED.status WHEN 'lost' THEN 2 WHEN 'closed' THEN 1 ELSE 0 END)
               > ("OcrPaymentDispute"."statusAt",
                  CASE "OcrPaymentDispute".status WHEN 'lost' THEN 2 WHEN 'closed' THEN 1 ELSE 0 END)"#,
    )
    .bind(format!("ocrdsp_{}", wf_foundation::ids::row_id()))
    .bind(dispute_id)
    .bind(payment_id)
    .bind(step.as_str())
    .bind(provider_status)
    .bind(at)
    .bind(now)
    .bind(user_id)
    .execute(&mut *conn)
    .await?;
    let (open, lost): (bool, bool) = sqlx::query_as(
        r#"SELECT COALESCE(bool_or(status = 'open'), false), COALESCE(bool_or(status = 'lost'), false)
           FROM "OcrPaymentDispute" WHERE "providerPaymentId" = $1"#,
    )
    .bind(payment_id)
    .fetch_one(&mut *conn)
    .await?;
    Ok(if lost {
        Step::Lost
    } else if open {
        Step::Open
    } else {
        Step::Closed
    })
}

/// The disputes a provider's payment lists: (dispute id, step, status).
pub fn listed(payment: &Value, payment_id: &str) -> Vec<(String, Step, String)> {
    payment
        .get("disputes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|dispute| {
            let status = text(dispute, "dispute_status")?;
            let step = Step::of_status(status)?;
            Some((dispute_id(dispute, payment_id), step, status.to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn events_and_listed_statuses_name_the_same_steps() {
        for (event, step) in [
            ("dispute.opened", Some(Step::Open)),
            ("dispute.challenged", Some(Step::Open)),
            ("dispute.won", Some(Step::Closed)),
            ("dispute.cancelled", Some(Step::Closed)),
            ("dispute.expired", Some(Step::Closed)),
            ("dispute.lost", Some(Step::Lost)),
            ("dispute.accepted", Some(Step::Lost)),
            ("dispute.updated", None),
        ] {
            assert_eq!(Step::of_event(event), step, "{event}");
            let status = event.replace('.', "_");
            assert_eq!(Step::of_status(&status), step, "{status}");
        }
        assert!(Step::Open < Step::Closed && Step::Closed < Step::Lost);
        let payment = json!({ "disputes": [
            { "dispute_id": "dsp_1", "dispute_status": "dispute_lost" },
            { "dispute_status": "dispute_opened" },
            { "dispute_id": "dsp_3", "dispute_status": "dispute_unknown" },
        ] });
        assert_eq!(
            listed(&payment, "pay_1"),
            vec![
                ("dsp_1".to_owned(), Step::Lost, "dispute_lost".to_owned()),
                (
                    "payment:pay_1".to_owned(),
                    Step::Open,
                    "dispute_opened".to_owned()
                ),
            ]
        );
    }
}
