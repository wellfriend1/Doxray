//! The lease loop and the three task kinds (architecture §15.1–15.4, plan §10).
//!
//! ```text
//! POST /jobs ─► intake task ─► [intake] download, open password, ocr-intake, render PDF pages one by one,
//!                               store each PageUnit (checkpoint `intake`), lifecycle::admit_pages (reserve)
//!                                   │ one `page` task per page (created by admit_pages)
//!                                   ▼
//!                              [page]  load the unit, reuse the `page` checkpoint or run the PageEngine,
//!                                      store the Page, lifecycle::page_done / page_failed, queue finalize
//!                                   │ when every page is settled (queue::enqueue_finalize)
//!                                   ▼
//!                              [finalize] assemble the document in page order, PageEngine::finish_document,
//!                                         ocr-render, store outputs + document, lifecycle::finish
//! ```
//!
//! **Per-page tasks, not in-process pages.** wf-ocr's `admit_pages` already
//! creates one `OcrPageTask` per page, and the plan prefers it: a crash loses
//! one page's work, not the job's; pages of one job spread over every worker;
//! and each page's stage outputs are checkpointed, so a re-leased page reuses
//! what the dead worker finished (the stored page result, cached model
//! responses) and is settled exactly once by the ledger.
//!
//! **Never charged for failure.** A page is committed only by
//! `lifecycle::page_done(Succeeded)`; a blank page is released; a failed page
//! (`page_failed`) is released. A provider outage is not a page failure: the
//! task is retried later with backoff and the worker stops leasing for a
//! while; only when the task runs out of attempts is the page failed (and
//! released). The stuck-job sweeper fails a job that makes no progress for 30
//! minutes, releasing everything still held.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::NaiveDateTime;
use ocr_core::{OcrDocument, OcrErrorCode, Page, PageImage, PageKind, PageUnit, Usage};
use ocr_intake::{FileKind, IntakeOptions};
use ocr_models::BatchPoll;
use ocr_models::call_log::{self, CallLog};
use ocr_models::scheduler::CostGuard;
use ocr_store::{CacheScope, CheckpointStore, JobScope, PageCheckpoints, StageKey};
use serde_json::Value;
use sqlx::PgPool;
use tokio::sync::watch;
use tokio::task::JoinSet;
use wf_foundation::AppState;
use wf_foundation::storage::{PutObject, SharedStorage};
use wf_ocr::OcrConfig;
use wf_ocr::lifecycle::{self, Admitted, JobRow, JobStatus, PageEnd, PageResult};
use wf_ocr::queue::{self, LeasedTask};
use wf_ocr::webhooks::Sender;

use crate::backoff::{Backoff, retry_delay};
use crate::engine::{JobOptions, Mode, PageEngine, PageFailure, RunContext, StageCheckpoints};
use crate::output;
use crate::service::batch::{BatchState, Collector, HeldStages};
use crate::service::config::Settings;
use crate::service::models::NoModel;
use crate::service::sweep;

/// `maxAttempts` of every task wf-ocr creates.
pub const MAX_ATTEMPTS: i64 = 5;
/// Bumped when a stored page result would differ for the same unit.
pub const PAGE_VERSION: &str = "page-v2";
const INTAKE_VERSION: &str = "intake-v1";

/// How one task ended, for logs and tests.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TaskOutcome {
    /// Done; the task is completed (or was already closed by the job).
    Completed,
    /// Will run again after a delay.
    Retrying { code: String },
    /// Out of attempts: the page or job was settled as failed.
    Exhausted { code: String },
    /// Another worker owns the task now (lease lost) or the job was closed.
    Abandoned,
    /// Waiting for a provider batch; queued again for the next poll without
    /// spending an attempt (`wf_ocr::batch::wait`).
    Waiting,
}

/// A retryable failure of a task, or (with `wait`) a task handing itself
/// back to wait for its provider batch.
#[derive(Debug)]
struct Retry {
    code: &'static str,
    delay: Option<Duration>,
    detail: String,
    /// The payload to keep while waiting (the batch handles); boxed to keep
    /// every task result small.
    wait: Option<Box<Value>>,
}

impl Retry {
    fn new(code: &'static str, detail: impl std::fmt::Display) -> Self {
        Retry {
            code,
            delay: None,
            detail: detail.to_string(),
            wait: None,
        }
    }

    fn waiting(payload: Value, delay: Duration) -> Self {
        Retry {
            code: "batch_pending",
            delay: Some(delay),
            detail: String::new(),
            wait: Some(Box::new(payload)),
        }
    }
}

type TaskResult = Result<(), Retry>;

/// What one `tick` did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TickReport {
    pub leased: usize,
    pub outcomes: Vec<(String, TaskOutcome)>,
}

pub struct Worker {
    pub state: AppState,
    pub ocr: OcrConfig,
    pub settings: Settings,
    pub engine: Arc<dyn PageEngine>,
    pub checkpoints: Arc<dyn CheckpointStore>,
    pub sender: Arc<dyn Sender>,
    pause_until: Mutex<Option<Instant>>,
    held: Mutex<HashMap<String, LeasedTask>>,
    clock: Clock,
    /// The AI model registry this worker read last (QF-6400).
    pub(crate) models: super::models::ModelState,
}

/// The worker's own clock: the records its calls stamp (`updatedAt`, a
/// job's start) and how often intake stamps progress (tests drive a fake
/// one, or one hours off). No queue decision reads it: leases, due times,
/// retry delays, the pages-per-minute window, the free tier's day, progress
/// stamps, a reservation's expiry and the sweepers run on the database's
/// clock (`wf_ocr::queue::DB_NOW`).
pub type Clock = Arc<dyn Fn() -> NaiveDateTime + Send + Sync>;

fn intake_key(job_id: &str, page_no: u32) -> StageKey {
    StageKey::hashed(
        page_no,
        "intake",
        &[
            INTAKE_VERSION.as_bytes(),
            job_id.as_bytes(),
            &page_no.to_be_bytes(),
        ],
    )
}

/// Where a settled page's result came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PageSource {
    /// Read now by the engine.
    Read,
    /// This task's own stored result (a re-leased task).
    Stored,
    /// The same person's earlier page (dedupe): free, released `duplicate`.
    Duplicate { stored: bool },
}

