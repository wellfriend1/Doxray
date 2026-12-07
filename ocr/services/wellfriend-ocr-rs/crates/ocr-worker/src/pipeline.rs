//! [`PipelineEngine`]: the `ocr-pipeline` page DAG behind the
//! [`PageEngine`] seam, for the worker and the CLI alike.
//!
//! | Seam | Pipeline |
//! |---|---|
//! | [`JobOptions`] `mode` | `Mode::Read`, or `Mode::Extract` with the job's custom `schema`, else its `queries`, else the built-in schema per document type |
//! | [`JobOptions`] `quality` | `CallContext` tier (picks the route chains) |
//! | [`RunContext`] `user_id`, `budget` | `CallContext` tenant and cost guard |
//! | [`RunContext`] `checkpoints` | the pipeline's `CheckpointStore` (stages stored as `pipeline_<stage>`) |
//! | `PageOutcome` `Ok(page)` | [`PageRun`]: cost and calls from the call stats, the stage trace |
//! | `PageOutcome` `Err` `engine_unavailable` / `engine_timeout` | [`PageFailure::Unavailable`], with the provider's `retry-after` when it sent one |
//! | `PageOutcome` `Err`, any other code | [`PageFailure::Final`] (released, never charged) |
//! | [`PageEngine::finish_document`] | Extract mode: classify, extract, validate and repair over the read pages |
//! | [`PageEngine::build_schema`] | one `build_schema` call for a saved template's description; its answer is not validated here |
//!
//! Language hints (`languages`) become `PipelineOptions::languages`: the
//! transcription prompts carry them as hints only, and the result reports
//! the languages the model saw.
//!
//! A confidence calibration table (an `ocr_core::ConfidenceCalibration`
//! JSON file fitted by `ocr-eval calibrate`) maps the pipeline's raw word
//! confidence to calibrated probabilities when one is configured
//! ([`CALIBRATION_ENV`], or the CLI's `--calibration`).

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ocr_core::{
    ConfidenceCalibration, EngineVersion, FailedPage, OcrDocument, OcrErrorCode, OcrResult,
    PageKind, PageUnit,
};
use ocr_models::presets::ProviderConfig as AnthropicConfig;
use ocr_models::scheduler::ResponseCache;
use ocr_models::{CallContext, Engine, ModelError};
use ocr_pipeline::extract::SchemaSpec;
use ocr_pipeline::{Calibration, CheckpointKey, CheckpointStore, ExtractOptions, PipelineOptions};

use crate::engine::{
    JobOptions, Mode, PageEngine, PageFailure, PageRun, RunContext, StageCheckpoints, StageTrace,
};

/// The calibration table's path, for the worker and the CLI.
pub const CALIBRATION_ENV: &str = "WELLFRIEND_OCR_CONFIDENCE_CALIBRATION_FILE";

/// Reads and validates a calibration table.
pub fn load_calibration(path: &Path) -> Result<ConfidenceCalibration, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    ConfidenceCalibration::from_json(&bytes).map_err(|e| format!("{}: {e}", path.display()))
}

/// The pipeline engine.
#[derive(Clone)]
pub struct PipelineEngine {
    models: Arc<Engine>,
    calibration: Option<Calibration>,
    /// The route table the engine was built with: what runs while the
    /// `OcrModelRoute` table is empty or invalid. `None` (production): each
    /// job's model's default routes.
    builtin: Option<Arc<ocr_models::RouteTable>>,
    /// The provider settings the AI model registry's models are registered
    /// with (production only, QF-6400).
    provider: Option<AnthropicConfig>,
    openrouter: Option<ocr_models::presets::OpenRouterConfig>,
}

/// The test call's 1x1 PNG (one tiny image: OCR's requests are vision requests).
const PROBE_PNG: [u8; 68] = [
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x04, 0x00, 0x00, 0x00, 0xb5, 0x1c, 0x0c,
    0x02, 0x00, 0x00, 0x00, 0x0b, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x64, 0x60, 0x00, 0x00,
    0x00, 0x06, 0x00, 0x02, 0x30, 0x81, 0xd0, 0x2f, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44,
    0xae, 0x42, 0x60, 0x82,
];

