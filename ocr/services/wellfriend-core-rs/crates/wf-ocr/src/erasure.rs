//! Account erasure of OCR data (architecture §15.5): a step of the Wellfriend
//! account-erasure pass (`wf_runtime_workers::account_erasure`, step `ocr`),
//! run before the `User` row is deleted.
//!
//! | Data | On erasure |
//! |---|---|
//! | every object under `ocr/{userId}/` (uploads, page images, stage checkpoints, results) | deleted |
//! | unfinished jobs | canceled first (their reserved pages released, nothing assembled) |
//! | jobs with their pages, tasks and checkpoints; the monthly free runs they took; webhook endpoints and deliveries; API keys; templates; idempotency keys; per-person model routes | deleted |
//! | ledger entries, page account and buckets, reservations, top-ups, plan subscriptions and payments, payment disputes, billing events, daily spend, model-call metrics | kept (financial and abuse records); `userId` replaced by the pseudonym (the page account's remembered free-grant refusal is cleared) |
//! | the free grant | kept with its identity hashes (`emailHash` and the others), so a re-created account is not granted again; `userId` pseudonymized |
//! | accepted AI-processing agreements (`OcrConsent`: version, text hash, time) | kept as evidence of the agreement the pages were processed under; `userId` pseudonymized |
//!
//! The ledger's append-only trigger permits exactly this: every column but
//! `userId` must stay as it was. Unused pages are forfeited: the pseudonymized
//! account can no longer be reached by anyone. The deletion screen's warning
//! is `OCR_DELETION_FORFEIT_WARNING` in `src/lib/ocr/deletion.ts` (owner
//! wording placeholder, shown only once the owner has replaced it).
//!
//! A browser plan that still renews refuses the erasure (`ocr_plan_renewing`):
//! its renewal must be cancelled first, or the provider would keep charging
//! for pages nobody can use. The step is idempotent: a retry after a partial
//! run finishes the work, and a run after a complete one changes nothing.

use chrono::NaiveDateTime;
use sqlx::PgPool;
use wf_foundation::storage::{ObjectStorage, StorageError};

use crate::lifecycle;

/// The pseudonym that replaces a person's `userId` in OCR's financial
/// records: derived from the deletion request's public id (kept on the
/// deletion request, like `erasedCustomerRequestId` in Wellfriend's own
/// financial records), so a retried erasure uses the same one.
pub fn pseudonym(public_request_id: &str) -> String {
    format!("erased_{public_request_id}")
}

/// What one run erased or pseudonymized (rows or objects affected).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ErasureReport {
    pub jobs_canceled: u64,
    pub objects_deleted: u64,
    pub rows_deleted: u64,
    pub rows_pseudonymized: u64,
}

