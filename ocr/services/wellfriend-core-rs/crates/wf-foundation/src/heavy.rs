//! CPU- and memory-heavy work off the async executor (security assessment
//! 2026-11-10 WF-04, WF-13, WF-15, WF-77, WF-117).
//!
//! The Rust core is one process: a request that lays out a large document,
//! decodes a large image, builds an archive or scans a large text on a tokio
//! worker stalls every other route on that worker, and several at once can
//! exhaust the unit's memory. Each kind of heavy work takes a permit from its
//! own small lane, so the number running at once is bounded per kind, and runs
//! on a blocking thread so the async workers stay free.

use std::future::Future;
use std::sync::OnceLock;

use tokio::runtime::{Handle, RuntimeFlavor};
use tokio::sync::{Semaphore, SemaphorePermit};

/// A kind of heavy work and its concurrency.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    /// Flow PDF/DOCX publication (template expansion, layout, image decode).
    Render,
    /// Image decode and re-encode (editor image uploads).
    Image,
    /// Room archives (tar + gzip + encryption of up to the archive limit).
    Archive,
    /// Viewer text search over a stored text representation.
    Search,
    /// Password hashing (scrypt) on public link routes.
    Password,
    /// Large downloads held in memory until sent (room archives).
    Download,
    /// Child processes on customer files (PDF engine, render and ingestion
    /// workers).
    Engine,
}

impl Lane {
    fn permits(self) -> usize {
        match self {
            Lane::Render => 2,
            Lane::Image => 2,
            Lane::Archive => 1,
            Lane::Search => 4,
            Lane::Password => 4,
            Lane::Download => 2,
            Lane::Engine => 4,
        }
    }

    fn semaphore(self) -> &'static Semaphore {
        static LANES: [OnceLock<Semaphore>; 7] = [
            OnceLock::new(),
            OnceLock::new(),
            OnceLock::new(),
            OnceLock::new(),
            OnceLock::new(),
            OnceLock::new(),
            OnceLock::new(),
        ];
        let index = match self {
            Lane::Render => 0,
            Lane::Image => 1,
            Lane::Archive => 2,
            Lane::Search => 3,
            Lane::Password => 4,
            Lane::Download => 5,
            Lane::Engine => 6,
        };
        LANES[index].get_or_init(|| Semaphore::new(self.permits()))
    }

    /// Waits for a permit of this lane.
    pub async fn permit(self) -> SemaphorePermit<'static> {
        self.semaphore()
            .acquire()
            .await
            .expect("heavy-work lanes are never closed")
    }

    /// Permits of this lane free right now (tests).
    pub fn available(self) -> usize {
        self.semaphore().available_permits()
    }
}

/// Runs a synchronous heavy closure on the blocking pool under a lane permit.
pub async fn blocking<F, R>(lane: Lane, work: F) -> R
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    let _permit = lane.permit().await;
    match tokio::task::spawn_blocking(work).await {
        Ok(value) => value,
        Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
        Err(error) => panic!("heavy work was cancelled: {error}"),
    }
}

/// Runs a synchronous closure on the blocking pool, for callers that already
/// hold their lane's permit.
pub async fn run_blocking<F, R>(work: F) -> R
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    match tokio::task::spawn_blocking(work).await {
        Ok(value) => value,
        Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
        Err(error) => panic!("heavy work was cancelled: {error}"),
    }
}

/// A response body that keeps `permit` until the body has been sent or
/// dropped, so a lane bounds bytes held for slow clients too.
pub fn hold_until_sent(body: axum::body::Body, permit: SemaphorePermit<'static>) -> axum::body::Body {
    use http_body_util::BodyExt as _;
    axum::body::Body::new(body.map_frame(move |frame| {
        let _held = &permit;
        frame
    }))
}

/// Drives a heavy future that borrows request state (so it cannot be moved
/// to the blocking pool) under a lane permit. On the multi-threaded runtime
/// the worker hands its other tasks to the rest of the pool for the duration
/// (`block_in_place`), so CPU-bound layout never stalls unrelated requests; a
/// current-thread runtime (tests) just awaits it.
pub async fn in_place<Fut: Future>(lane: Lane, work: Fut) -> Fut::Output {
    let _permit = lane.permit().await;
    match Handle::try_current().map(|handle| handle.runtime_flavor()) {
        Ok(RuntimeFlavor::MultiThread) => {
            tokio::task::block_in_place(|| Handle::current().block_on(work))
        }
        _ => work.await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_lane_bounds_concurrent_work() {
        let lane = Lane::Archive;
        assert_eq!(lane.available(), 1);
        let held = lane.permit().await;
        assert_eq!(lane.available(), 0);
        let waiting = tokio::spawn(blocking(lane, || 7));
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!waiting.is_finished(), "a second archive waits for the first");
        drop(held);
        assert_eq!(waiting.await.unwrap(), 7);
        assert_eq!(in_place(Lane::Render, async { 3 }).await, 3);
    }

    #[tokio::test]
    async fn in_place_runs_on_a_current_thread_runtime() {
        assert_eq!(in_place(Lane::Render, async { 5 }).await, 5);
    }
}