/// The test call (QF-6400): OCR's request shape at its smallest. One 1x1
/// image, a JSON schema answer, low effort, thinking off the model's way
/// (adaptive for a model whose thinking is always on), a handful of output
/// tokens; no response cache.
pub fn probe_request(model: &ocr_models::ModelDescriptor) -> ocr_models::ModelRequest {
    let thinking_off = model.thinking.can_turn_off();
    let request = ocr_models::ModelRequest::new(
        ocr_models::Role::Classify,
        "You check that a document reader works. Answer with the JSON object the schema describes.",
        "model-test-v1",
    )
    .image(ocr_models::ImagePart::new(
        ocr_models::ImageMediaType::Png,
        PROBE_PNG.to_vec(),
        1,
        1,
    ))
    .text("Is there an image above?")
    .with_schema(
        "model_test",
        serde_json::json!({
            "type": "object",
            "properties": { "image": { "type": "boolean" } },
            "required": ["image"],
            "additionalProperties": false
        }),
    );
    ocr_models::ModelRequest {
        effort: ocr_models::Effort::Low,
        thinking: if thinking_off {
            ocr_models::Thinking::Off
        } else {
            ocr_models::Thinking::Adaptive
        },
        max_output_tokens: if thinking_off { 64 } else { 1_024 }.min(model.max_output_tokens),
        cache: ocr_models::CacheHints {
            response_cache: false,
            ..ocr_models::CacheHints::default()
        },
        ..request
    }
}

impl PipelineEngine {
    pub fn new(models: Arc<Engine>) -> Self {
        let builtin = models.routes();
        PipelineEngine {
            models,
            calibration: None,
            builtin,
            provider: None,
            openrouter: None,
        }
    }

    /// The production engine: no model until the worker registers the AI
    /// model registry's (QF-6400); the key comes from
    /// `WELLFRIEND_OCR_ANTHROPIC_API_KEY_FILE`.
    pub fn from_env(cache: Option<Arc<dyn ResponseCache>>) -> Result<Self, ModelError> {
        let config = AnthropicConfig::from_env()?;
        let mut engine = Self::with_provider(config, cache)?;
        engine.openrouter = ocr_models::presets::openrouter_from_env()?;
        Ok(engine)
    }

    /// [`Self::from_env`] with the provider settings given (tests point
    /// them at a local fixture server).
    pub fn with_provider(
        config: AnthropicConfig,
        cache: Option<Arc<dyn ResponseCache>>,
    ) -> Result<Self, ModelError> {
        let engine = ocr_models::presets::anthropic(config.clone(), cache)?;
        Ok(PipelineEngine {
            provider: Some(config),
            ..Self::new(Arc::new(engine))
        })
    }

    fn registry_model(
        &self,
        model: ocr_models::ModelDescriptor,
    ) -> Result<Arc<dyn ocr_models::VisionModel>, String> {
        match model.provider {
            ocr_models::ProviderKind::Anthropic => {
                let config = self
                    .provider
                    .clone()
                    .ok_or("Anthropic is not configured.")?;
                ocr_models::presets::anthropic_model(model, config)
            }
            ocr_models::ProviderKind::OpenaiCompatible => {
                let config = self
                    .openrouter
                    .clone()
                    .ok_or("OpenRouter is not configured.")?;
                ocr_models::presets::openrouter_model(model, config)
            }
            _ => return Err("This provider is not available in the OCR registry.".into()),
        }
        .map_err(|error| error.detail)
    }

    /// The placeholder model (no key, no network): every measured text line
    /// of a scanned page reads as [`ocr_pipeline::mock::PLACEHOLDER`].
    pub fn mock(cache: Option<Arc<dyn ResponseCache>>) -> Result<Self, ModelError> {
        Ok(Self::new(Arc::new(ocr_pipeline::mock::placeholder_engine(
            cache,
        )?)))
    }