fn kind_name(kind: PageKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn now() -> NaiveDateTime {
    wf_foundation::time::now()
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The service's [`StageCheckpoints`] over the checkpoint store.
struct StoreStages(PageCheckpoints);

/// The pipeline's checkpoint of the whole page result: the same bytes the
/// worker stores under its own `page` key as soon as the run returns, so the
/// worker keeps it once (a crash in between re-runs the page from its stage
/// checkpoints and cached model responses, at no model cost).
const PIPELINE_PAGE_STAGE: &str = "pipeline_page";

impl StageCheckpoints for StoreStages {
    fn get(&self, stage: &str, input_hash: &str) -> Option<Vec<u8>> {
        if stage == PIPELINE_PAGE_STAGE {
            return None;
        }
        self.0.get_blocking(stage, input_hash)
    }
    fn put(&self, stage: &str, input_hash: &str, value: Vec<u8>) {
        if stage == PIPELINE_PAGE_STAGE {
            return;
        }
        self.0.put_blocking(stage, input_hash, value)
    }
    fn remove_stage(&self, stage: &str) {
        self.0.remove_stage_blocking(stage)
    }
}

impl Worker {
    pub fn new(
        state: AppState,
        ocr: OcrConfig,
        settings: Settings,
        engine: Arc<dyn PageEngine>,
        checkpoints: Arc<dyn CheckpointStore>,
        sender: Arc<dyn Sender>,
    ) -> Self {
        Worker {
            state,
            ocr,
            settings,
            engine,
            checkpoints,
            sender,
            pause_until: Mutex::new(None),
            held: Mutex::new(HashMap::new()),
            clock: Arc::new(now),
            models: super::models::ModelState::default(),
        }
    }

    /// The worker's clock ([`Clock`]): intake's start, how often intake
    /// stamps progress, and the records its queue calls stamp.
    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    pub(crate) fn clock(&self) -> NaiveDateTime {
        (self.clock)()
    }

    pub(crate) fn pool(&self) -> &PgPool {
        &self.state.pool
    }

    fn storage(&self) -> Result<&SharedStorage, Retry> {
        self.state
            .storage()
            .map_err(|e| Retry::new("storage_unavailable", e))
    }

    /// Whether leasing is paused after a provider outage.
    pub fn paused(&self) -> bool {
        self.pause_until
            .lock()
            .unwrap()
            .is_some_and(|until| Instant::now() < until)
    }

    fn pause(&self, wait: Duration) {
        let until = Instant::now() + wait;
        let mut slot = self.pause_until.lock().unwrap();
        if slot.is_none_or(|current| current < until) {
            tracing::warn!(target: "ocr_worker", pause_seconds = wait.as_secs(), "provider unavailable; leasing paused");
            *slot = Some(until);
        }
    }

    /// Clears an outage pause (operators and tests).
    pub fn resume(&self) {
        *self.pause_until.lock().unwrap() = None;
    }

    /// Leases up to `limit` tasks at `at` (none while OCR is off or paused);
    /// with `job`, only that job's tasks (`queue::lease_job`).
    pub async fn lease(
        &self,
        job: Option<&str>,
        limit: usize,
        at: NaiveDateTime,
    ) -> Vec<LeasedTask> {
        if !self.ocr.enabled || limit == 0 || self.paused() {
            return Vec::new();
        }
        let (worker, lease) = (&self.settings.worker_id, self.settings.lease);
        let leased = match job {
            None => queue::lease(self.pool(), &self.ocr, worker, limit as i64, lease, at).await,
            Some(job) => {
                queue::lease_job(self.pool(), &self.ocr, worker, job, limit as i64, lease, at).await
            }
        };
        match leased {
            Ok(tasks) => tasks,
            Err(error) => {
                tracing::error!(target: "ocr_worker", error = %error.detail.as_deref().unwrap_or("lease"), "lease failed");
                Vec::new()
            }
        }
    }

    /// One pass: lease what fits at `at`, run it all, return what happened.
    /// The service loop is [`Worker::run`]; tests drive the worker with this.
    pub async fn tick(self: &Arc<Self>, at: NaiveDateTime) -> TickReport {
        self.tick_for(None, at).await
    }

    /// [`Worker::tick`] for one job's tasks only (inline `/detect` runs, tests).
    pub async fn tick_job(self: &Arc<Self>, job_id: &str, at: NaiveDateTime) -> TickReport {
        self.tick_for(Some(job_id), at).await
    }

    async fn tick_for(self: &Arc<Self>, job: Option<&str>, at: NaiveDateTime) -> TickReport {
        let tasks = self.lease(job, self.settings.concurrency, at).await;
        let mut report = TickReport {
            leased: tasks.len(),
            outcomes: Vec::new(),
        };
        let mut set = JoinSet::new();
        for task in tasks {
            let worker = Arc::clone(self);
            set.spawn(async move {
                let label = format!("{}:{}", task.stage, task.page_no);
                (label, worker.process(task).await)
            });
        }
        while let Some(done) = set.join_next().await {
            if let Ok(outcome) = done {
                report.outcomes.push(outcome);
            }
        }
        report.outcomes.sort();
        report
    }

    /// The service: lease into free slots, idle with backoff, run the
    /// sweepers on their interval, and on shutdown stop leasing, give
    /// running tasks `shutdown_grace`, then release what is still held.
    pub async fn run(self: Arc<Self>, mut shutdown: watch::Receiver<bool>) {
        let mut set: JoinSet<()> = JoinSet::new();
        let mut idle = Backoff::new(self.settings.idle_min, self.settings.idle_max);
        let mut next_sweep = Instant::now();
        let mut sweeping: Option<tokio::task::JoinHandle<()>> = None;
        let mut building: Option<tokio::task::JoinHandle<usize>> = None;
        // The engine status behind `/health`'s `degraded` flag: reported at
        // start, on every change and at least every STATUS_EVERY_SECONDS.
        let status_every =
            Duration::from_secs(wf_ocr::monitoring::STATUS_EVERY_SECONDS.unsigned_abs());
        let mut reported: Option<(Instant, bool)> = None;
        // The model routes from the `OcrModelRoute` table (§7.1), read again
        // every RELOAD_SECONDS.
        let routes_every = Duration::from_secs(wf_ocr::model_routes::RELOAD_SECONDS);
        let mut next_routes = Instant::now();
        let mut routes: Option<super::routes::RoutesRunning> = None;
        // QF-6400: the AI model registry is read with the routes (a change
        // re-applies a saved table, whose models may just have arrived);
        // a model waiting for its test call is looked for every few seconds.
        let probe_every = Duration::from_secs(5);
        let mut next_probe = Instant::now();
        tracing::info!(target: "ocr_worker", worker = %self.settings.worker_id, concurrency = self.settings.concurrency, "ocr worker started");
        loop {
            if *shutdown.borrow() {
                break;
            }
            while set.try_join_next().is_some() {}
            if self.ocr.enabled && Instant::now() >= next_routes {
                if self.reload_models(false).await {
                    routes = None;
                }
                if let Some(running) = self.reload_routes(routes.as_ref()).await {
                    routes = Some(running);
                }
                next_routes = Instant::now() + routes_every;
            }
            if self.ocr.enabled && Instant::now() >= next_probe {
                if self.probe_models().await {
                    routes = None;
                    next_routes = Instant::now();
                }
                next_probe = Instant::now() + probe_every;
            }
            let degraded = self.engine.open_circuits() > 0 || self.paused();
            if self.ocr.enabled
                && reported.is_none_or(|(at, was)| was != degraded || at.elapsed() >= status_every)
            {
                self.report_status().await;
                reported = Some((Instant::now(), degraded));
            }
            if Instant::now() >= next_sweep && sweeping.as_ref().is_none_or(|h| h.is_finished()) {
                let worker = Arc::clone(&self);
                sweeping = Some(tokio::spawn(async move {
                    sweep::sweep_once(&worker.state, &worker.ocr, worker.sender.as_ref()).await;
                }));
                next_sweep = Instant::now() + self.settings.sweep_every;
            }
            // Templates waiting for their schema (one model call each), beside
            // the page tasks; a pass that built something runs again at once.
            let mut built = 0;
            if building.as_ref().is_none_or(|h| h.is_finished()) {
                if let Some(done) = building.take() {
                    built = done.await.unwrap_or(0);
                }
                let worker = Arc::clone(&self);
                building = Some(tokio::spawn(async move {
                    worker.build_templates(None, now()).await.len()
                }));
            }
            let free = self.settings.concurrency.saturating_sub(set.len());
            let tasks = self.lease(None, free, now()).await;
            let leased = tasks.len() + built;
            for task in tasks {
                let worker = Arc::clone(&self);
                set.spawn(async move {
                    worker.process(task).await;
                });
            }
            let wait = if leased > 0 {
                idle.reset();
                if set.len() < self.settings.concurrency {
                    continue;
                }
                self.settings.idle_max
            } else {
                idle.idle()
            };
            tokio::select! {
                _ = shutdown.changed() => {}
                _ = set.join_next(), if !set.is_empty() => {}
                _ = tokio::time::sleep(wait) => {}
            }
        }
        tracing::info!(target: "ocr_worker", running = set.len(), "shutting down: no new leases");
        let deadline = tokio::time::sleep(self.settings.shutdown_grace);
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                next = set.join_next() => if next.is_none() { break },
                _ = &mut deadline => {
                    set.abort_all();
                    while set.join_next().await.is_some() {}
                    break;
                }
            }
        }
        let released = self.release_held().await;
        if let Some(handle) = sweeping {
            let _ = handle.await;
        }
        if let Some(handle) = building {
            let _ = handle.await;
        }
        tracing::info!(target: "ocr_worker", released, "ocr worker stopped");
    }

    /// Hands every task still held back to the queue at once (instead of
    /// waiting out its lease), giving back the attempt its lease took
    /// (`queue::hand_back`): a shutdown is not the task's failure, so rolling
    /// restarts never exhaust a page. A crash, which never gets here, still
    /// spends the attempt when its lease runs out.
    pub async fn release_held(&self) -> usize {
        let held: Vec<LeasedTask> = self
            .held
            .lock()
            .unwrap()
            .drain()
            .map(|(_, task)| task)
            .collect();
        let mut released = 0;
        for task in &held {
            if matches!(
                queue::hand_back(
                    self.pool(),
                    &task.id,
                    &self.settings.worker_id,
                    self.clock()
                )
                .await,
                Ok(true)
            ) {
                released += 1;
            }
        }
        released
    }

    /// Runs one leased task with a heartbeat, then completes, retries or
    /// settles it.
    pub async fn process(self: &Arc<Self>, task: LeasedTask) -> TaskOutcome {
        self.held
            .lock()
            .unwrap()
            .insert(task.id.clone(), task.clone());
        let (lost_tx, mut lost_rx) = watch::channel(false);
        // Aborted when this future ends or is dropped (shutdown abort), so a
        // task this worker no longer runs is never kept alive.
        let heartbeat = AbortOnDrop({
            let worker = Arc::clone(self);
            let id = task.id.clone();
            tokio::spawn(async move {
                let every = (worker.settings.lease / 3).max(Duration::from_secs(1));
                loop {
                    tokio::time::sleep(every).await;
                    match queue::heartbeat(
                        worker.pool(),
                        &id,
                        &worker.settings.worker_id,
                        worker.settings.lease,
                        worker.clock(),
                    )
                    .await
                    {
                        Ok(true) => {}
                        Ok(false) => {
                            let _ = lost_tx.send(true);
                            return;
                        }
                        Err(_) => {}
                    }
                }
            })
        });
        let started = Instant::now();
        let work = async {
            match task.stage.as_str() {
                "intake" => self.intake(&task).await,
                "page" => self.page(&task).await,
                "finalize" => self.finalize(&task).await,
                _ => Ok(()),
            }
        };
        let result = tokio::select! {
            result = work => Some(result),
            _ = lost_rx.wait_for(|lost| *lost) => None,
        };
        drop(heartbeat);
        let outcome = match result {
            None => TaskOutcome::Abandoned,
            Some(Ok(())) => {
                match queue::complete(
                    self.pool(),
                    &task.id,
                    &self.settings.worker_id,
                    self.clock(),
                )
                .await
                {
                    Ok(true) => TaskOutcome::Completed,
                    _ => TaskOutcome::Abandoned,
                }
            }
            Some(Err(retry)) => self.retry_or_settle(&task, retry).await,
        };
        self.held.lock().unwrap().remove(&task.id);
        tracing::info!(
            target: "ocr_worker",
            stage = %task.stage,
            job = %task.job_id,
            page = task.page_no,
            attempt = task.attempts,
            ms = started.elapsed().as_millis() as u64,
            outcome = ?outcome,
            "task"
        );
        outcome
    }

    async fn retry_or_settle(&self, task: &LeasedTask, retry: Retry) -> TaskOutcome {
        if let Some(payload) = retry.wait.as_deref() {
            let delay = retry.delay.unwrap_or(self.settings.batch_poll);
            return match wf_ocr::batch::wait(
                self.pool(),
                &task.id,
                &self.settings.worker_id,
                payload,
                delay,
                self.clock(),
            )
            .await
            {
                Ok(true) => TaskOutcome::Waiting,
                _ => TaskOutcome::Abandoned,
            };
        }
        let delay = retry.delay.unwrap_or_else(|| {
            retry_delay(
                Duration::from_secs(5),
                task.attempts,
                self.settings.outage_retry_cap,
                None,
            )
        });
        tracing::warn!(target: "ocr_worker", stage = %task.stage, job = %task.job_id, page = task.page_no, code = retry.code,
            detail = %retry.detail, delay_seconds = delay.as_secs(), "task will retry");
        match queue::retry(
            self.pool(),
            &task.id,
            &self.settings.worker_id,
            retry.code,
            delay,
            self.clock(),
        )
        .await
        {
            Ok(true) => TaskOutcome::Retrying {
                code: retry.code.to_owned(),
            },
            Ok(false) if task.attempts >= MAX_ATTEMPTS => {
                // Out of attempts: the page fails and is released (never
                // charged); an intake or finalize failure fails the job, and
                // failing it refunds every page already charged
                // (`lifecycle::fail`).
                let code = if retry.code == "engine_unavailable" {
                    OcrErrorCode::EngineUnavailable
                } else {
                    OcrErrorCode::EngineTimeout
                };
                let settled = if task.stage == "page" {
                    let r = lifecycle::page_failed(
                        self.pool(),
                        &task.job_id,
                        task.page_no,
                        code,
                        now(),
                    )
                    .await
                    .map(|_| ());
                    let _ =
                        queue::enqueue_finalize(self.pool(), Some(&task.job_id), now(), 1).await;
                    r
                } else {
                    lifecycle::fail(self.pool(), &task.job_id, code.as_str(), now())
                        .await
                        .map(|_| ())
                };
                if let Err(error) = settled {
                    tracing::error!(target: "ocr_worker", job = %task.job_id, %error, "could not settle an exhausted task");
                }
                TaskOutcome::Exhausted {
                    code: code.as_str().to_owned(),
                }
            }
            _ => TaskOutcome::Abandoned,
        }
    }

    async fn open_job(&self, task: &LeasedTask) -> Result<Option<JobRow>, Retry> {
        let job = lifecycle::load_job(self.pool(), &task.user_id, &task.job_id)
            .await
            .map_err(|e| Retry::new("internal_error", e))?;
        Ok(job.filter(|job| !job.status.terminal()))
    }

    // -----------------------------------------------------------------------
    // intake

    async fn intake(&self, task: &LeasedTask) -> TaskResult {
        let Some(job) = self.open_job(task).await? else {
            return Ok(());
        };
        if job.page_count.is_some() {
            return Ok(()); // admitted before a crash; the page tasks exist
        }
        let started = Instant::now();
        lifecycle::start(self.pool(), &job.id, self.clock())
            .await
            .map_err(|e| Retry::new("internal_error", e))?;
        let mut progress = Progress::new(self, &job.id);
        let Some(input_key) = job.input_key.clone() else {
            fail_job(self.pool(), &job.id, OcrErrorCode::FileCorrupt).await?;
            return Ok(());
        };
        let bytes = self
            .storage()?
            .get_object(&input_key)
            .await
            .map_err(|e| Retry::new("storage_unavailable", e))?
            .body;
        progress.stamp().await;
        let password = queue::intake_password(&self.ocr, task)
            .await
            .map_err(|e| Retry::new("internal_error", e.detail.unwrap_or_default()))?;
        let options = JobOptions::from_json(&job.options);
        let max_pages = task
            .payload
            .get("maxPages")
            .and_then(Value::as_i64)
            .unwrap_or(i64::from(self.ocr.limits.max_job_pages));
        let name = job.input_name.clone().unwrap_or_else(|| "upload".into());
        let is_pdf = ocr_intake::sniff(&bytes) == Some(FileKind::Pdf);
        // QF-9551: the file cap follows the cap the API admitted the upload
        // under; the 50 MiB default refused admitted 50-100 MiB files.
        let limits = ocr_intake::Limits::for_job(self.ocr.limits.max_upload_bytes, max_pages);
        let intake_options = IntakeOptions {
            password: password.clone(),
            limits,
            render_pdf_pages: !is_pdf,
            ..Default::default()
        };
        // QF-4700 (WF-17/18/19): intake runs in an isolated stage child
        // (crate::sandbox) with memory, CPU and wall-clock limits. A file
        // that crashes it or overruns it fails this job, never the worker.
        let intake = match crate::sandbox::intake(name.clone(), bytes.to_vec(), &intake_options)
            .await
        {
            Ok(intake) => intake,
            Err(error) if error.code == OcrErrorCode::InternalError => {
                return Err(Retry::new("internal_error", error));
            }
            Err(error) => {
                tracing::warn!(target: "ocr_worker", stage = "intake", job = %job.id, code = error.code.as_str(), "intake stage failed on this file");
                fail_job(self.pool(), &job.id, error.code).await?;
                return Ok(());
            }
        };
        progress.stamp().await;
        let mut units = match intake {
            Ok(units) => units,
            Err(error) => {
                tracing::info!(target: "ocr_worker", stage = "intake", job = %job.id, code = error.code.as_str(), "intake refused the file");
                fail_job(self.pool(), &job.id, error.code).await?;
                return Ok(());
            }
        };
        if let Some(ranges) = options
            .pages
            .as_deref()
            .and_then(wf_ocr::options::parse_pages)
        {
            units.retain(|u| {
                ranges
                    .iter()
                    .any(|r| u.page_no >= r.start && r.end.is_none_or(|end| u.page_no <= end))
            });
            for (index, unit) in units.iter_mut().enumerate() {
                unit.page_no = index as u32 + 1;
            }
        }
        let count = units.len() as i64;
        // QF-4705 (WF-87): a job that cannot be admitted (too many pages for a
        // free run, no balance, a guest's long file) is refused here, before
        // any page is rendered or stored.
        if count > 0 && count <= max_pages {
            let at = wf_ocr::queue::db_now(self.pool())
                .await
                .map_err(|e| Retry::new("internal_error", e.detail.unwrap_or(e.message)))?;
            let check = lifecycle::precheck_pages(self.pool(), &job.id, count, max_pages, at)
                .await
                .map_err(|e| Retry::new("internal_error", e))?;
            if let Admitted::Refused(code) = check {
                tracing::info!(target: "ocr_worker", stage = "intake", job = %job.id, pages = count, code = %code, "refused before rendering");
                return Ok(());
            }
        }
        if count > 0 && count <= max_pages {
            self.store_units(
                &job,
                units,
                if is_pdf {
                    Some((bytes, password))
                } else {
                    None
                },
                &mut progress,
            )
            .await?;
        }
        // The reservation's expiry is the database's clock plus its lifetime:
        // the stuck-job and stuck-reservation sweepers compare it with that
        // clock, so a worker whose clock runs behind must not admit a job
        // whose reservation already looks hours older than it is.
        let at = wf_ocr::queue::db_now(self.pool())
            .await
            .map_err(|e| Retry::new("internal_error", e.detail.unwrap_or(e.message)))?;
        // A batch job's pages wait on the provider: its reservation lives 30 h.
        let ttl = if options.batch {
            chrono::Duration::hours(wf_ocr::batch::RESERVATION_HOURS)
        } else {
            chrono::Duration::from_std(self.ocr.limits.reservation_ttl)
                .unwrap_or(chrono::Duration::hours(6))
        };
        let admitted = lifecycle::admit_pages(self.pool(), &job.id, count, max_pages, at + ttl, at)
            .await
            .map_err(|e| Retry::new("internal_error", e))?;
        tracing::info!(target: "ocr_worker", stage = "intake", job = %job.id, pages = count,
            admitted = matches!(admitted, Admitted::Ready { .. }), ms = started.elapsed().as_millis() as u64, "intake");
        Ok(())
    }

    /// Stores every unit as its `intake` checkpoint, skipping pages already
    /// stored by an earlier attempt. PDF pages are rendered here one at a
    /// time (the reference image), so memory holds one page, not the file.
    async fn store_units(
        &self,
        job: &JobRow,
        units: Vec<PageUnit>,
        pdf: Option<(bytes::Bytes, Option<String>)>,
        progress: &mut Progress<'_>,
    ) -> TaskResult {
        let scope = JobScope::new(&job.user_id, &job.id);
        let mut pending = Vec::new();
        for unit in units {
            let key = intake_key(&job.id, unit.page_no);
            if !self
                .checkpoints
                .contains(&scope, &key)
                .await
                .map_err(|e| Retry::new("storage_unavailable", e))?
            {
                pending.push(unit);
            }
        }
        if pending.is_empty() {
            return Ok(());
        }
        let Some((bytes, password)) = pdf else {
            for unit in pending {
                self.put_unit(&scope, unit).await?;
                progress.stamp().await;
            }
            return Ok(());
        };
        let wanted: Vec<u32> = pending.iter().map(|u| u.source.page_in_file).collect();
        // QF-4700 (WF-17/19/100): pages render in isolated stage children
        // with a per-page deadline; dropping `rx` (lost lease) kills them.
        let (mut rx, render) = crate::sandbox::render_pages(bytes.to_vec(), password, wanted);
        let mut by_page: BTreeMap<u32, PageUnit> = pending
            .into_iter()
            .map(|u| (u.source.page_in_file, u))
            .collect();
        while let Some((page_in_file, image)) = rx.recv().await {
            let Some(mut unit) = by_page.remove(&page_in_file) else {
                continue;
            };
            if image.is_none() {
                tracing::warn!(target: "ocr_worker", stage = "intake", job = %job.id, page = unit.page_no, "page did not render; text layer only");
            }
            unit.image_sha256 = image.as_ref().map(|i| ocr_core::sha256_hex(&i.bytes));
            unit.image = image;
            self.put_unit(&scope, unit).await?;
            progress.stamp().await;
        }
        let _ = render.await;
        if !by_page.is_empty() {
            return Err(Retry::new(
                "internal_error",
                format!("{} pages were not rendered", by_page.len()),
            ));
        }
        Ok(())
    }

    /// Stores a page as intake read it: the unit's JSON head with the
    /// reference image as its own bytes after it, one object
    /// (`wf_ocr::store::encode_intake_unit`), never base64.
    async fn put_unit(&self, scope: &JobScope, unit: PageUnit) -> TaskResult {
        let key = &intake_key(&scope.job_id, unit.page_no);
        let bytes =
            wf_ocr::store::encode_intake_unit(unit).map_err(|e| Retry::new("internal_error", e))?;
        self.checkpoints
            .put(scope, key, bytes, wf_ocr::store::INTAKE_UNIT_MEDIA_TYPE)
            .await
            .map_err(|e| Retry::new("storage_unavailable", e))?;
        Ok(())
    }

    async fn load_unit(&self, scope: &JobScope, page_no: u32) -> Result<Option<PageUnit>, Retry> {
        Ok(self
            .load_stored_unit(scope, page_no)
            .await?
            .map(|(unit, _)| unit))
    }

    /// The page's unit and the checkpoint bytes it was read from, in either
    /// layout (`wf_ocr::store::decode_intake_unit`: checkpoints of the
    /// earlier JSON layout stay readable for their 24 hours).
    async fn load_stored_unit(
        &self,
        scope: &JobScope,
        page_no: u32,
    ) -> Result<Option<(PageUnit, Vec<u8>)>, Retry> {
        let bytes = self
            .checkpoints
            .get(scope, &intake_key(&scope.job_id, page_no))
            .await
            .map_err(|e| Retry::new("storage_unavailable", e))?;
        Ok(bytes.and_then(|b| wf_ocr::store::decode_intake_unit(&b).map(|unit| (unit, b))))
    }

    // -----------------------------------------------------------------------
    // page

    async fn page(&self, task: &LeasedTask) -> TaskResult {
        let Some(job) = self.open_job(task).await? else {
            return Ok(());
        };
        let page_no = u32::try_from(task.page_no).unwrap_or(0);
        let scope = JobScope::new(&job.user_id, &job.id);
        let started = Instant::now();
        let Some((unit, unit_bytes)) = self.load_stored_unit(&scope, page_no).await? else {
            return Err(Retry::new(
                "internal_error",
                "the page's intake checkpoint is missing",
            ));
        };
        let options = JobOptions::from_json(&job.options);
        // The page's key covers the unit as stored (the bytes just read, not
        // the unit encoded again): an earlier JSON checkpoint is exactly the
        // unit's JSON, so its pages keep their keys.
        let key = StageKey::hashed(
            page_no,
            "page",
            &[
                PAGE_VERSION.as_bytes(),
                &unit_bytes,
                &options.page_fingerprint(),
            ],
        );
        // A page reused from the person's earlier upload is stored under its
        // own key, so a re-leased task settles it as a duplicate again.
        let duplicate_key = StageKey::hashed(
            page_no,
            "page",
            &[
                PAGE_VERSION.as_bytes(),
                &unit_bytes,
                &options.page_fingerprint(),
                b"duplicate",
            ],
        );
        let dedupe = wf_ocr::dedupe::page_hash(
            PAGE_VERSION,
            unit.image_sha256.as_deref(),
            unit.text_sha256.as_deref(),
            &options.page_fingerprint(),
        );
        let stored_page =
            |bytes: Option<Vec<u8>>| bytes.and_then(|b| serde_json::from_slice::<Page>(&b).ok());
        let stored = self
            .checkpoints
            .get(&scope, &key)
            .await
            .map_err(|e| Retry::new("storage_unavailable", e))?;
        let mut source = PageSource::Read;
        let (page, cost, calls) = match stored_page(stored) {
            Some(page) => {
                source = PageSource::Stored;
                (page, 0, 0)
            }
            None => {
                let stored_duplicate = self
                    .checkpoints
                    .get(&scope, &duplicate_key)
                    .await
                    .map_err(|e| Retry::new("storage_unavailable", e))?;
                match stored_page(stored_duplicate) {
                    Some(page) => {
                        source = PageSource::Duplicate { stored: true };
                        (page, 0, 0)
                    }
                    None => match self
                        .reusable_page(&job, task.page_no, dedupe.as_deref())
                        .await
                    {
                        Some(page) => {
                            source = PageSource::Duplicate { stored: false };
                            (page, 0, 0)
                        }
                        None => match self
                            .read_page(task, &job, &unit, &options, &scope, page_no)
                            .await?
                        {
                            Ok(run) => (run.page, run.cost_micro_usd, run.model_calls),
                            Err(PageFailure::Unavailable {
                                retry_after,
                                detail,
                            }) => {
                                let delay = retry_delay(
                                    self.settings.outage_retry,
                                    task.attempts,
                                    self.settings.outage_retry_cap,
                                    retry_after,
                                );
                                self.pause(
                                    retry_after
                                        .unwrap_or(self.settings.outage_retry)
                                        .min(self.settings.outage_retry_cap),
                                );
                                return Err(Retry {
                                    code: "engine_unavailable",
                                    delay: Some(delay),
                                    detail,
                                    wait: None,
                                });
                            }
                            Err(PageFailure::Final { code, .. }) => {
                                lifecycle::page_failed(
                                    self.pool(),
                                    &job.id,
                                    task.page_no,
                                    code,
                                    now(),
                                )
                                .await
                                .map_err(|e| Retry::new("internal_error", e))?;
                                tracing::info!(target: "ocr_worker", stage = "page", job = %job.id, page = page_no, outcome = "failed", code = code.as_str(),
                                    ms = started.elapsed().as_millis() as u64, "page");
                                self.queue_finalize(&job.id).await;
                                return Ok(());
                            }
                        },
                    },
                }
            }
        };
        let page_bytes = serde_json::to_vec(&page).map_err(|e| Retry::new("internal_error", e))?;
        let own_key = if matches!(source, PageSource::Duplicate { .. }) {
            &duplicate_key
        } else {
            &key
        };
        let checkpoint = if matches!(
            source,
            PageSource::Stored | PageSource::Duplicate { stored: true }
        ) {
            ocr_store::StoredCheckpoint {
                output_key: wf_ocr::store::stage_key(
                    &scope.user_id,
                    &scope.job_id,
                    page_no,
                    "page",
                    &own_key.input_hash,
                )
                .map_err(|e| Retry::new("internal_error", e.message))?,
                output_sha256: ocr_core::sha256_hex(&page_bytes),
            }
        } else {
            // A reused page is copied under this job's own prefix, so it lives
            // and dies with this job, whatever happens to the earlier one.
            self.checkpoints
                .put(&scope, own_key, page_bytes, "application/json")
                .await
                .map_err(|e| Retry::new("storage_unavailable", e))?
        };
        if source == PageSource::Read {
            self.record_spend(&job, task.free, 1, cost).await;
        }
        let end = if page.kind == PageKind::Blank {
            PageEnd::Blank
        } else if matches!(source, PageSource::Duplicate { .. }) {
            PageEnd::Duplicate
        } else {
            PageEnd::Succeeded
        };
        let result = PageResult {
            kind: Some(kind_name(page.kind)),
            result_key: Some(checkpoint.output_key),
            checkpoint_hash: Some(own_key.input_hash.clone()),
            image_sha256: unit.image_sha256.clone(),
        };
        let settled = lifecycle::page_done(self.pool(), &job.id, task.page_no, end, &result, now())
            .await
            .map_err(|e| Retry::new("internal_error", e))?;
        if let Some(hash) = &dedupe
            && end != PageEnd::Blank
            && let Err(error) =
                wf_ocr::dedupe::record(self.pool(), &job.id, task.page_no, hash).await
        {
            tracing::warn!(target: "ocr_worker", job = %job.id, page = page_no, %error, "dedupe hash not recorded");
        }
        tracing::info!(target: "ocr_worker", stage = "page", job = %job.id, page = page_no, outcome = ?end, kind = %kind_name(page.kind),
            source = ?source, settled = ?settled, model_calls = calls, cost_micro_usd = cost, ms = started.elapsed().as_millis() as u64, "page");
        self.queue_finalize(&job.id).await;
        Ok(())
    }

    /// Adds AI cost to the person's UTC day (`wf_ocr::spend`, architecture
    /// §16): the free tier's daily cost cap and the spend alert read it.
    /// `free` is the lane the task was leased in. A failure is logged only.
    async fn record_spend(&self, job: &JobRow, free: bool, pages: i64, cost_micro_usd: u64) {
        if let Err(error) = wf_ocr::spend::record(
            self.pool(),
            &job.user_id,
            &job.mode,
            free,
            pages,
            cost_micro_usd,
            now(),
        )
        .await
        {
            tracing::warn!(target: "ocr_worker", job = %job.id, error = %error.detail.as_deref().unwrap_or(&error.message), "spend not recorded");
        }
    }

    /// The same person's page with the same content and options, read within
    /// 24 hours (architecture §5.2): its stored result, or `None`.
    async fn reusable_page(&self, job: &JobRow, page_no: i64, hash: Option<&str>) -> Option<Page> {
        let hash = hash?;
        let found = wf_ocr::dedupe::find(self.pool(), &job.user_id, hash, &job.id, page_no)
            .await
            .ok()
            .flatten()?;
        // Defence in depth: only ever under this person's own prefix.
        if !found
            .result_key
            .starts_with(&format!("ocr/{}/", job.user_id))
        {
            return None;
        }
        let object = self
            .storage()
            .ok()?
            .get_object(&found.result_key)
            .await
            .ok()?;
        serde_json::from_slice::<Page>(&object.body).ok()
    }

    /// Reads a page through the engine: live, or on the batch path for a job
    /// submitted with `batch` (`crate::service::batch`), where a run that
    /// defers calls submits them and hands the task back to wait.
    async fn read_page(
        &self,
        task: &LeasedTask,
        job: &JobRow,
        unit: &PageUnit,
        options: &JobOptions,
        scope: &JobScope,
        page_no: u32,
    ) -> Result<Result<crate::engine::PageRun, PageFailure>, Retry> {
        // QF-6400: the model the job was admitted on; one this worker cannot
        // run yet (or OCR off for a job without one) waits like an outage.
        let model = match self.job_model(job.ai_model.as_deref()).await {
            Ok(model) => model,
            // QF-9310: a model that is gone from the registry (or failed its test call) never
            // comes back by waiting: the page fails now, released and never charged.
            Err(NoModel::Gone(detail)) => {
                tracing::warn!(target: "ocr_worker", job = %job.id, page = page_no, detail = %detail, "the job's AI model is gone; the page fails");
                return Ok(Err(PageFailure::Final {
                    code: OcrErrorCode::EngineUnavailable,
                    detail,
                }));
            }
            Err(NoModel::Wait(detail)) => {
                tracing::warn!(target: "ocr_worker", job = %job.id, page = page_no, detail = %detail, "the job's AI model is not available here; the page waits");
                return Ok(Err(PageFailure::Unavailable {
                    retry_after: None,
                    detail,
                }));
            }
        };
        let state = if options.batch && self.engine.batch_supported() {
            self.batch_ready(task, scope, page_no).await?
        } else {
            None
        };
        let stages: Arc<dyn StageCheckpoints> = Arc::new(StoreStages(PageCheckpoints::new(
            self.checkpoints.clone(),
            scope.clone(),
            page_no,
        )));
        let held = state
            .as_ref()
            .map(|_| Arc::new(HeldStages::new(stages.clone())));
        let cx = RunContext {
            job_id: job.id.clone(),
            user_id: Some(job.user_id.clone()),
            page_count: job.page_count.and_then(|n| u32::try_from(n).ok()),
            budget: Some(Arc::new(CostGuard::new(self.page_budget(model.as_ref())))),
            checkpoints: Some(match &held {
                Some(held) => held.clone() as Arc<dyn StageCheckpoints>,
                None => stages,
            }),
            max_concurrent_pages: 1,
            units: None,
            model,
        };
        // Every model call of the page is recorded (`OcrModelCall`), retries included.
        let log = CallLog::new();
        let run = call_log::logged(
            log.clone(),
            ocr_store::scoped(
                CacheScope {
                    job: scope.clone(),
                    page_no,
                },
                self.engine.run_page(unit, options, &cx),
            ),
        );
        let page = i32::try_from(page_no).ok();
        let Some(state) = state else {
            let outcome = run.await;
            self.record_calls(&job.user_id, Some(&job.id), page, &log, None)
                .await;
            return Ok(outcome);
        };
        let collector = Arc::new(Collector::new(
            self.checkpoints.clone(),
            scope.clone(),
            page_no,
        ));
        let outcome = ocr_models::deferral::deferred(collector.clone(), run).await;
        self.record_calls(&job.user_id, Some(&job.id), page, &log, None)
            .await;
        let deferred = collector.take();
        if deferred.is_empty() {
            if let Some(held) = held {
                held.flush();
            }
            return Ok(outcome);
        }
        Err(self.batch_submit(task, page_no, state, deferred).await)
    }

    /// The batch state to run with (`None`: run live), after collecting a
    /// submitted batch that has ended. A batch still in progress hands the
    /// task back to wait.
    async fn batch_ready(
        &self,
        task: &LeasedTask,
        scope: &JobScope,
        page_no: u32,
    ) -> Result<Option<BatchState>, Retry> {
        let mut state = BatchState::from_payload(&task.payload);
        if !state.batching() {
            return Ok(None);
        }
        if state.handles.is_empty() {
            return Ok(Some(state));
        }
        let mut results = BTreeMap::new();
        for handle in &state.handles {
            match self.engine.poll_batch(handle).await {
                Ok(BatchPoll::InProgress(_)) => {
                    return Err(Retry::waiting(
                        state.to_payload(&task.payload),
                        self.settings.batch_poll,
                    ));
                }
                Ok(BatchPoll::Ended(items)) => results.extend(items),
                Err(error) => {
                    return Err(Retry {
                        code: "engine_unavailable",
                        delay: Some(self.settings.batch_poll),
                        detail: error.to_string(),
                        wait: None,
                    });
                }
            }
        }
        let (stored, failed) = crate::service::batch::store_results(
            self.checkpoints.as_ref(),
            scope,
            page_no,
            &state.keys,
            results,
        )
        .await
        .map_err(|e| Retry::new("storage_unavailable", e))?;
        let _ = lifecycle::progress(self.pool(), &task.job_id).await;
        tracing::info!(target: "ocr_worker", stage = %task.stage, job = %task.job_id, page = page_no, round = state.round, stored, failed, "batch collected");
        state.handles.clear();
        state.keys.clear();
        Ok(Some(state))
    }

    /// Submits deferred calls (one provider batch per model) and hands the
    /// task back to wait for them. An engine without a batch path makes the
    /// task run live on its next lease.
    async fn batch_submit(
        &self,
        task: &LeasedTask,
        page_no: u32,
        mut state: BatchState,
        deferred: Vec<crate::service::batch::Deferred>,
    ) -> Retry {
        state.round += 1;
        let groups = crate::service::batch::group(deferred, page_no, &mut state);
        let mut submitted = 0;
        for (step, requests) in groups {
            submitted += requests.len();
            match self.engine.submit_batch(&step, requests).await {
                Ok(handle) => state.handles.push(handle),
                Err(error) if error.kind == ocr_models::ModelErrorKind::Unsupported => {
                    state = BatchState {
                        live: true,
                        ..BatchState::default()
                    };
                    return Retry::waiting(state.to_payload(&task.payload), Duration::ZERO);
                }
                Err(error) => {
                    return Retry {
                        code: "engine_unavailable",
                        delay: Some(self.settings.batch_poll),
                        detail: error.to_string(),
                        wait: None,
                    };
                }
            }
        }
        tracing::info!(target: "ocr_worker", stage = %task.stage, job = %task.job_id, page = page_no, round = state.round, requests = submitted, "batch submitted");
        Retry::waiting(state.to_payload(&task.payload), self.settings.batch_poll)
    }

    async fn queue_finalize(&self, job_id: &str) {
        if let Err(error) = queue::enqueue_finalize(self.pool(), Some(job_id), now(), 1).await {
            // The sweeper queues it on its next pass.
            tracing::warn!(target: "ocr_worker", job = %job_id, error = %error.detail.as_deref().unwrap_or("finalize"), "finalize not queued");
        }
    }

    // -----------------------------------------------------------------------
    // finalize

    async fn finalize(&self, task: &LeasedTask) -> TaskResult {
        if task.page_no > 0 {
            return self.rerender(task).await;
        }
        // An unfinished job, or one canceled with `POST /jobs/{id}/cancel`
        // whose done pages still need their result (`lifecycle::cancel`).
        let Some(job) = lifecycle::load_job(self.pool(), &task.user_id, &task.job_id)
            .await
            .map_err(|e| Retry::new("internal_error", e))?
            .filter(|job| {
                !job.status.terminal()
                    || (job.status == JobStatus::Canceled
                        && job.result_key.is_none()
                        && job.content_deleted_at.is_none())
            })
        else {
            return Ok(());
        };
        let canceled = job.status == JobStatus::Canceled;
        let started = Instant::now();
        let storage = self.storage()?.clone();
        let options = JobOptions::from_json(&job.options);
        let rows = ocr_store::page_rows(self.pool(), &job.id)
            .await
            .map_err(|e| Retry::new("internal_error", e))?;
        if rows
            .iter()
            .any(|r| matches!(r.status.as_str(), "pending" | "running"))
        {
            return Ok(()); // queued early; the last page queues it again
        }
        let mut document = OcrDocument {
            job_id: job.id.clone(),
            engine: options.mode.engine(),
            pages: Vec::new(),
            documents: Vec::new(),
            failed_pages: Vec::new(),
            usage: Usage {
                pages_charged: u32::try_from(job.pages_charged).unwrap_or(0),
                pages_free: u32::try_from(job.pages_free).unwrap_or(0),
            },
            shaping: None,
        };
        for row in &rows {
            match (row.status.as_str(), &row.result_key) {
                ("succeeded" | "blank" | "duplicate", Some(key)) => {
                    let object = storage
                        .get_object(key)
                        .await
                        .map_err(|e| Retry::new("storage_unavailable", e))?;
                    let mut page: Page = serde_json::from_slice(&object.body)
                        .map_err(|e| Retry::new("internal_error", e))?;
                    page.page_no = row.page_no;
                    page.charged = row.charged;
                    document.pages.push(page);
                }
                ("failed", _) => {
                    let code = row
                        .error_code
                        .clone()
                        .unwrap_or_else(|| OcrErrorCode::InternalError.as_str().to_owned());
                    let retryable = matches!(
                        code.as_str(),
                        "engine_unavailable" | "engine_timeout" | "internal_error"
                    );
                    document.failed_pages.push(ocr_core::FailedPage {
                        page_no: row.page_no,
                        code,
                        retryable,
                    });
                }
                _ => {}
            }
        }
        let scope = JobScope::new(&job.user_id, &job.id);
        // Extract repairs look at the page image around the fields they
        // re-check, so the read pages' units come along in Extract mode.
        let units = if options.mode == Mode::Extract {
            let mut units = Vec::new();
            for page in &document.pages {
                if let Some(unit) = self.load_unit(&scope, page.page_no).await? {
                    units.push(unit);
                }
            }
            Some(units.into())
        } else {
            None
        };
        // QF-6400: Extract's document step runs on the job's model (Read makes no call here).
        let model = if options.mode == Mode::Extract {
            self.job_model(job.ai_model.as_deref())
                .await
                .map_err(|no_model| Retry::new("engine_unavailable", no_model.into_detail()))?
        } else {
            None
        };
        let mut cx = RunContext {
            job_id: job.id.clone(),
            user_id: Some(job.user_id.clone()),
            page_count: Some(rows.len() as u32),
            budget: Some(Arc::new(CostGuard::new(
                self.page_budget(model.as_ref())
                    .saturating_mul(rows.len().max(1) as u64),
            ))),
            checkpoints: None,
            max_concurrent_pages: 1,
            units,
            model,
        };
        let has_result = !document.pages.is_empty();
        // Counted now: the document moves into the render.
        let (pages_read, pages_failed) = (document.pages.len(), document.failed_pages.len());
        let first_failure = document.failed_pages.first().map(|f| f.code.clone());
        let mut result_key = None;
        let mut stored = 0usize;
        let mut document_cost = 0u64;
        if has_result {
            // Extract's document step goes through the batch path too.
            let state = if options.batch
                && options.mode == Mode::Extract
                && self.engine.batch_supported()
            {
                self.batch_ready(task, &scope, 0).await?
            } else {
                None
            };
            let log = CallLog::new();
            let finish = call_log::logged(
                log.clone(),
                ocr_store::scoped(
                    CacheScope {
                        job: scope.clone(),
                        page_no: 0,
                    },
                    self.engine.finish_document(&mut document, &options, &cx),
                ),
            );
            let finished = match state {
                None => finish.await,
                Some(state) => {
                    let collector =
                        Arc::new(Collector::new(self.checkpoints.clone(), scope.clone(), 0));
                    let finished = ocr_models::deferral::deferred(collector.clone(), finish).await;
                    let deferred = collector.take();
                    if !deferred.is_empty() {
                        self.record_calls(&job.user_id, Some(&job.id), None, &log, None)
                            .await;
                        return Err(self.batch_submit(task, 0, state, deferred).await);
                    }
                    finished
                }
            };
            // The document step's calls, each extracted document's outcome on its extract call.
            self.record_calls(&job.user_id, Some(&job.id), None, &log, Some(&document))
                .await;
            document_cost = finished.map_err(|e| Retry::new("internal_error", e))?;
            self.record_spend(&job, task.free, 0, document_cost).await;
            let formats = output::formats(&options.outputs);
            let mut images = BTreeMap::new();
            if output::needs_page_images(&formats) {
                // Extract already holds the read pages' units: their images
                // move over instead of being read (and held) a second time.
                if let Some(units) = cx.units.as_mut().and_then(Arc::get_mut) {
                    for unit in units.iter_mut() {
                        if let Some(image) = unit.image.take() {
                            images.insert(unit.page_no, image);
                        }
                    }
                }
                for page in &document.pages {
                    if images.contains_key(&page.page_no) {
                        continue;
                    }
                    if let Some(image) = self
                        .load_unit(&scope, page.page_no)
                        .await?
                        .and_then(|u| u.image)
                    {
                        images.insert(page.page_no, image);
                    }
                }
            }
            cx.units = None;
            let mut pdfs = BTreeMap::new();
            if formats.contains(&ocr_render::OutputFormat::SearchablePdf)
                && let Some(key) = &job.input_key
                && let Ok(object) = storage.get_object(key).await
                && ocr_intake::sniff(&object.body) == Some(FileKind::Pdf)
            {
                pdfs.insert(0u32, object.body.to_vec());
            }
            // The template's output shaping travels with the result, so a
            // re-render after a correction shapes it the same way.
            let options = output::shaped(
                &mut document,
                &options,
                output::service_options(&job.id, None),
            );
            // The document, its page images and the PDF move into the render
            // and are freed with it (no second copy of every page).
            // QF-4700 (WF-56): output rendering (it copies pages out of the
            // customer's PDF) runs in an isolated stage child.
            let artifacts =
                crate::sandbox::render_outputs(document, formats.clone(), images, pdfs, options)
                    .await
                    .map_err(|e| Retry::new("internal_error", e))?;
            for artifact in artifacts {
                let name = output::api_name(artifact.format);
                // A multi-table CSV is a zip of CSV files: stored as `.csv.zip`.
                let key = if name == "json" {
                    wf_ocr::store::document_key(&job.user_id, &job.id)
                } else {
                    wf_ocr::store::output_key_for(&job.user_id, &job.id, name, &artifact.media_type)
                }
                .map_err(|e| Retry::new("internal_error", e.message))?;
                storage
                    .put_object(PutObject {
                        key: key.clone(),
                        body: artifact.bytes.into(),
                        content_type: artifact.media_type,
                        cache_control: None,
                    })
                    .await
                    .map_err(|e| Retry::new("storage_unavailable", e))?;
                stored += 1;
                if name == "json" {
                    result_key = Some(key);
                }
            }
        }
        if canceled {
            // The job stays canceled; its result covers the pages done
            // before the cancel. Deleted meanwhile: what was stored goes.
            let recorded = match &result_key {
                Some(key) => lifecycle::finish_canceled(self.pool(), &job.id, key, now())
                    .await
                    .map_err(|e| Retry::new("internal_error", e))?,
                None => false,
            };
            if !recorded && stored > 0 {
                self.discard_result(&storage, &job).await;
            }
            tracing::info!(target: "ocr_worker", stage = "finalize", job = %job.id, status = "canceled", pages = pages_read,
                recorded, outputs = stored, cost_micro_usd = document_cost, ms = started.elapsed().as_millis() as u64, "finalize");
            return Ok(());
        }
        let status = if has_result {
            lifecycle::finish(self.pool(), &job.id, result_key.as_deref(), now()).await
        } else {
            // No page was read: the job fails with its pages' own reason.
            let code = first_failure
                .as_deref()
                .unwrap_or(OcrErrorCode::EngineOutputInvalid.as_str());
            lifecycle::fail(self.pool(), &job.id, code, now()).await
        }
        .map_err(|e| Retry::new("internal_error", e))?;
        // A job that ended another way meanwhile (deleted, canceled, failed by
        // a sweeper) never takes this result: what was stored goes.
        if stored > 0
            && lifecycle::load_job(self.pool(), &job.user_id, &job.id)
                .await
                .ok()
                .flatten()
                .is_none_or(|current| current.result_key != result_key)
        {
            self.discard_result(&storage, &job).await;
        }
        tracing::info!(target: "ocr_worker", stage = "finalize", job = %job.id, status = status.as_str(), pages = pages_read,
            failed = pages_failed, outputs = stored, cost_micro_usd = document_cost, ms = started.elapsed().as_millis() as u64, "finalize");
        Ok(())
    }
}

