//! Page results of a job (`OcrPage`), read when the worker assembles the
//! job's document. Pages are written only by `wf_ocr::lifecycle`.

use sqlx::{PgPool, Row};

/// One page's settled outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageRow {
    pub page_no: u32,
    /// `pending`, `running`, `succeeded`, `failed`, `blank`, `duplicate` or `canceled`.
    pub status: String,
    pub charged: bool,
    pub kind: Option<String>,
    /// The object holding the page's canonical `Page` JSON.
    pub result_key: Option<String>,
    pub checkpoint_hash: Option<String>,
    pub error_code: Option<String>,
}

/// Every page of a job, in page order.
pub async fn page_rows(pool: &PgPool, job_id: &str) -> sqlx::Result<Vec<PageRow>> {
    let rows = sqlx::query(
        r#"SELECT "pageNo", status, charged, kind, "resultKey", "checkpointHash", "errorCode" FROM "OcrPage"
           WHERE "jobId" = $1 ORDER BY "pageNo""#,
    )
    .bind(job_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|row| PageRow {
            page_no: u32::try_from(row.get::<i32, _>("pageNo")).unwrap_or(0),
            status: row.get("status"),
            charged: row.get("charged"),
            kind: row.get("kind"),
            result_key: row.get("resultKey"),
            checkpoint_hash: row.get("checkpointHash"),
            error_code: row.get("errorCode"),
        })
        .collect())
}