    /// Maps word confidence through a fitted calibration table.
    pub fn with_calibration(mut self, table: &ConfidenceCalibration) -> Self {
        self.calibration = Some(Calibration {
            points: table
                .breakpoints
                .iter()
                .map(|[raw, cal]| (*raw, *cal))
                .collect(),
        });
        self
    }

    pub fn models(&self) -> &Arc<Engine> {
        &self.models
    }

    /// The pipeline options of one run.
    pub fn options(&self, opts: &JobOptions, cx: &RunContext) -> PipelineOptions {
        let mut options = PipelineOptions {
            job_id: cx.job_id.clone(),
            mode: match opts.mode {
                Mode::Read => ocr_pipeline::Mode::Read,
                Mode::Extract => ocr_pipeline::Mode::Extract(extract_options(opts)),
            },
            max_concurrent_pages: cx.max_concurrent_pages.max(1),
            languages: opts.languages.clone(),
            checkpoints: cx
                .checkpoints
                .clone()
                .map(|stages| Arc::new(SeamCheckpoints(stages)) as Arc<dyn CheckpointStore>),
            ..PipelineOptions::default()
        };
        options.confidence.calibration = self.calibration.clone();
        options
    }
}

/// What Extract extracts: the job's schema, else its questions, else the
/// built-in schema of each document's type.
pub fn extract_options(opts: &JobOptions) -> ExtractOptions {
    let schema = match (&opts.schema, opts.queries.is_empty()) {
        (Some(schema), _) => SchemaSpec::Custom(schema.clone()),
        (None, false) => SchemaSpec::Queries(opts.queries.clone()),
        (None, true) => SchemaSpec::BuiltIn,
    };
    ExtractOptions {
        schema,
        ..ExtractOptions::default()
    }
}

fn call_context<'a>(opts: &JobOptions, cx: &'a RunContext) -> CallContext<'a> {
    CallContext {
        tenant: cx.user_id.as_deref(),
        tier: Some(opts.quality.tier()),
        budget: cx.budget.as_deref(),
        model: cx.model.as_ref(),
    }
}

/// The seam's per-page checkpoints as the pipeline's store. The pipeline's
/// stages are prefixed so they never share a name with the worker's own
/// `intake` and `page` checkpoints.
struct SeamCheckpoints(Arc<dyn StageCheckpoints>);

fn stage_name(stage: &str) -> String {
    format!("pipeline_{stage}")
}

impl CheckpointStore for SeamCheckpoints {
    fn get(&self, key: &CheckpointKey) -> Option<Vec<u8>> {
        self.0.get(&stage_name(key.stage), &key.hash)
    }
    fn put(&self, key: &CheckpointKey, value: Vec<u8>) {
        self.0.put(&stage_name(key.stage), &key.hash, value)
    }
    fn remove_stage(&self, stage: &str) {
        self.0.remove_stage(&stage_name(stage))
    }
}

/// How a page the pipeline could not read lands on the seam: a provider
/// that is down or slow is retried later; anything else is final.
pub fn page_failure(failed: &FailedPage, retry_after: Option<Duration>) -> PageFailure {
    let code = serde_json::from_value(serde_json::Value::String(failed.code.clone()))
        .unwrap_or(OcrErrorCode::InternalError);
    match code {
        OcrErrorCode::EngineUnavailable | OcrErrorCode::EngineTimeout => PageFailure::Unavailable {
            retry_after,
            detail: code.as_str().to_owned(),
        },
        code => PageFailure::Final {
            code,
            detail: failed.code.clone(),
        },
    }
}

