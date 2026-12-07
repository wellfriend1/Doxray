//! The batch path (architecture §7.2): model calls deferred to a provider
//! batch instead of being sent one by one.
//!
//! A caller (the OCR worker, for a job submitted with `batch`) runs a page
//! inside [`deferred`] with its own [`BatchCalls`]. Every call the engine
//! would send ([`crate::Engine::run_step`]) is then answered from a result
//! that arrived in an earlier batch ([`BatchCalls::result`]), or recorded
//! for the next batch ([`BatchCalls::defer`]) and failed with
//! [`crate::ModelErrorKind::Deferred`], which no stage retries or escalates.
//! The caller submits what was deferred with [`crate::Engine::submit_batch`]
//! (half price), polls it later with [`crate::Engine::poll_batch`], stores
//! the results by their [`CacheKey`], and runs the page again: calls already
//! answered are served from those results and the run gets further, until a
//! run defers nothing.
//!
//! Results are matched by the engine's cache key (model, prompt version,
//! request bytes), never by the order a provider returns them in.

use std::future::Future;
use std::sync::Arc;

use async_trait::async_trait;

use crate::routing::RouteStep;
use crate::scheduler::CacheKey;
use crate::types::{ModelRequest, ModelResult};

/// Where deferred calls go and batch results come from.
#[async_trait]
pub trait BatchCalls: Send + Sync {
    /// The result of this request from an earlier batch, if one arrived.
    async fn result(&self, key: &CacheKey) -> Option<ModelResult>;
    /// Records a request for the next batch (the step it runs on, and the
    /// request as the engine prepared it).
    fn defer(&self, step: &RouteStep, key: &CacheKey, request: &ModelRequest);
}

tokio::task_local! {
    static CALLS: Arc<dyn BatchCalls>;
}

/// Runs `future` with every model call deferred to `calls`.
pub async fn deferred<F: Future>(calls: Arc<dyn BatchCalls>, future: F) -> F::Output {
    CALLS.scope(calls, future).await
}

/// The batch calls of the running task, if it runs inside [`deferred`].
pub fn current() -> Option<Arc<dyn BatchCalls>> {
    CALLS.try_with(Clone::clone).ok()
}
