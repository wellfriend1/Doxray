//! OCR billed in credits (QF-3240). The owner's rule: the plans' credits and
//! request units cover every tool, OCR included; there is no OCR plan, page
//! allowance or page pack. A credit-billed job (`options.billing = "credits"`,
//! set at admission while [`crate::OcrConfig::credit_billing`] is on, the
//! production default) holds no OCR pages and takes no free run; it needs the
//! credits of the shared `ocr` price for its pages when intake counts them,
//! and is charged once, for the pages it delivered, when it finishes. The
//! wallet itself (balance, charge) is `wf_foundation::credits`, so this crate
//! still writes only OCR tables. Platform OCR operations (`platform:<job>`)
//! are charged by the platform.

use serde_json::Value;
use sqlx::PgConnection;

pub use wf_foundation::credits::{balance, ocr_credits};

/// The value of `options.billing` on a credit-billed job.
pub const CREDIT_BILLING: &str = "credits";

/// Whether a stored job is billed in credits by OCR itself.
pub fn credit_billed(options: &Value) -> bool {
    options.get("billing").and_then(Value::as_str) == Some(CREDIT_BILLING)
}

/// The organisation a credit-billed job was admitted in (r54, QF-4155):
/// `options.organisationId`, set only for a shared organisation.
pub fn job_organisation(options: &Value) -> Option<&str> {
    options
        .get("organisationId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
}

/// The account an organisation OCR charge of `credits` lands on (r54,
/// QF-4155): the shared resolver's choice (the actor's own Team seat, shared
/// seats, the pool; member and organisation caps apply), never the actor's
/// personal credits. Must run inside the transaction that writes the charge.
pub async fn organisation_payer(
    conn: &mut PgConnection,
    organisation_id: &str,
    actor_user_id: &str,
    credits: i64,
) -> Result<wf_foundation::org_billing::Charge, wf_foundation::org_billing::BillingSubjectError> {
    wf_foundation::org_billing::resolve_billing_subject(
        conn,
        Some(organisation_id),
        actor_user_id,
        wf_foundation::org_billing::Meter::Credits,
        credits,
        &wf_foundation::credits::PoolCredits,
    )
    .await
}

/// Charges a finished credit-billed job for the pages it read (blank,
/// duplicate and failed pages are never charged), once. A job admitted in an
/// organisation is charged to that organisation (r54, QF-4155): the account
/// the resolver picks, else (the pool spent by another job meanwhile, or the
/// member removed while it ran) the organisation's pool account, so a job
/// that ran always settles on the organisation and never on a personal
/// balance.
pub async fn charge_job(
    conn: &mut PgConnection,
    job_id: &str,
    user_id: &str,
    pages_done: i64,
    organisation_id: Option<&str>,
) -> Result<i64, sqlx::Error> {
    if pages_done <= 0 {
        return Ok(0);
    }
    let credits = ocr_credits(pages_done);
    let Some(organisation_id) = organisation_id else {
        return wf_foundation::credits::charge_once(
            conn,
            user_id,
            credits,
            "ocr",
            &format!("ocr-job:{job_id}"),
            serde_json::json!({"ocrJobId": job_id, "pages": pages_done}),
        )
        .await;
    };
    let subject = match organisation_payer(conn, organisation_id, user_id, credits).await {
        Ok(charge) => charge.subject.user_id,
        Err(wf_foundation::org_billing::BillingSubjectError::Database(error)) => return Err(error),
        Err(_) => wf_foundation::credits::organisation_fallback_account(conn, organisation_id)
            .await?
            .unwrap_or_else(|| user_id.to_owned()),
    };
    wf_foundation::credits::charge_once_in_organisation(
        conn,
        &subject,
        credits,
        "ocr",
        &format!("ocr-job:{job_id}"),
        serde_json::json!({"ocrJobId": job_id, "pages": pages_done, "organisationId": organisation_id, "actorUserId": user_id}),
        organisation_id,
        user_id,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_credit_billed_job_is_marked_in_its_options() {
        assert!(credit_billed(&serde_json::json!({"billing": "credits"})));
        assert!(!credit_billed(&serde_json::json!({"mode": "read"})));
        assert_eq!(ocr_credits(16), 9);
    }
}