/// A model call's failure on the seam: a provider that is down or slow is
/// retried later (with its `retry-after`); anything else is final.
pub fn model_failure(error: &ModelError) -> PageFailure {
    match error.code() {
        OcrErrorCode::EngineUnavailable | OcrErrorCode::EngineTimeout => PageFailure::Unavailable {
            retry_after: error.retry_after,
            detail: error.code().as_str().to_owned(),
        },
        code => PageFailure::Final {
            code,
            detail: code.as_str().to_owned(),
        },
    }
}

#[async_trait]
impl PageEngine for PipelineEngine {
    fn batch_supported(&self) -> bool {
        true
    }

    async fn submit_batch(
        &self,
        step: &ocr_models::RouteStep,
        requests: Vec<(ocr_models::CustomId, ocr_models::ModelRequest)>,
    ) -> Result<ocr_models::BatchHandle, ModelError> {
        self.models.submit_batch(step, requests).await
    }

    async fn poll_batch(
        &self,
        handle: &ocr_models::BatchHandle,
    ) -> Result<ocr_models::BatchPoll, ModelError> {
        self.models.poll_batch(handle).await
    }

    fn open_circuits(&self) -> usize {
        self.models.open_circuits()
    }

    fn use_routes(&self, routes: Option<ocr_models::RouteTable>) -> Result<(), String> {
        let builtin = || match &self.builtin {
            Some(table) => self
                .models
                .replace_routes((**table).clone())
                .map_err(|error| error.to_string()),
            None => {
                self.models.clear_routes();
                Ok(())
            }
        };
        match routes {
            None => builtin(),
            Some(table) => match self.models.replace_routes(table) {
                Ok(()) => Ok(()),
                Err(error) => {
                    builtin()?;
                    Err(error.to_string())
                }
            },
        }
    }

    fn uses_registry(&self) -> bool {
        self.provider.is_some()
    }

    fn register_model(&self, model: ocr_models::ModelDescriptor) -> Result<bool, String> {
        let model = self.registry_model(model)?;
        Ok(self.models.register(model))
    }

    fn has_model(&self, key: &str) -> bool {
        self.models.has_model(&ocr_models::ModelKey::new(key))
    }

    async fn probe_model(&self, model: ocr_models::ModelDescriptor) -> Result<String, String> {
        let request = probe_request(&model);
        let adapter = self.registry_model(model)?;
        let started = Instant::now();
        match adapter.run(request).await {
            Ok(result) => Ok(format!(
                "Answered in {} ms ({} input and {} output tokens).",
                started.elapsed().as_millis(),
                result.usage.prompt_tokens(),
                result.usage.output_tokens
            )),
            Err(error) => Err(format!(
                "{:?}{}: {}",
                error.kind,
                error
                    .status
                    .map(|s| format!(" (HTTP {s})"))
                    .unwrap_or_default(),
                error.detail
            )),
        }
    }

    async fn run_page(
        &self,
        unit: &PageUnit,
        opts: &JobOptions,
        cx: &RunContext,
    ) -> Result<PageRun, PageFailure> {
        let started = Instant::now();
        let options = self.options(opts, cx);
        let ctx = call_context(opts, cx);
        let outcome =
            ocr_pipeline::run_page(unit, cx.page_count, &options, &self.models, &ctx).await;
        // The pipeline records each stage's wall time and whether it was a
        // checkpoint hit; `total` carries the page's wall time. Only
        // triage's decision and the orientation outcome are noted (codes;
        // hashes and text never are).
        let mut trace: Vec<StageTrace> = outcome
            .trace
            .iter()
            .map(|record| StageTrace {
                stage: record.stage.clone(),
                millis: record.millis,
                hit: record.hit,
                note: matches!(record.stage.as_str(), "triage" | "rotation")
                    .then(|| record.key.clone()),
            })
            .collect();
        let served = outcome.trace.first().is_some_and(|r| r.hit);
        trace.push(StageTrace::since("total", started, served, None));
        match outcome.result {
            Ok(page) => Ok(PageRun {
                page,
                cost_micro_usd: outcome.stats.cost_micro_usd,
                model_calls: outcome.stats.calls,
                trace,
            }),
            Err(failed) => Err(page_failure(
                &failed,
                outcome.stats.retry_after_ms.map(Duration::from_millis),
            )),
        }
    }

