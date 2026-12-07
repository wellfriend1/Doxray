//! The engine seam: how the worker and the CLI run pages without knowing
//! which engine reads them.
//!
//! ```text
//!   worker page task ─┐
//!                     ├─► dyn PageEngine ───► PipelineEngine (crate::pipeline): ocr-pipeline's page DAG
//!   CLI run_document ─┘
//! ```
//!
//! [`PageEngine::run_page`] reads one page and never settles, charges or
//! stores anything: the worker does that from the result.
//! [`PageEngine::finish_document`] runs once per job after every page is
//! settled (Extract mode's classify, extract, validate and repair).
//! [`PageEngine::build_schema`] turns a saved template's plain-English
//! description into a schema (one model call).
//! [`PageEngine::run_document`] runs a whole document locally (the CLI;
//! the worker runs pages as separate tasks). The worker's construction
//! point is `ocr_worker::service::build_engine`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ocr_core::{
    EngineVersion, FailedPage, OcrDocument, OcrErrorCode, OcrResult, Page, PageUnit, Usage,
};
use ocr_models::scheduler::CostGuard;
use ocr_models::{
    BatchHandle, BatchPoll, CustomId, ModelError, ModelRequest, QualityTier, RouteStep,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Read or Extract (architecture §9).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Read,
    Extract,
}

impl Mode {
    pub fn engine(self) -> EngineVersion {
        match self {
            Mode::Read => EngineVersion::ReadV1,
            Mode::Extract => EngineVersion::ExtractV1,
        }
    }

    pub fn parse(value: &str) -> Option<Mode> {
        match value {
            "read" => Some(Mode::Read),
            "extract" => Some(Mode::Extract),
            _ => None,
        }
    }
}

/// The quality tier (`fast | standard | high`), which picks the route chains.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Quality {
    Fast,
    #[default]
    Standard,
    High,
}

impl Quality {
    pub fn tier(self) -> QualityTier {
        match self {
            Quality::Fast => QualityTier::Fast,
            Quality::Standard => QualityTier::Standard,
            Quality::High => QualityTier::High,
        }
    }

    pub fn parse(value: &str) -> Option<Quality> {
        match value {
            "fast" => Some(Quality::Fast),
            "standard" => Some(Quality::Standard),
            "high" => Some(Quality::High),
            _ => None,
        }
    }
}

fn json_only() -> Vec<String> {
    vec!["json".to_owned()]
}

/// What a job asked for: the job's stored options (validated by the API,
/// `wf_ocr::options`), or the CLI flags. Unknown fields are ignored here.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobOptions {
    #[serde(default)]
    pub mode: Mode,
    #[serde(default)]
    pub quality: Quality,
    #[serde(default)]
    pub features: Vec<String>,
    /// Output format names as the API takes them (`json`, `txt`, `searchable_pdf`, …).
    #[serde(default = "json_only")]
    pub outputs: Vec<String>,
    /// BCP-47 hints. A hint, never a guess written into the result.
    #[serde(default)]
    pub languages: Vec<String>,
    /// Normalised page ranges (`1-5,8,10-`).
    #[serde(default)]
    pub pages: Option<String>,
    #[serde(default)]
    pub queries: Vec<String>,
    #[serde(default)]
    pub schema: Option<Value>,
    /// Model calls through the provider's batch API (architecture §7.2).
    #[serde(default)]
    pub batch: bool,
    /// The template's output shaping (architecture §9.5), as the API
    /// validated and stored it; read with [`JobOptions::output_shaping`].
    #[serde(default)]
    pub shaping: Option<Value>,
}

impl Default for JobOptions {
    fn default() -> Self {
        JobOptions {
            mode: Mode::Read,
            quality: Quality::Standard,
            features: Vec::new(),
            outputs: json_only(),
            languages: Vec::new(),
            pages: None,
            queries: Vec::new(),
            schema: None,
            batch: false,
            shaping: None,
        }
    }
}

impl JobOptions {
    /// A job's stored options; anything unreadable falls back to the defaults.
    pub fn from_json(value: &Value) -> JobOptions {
        serde_json::from_value(value.clone()).unwrap_or_default()
    }

