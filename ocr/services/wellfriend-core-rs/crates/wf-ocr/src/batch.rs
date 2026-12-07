//! The batch path of a job (architecture §7.2, §13.3, §15.3): a job submitted
//! with `batch` (option, or `POST /jobs?mode=batch`) has its model calls sent
//! through the provider's batch API at half price and is finished within 24
//! hours.
//!
//! The OCR worker submits a task's deferred calls as a batch, keeps the batch
//! handle in the task's payload and hands the task back with [`wait`]: it is
//! queued again for the next poll without spending one of its attempts, so a
//! batch that takes hours never exhausts the task. The longer limits of a
//! batch job: its reservation lives [`RESERVATION_HOURS`] and the stuck-job
//! sweeper waits `crate::sweepers::STUCK_BATCH_JOB_HOURS`.

use std::time::Duration;

use chrono::NaiveDateTime;
use serde_json::Value;
use sqlx::PgPool;

use crate::error::ApiResult;

/// The reservation lifetime of a batch job (architecture §15.3: 30 h).
pub const RESERVATION_HOURS: i64 = 30;

/// Whether a job's stored options ask for the batch path.
pub fn requested(options: &Value) -> bool {
    options.get("batch").and_then(Value::as_bool) == Some(true)
}

/// Hands a leased task back to wait for its batch: queued again `delay` from
/// now on the database's clock ([`crate::queue::DB_NOW`]) with `payload` (the
/// batch handle), the attempt it used given back.
/// Returns whether this worker still held the lease.
pub async fn wait(
    pool: &PgPool,
    task_id: &str,
    worker: &str,
    payload: &Value,
    delay: Duration,
    now: NaiveDateTime,
) -> ApiResult<bool> {
    Ok(sqlx::query(&format!(
        r#"UPDATE "OcrPageTask" SET status = 'queued', "availableAt" = {due}, "leaseOwner" = NULL, "leaseExpiresAt" = NULL,
             payload = $3, attempts = GREATEST(attempts - 1, 0), "lastErrorCode" = NULL, "updatedAt" = $5
           WHERE id = $1 AND "leaseOwner" = $2 AND status = 'leased'"#,
        due = crate::queue::db_after("$4"),
    ))
    .bind(task_id)
    .bind(worker)
    .bind(payload)
    .bind(crate::queue::seconds(delay))
    .bind(now)
    .execute(pool)
    .await?
    .rows_affected()
        == 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_an_explicit_yes_asks_for_the_batch_path() {
        assert!(requested(&json!({"batch": true})));
        for no in [json!({}), json!({"batch": false}), json!({"batch": "true"})] {
            assert!(!requested(&no), "{no}");
        }
    }
}