    async fn build_schema(
        &self,
        description: &str,
        cx: &RunContext,
    ) -> Result<serde_json::Value, PageFailure> {
        let ctx = CallContext {
            tenant: cx.user_id.as_deref(),
            tier: None,
            budget: cx.budget.as_deref(),
            model: cx.model.as_ref(),
        };
        ocr_pipeline::extract::build_schema_raw(&self.models, &ctx, description)
            .await
            .map_err(|error| model_failure(&error))
    }

    /// Extract mode: classify, extract, validate and repair over the read
    /// pages: every page with content, whether it was read for this job
    /// (charged) or reused from the same person's earlier upload (a
    /// duplicate, free). Blank pages carry no text.
    async fn finish_document(
        &self,
        doc: &mut OcrDocument,
        opts: &JobOptions,
        cx: &RunContext,
    ) -> OcrResult<u64> {
        if opts.mode != Mode::Extract {
            return Ok(0);
        }
        // The extractor reads the pages marked charged; here that means read.
        let pages: Vec<_> = doc
            .pages
            .iter()
            .cloned()
            .map(|mut page| {
                page.charged = page.kind != PageKind::Blank;
                page
            })
            .collect();
        let units = cx.units.as_deref().unwrap_or(&[]);
        let ctx = call_context(opts, cx);
        let (documents, stats) = ocr_pipeline::extract::run(
            &pages,
            units,
            &extract_options(opts),
            &self.models,
            &ctx,
            &cx.job_id,
        )
        .await;
        doc.documents = documents;
        doc.engine = EngineVersion::ExtractV1;
        Ok(stats.cost_micro_usd)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocr_core::{BoxN, NativeWord, SourceRef};
    use serde_json::json;

    fn unit(page_no: u32) -> PageUnit {
        PageUnit {
            page_no,
            source: SourceRef {
                file_name: "a.pdf".into(),
                path_in_archive: None,
                file_index: 0,
                page_in_file: page_no,
            },
            image: None,
            native_words: None,
            cells: None,
            image_sha256: None,
            text_sha256: None,
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_pipeline_engine_reads_text_layers_and_cells_and_finds_blank_pages() {
        let engine = PipelineEngine::mock(None).unwrap();
        let opts = JobOptions::default();
        let cx = RunContext::default();
        let mut born = unit(1);
        born.native_words = Some(vec![NativeWord {
            text: "Invoice".into(),
            bbox: BoxN::new(0.1, 0.1, 0.3, 0.12),
        }]);
        let run = engine.run_page(&born, &opts, &cx).await.unwrap();
        assert_eq!(
            (run.page.kind, run.page.text().trim()),
            (PageKind::BornDigital, "Invoice")
        );
        assert_eq!((run.model_calls, run.cost_micro_usd), (0, 0));
        assert_eq!(run.trace.last().unwrap().stage, "total");
        let mut sheet = unit(2);
        sheet.cells = Some(vec![
            vec!["a".into(), "b".into()],
            vec!["1".into(), "2".into()],
        ]);
        let run = engine.run_page(&sheet, &opts, &cx).await.unwrap();
        assert_eq!(
            (run.page.kind, run.page.tables[0].cells.len()),
            (PageKind::Cells, 4)
        );
        let run = engine.run_page(&unit(3), &opts, &cx).await.unwrap();
        assert_eq!(run.page.kind, PageKind::Blank);
        let triage = run.trace.iter().find(|s| s.stage == "triage").unwrap();
        assert_eq!(triage.note.as_deref(), Some("native_text"));
    }

    #[test]
    fn provider_trouble_retries_later_and_everything_else_fails_the_page() {
        let failed = |code: &str| FailedPage {
            page_no: 1,
            code: code.into(),
            retryable: false,
        };
        let wait = Some(Duration::from_secs(30));
        assert_eq!(
            page_failure(&failed("engine_unavailable"), wait),
            PageFailure::Unavailable {
                retry_after: wait,
                detail: "engine_unavailable".into()
            }
        );
        assert!(matches!(
            page_failure(&failed("engine_timeout"), None),
            PageFailure::Unavailable {
                retry_after: None,
                ..
            }
        ));
        for (code, expected) in [
            ("cost_limit_reached", OcrErrorCode::CostLimitReached),
            ("content_refused", OcrErrorCode::ContentRefused),
            ("engine_output_invalid", OcrErrorCode::EngineOutputInvalid),
            ("internal_error", OcrErrorCode::InternalError),
            ("not_a_code", OcrErrorCode::InternalError),
        ] {
            assert_eq!(page_failure(&failed(code), wait).code(), expected, "{code}");
        }
    }

    #[test]
    fn job_options_become_pipeline_options() {
        let engine = PipelineEngine::mock(None).unwrap();
        let cx = RunContext {
            job_id: "ocrjob_1".into(),
            max_concurrent_pages: 3,
            ..RunContext::default()
        };
        let read = engine.options(&JobOptions::default(), &cx);
        assert_eq!(
            (read.job_id.as_str(), &read.mode, read.max_concurrent_pages),
            ("ocrjob_1", &ocr_pipeline::Mode::Read, 3)
        );
        assert!(read.checkpoints.is_none() && read.confidence.calibration.is_none());
        let hinted = engine.options(
            &JobOptions::from_json(&json!({"languages": ["de", "fr"]})),
            &cx,
        );
        assert_eq!(
            hinted.languages,
            ["de", "fr"],
            "language hints reach the pipeline"
        );
        let mut opts =
            JobOptions::from_json(&json!({"mode": "extract", "queries": ["What is the total?"]}));
        let ocr_pipeline::Mode::Extract(extract) = engine.options(&opts, &cx).mode else {
            panic!("extract mode");
        };
        assert_eq!(
            extract.schema,
            SchemaSpec::Queries(vec!["What is the total?".into()])
        );
        opts.schema = Some(json!({"type": "object"}));
        assert_eq!(
            extract_options(&opts).schema,
            SchemaSpec::Custom(json!({"type": "object"})),
            "a schema wins over questions"
        );
        opts.schema = None;
        opts.queries.clear();
        assert_eq!(extract_options(&opts).schema, SchemaSpec::BuiltIn);

        let table = ConfidenceCalibration {
            format: ConfidenceCalibration::FORMAT.into(),
            version: ConfidenceCalibration::VERSION,
            method: "isotonic-pav".into(),
            breakpoints: vec![[0.2, 0.1], [0.9, 0.95]],
            metadata: Default::default(),
        };
        let calibrated = engine
            .with_calibration(&table)
            .options(&JobOptions::default(), &cx);
        let points = calibrated.confidence.calibration.unwrap().points;
        assert_eq!(points, [(0.2, 0.1), (0.9, 0.95)]);
    }

    #[test]
    fn a_calibration_file_is_validated_when_loaded() {
        let dir = std::env::temp_dir().join(format!("wf-ocr-calibration-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let good = dir.join("good.json");
        std::fs::write(
            &good,
            json!({"format": ConfidenceCalibration::FORMAT, "version": 1, "method": "isotonic-pav", "breakpoints": [[0.1, 0.2], [0.8, 0.9]]})
                .to_string(),
        )
        .unwrap();
        assert_eq!(load_calibration(&good).unwrap().breakpoints.len(), 2);
        let bad = dir.join("bad.json");
        std::fs::write(
            &bad,
            json!({"format": ConfidenceCalibration::FORMAT, "version": 1, "method": "x", "breakpoints": [[0.8, 0.9], [0.1, 0.2]]})
                .to_string(),
        )
        .unwrap();
        assert!(load_calibration(&bad).is_err(), "raw values must increase");
        assert!(load_calibration(&dir.join("missing.json")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