    /// The output shaping of an Extract job (`None` for Read, or when the
    /// stored value no longer passes the shaping rules).
    pub fn output_shaping(&self) -> Option<ocr_core::Shaping> {
        if self.mode != Mode::Extract {
            return None;
        }
        self.shaping
            .as_ref()
            .and_then(|v| ocr_core::Shaping::parse(v).ok())
    }

    /// A stable fingerprint of what changes a page's result (keys page checkpoints).
    pub fn page_fingerprint(&self) -> Vec<u8> {
        serde_json::to_vec(&(self.mode, self.quality, &self.features, &self.languages))
            .unwrap_or_default()
    }
}

/// A page's stage checkpoints (scoped to one job and page), with a blocking
/// interface because pipeline stages are synchronous. The service implements
/// it over `ocr_store::PageCheckpoints`.
pub trait StageCheckpoints: Send + Sync {
    fn get(&self, stage: &str, input_hash: &str) -> Option<Vec<u8>>;
    fn put(&self, stage: &str, input_hash: &str, value: Vec<u8>);
    fn remove_stage(&self, stage: &str);
}

/// Who a page runs for and what it may spend.
#[derive(Clone, Default)]
pub struct RunContext {
    pub job_id: String,
    /// The tenant for per-tenant routes; `None` locally.
    pub user_id: Option<String>,
    /// Pages in the job, when known.
    pub page_count: Option<u32>,
    /// The page's (or document's) AI budget (architecture §11.4).
    pub budget: Option<Arc<CostGuard>>,
    /// Stage checkpoints for this page (worker only).
    pub checkpoints: Option<Arc<dyn StageCheckpoints>>,
    /// Pages run at once by [`PageEngine::run_document`].
    pub max_concurrent_pages: usize,
    /// The job's page units, when the caller holds them (Extract repairs
    /// look at the page image around the fields they re-check).
    pub units: Option<Arc<[PageUnit]>>,
    /// QF-6400: the AI model the work runs on (the job's pinned model, from
    /// the Admin AI model switch). `None` for an engine with routes of its
    /// own (the staging mock, the CLI, tests).
    pub model: Option<ocr_models::ModelKey>,
}

/// One stage of a page, for traces and metrics. Never document text.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StageTrace {
    pub stage: String,
    pub millis: f64,
    /// Served from a checkpoint or the response cache.
    pub hit: bool,
    /// A short code (e.g. `blank`, `model:transcribe`, `cached`); no content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl StageTrace {
    pub fn since(stage: &str, started: Instant, hit: bool, note: Option<&str>) -> StageTrace {
        StageTrace {
            stage: stage.to_owned(),
            millis: started.elapsed().as_secs_f64() * 1000.0,
            hit,
            note: note.map(str::to_owned),
        }
    }
}

/// A page that was read (or found blank: `page.kind == Blank`, released free).
#[derive(Clone, Debug, PartialEq)]
pub struct PageRun {
    pub page: Page,
    /// Provider cost of the page in micro-USD (internal only).
    pub cost_micro_usd: u64,
    pub model_calls: u32,
    pub trace: Vec<StageTrace>,
}

/// Why a page has no result.
#[derive(Clone, Debug, PartialEq)]
pub enum PageFailure {
    /// The page cannot be read (refused, unreadable, over budget): it is
    /// released and never charged.
    Final { code: OcrErrorCode, detail: String },
    /// The provider is failing (circuit open, overloaded, timeouts, a
    /// misconfigured key): try the page again later. The job keeps its
    /// reservation meanwhile (architecture §15.4).
    Unavailable {
        retry_after: Option<Duration>,
        detail: String,
    },
}

impl PageFailure {
    pub fn code(&self) -> OcrErrorCode {
        match self {
            PageFailure::Final { code, .. } => *code,
            PageFailure::Unavailable { .. } => OcrErrorCode::EngineUnavailable,
        }
    }

    pub fn detail(&self) -> &str {
        match self {
            PageFailure::Final { detail, .. } | PageFailure::Unavailable { detail, .. } => detail,
        }
    }

    pub fn to_failed_page(&self, page_no: u32) -> FailedPage {
        let code = self.code();
        FailedPage {
            page_no,
            code: code.as_str().to_owned(),
            retryable: code.retryable(),
        }
    }
}

