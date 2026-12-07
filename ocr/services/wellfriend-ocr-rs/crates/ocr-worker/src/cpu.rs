//! The bounded CPU pool. Intake, PDF rendering, image decoding and output
//! rendering run on tokio's blocking threads behind one process-wide
//! semaphore, so at most `WELLFRIEND_OCR_CPU_THREADS` CPU jobs run at once and
//! the async runtime (model calls, database, heartbeats) is never starved.
//! The pipeline's own CPU stages use the global rayon pool, which the worker
//! sizes to the same limit at start-up.

use std::sync::OnceLock;

use ocr_core::{OcrError, OcrErrorCode, OcrResult};
use tokio::sync::Semaphore;

static POOL: OnceLock<Semaphore> = OnceLock::new();

fn default_threads() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .saturating_sub(1)
        .max(1)
}

/// Sets the CPU limit; the first call wins (later calls are ignored).
pub fn configure(threads: usize) -> usize {
    POOL.get_or_init(|| Semaphore::new(threads.max(1)))
        .available_permits()
}

fn pool() -> &'static Semaphore {
    POOL.get_or_init(|| Semaphore::new(default_threads()))
}

/// Waits for a CPU slot and holds it until the permit is dropped (a stage
/// running in a child process counts as one CPU job).
pub async fn permit() -> OcrResult<tokio::sync::SemaphorePermit<'static>> {
    pool()
        .acquire()
        .await
        .map_err(|_| OcrError::new(OcrErrorCode::InternalError, "cpu pool closed"))
}

/// Runs `f` on a blocking thread once a CPU slot is free. A panic becomes
/// an internal error for the page or job, never a crashed worker.
pub async fn run<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> OcrResult<T> {
    let _permit = pool()
        .acquire()
        .await
        .map_err(|_| OcrError::new(OcrErrorCode::InternalError, "cpu pool closed"))?;
    match tokio::task::spawn_blocking(move || {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
    })
    .await
    {
        Ok(Ok(value)) => Ok(value),
        _ => Err(OcrError::new(
            OcrErrorCode::InternalError,
            "a CPU stage failed",
        )),
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn panics_become_errors() {
        assert_eq!(super::run(|| 2 + 2).await.unwrap(), 4);
        let failed = super::run(|| -> u8 { panic!("boom") }).await.unwrap_err();
        assert_eq!(failed.code, ocr_core::OcrErrorCode::InternalError);
    }
}