impl Worker {
    /// Removes the result a finalize stored for a job that did not take it.
    async fn discard_result(&self, storage: &SharedStorage, job: &JobRow) {
        let prefix = match wf_ocr::store::job_prefix(&job.user_id, &job.id) {
            Ok(prefix) => format!("{prefix}result/"),
            Err(_) => return,
        };
        if let Err(error) = wf_ocr::store::delete_prefix(storage.as_ref(), &prefix).await {
            // Retention deletes the job's prefix at its retention time anyway.
            tracing::warn!(target: "ocr_worker", job = %job.id, %error, "an unused result was not deleted");
        }
    }

    /// Re-renders the formats that show extracted values after a
    /// review-screen correction (`wf_ocr::edits`: a `finalize` task whose
    /// `pageNo` is the edit's version), from the corrected values
    /// (`ocr_core::edits::effective`). The canonical document already holds
    /// the corrections next to the original values and is not rewritten.
    async fn rerender(&self, task: &LeasedTask) -> TaskResult {
        let Some(job) = lifecycle::load_job(self.pool(), &task.user_id, &task.job_id)
            .await
            .map_err(|e| Retry::new("internal_error", e))?
        else {
            return Ok(());
        };
        let Some(document_key) = job.result_key.clone() else {
            return Ok(()); // deleted, or never finished
        };
        if job.content_deleted_at.is_some() {
            return Ok(());
        }
        let started = Instant::now();
        let storage = self.storage()?.clone();
        let options = JobOptions::from_json(&job.options);
        let object = storage
            .get_object(&document_key)
            .await
            .map_err(|e| Retry::new("storage_unavailable", e))?;
        let document: OcrDocument =
            serde_json::from_slice(&object.body).map_err(|e| Retry::new("internal_error", e))?;
        let shown = ocr_core::edits::effective(&document);
        let formats: Vec<_> = output::formats(&options.outputs)
            .into_iter()
            .filter(|f| wf_ocr::edits::RERENDERED.contains(&output::api_name(*f)))
            .collect();
        if formats.is_empty() {
            return Ok(());
        }
        // Page images (HTML) while the job's inputs are kept (24 hours). The
        // images are never kept longer than the inputs (architecture §15.5),
        // so after that each HTML page says its image is gone, on purpose,
        // and shows its corrected text only (docs/ocr/outputs.md).
        let scope = JobScope::new(&job.user_id, &job.id);
        let mut images = BTreeMap::new();
        if output::needs_page_images(&formats) {
            for page in &shown.pages {
                if let Ok(Some(image)) = self
                    .load_unit(&scope, page.page_no)
                    .await
                    .map(|u| u.and_then(|u| u.image))
                {
                    images.insert(page.page_no, image);
                }
            }
        }
        // Retention clears the input key when it deletes the inputs and images.
        let deleted = job.input_key.is_none();
        let kinds = output::field_kinds(&shown, &options);
        let mut options =
            output::service_options(&job.id, deleted.then_some(output::PAGE_IMAGE_NOT_KEPT));
        options.field_kinds = kinds;
        let artifacts = crate::sandbox::render_outputs(
            shown,
            formats.clone(),
            images,
            BTreeMap::new(),
            options,
        )
        .await
        .map_err(|e| Retry::new("internal_error", e))?;
        for artifact in artifacts {
            let name = output::api_name(artifact.format);
            let key =
                wf_ocr::store::output_key_for(&job.user_id, &job.id, name, &artifact.media_type)
                    .map_err(|e| Retry::new("internal_error", e.message))?;
            // The other CSV shape (one table ↔ several) must not linger.
            if name == "csv" {
                for (other, _, _) in wf_ocr::store::output_candidates(&job.user_id, &job.id, "csv")
                    .map_err(|e| Retry::new("internal_error", e.message))?
                {
                    if other != key {
                        let _ = storage.delete_object(&other).await;
                    }
                }
            }
            storage
                .put_object(PutObject {
                    key,
                    body: artifact.bytes.into(),
                    content_type: artifact.media_type,
                    cache_control: None,
                })
                .await
                .map_err(|e| Retry::new("storage_unavailable", e))?;
        }
        tracing::info!(target: "ocr_worker", stage = "rerender", job = %job.id, version = task.page_no, formats = formats.len(),
            ms = started.elapsed().as_millis() as u64, "rerender");
        Ok(())
    }
}