/// A whole document run locally (CLI, tests).
#[derive(Clone, Debug)]
pub struct DocumentRun {
    pub document: OcrDocument,
    /// Each page's outcome, in page order.
    pub pages: Vec<(u32, Result<PageRun, PageFailure>)>,
    /// Pages and the document step together.
    pub cost_micro_usd: u64,
}

/// The seam between job orchestration and the engine (module docs).
#[async_trait]
pub trait PageEngine: Send + Sync {
    /// Reads one page. Must not settle, charge or store anything: the worker
    /// does that from the result.
    async fn run_page(
        &self,
        unit: &PageUnit,
        opts: &JobOptions,
        cx: &RunContext,
    ) -> Result<PageRun, PageFailure>;

    /// How many of the engine's models have their circuit breaker open (or
    /// half-open) now: above zero the engine is degraded (architecture
    /// §15.4). The default has no breakers.
    fn open_circuits(&self) -> usize {
        0
    }

    /// Runs `routes` from now on, once the engine has checked them against
    /// the models it has (architecture §7.1: the `OcrModelRoute` table), or,
    /// with `None`, the table it was built with. A refused table leaves the
    /// built-in table running; the error says why. The default has no
    /// routes to change.
    fn use_routes(&self, _routes: Option<ocr_models::RouteTable>) -> Result<(), String> {
        Ok(())
    }

    /// Whether this engine runs the AI model registry's models (the
    /// production provider engine, QF-6400): the worker then registers the
    /// registry's tested models ([`PageEngine::register_model`]), passes
    /// each job's model ([`RunContext::model`]) and makes the test calls
    /// ([`PageEngine::probe_model`]). The default (the staging mock, tests)
    /// runs routes of its own.
    fn uses_registry(&self) -> bool {
        false
    }

    /// Registers (or updates) one registry model; returns whether anything
    /// changed.
    fn register_model(&self, _model: ocr_models::ModelDescriptor) -> Result<bool, String> {
        Err("this engine runs no registry models".into())
    }

    /// Whether the model `key` is registered.
    fn has_model(&self, _key: &str) -> bool {
        true
    }

    /// The one tiny real call that tests a registry model before it is
    /// used: `Ok` with a short note (latency, tokens), or `Err` with why it
    /// failed (never a key).
    async fn probe_model(&self, _model: ocr_models::ModelDescriptor) -> Result<String, String> {
        Err("this engine runs no registry models".into())
    }

    /// Whether this engine can send its model calls as provider batches
    /// ([`PageEngine::submit_batch`], [`PageEngine::poll_batch`]).
    fn batch_supported(&self) -> bool {
        false
    }

    /// Submits deferred model calls as one provider batch on `step`'s model
    /// (`ocr_models::deferral`). The default has no batch path.
    async fn submit_batch(
        &self,
        _step: &RouteStep,
        _requests: Vec<(CustomId, ModelRequest)>,
    ) -> Result<BatchHandle, ModelError> {
        Err(ModelError::unsupported("This engine has no batch path."))
    }

    /// Polls a submitted batch.
    async fn poll_batch(&self, _handle: &BatchHandle) -> Result<BatchPoll, ModelError> {
        Err(ModelError::unsupported("This engine has no batch path."))
    }

    /// One `build_schema` call (architecture §9.4): the model's schema for a
    /// plain-English description, not yet validated (the caller checks it
    /// with the API's schema rules and stores it as a template). A provider
    /// that is down or slow is [`PageFailure::Unavailable`]; anything else is
    /// final. The default has no model.
    async fn build_schema(
        &self,
        _description: &str,
        _cx: &RunContext,
    ) -> Result<Value, PageFailure> {
        Err(PageFailure::Final {
            code: OcrErrorCode::EngineUnavailable,
            detail: "this engine cannot build schemas".into(),
        })
    }

    /// Job-level work after every page settled (Extract mode: split,
    /// classify, extract, validate). Returns its provider cost in micro-USD.
    /// The default leaves the document as it is.
    async fn finish_document(
        &self,
        _doc: &mut OcrDocument,
        _opts: &JobOptions,
        _cx: &RunContext,
    ) -> OcrResult<u64> {
        Ok(0)
    }

