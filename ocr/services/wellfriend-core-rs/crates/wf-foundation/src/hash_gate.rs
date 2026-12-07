//! One process-wide budget for memory-hard password hashing (QF-4502).
//!
//! Customer passwords use scrypt (about 33 MiB per call), employee portal
//! passwords Argon2id (64 MiB per call). Every hash and verification in every
//! crate runs through [`run`], so at most [`permits`] of them hold their work
//! area at once, whatever mix of sign-in, sign-up, reset, re-authentication
//! or link-password checks arrives. A caller waits at most [`QUEUE_WAIT`] in
//! a queue of at most [`MAX_WAITING`]; beyond that it gets [`Busy`] at once,
//! which routes answer as a fast `503 PASSWORD_HASHING_BUSY`.

use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::sync::Semaphore;

/// Concurrent hashes when `WELLFRIEND_PASSWORD_HASH_CONCURRENCY` is unset.
pub const DEFAULT_PERMITS: usize = 4;
/// The longest a caller waits for a permit.
pub const QUEUE_WAIT: Duration = Duration::from_secs(2);
/// Callers allowed to wait at once; the next one is refused immediately.
pub const MAX_WAITING: usize = 32;
/// The registered refusal code.
pub const BUSY_CODE: &str = "PASSWORD_HASHING_BUSY";

/// The hashing budget was full (or the work failed); nothing was computed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("PASSWORD_HASHING_BUSY")]
pub struct Busy;

/// The number of permits: `WELLFRIEND_PASSWORD_HASH_CONCURRENCY`, 1 to 16.
pub fn permits() -> usize {
    std::env::var("WELLFRIEND_PASSWORD_HASH_CONCURRENCY")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .map_or(DEFAULT_PERMITS, |value| value.clamp(1, 16))
}

static GATE: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(permits()));
static WAITING: AtomicUsize = AtomicUsize::new(0);

struct Waiting;

impl Waiting {
    fn enter() -> Option<Self> {
        let before = WAITING.fetch_add(1, Ordering::SeqCst);
        if before >= MAX_WAITING {
            WAITING.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(Self)
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        WAITING.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Runs one password hash or verification on the blocking pool inside the
/// shared budget.
pub async fn run<T, F>(work: F) -> Result<T, Busy>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let permit = match GATE.try_acquire() {
        Ok(permit) => permit,
        Err(_) => {
            let waiting = Waiting::enter().ok_or(Busy)?;
            let permit = tokio::time::timeout(QUEUE_WAIT, GATE.acquire())
                .await
                .map_err(|_| Busy)?
                .map_err(|_| Busy)?;
            drop(waiting);
            permit
        }
    };
    let result = tokio::task::spawn_blocking(work).await;
    drop(permit);
    result.map_err(|_| Busy)
}

/// Permits free right now (tests and diagnostics).
pub fn available() -> usize {
    GATE.available_permits()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    /// QF-4502 (security assessment 2026-11-10 WF-06, WF-07): no more than
    /// the configured number of hashes run at once, and a burst beyond the
    /// queue is refused fast instead of piling up work.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn caps_concurrency_and_refuses_a_burst_fast() {
        let running = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let mut tasks = Vec::new();
        for _ in 0..(permits() + MAX_WAITING + 40) {
            let running = running.clone();
            let peak = peak.clone();
            tasks.push(tokio::spawn(async move {
                run(move || {
                    let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(1500));
                    running.fetch_sub(1, Ordering::SeqCst);
                })
                .await
            }));
        }
        let started = std::time::Instant::now();
        let mut refused = 0;
        for task in tasks {
            if task.await.unwrap().is_err() {
                refused += 1;
            }
        }
        assert!(peak.load(Ordering::SeqCst) <= permits());
        assert!(refused >= 40, "only {refused} refused");
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(available(), permits());
    }
}