impl ErasureReport {
    pub fn affected(&self) -> u64 {
        self.jobs_canceled + self.objects_deleted + self.rows_deleted + self.rows_pseudonymized
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ErasureError {
    #[error("ocr_plan_renewing: the OCR browser plan still renews; cancel its renewal first")]
    PlanRenewing,
    #[error("ocr_storage_unavailable: OCR files exist but object storage is not configured")]
    StorageUnavailable,
    #[error("ocr_invalid_pseudonym")]
    InvalidPseudonym,
    #[error("ocr_storage: {0}")]
    Storage(#[from] StorageError),
    #[error("ocr_job: {0}")]
    Lifecycle(#[from] lifecycle::LifecycleError),
    #[error("database: {0}")]
    Database(#[from] sqlx::Error),
}

/// Rows deleted with the account, in dependency order (a job's pages,
/// tasks and checkpoints before it, an endpoint's deliveries before it).
const DELETED: [&str; 11] = [
    r#"DELETE FROM "OcrWebhookDelivery" WHERE "userId" = $1"#,
    r#"DELETE FROM "OcrWebhookEndpoint" WHERE "userId" = $1"#,
    r#"DELETE FROM "OcrStageCheckpoint" WHERE "userId" = $1"#,
    r#"DELETE FROM "OcrPageTask" WHERE "userId" = $1"#,
    r#"DELETE FROM "OcrPage" WHERE "userId" = $1"#,
    r#"DELETE FROM "OcrJob" WHERE "userId" = $1"#,
    r#"DELETE FROM "OcrMonthlyFreeRun" WHERE "userId" = $1"#,
    r#"DELETE FROM "OcrApiKey" WHERE "userId" = $1"#,
    r#"DELETE FROM "OcrTemplate" WHERE "userId" = $1"#,
    r#"DELETE FROM "OcrIdempotencyKey" WHERE "userId" = $1"#,
    r#"DELETE FROM "OcrModelRoute" WHERE "userId" = $1"#,
];

/// Rows kept as financial or abuse records, with `userId` replaced by the
/// pseudonym ($2). The ledger's trigger permits this one column to change.
const PSEUDONYMIZED: [&str; 13] = [
    r#"UPDATE "OcrLedgerEntry" SET "userId" = $2 WHERE "userId" = $1"#,
    r#"UPDATE "OcrPageBucket" SET "userId" = $2 WHERE "userId" = $1"#,
    r#"UPDATE "OcrReservation" SET "userId" = $2 WHERE "userId" = $1"#,
    r#"UPDATE "OcrPageAccount" SET "userId" = $2, "freeGrantRefusedAt" = NULL, "freeGrantRefusedFor" = NULL WHERE "userId" = $1"#,
    r#"UPDATE "OcrTopUp" SET "userId" = $2 WHERE "userId" = $1"#,
    r#"UPDATE "OcrPlanSubscription" SET "userId" = $2 WHERE "userId" = $1"#,
    r#"UPDATE "OcrPlanPayment" SET "userId" = $2 WHERE "userId" = $1"#,
    r#"UPDATE "OcrPaymentDispute" SET "userId" = $2 WHERE "userId" = $1"#,
    r#"UPDATE "OcrBillingEvent" SET "userId" = $2 WHERE "userId" = $1"#,
    r#"UPDATE "OcrSpendDay" SET "userId" = $2 WHERE "userId" = $1"#,
    r#"UPDATE "OcrModelCall" SET "userId" = $2 WHERE "userId" = $1"#,
    r#"UPDATE "OcrFreeGrant" SET "userId" = $2 WHERE "userId" = $1"#,
    r#"UPDATE "OcrConsent" SET "userId" = $2 WHERE "userId" = $1"#,
];

/// Erases one person's OCR data (module docs). `storage` is `None` only
/// when object storage is not configured; then any job whose files were not
/// already deleted refuses the erasure.
pub async fn erase_account(
    pool: &PgPool,
    storage: Option<&dyn ObjectStorage>,
    user_id: &str,
    pseudonym: &str,
    now: NaiveDateTime,
) -> Result<ErasureReport, ErasureError> {
    if pseudonym.is_empty() || pseudonym == user_id || pseudonym.len() > 191 {
        return Err(ErasureError::InvalidPseudonym);
    }
    let mut report = ErasureReport::default();
    if plan_renews(pool, user_id).await? {
        return Err(ErasureError::PlanRenewing);
    }

    // Unfinished jobs stop first: their reserved pages are released exactly
    // (the ledger stays sound) and no worker writes their files again.
    let open: Vec<String> = sqlx::query_scalar(
        r#"SELECT id FROM "OcrJob" WHERE "userId" = $1 AND status IN ('queued','running') ORDER BY "createdAt", id"#,
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    for job in &open {
        let mut tx = pool.begin().await?;
        lifecycle::cancel_tx(&mut tx, job, now).await?;
        tx.commit().await?;
        report.jobs_canceled += 1;
    }

    // Files: everything under `ocr/{userId}/`.
    match storage {
        Some(storage) => {
            report.objects_deleted =
                crate::store::delete_user_objects(storage, user_id).await? as u64;
        }
        None => {
            let kept: bool = sqlx::query_scalar(
                r#"SELECT EXISTS (SELECT 1 FROM "OcrJob" WHERE "userId" = $1 AND "contentDeletedAt" IS NULL)"#,
            )
            .bind(user_id)
            .fetch_one(pool)
            .await?;
            if kept {
                return Err(ErasureError::StorageUnavailable);
            }
        }
    }

    // Rows: one transaction under the person's ledger lock, so no job can
    // be admitted or reserved in between.
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('wellfriend_ocr_pages'), hashtext($1))")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    if plan_renews(&mut *tx, user_id).await? {
        return Err(ErasureError::PlanRenewing);
    }
    for sql in DELETED {
        report.rows_deleted += sqlx::query(sql)
            .bind(user_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
    }
    for sql in PSEUDONYMIZED {
        report.rows_pseudonymized += sqlx::query(sql)
            .bind(user_id)
            .bind(pseudonym)
            .execute(&mut *tx)
            .await?
            .rows_affected();
    }
    tx.commit().await?;
    Ok(report)
}

/// Whether the person's browser plan still renews (active or on hold, and
/// not cancelled at the period end).
async fn plan_renews<'e, E>(executor: E, user_id: &str) -> Result<bool, sqlx::Error>
where
    E: sqlx::PgExecutor<'e>,
{
    sqlx::query_scalar(
        r#"SELECT EXISTS (SELECT 1 FROM "OcrPlanSubscription"
             WHERE "userId" = $1 AND status IN ('active','on_hold') AND NOT "cancelAtPeriodEnd")"#,
    )
    .bind(user_id)
    .fetch_one(executor)
    .await
}

/// How long job metadata (counts, status, no content) is kept (architecture
/// §15.5: 13 months).
pub const JOB_METADATA_MONTHS: u32 = 13;

/// The 13-month purge: finished jobs created more than
/// [`JOB_METADATA_MONTHS`] ago are deleted with their pages, tasks,
/// checkpoints, webhook deliveries and monthly free run (their files went at
/// their retention time; any left are deleted first). The ledger keeps its entries; their
/// `jobId` then names a job that no longer exists. Returns the jobs deleted.
pub async fn purge_job_metadata(
    pool: &PgPool,
    storage: Option<&dyn ObjectStorage>,
    now: NaiveDateTime,
    limit: i64,
) -> Result<u64, ErasureError> {
    let cutoff = now
        .checked_sub_months(chrono::Months::new(JOB_METADATA_MONTHS))
        .unwrap_or(now);
    let due: Vec<(String, String, bool)> = sqlx::query_as(
        r#"SELECT id, "userId", "contentDeletedAt" IS NULL FROM "OcrJob"
           WHERE "createdAt" <= $1 AND status IN ('completed','partially_completed','failed','canceled')
           ORDER BY "createdAt", id LIMIT $2"#,
    )
    .bind(cutoff)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    let mut purged = 0;
    for (job, user, content) in &due {
        // Even a job whose content was deleted: a page its worker was still
        // reading at the deletion may have stored checkpoints afterwards.
        match (storage, crate::store::job_prefix(user, job)) {
            (Some(storage), Ok(prefix)) => {
                crate::store::delete_prefix(storage, &prefix).await?;
            }
            // Without storage the files cannot be confirmed gone: keep the row.
            _ if *content => continue,
            _ => {}
        }
        let mut tx = pool.begin().await?;
        sqlx::query(r#"DELETE FROM "OcrWebhookDelivery" WHERE "jobId" = $1"#)
            .bind(job)
            .execute(&mut *tx)
            .await?;
        sqlx::query(r#"DELETE FROM "OcrMonthlyFreeRun" WHERE "jobId" = $1"#)
            .bind(job)
            .execute(&mut *tx)
            .await?;
        sqlx::query(r#"DELETE FROM "OcrGuestFreeRun" WHERE "jobId" = $1"#)
            .bind(job)
            .execute(&mut *tx)
            .await?;
        purged += sqlx::query(r#"DELETE FROM "OcrJob" WHERE id = $1"#)
            .bind(job)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        tx.commit().await?;
    }
    Ok(purged)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pseudonym_is_stable_per_request_and_never_the_user() {
        assert_eq!(pseudonym("del_abc"), "erased_del_abc");
        assert_eq!(pseudonym("del_abc"), pseudonym("del_abc"));
        // Every OCR table with a `userId` is either deleted or pseudonymized,
        // never both (prisma/models/ocr.prisma).
        let schema = include_str!("../../../../../prisma/models/ocr.prisma");
        let table = |sql: &str| sql.split('"').nth(1).unwrap().to_owned();
        let deleted: Vec<String> = DELETED.iter().map(|sql| table(sql)).collect();
        let kept: Vec<String> = PSEUDONYMIZED.iter().map(|sql| table(sql)).collect();
        for block in schema.split("\nmodel ").skip(1) {
            let name = block.split_whitespace().next().unwrap();
            let body = &block[..block.find("\n}").unwrap()];
            let keyed = body
                .lines()
                .any(|line| line.trim_start().starts_with("userId "));
            let erased = deleted.iter().any(|t| t == name);
            let pseudonymized = kept.iter().any(|t| t == name);
            assert_eq!(keyed, erased || pseudonymized, "{name}");
            assert!(!(erased && pseudonymized), "{name}");
        }
    }
}