    /// Runs every page with bounded concurrency and assembles the document
    /// (pages in order, failures listed). Used by the CLI; the worker runs
    /// pages as separate tasks instead.
    /// The units are shared, not consumed: the caller keeps them (the CLI
    /// renders the page images after the run) without a second copy.
    async fn run_document(
        &self,
        units: Arc<[PageUnit]>,
        opts: &JobOptions,
        cx: &RunContext,
    ) -> OcrResult<DocumentRun> {
        let mut cx = cx.clone();
        cx.page_count = Some(units.len() as u32);
        let limit = cx.max_concurrent_pages.max(1);
        let permits = tokio::sync::Semaphore::new(limit);
        let (cx_ref, permits_ref) = (&cx, &permits);
        let mut runs = Vec::with_capacity(units.len());
        for unit in units.iter() {
            runs.push(async move {
                let _permit = permits_ref.acquire().await;
                (unit.page_no, self.run_page(unit, opts, cx_ref).await)
            });
        }
        let mut pages: Vec<(u32, Result<PageRun, PageFailure>)> =
            futures_util::future::join_all(runs).await;
        pages.sort_by_key(|(page_no, _)| *page_no);
        let pages_cost: u64 = pages
            .iter()
            .filter_map(|(_, r)| r.as_ref().ok())
            .map(|r| r.cost_micro_usd)
            .sum();
        let mut document = assemble(&cx.job_id, opts.mode, &pages);
        cx.units = Some(units);
        let document_cost = self.finish_document(&mut document, opts, &cx).await?;
        let cost_micro_usd = pages_cost + document_cost;
        Ok(DocumentRun {
            document,
            pages,
            cost_micro_usd,
        })
    }
}

/// The canonical document of a local run: read pages in order, blank pages
/// kept (they are part of the file), failures listed. Nothing is charged
/// locally, so every page is free.
pub fn assemble(
    job_id: &str,
    mode: Mode,
    pages: &[(u32, Result<PageRun, PageFailure>)],
) -> OcrDocument {
    let mut document = OcrDocument {
        job_id: job_id.to_owned(),
        engine: mode.engine(),
        pages: Vec::new(),
        documents: Vec::new(),
        failed_pages: Vec::new(),
        usage: Usage::default(),
        shaping: None,
    };
    for (page_no, outcome) in pages {
        match outcome {
            Ok(run) => {
                let mut page = run.page.clone();
                page.charged = false;
                document.pages.push(page);
                document.usage.pages_free += 1;
            }
            Err(failure) => document.failed_pages.push(failure.to_failed_page(*page_no)),
        }
    }
    document
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn stored_job_options_parse_leniently() {
        let options = JobOptions::from_json(&json!({
            "mode": "extract", "quality": "high", "outputs": ["json", "searchable_pdf"], "languages": ["en"],
            "features": ["text"], "save_history": true, "webhook_url": "https://example.test/hook", "pages": "1-2"
        }));
        assert_eq!(options.mode, Mode::Extract);
        assert_eq!(options.quality.tier(), QualityTier::High);
        assert_eq!(options.outputs, ["json", "searchable_pdf"]);
        assert_eq!(options.pages.as_deref(), Some("1-2"));
        assert_eq!(JobOptions::from_json(&json!({})), JobOptions::default());
        assert_eq!(
            JobOptions::from_json(&json!({"mode": 7})),
            JobOptions::default(),
            "unreadable → defaults"
        );
        assert_eq!(Mode::parse("read"), Some(Mode::Read));
        assert_eq!(Quality::parse("fast"), Some(Quality::Fast));
        assert_eq!(Quality::parse("best"), None);
    }

    #[test]
    fn failures_list_their_public_code() {
        let unavailable = PageFailure::Unavailable {
            retry_after: None,
            detail: "circuit open".into(),
        };
        assert_eq!(unavailable.code(), OcrErrorCode::EngineUnavailable);
        let failed = unavailable.to_failed_page(3);
        assert_eq!(
            (failed.page_no, failed.code.as_str(), failed.retryable),
            (3, "engine_unavailable", true)
        );
        let refused = PageFailure::Final {
            code: OcrErrorCode::ContentRefused,
            detail: String::new(),
        };
        assert!(!refused.to_failed_page(1).retryable);
    }
}
