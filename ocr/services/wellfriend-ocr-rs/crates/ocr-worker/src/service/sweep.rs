//! The sweepers (architecture §15.3, `wf_ocr::sweepers::run_once`) on the
//! worker's interval. A Postgres transaction-scoped advisory lock makes one
//! worker run them at a time; it goes with the transaction if the worker
//! dies. It must be a transaction lock, not a session lock: production reaches
//! Postgres through PgBouncer in transaction mode, where a session lock and
//! its unlock can run on different server connections and the lock leaks
//! (QF-9301). After the sweep, every job whose pages are all settled gets
//! its finalize task (pages failed by the exhausted-task sweeper included).
//!
//! A pass runs on the database's clock (`wf_ocr::queue::db_now`, read once
//! under the lock), never the worker's: a worker whose clock is hours ahead
//! would otherwise delete results and inputs before their retention, expire
//! pages and release reservations early.

use wf_foundation::AppState;
use wf_ocr::OcrConfig;
use wf_ocr::sweepers::{self, MaintenanceReport};
use wf_ocr::webhooks::Sender;

/// The advisory-lock name (`pg_try_advisory_xact_lock(hashtext(LOCK))`).
pub const LOCK: &str = "wellfriend-ocr-sweepers";

/// One sweep if this worker gets the lock; `None` when another worker holds
/// it, OCR is off, or the database is unreachable.
pub async fn sweep_once(
    state: &AppState,
    config: &OcrConfig,
    sender: &dyn Sender,
) -> Option<(MaintenanceReport, u64)> {
    if !config.enabled {
        return None;
    }
    let mut transaction = state.pool.begin().await.ok()?;
    let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtext($1))")
        .bind(LOCK)
        .fetch_one(&mut *transaction)
        .await
        .ok()?;
    if !locked {
        return None;
    }
    let swept: wf_ocr::error::ApiResult<(MaintenanceReport, u64)> = async {
        let now = wf_ocr::queue::db_now(&mut *transaction).await?;
        let report = sweepers::run_once(state, config, sender, now).await;
        let finalizing = wf_ocr::queue::enqueue_finalize(&state.pool, None, now, 200).await;
        Ok((report?, finalizing?))
    }
    .await;
    // Ending the transaction releases the lock.
    let _ = transaction.rollback().await;
    match swept {
        Ok((report, queued)) => {
            tracing::info!(target: "ocr_worker", stage = "sweep", buckets_expired = report.buckets_expired,
                reservations_released = report.reservations_released, jobs_failed = report.jobs_failed,
                tasks_exhausted = report.tasks_exhausted, retention_jobs = report.retention.jobs,
                webhooks_delivered = report.webhooks.delivered, webhooks_failed = report.webhooks.failed,
                top_ups_checked = report.top_ups.checked, top_ups_credited = report.top_ups.credited,
                top_ups_failed = report.top_ups.failed, ledger_accounts_checked = report.ledger.accounts,
                ledger_mismatches = report.ledger.mismatches.len(), free_reservations_held = report.free_reservations_held,
                spend_alerts = report.spend_alerts, quality_alerts = report.quality_alerts, finalize_queued = queued, "sweep");
            Some((report, queued))
        }
        Err(error) => {
            tracing::error!(target: "ocr_worker", stage = "sweep", error = %error.detail.as_deref().unwrap_or(&error.message), "sweep failed");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    /// QF-9301: production uses PgBouncer in transaction mode, so the sweeper lock must be
    /// a transaction-scoped advisory lock; a session lock leaks across pooled connections.
    #[test]
    fn the_sweeper_lock_is_transaction_scoped() {
        let source = include_str!("sweep.rs");
        let session_lock = ["pg_try_advisory", "_lock("].concat();
        let session_unlock = ["pg_advisory", "_unlock("].concat();
        let production: &str = source.split("#[cfg(test)]").next().unwrap();
        assert!(!production.contains(&session_lock), "the sweeper must not take a session advisory lock");
        assert!(!production.contains(&session_unlock));
        assert!(production.contains("pg_try_advisory_xact_lock"));
    }
}
