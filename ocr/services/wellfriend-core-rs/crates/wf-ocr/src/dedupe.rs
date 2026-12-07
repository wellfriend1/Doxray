//! Per-person page dedupe (architecture §5.2 rule 7, §15.5).
//!
//! When the same person uploads the same page again within 24 hours, the
//! stored page result is reused: no engine call and no charge (the page is
//! released with reason `duplicate`, [`crate::lifecycle::PageEnd::Duplicate`]).
//! Dedupe never crosses people: every lookup is keyed on the person's
//! `userId`, so one person's result is never served to another.
//!
//! The dedupe hash covers the page's content (the normalized image's SHA-256,
//! else the text layer's) and everything that changes its result (the job
//! options' page fingerprint and the worker's page-result version), so a
//! page read in Read mode is never reused for a higher quality tier or for
//! Extract. Results of a failed job (refunded) and content already deleted
//! (retention, `DELETE /jobs/{id}`) are never reused.
//!
//! The window is the database's clock ([`crate::queue::DB_NOW`]): a page's
//! `updatedAt` is stamped on it when its result is recorded
//! ([`crate::lifecycle::page_done`], [`record`]) and compared on it, so two
//! workers whose clocks disagree reuse a page for exactly 24 hours.

use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};

/// How long a page result can be reused (architecture §15.5: dedupe hashes 24 h).
pub const WINDOW_HOURS: i64 = 24;

/// The ledger reason of a reused page's release.
pub const REASON: &str = "duplicate";

/// The dedupe hash of a page, or `None` when the page has no content hash
/// (nothing to compare, so it is always read).
pub fn page_hash(
    version: &str,
    image_sha256: Option<&str>,
    text_sha256: Option<&str>,
    fingerprint: &[u8],
) -> Option<String> {
    let content = image_sha256
        .filter(|h| !h.is_empty())
        .map(|h| ("image", h))
        .or_else(|| text_sha256.filter(|h| !h.is_empty()).map(|h| ("text", h)))?;
    let mut hasher = Sha256::new();
    for part in [
        b"ocr-dedupe-v1".as_slice(),
        version.as_bytes(),
        content.0.as_bytes(),
        content.1.as_bytes(),
        fingerprint,
    ] {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part);
    }
    Some(hex::encode(hasher.finalize()))
}

/// A stored page result that can be reused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reusable {
    pub job_id: String,
    pub page_no: i64,
    /// The stored page (under the same person's `ocr/{userId}/…` prefix).
    pub result_key: String,
    pub kind: Option<String>,
}

/// The newest page of `user_id` with this hash, read (or itself reused)
/// within the window, whose result still exists, other than the page asking.
pub async fn find(
    pool: &PgPool,
    user_id: &str,
    hash: &str,
    job_id: &str,
    page_no: i64,
) -> Result<Option<Reusable>, sqlx::Error> {
    let row = sqlx::query(&format!(
        r#"SELECT p."jobId", p."pageNo", p."resultKey", p.kind FROM "OcrPage" p JOIN "OcrJob" j ON j.id = p."jobId"
           WHERE p."userId" = $1 AND j."userId" = $1 AND p."dedupeHash" = $2
             AND p.status IN ('succeeded','duplicate') AND p."resultKey" IS NOT NULL
             AND p."updatedAt" >= {} - make_interval(hours => $3)
             AND j."contentDeletedAt" IS NULL AND j.status <> 'failed'
             AND NOT (p."jobId" = $4 AND p."pageNo" = $5)
           ORDER BY p."updatedAt" DESC LIMIT 1"#,
        crate::queue::DB_NOW
    ))
    .bind(user_id)
    .bind(hash)
    .bind(WINDOW_HOURS as i32)
    .bind(job_id)
    .bind(i32::try_from(page_no).unwrap_or(i32::MAX))
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| Reusable {
        job_id: row.get("jobId"),
        page_no: i64::from(row.get::<i32, _>("pageNo")),
        result_key: row.get("resultKey"),
        kind: row.get("kind"),
    }))
}

/// Records a settled page's dedupe hash, so a later upload can reuse it.
pub async fn record(
    pool: &PgPool,
    job_id: &str,
    page_no: i64,
    hash: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(&format!(
        r#"UPDATE "OcrPage" SET "dedupeHash" = $3, "updatedAt" = {}
           WHERE "jobId" = $1 AND "pageNo" = $2 AND status IN ('succeeded','duplicate')"#,
        crate::queue::DB_NOW
    ))
    .bind(job_id)
    .bind(i32::try_from(page_no).unwrap_or(i32::MAX))
    .bind(hash)
    .execute(pool)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hash_covers_content_and_what_changes_the_result() {
        let a = page_hash("page-v2", Some("aa"), None, b"read").unwrap();
        assert_eq!(a.len(), 64);
        assert_eq!(
            page_hash("page-v2", Some("aa"), Some("tt"), b"read").unwrap(),
            a,
            "the image wins"
        );
        assert_ne!(page_hash("page-v2", Some("ab"), None, b"read").unwrap(), a);
        assert_ne!(
            page_hash("page-v2", Some("aa"), None, b"extract").unwrap(),
            a
        );
        assert_ne!(page_hash("page-v3", Some("aa"), None, b"read").unwrap(), a);
        let text = page_hash("page-v2", None, Some("aa"), b"read").unwrap();
        assert_ne!(text, a, "an image hash never matches a text hash");
        assert_eq!(page_hash("page-v2", None, None, b"read"), None);
        assert_eq!(page_hash("page-v2", Some(""), None, b"read"), None);
    }
}