/// A long intake's progress stamps (`lifecycle::progress`, on the database's
/// clock): after the download, after the file is opened and after each page
/// is stored, at most once per `progress_every` by the worker's clock (only
/// how often it stamps), so the stuck-job sweeper (no progress for 30
/// minutes) never fails an intake that is moving.
struct Progress<'a> {
    worker: &'a Worker,
    job_id: &'a str,
    last: Option<NaiveDateTime>,
}

impl<'a> Progress<'a> {
    fn new(worker: &'a Worker, job_id: &'a str) -> Self {
        Progress {
            worker,
            job_id,
            last: None,
        }
    }

    async fn stamp(&mut self) {
        let at = self.worker.clock();
        let every = chrono::Duration::from_std(self.worker.settings.progress_every)
            .unwrap_or(chrono::Duration::minutes(1));
        if self.last.is_some_and(|last| at - last < every) {
            return;
        }
        match lifecycle::progress(self.worker.pool(), self.job_id).await {
            Ok(_) => self.last = Some(at),
            // The next stamp tries again; a missed one only shortens the margin.
            Err(error) => {
                tracing::warn!(target: "ocr_worker", job = %self.job_id, %error, "intake progress not stamped")
            }
        }
    }
}

async fn fail_job(pool: &PgPool, job_id: &str, code: OcrErrorCode) -> TaskResult {
    let status = lifecycle::fail(pool, job_id, code.as_str(), now())
        .await
        .map_err(|e| Retry::new("internal_error", e))?;
    debug_assert!(status.terminal() || status == JobStatus::Failed);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intake_keys_are_stable_per_job_and_page() {
        assert_eq!(intake_key("ocrjob_a", 1), intake_key("ocrjob_a", 1));
        assert_ne!(intake_key("ocrjob_a", 1), intake_key("ocrjob_a", 2));
        assert_ne!(intake_key("ocrjob_a", 1), intake_key("ocrjob_b", 1));
        assert_eq!(kind_name(PageKind::BornDigital), "born_digital");
    }
}
