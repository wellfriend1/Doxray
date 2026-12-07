//! `wellfriend-ocr`: the engine on local files (plan §3.1). Intake, the
//! pipeline (`PipelineEngine`, through the same `PageEngine` seam the worker
//! uses) and the renderers run in-process; nothing touches a database or
//! object storage.
//!
//! ```text
//! wellfriend-ocr run FILE... --out DIR|FILE.json [--format f1,f2] [--mode read|extract]
//!     [--quality fast|standard|high] [--languages de,fr] [--mock | --mock-truth PATH]
//!     [--calibration FILE] [--tile-min-text-height PX] [--image-long-edge PX]
//!     [--password-file F] [--metrics FILE] [--shaping FILE.json] [--trace]
//! ```
//!
//! Each FILE writes `<name>.json` (the canonical result), `<name>.metrics.json`
//! (`pages`, `cost_usd`, `latency_ms`, `page_latency_ms`, and `stages`: wall
//! milliseconds per pipeline stage summed over the pages) and one file per
//! requested format, `<name>` being the file's stem. With a single FILE and
//! `--out` ending in `.json`, that path is the canonical result and the
//! metrics go beside it, which is what `ocr-eval run --engine-cmd` expects:
//!
//! ```text
//! ocr-eval run --truth golden --out preds \
//!     --engine-cmd "wellfriend-ocr run {source} --out {out} --mock-truth {doc_dir}"
//! ```
//!
//! Models: by default the provider (key from
//! `WELLFRIEND_OCR_ANTHROPIC_API_KEY_FILE`). `--mock` reads scanned pages with
//! the placeholder model (no key, no network; every measured line reads as
//! a fixed placeholder). `--mock-truth PATH` replays a golden document's
//! truth (`PATH/expected.json`, or PATH itself when it is a file) through
//! the real pipeline: every stage runs, only the model's answers come from
//! the truth. When that truth holds Extract `documents` and no `--mode` is
//! given, the run is in Extract mode and classify, extract and repair are
//! answered from them too. Text layers, spreadsheets and blank pages never call a model.
//! `--calibration FILE` (or `WELLFRIEND_OCR_CONFIDENCE_CALIBRATION_FILE`)
//! applies an `ocr-eval calibrate` table to word confidence. `--languages`
//! passes BCP-47 hints to the transcription prompts (hints only: the result
//! reports the languages the model saw). `--shaping FILE.json` lays out an
//! Extract run's XLSX and CSV as a template's output shaping does
//! (architecture §9.5: columns, rows, dates, separators, currency,
//! metadata): it is checked with `ocr_core::Shaping::parse`, the API's
//! validator, and applied as the worker applies it (`output::shaped`); a Read
//! run refuses it. `--trace`
//! prints each page's stages, cache hits and outcome codes, never document
//! text.
//!
//! Exit codes: 0 every file written, 1 a file could not be read or produced
//! no result, 2 bad usage or no engine.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use ocr_core::{PageImage, PageUnit};
use ocr_intake::{FileKind, IntakeOptions};
use ocr_models::scheduler::CostGuard;
use ocr_render::{OutputFormat, RenderOptions};
use ocr_worker::engine::{DocumentRun, JobOptions, Mode, PageEngine, Quality, RunContext};
use ocr_worker::output;
use ocr_worker::pipeline::{CALIBRATION_ENV, PipelineEngine, load_calibration};
use serde_json::json;

const USAGE: &str = "usage: wellfriend-ocr run FILE... --out DIR|FILE.json [--format f1,f2] [--mode read|extract] \
[--quality fast|standard|high] [--languages de,fr] [--mock | --mock-truth PATH] [--calibration FILE] \
[--tile-min-text-height PX] [--image-long-edge PX] [--password-file F] [--metrics FILE] \
[--shaping FILE.json] [--trace]";
/// Local AI budget per page (micro-USD), the worker's default.
const PAGE_BUDGET_MICRO_USD: u64 = 20_000;

#[derive(Debug, Default)]
struct Args {
    files: Vec<PathBuf>,
    out: PathBuf,
    formats: Vec<String>,
    /// `None`: Read, or Extract when `--mock-truth` replays Extract truth.
    mode: Option<Mode>,
    quality: Quality,
    mock: bool,
    mock_truth: Option<PathBuf>,
    calibration: Option<PathBuf>,
    languages: Vec<String>,
    /// Route overrides for the transcription steps (tuning, quality.md §6).
    tile_min_text_height: Option<f64>,
    image_long_edge: Option<u32>,
    password_file: Option<PathBuf>,
    metrics: Option<PathBuf>,
    /// An output shaping for an Extract run's XLSX and CSV (architecture §9.5).
    shaping: Option<PathBuf>,
    trace: bool,
}

fn parse(argv: &[String]) -> Result<Args, String> {
    let mut it = argv.iter();
    match it.next().map(String::as_str) {
        Some("run") => {}
        _ => return Err(USAGE.into()),
    }
    let mut args = Args::default();
    let mut out = None;
    while let Some(arg) = it.next() {
        let mut value = |name: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match arg.as_str() {
            "--out" => out = Some(PathBuf::from(value("--out")?)),
            "--format" | "--formats" => {
                args.formats = value("--format")?
                    .split(',')
                    .map(|f| f.trim().to_owned())
                    .filter(|f| !f.is_empty())
                    .collect();
                for f in &args.formats {
                    if f != "json" && OutputFormat::parse(f).is_none() {
                        return Err(format!("unknown format {f:?}"));
                    }
                }
            }
            "--mode" => {
                args.mode = Some(Mode::parse(&value("--mode")?).ok_or("--mode is read or extract")?)
            }
            "--quality" => {
                args.quality = Quality::parse(&value("--quality")?)
                    .ok_or("--quality is fast, standard or high")?
            }
            "--password-file" => {
                args.password_file = Some(PathBuf::from(value("--password-file")?))
            }
            "--metrics" => args.metrics = Some(PathBuf::from(value("--metrics")?)),
            "--shaping" => args.shaping = Some(PathBuf::from(value("--shaping")?)),
            "--tile-min-text-height" => {
                args.tile_min_text_height = Some(
                    value("--tile-min-text-height")?
                        .parse()
                        .map_err(|_| "--tile-min-text-height is a number of pixels")?,
                )
            }
            "--image-long-edge" => {
                args.image_long_edge = Some(
                    value("--image-long-edge")?
                        .parse()
                        .map_err(|_| "--image-long-edge is a number of pixels")?,
                )
            }
            "--languages" => {
                args.languages = value("--languages")?
                    .split(',')
                    .map(|l| l.trim().to_owned())
                    .filter(|l| !l.is_empty())
                    .collect();
            }
            "--mock" => args.mock = true,
            "--mock-truth" => args.mock_truth = Some(PathBuf::from(value("--mock-truth")?)),
            "--calibration" => args.calibration = Some(PathBuf::from(value("--calibration")?)),
            "--trace" => args.trace = true,
            "-h" | "--help" => return Err(USAGE.into()),
            flag if flag.starts_with("--") => return Err(format!("unknown option {flag}")),
            file => args.files.push(PathBuf::from(file)),
        }
    }
    args.out = out.ok_or("--out is required")?;
    if args.files.is_empty() {
        return Err("give at least one FILE".into());
    }
    if args.files.len() > 1 && is_json_path(&args.out) {
        return Err("--out FILE.json takes one FILE; give a directory for several".into());
    }
    if args.metrics.is_some() && args.files.len() > 1 {
        return Err("--metrics takes one FILE".into());
    }
    if args.mock_truth.is_some() && args.mock {
        return Err("--mock and --mock-truth are alternatives".into());
    }
    if args.mock_truth.is_some() && args.files.len() > 1 {
        return Err("--mock-truth takes one FILE (the truth is one document's)".into());
    }
    // Without --mode, only --mock-truth with Extract truth runs Extract; that
    // is known once the truth is read (`run_mode`).
    if args.shaping.is_some()
        && (args.mode == Some(Mode::Read) || (args.mode.is_none() && args.mock_truth.is_none()))
    {
        return Err(SHAPING_NEEDS_EXTRACT.into());
    }
    Ok(args)
}

const SHAPING_NEEDS_EXTRACT: &str =
    "--shaping lays out Extract results; this is a Read run (add --mode extract)";

/// The shaping in FILE, checked with the API's validator
/// (`ocr_core::Shaping::parse`), as the worker reads a job's stored shaping.
fn load_shaping(path: &Path) -> Result<serde_json::Value, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("--shaping {}: {e}", path.display()))?;
    let value: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|e| format!("--shaping {}: not JSON: {e}", path.display()))?;
    let shaping = ocr_core::Shaping::parse(&value)
        .map_err(|reason| format!("--shaping {}: {reason}", path.display()))?;
    Ok(shaping.to_value())
}

/// Read or Extract: `--mode`, else Extract when `--mock-truth` replays
/// Extract truth.
fn run_mode(args: &Args, models: &Models) -> Mode {
    let truth_extract = matches!(models, Models::Truth { documents, .. } if !documents.is_empty());
    args.mode.unwrap_or(if truth_extract {
        Mode::Extract
    } else {
        Mode::Read
    })
}

fn is_json_path(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "json")
}

/// Where one file's results go: (directory, name stem, canonical path, metrics path).
fn targets(args: &Args, file: &Path) -> (PathBuf, String, PathBuf, PathBuf) {
    if is_json_path(&args.out) {
        let dir = args.out.parent().map(Path::to_path_buf).unwrap_or_default();
        let stem = args
            .out
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "result".into());
        let metrics = args
            .metrics
            .clone()
            .unwrap_or_else(|| dir.join(format!("{stem}.metrics.json")));
        (dir, stem, args.out.clone(), metrics)
    } else {
        let stem = file
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "result".into());
        let metrics = args
            .metrics
            .clone()
            .unwrap_or_else(|| args.out.join(format!("{stem}.metrics.json")));
        let canonical = args.out.join(format!("{stem}.json"));
        (args.out.clone(), stem, canonical, metrics)
    }
}

/// The stage trace: stages, timings, cache hits and codes; never text.
fn trace(file: &str, run: &DocumentRun) {
    for (page_no, outcome) in &run.pages {
        match outcome {
            Ok(page) => {
                let stages: Vec<String> = page
                    .trace
                    .iter()
                    .map(|s| {
                        let note = s
                            .note
                            .as_deref()
                            .map(|n| format!(" {n}"))
                            .unwrap_or_default();
                        format!(
                            "{} {:.1}ms{}{}",
                            s.stage,
                            s.millis,
                            if s.hit { " hit" } else { "" },
                            note
                        )
                    })
                    .collect();
                let kind = serde_json::to_value(page.page.kind)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default();
                println!(
                    "trace {file} page {page_no} kind={kind} words={} calls={} cost_usd={:.6} stages: {}",
                    page.page.words().count(),
                    page.model_calls,
                    page.cost_micro_usd as f64 / 1e6,
                    stages.join("; ")
                );
            }
            Err(failure) => println!(
                "trace {file} page {page_no} failed code={}",
                failure.code().as_str()
            ),
        }
    }
}

/// The local CLI's provider engine: the reference model fixture on every
/// role (`ocr_models::fixtures`). The CLI is a developer tool and is never
/// deployed; the OCR worker runs the models Admin chooses (QF-6400).
fn reference_engine() -> Result<PipelineEngine, ocr_models::ModelError> {
    let config = ocr_models::presets::ProviderConfig::from_env()?;
    let model = ocr_models::presets::anthropic_model(
        ocr_models::ModelDescriptor::claude_haiku_5_5(),
        config,
    )?;
    let engine = ocr_models::Engine::builder()
        .model(model)
        .routes(ocr_models::fixtures::haiku_routes())
        .build()?;
    Ok(PipelineEngine::new(Arc::new(engine)))
}

/// Applies `--tile-min-text-height` and `--image-long-edge` to every step of
/// the transcription routes (`transcribe`, `consensus_read`) of all tiers,
/// for tuning on the golden set (docs/ocr/quality.md). The route table
/// validates the values.
fn apply_route_overrides(engine: &ocr_models::Engine, args: &Args) -> Result<(), String> {
    if args.tile_min_text_height.is_none() && args.image_long_edge.is_none() {
        return Ok(());
    }
    let mut cfg = engine
        .routes()
        .ok_or("the engine has no route table to override")?
        .to_config();
    for route in &mut cfg.routes {
        if !matches!(
            route.role,
            ocr_models::Role::Transcribe | ocr_models::Role::ConsensusRead
        ) {
            continue;
        }
        for step in &mut route.steps {
            if let Some(t) = args.tile_min_text_height {
                step.tile_min_text_height_px = Some(t);
            }
            if let Some(e) = args.image_long_edge {
                step.image_long_edge = e;
            }
        }
    }
    let table = ocr_models::RouteTable::from_config(cfg).map_err(|e| e.to_string())?;
    engine
        .replace_routes(table)
        .map_err(|e| format!("route overrides: {}", e.detail))
}

/// Per page, its wall time (the `total` stage); per stage, the wall time
/// summed over the pages. A failed page counts as 0 ms.
fn latencies(run: &DocumentRun) -> (Vec<f64>, std::collections::BTreeMap<String, f64>) {
    let mut stages = std::collections::BTreeMap::new();
    let pages = run
        .pages
        .iter()
        .map(|(_, outcome)| {
            let Ok(page) = outcome else { return 0.0 };
            for s in page.trace.iter().filter(|s| s.stage != "total") {
                *stages.entry(s.stage.clone()).or_insert(0.0) += s.millis;
            }
            page.trace
                .iter()
                .find(|s| s.stage == "total")
                .map(|s| s.millis)
                .unwrap_or_else(|| page.trace.iter().map(|s| s.millis).sum())
        })
        .collect();
    (pages, stages)
}

/// Which models read scanned pages.
enum Models {
    /// One engine for every file (the provider or the placeholder model).
    Shared(Arc<dyn PageEngine>),
    /// The truth of one golden document, replayed per file.
    Truth {
        expected: Vec<ocr_core::Page>,
        documents: Vec<ocr_core::ExtractedDocument>,
        calibration: Option<ocr_core::ConfidenceCalibration>,
    },
}

/// Truth pages and Extract documents of `PATH/expected.json`, or of PATH
/// itself when it is a file.
type Truth = (Vec<ocr_core::Page>, Vec<ocr_core::ExtractedDocument>);
fn load_truth(path: &Path) -> Result<Truth, String> {
    let file = if path.is_dir() {
        path.join("expected.json")
    } else {
        path.to_path_buf()
    };
    let bytes = std::fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let pages = ocr_pipeline::testing::parse_expected(&bytes)
        .map_err(|e| format!("{}: {e}", file.display()))?;
    let documents = ocr_pipeline::testing::parse_expected_documents(&bytes)
        .map_err(|e| format!("{}: {e}", file.display()))?;
    Ok((pages, documents))
}

fn build_models(args: &Args) -> Result<Models, String> {
    let calibration_path = args.calibration.clone().or_else(|| {
        std::env::var_os(CALIBRATION_ENV)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    });
    let calibration = calibration_path
        .as_deref()
        .map(load_calibration)
        .transpose()
        .map_err(|e| format!("confidence calibration: {e}"))?;
    if let Some(path) = &args.mock_truth {
        let (expected, documents) = load_truth(path)?;
        return Ok(Models::Truth {
            expected,
            documents,
            calibration,
        });
    }
    let engine = if args.mock {
        PipelineEngine::mock(None)
    } else {
        reference_engine()
    }
    .map_err(|e| format!("{} (use --mock to run without a provider key)", e.detail))?;
    apply_route_overrides(engine.models(), args)?;
    let engine = match &calibration {
        Some(table) => engine.with_calibration(table),
        None => engine,
    };
    Ok(Models::Shared(Arc::new(engine)))
}

async fn run_file(
    args: &Args,
    models: &Models,
    file: &Path,
    password: Option<String>,
    shaping: Option<&serde_json::Value>,
) -> Result<(), String> {
    let started = Instant::now();
    let bytes = std::fs::read(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let display = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (dir, stem, canonical, metrics) = targets(args, file);
    if !dir.as_os_str().is_empty() {
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let is_pdf = ocr_intake::sniff(&bytes) == Some(FileKind::Pdf);
    let (intake_name, intake_password) = (display.clone(), password.clone());
    // The file goes to intake and comes back (kept for a searchable PDF),
    // never held twice.
    let (intake, bytes) = ocr_worker::cpu::run(move || {
        let options = IntakeOptions {
            password: intake_password,
            ..IntakeOptions::default()
        };
        (
            ocr_intake::intake_file(&intake_name, &bytes, &options),
            bytes,
        )
    })
    .await
    .map_err(|e| format!("{display}: {}", e.code.as_str()))?;
    let mut units: Arc<[PageUnit]> = intake
        .map_err(|e| format!("{display}: {}", e.code.as_str()))?
        .units
        .into();
    let mode = run_mode(args, models);
    let options = JobOptions {
        mode,
        quality: args.quality,
        outputs: if args.formats.is_empty() {
            vec!["json".into()]
        } else {
            args.formats.clone()
        },
        languages: args.languages.clone(),
        shaping: shaping.cloned(),
        ..JobOptions::default()
    };
    let cx = RunContext {
        job_id: format!(
            "local_{}",
            stem.chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect::<String>()
        ),
        user_id: None,
        page_count: Some(units.len() as u32),
        budget: Some(Arc::new(CostGuard::new(
            PAGE_BUDGET_MICRO_USD.saturating_mul(units.len().max(1) as u64),
        ))),
        checkpoints: None,
        max_concurrent_pages: 4,
        units: None,
        // The engine carries its own route table (the reference fixture).
        model: None,
    };
    let engine: Arc<dyn PageEngine> = match models {
        Models::Shared(engine) => engine.clone(),
        Models::Truth {
            expected,
            documents,
            calibration,
        } => {
            let settings = ocr_pipeline::PreprocessSettings::default();
            let mut oracle = ocr_pipeline::testing::truth_oracle(expected, &units, &settings)
                .map_err(|e| format!("{display}: --mock-truth: {e}"))?;
            oracle.documents = documents.clone();
            let models = ocr_pipeline::testing::truth_engine(oracle)
                .map_err(|e| format!("{display}: --mock-truth: {}", e.detail))?;
            apply_route_overrides(&models, args).map_err(|e| format!("{display}: {e}"))?;
            let engine = PipelineEngine::new(models);
            Arc::new(match calibration {
                Some(table) => engine.with_calibration(table),
                None => engine,
            })
        }
    };
    let run = engine
        .run_document(units.clone(), &options, &cx)
        .await
        .map_err(|e| format!("{display}: {}", e.code.as_str()))?;
    // The page images move out of the units for rendering (the engine has
    // let go of them); they are copied only if something still shares them.
    let images: std::collections::BTreeMap<u32, PageImage> = match Arc::get_mut(&mut units) {
        Some(owned) => owned
            .iter_mut()
            .filter_map(|u| u.image.take().map(|i| (u.page_no, i)))
            .collect(),
        None => units
            .iter()
            .filter_map(|u| u.image.clone().map(|i| (u.page_no, i)))
            .collect(),
    };
    drop(units);
    if args.trace {
        trace(&display, &run);
    }
    // What the sidecar needs of the page runs; then they go, so the
    // document is the only copy of the pages from here on (it is shared
    // with the renderers, not cloned).
    let (page_latency, stages) = latencies(&run);
    let (n_pages, cost_micro_usd) = (run.pages.len(), run.cost_micro_usd);
    let DocumentRun { mut document, .. } = run;
    // The output shaping and each field's kind, as the worker applies them.
    let render_options = output::shaped(
        &mut document,
        &options,
        RenderOptions {
            base_name: stem.clone(),
            ..RenderOptions::default()
        },
    );
    let document = Arc::new(document);
    // The canonical JSON is written to its file as it is serialized; the
    // other formats are rendered in memory.
    let formats: Vec<OutputFormat> = output::formats(&options.outputs)
        .into_iter()
        .filter(|f| *f != OutputFormat::CanonicalJson)
        .collect();
    let mut pdfs = std::collections::BTreeMap::new();
    if is_pdf && password.is_none() {
        pdfs.insert(0u32, bytes);
    }
    let render_doc = document.clone();
    let canonical_path = canonical.clone();
    let artifacts = ocr_worker::cpu::run(move || {
        let file = std::fs::File::create(&canonical_path).map_err(|e| {
            ocr_core::OcrError::new(
                ocr_core::OcrErrorCode::InternalError,
                format!("{}: {e}", canonical_path.display()),
            )
        })?;
        let mut w = std::io::BufWriter::new(file);
        ocr_render::canonical::write(&render_doc, &mut w)
            .map_err(std::io::Error::from)
            .and_then(|()| std::io::Write::flush(&mut w))
            .map_err(|e| {
                ocr_core::OcrError::new(
                    ocr_core::OcrErrorCode::InternalError,
                    format!("{}: {e}", canonical_path.display()),
                )
            })?;
        if formats.is_empty() {
            return Ok(Vec::new());
        }
        output::render_with(&render_doc, &formats, &images, &pdfs, render_options)
    })
    .await
    .and_then(|r| r)
    .map_err(|e| format!("{display}: rendering failed ({})", e.code.as_str()))?;
    for artifact in artifacts {
        let path = dir.join(&artifact.file_name);
        std::fs::write(&path, &artifact.bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    let sidecar = json!({
        "pages": n_pages,
        "cost_usd": cost_micro_usd as f64 / 1e6,
        "latency_ms": started.elapsed().as_secs_f64() * 1000.0,
        "page_latency_ms": page_latency,
        "stages": stages,
    });
    std::fs::write(
        &metrics,
        serde_json::to_vec_pretty(&sidecar).unwrap_or_default(),
    )
    .map_err(|e| format!("{}: {e}", metrics.display()))?;
    if document.pages.is_empty() {
        return Err(format!("{display}: no page could be read"));
    }
    Ok(())
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let args = match parse(&argv) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(2);
        }
    };
    let models = match build_models(&args) {
        Ok(models) => models,
        Err(message) => {
            eprintln!("no engine: {message}");
            std::process::exit(2);
        }
    };
    let shaping = match args.shaping.as_deref().map(load_shaping).transpose() {
        Ok(shaping) => shaping,
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(2);
        }
    };
    if shaping.is_some() && run_mode(&args, &models) != Mode::Extract {
        eprintln!("{SHAPING_NEEDS_EXTRACT}");
        std::process::exit(2);
    }
    let password = match &args.password_file {
        None => None,
        Some(path) => match std::fs::read_to_string(path) {
            Ok(text) => Some(text.trim_end_matches(['\r', '\n']).to_owned()),
            Err(e) => {
                eprintln!("{}: {e}", path.display());
                std::process::exit(2);
            }
        },
    };
    let mut failed = false;
    for file in &args.files {
        if let Err(message) =
            run_file(&args, &models, file, password.clone(), shaping.as_ref()).await
        {
            eprintln!("{message}");
            failed = true;
        }
    }
    std::process::exit(i32::from(failed));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn arguments_parse_and_refuse_what_cannot_work() {
        let args = parse(&argv("run a.pdf b.png --out out --format json,txt,searchable_pdf --mode extract --quality high --mock --trace")).unwrap();
        assert_eq!(args.files.len(), 2);
        assert_eq!(args.formats, ["json", "txt", "searchable_pdf"]);
        assert_eq!(
            (args.mode, args.quality, args.mock, args.trace),
            (Some(Mode::Extract), Quality::High, true, true)
        );
        assert!(parse(&argv("run a.pdf")).is_err(), "--out is required");
        assert!(parse(&argv("run --out d")).is_err(), "a file is required");
        assert!(parse(&argv("run a.pdf b.pdf --out x.json")).is_err());
        assert!(parse(&argv("run a.pdf --out d --format pptx")).is_err());
        assert!(parse(&argv("read a.pdf --out d")).is_err());
        assert!(parse(&argv("run a.pdf --out d --bogus")).is_err());
        let args = parse(&argv(
            "run g/source.png --out p/g.json --mock-truth g --calibration c.json",
        ))
        .unwrap();
        assert_eq!(
            (args.mock_truth, args.calibration, args.mock),
            (
                Some(PathBuf::from("g")),
                Some(PathBuf::from("c.json")),
                false
            )
        );
        assert!(parse(&argv("run a.png --out d --mock --mock-truth g")).is_err());
        let args = parse(&argv("run a.png --out d --languages de,pt-BR, --mock")).unwrap();
        assert_eq!(args.languages, ["de", "pt-BR"]);
        let args = parse(&argv(
            "run a.png --out d --mock --tile-min-text-height 10 --image-long-edge 1280",
        ))
        .unwrap();
        assert_eq!(
            (args.tile_min_text_height, args.image_long_edge),
            (Some(10.0), Some(1280))
        );
        assert!(parse(&argv("run a.png --out d --tile-min-text-height x")).is_err());
        let engine = PipelineEngine::mock(None).unwrap();
        apply_route_overrides(engine.models(), &args).unwrap();
        let routes = engine.models().routes().unwrap().to_config();
        let t = routes
            .routes
            .iter()
            .find(|r| r.role == ocr_models::Role::Transcribe)
            .unwrap();
        assert_eq!(
            (
                t.steps[0].tile_min_text_height_px,
                t.steps[0].image_long_edge
            ),
            (Some(10.0), 1280)
        );
        let bad = parse(&argv("run a.png --out d --tile-min-text-height 1")).unwrap();
        assert!(
            apply_route_overrides(engine.models(), &bad).is_err(),
            "validated"
        );
        assert!(parse(&argv("run a.png b.png --out d --mock-truth g")).is_err());
    }

    #[test]
    fn a_shaping_needs_an_extract_run_and_passes_the_apis_validator() {
        let args = parse(&argv(
            "run a.png --out d --mock --mode extract --shaping s.json",
        ))
        .unwrap();
        assert_eq!(args.shaping, Some(PathBuf::from("s.json")));
        // --mock-truth may replay Extract truth; the mode is known once it is read.
        assert!(parse(&argv("run a.png --out d --mock-truth g --shaping s.json")).is_ok());
        for refused in [
            "run a.png --out d --mock --shaping s.json",
            "run a.png --out d --mock --mode read --shaping s.json",
        ] {
            assert_eq!(parse(&argv(refused)).unwrap_err(), SHAPING_NEEDS_EXTRACT);
        }
        assert!(parse(&argv("run a.png --out d --shaping")).is_err());
        let dir =
            std::env::temp_dir().join(format!("wf-ocr-cli-shaping-unit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("s.json");
        std::fs::write(
            &file,
            r#"{ "columns": [{ "key": "total", "name": "Total" }], "date_style": "dd/mm/yyyy" }"#,
        )
        .unwrap();
        let loaded = load_shaping(&file).unwrap();
        assert_eq!(
            loaded,
            ocr_core::Shaping::parse(&loaded).unwrap().to_value()
        );
        std::fs::write(&file, r#"{ "colums": [] }"#).unwrap();
        assert!(
            load_shaping(&file)
                .unwrap_err()
                .contains("unknown shaping option")
        );
        std::fs::write(&file, "not json").unwrap();
        assert!(load_shaping(&file).unwrap_err().contains("not JSON"));
        let _ = std::fs::remove_dir_all(&dir);
        // A Read run carries no shaping into the render, as in the worker.
        let options = JobOptions {
            shaping: Some(serde_json::json!({ "grain": "line_item" })),
            ..JobOptions::default()
        };
        let mut doc = ocr_core::OcrDocument {
            job_id: "j".into(),
            engine: ocr_core::EngineVersion::ExtractV1,
            pages: vec![],
            documents: vec![],
            failed_pages: vec![],
            usage: Default::default(),
            shaping: None,
        };
        output::shaped(&mut doc, &options, RenderOptions::default());
        assert!(doc.shaping.is_none());
    }

    #[test]
    fn a_json_out_path_names_the_canonical_file_and_its_sidecar() {
        let args = parse(&argv("run /g/a/source.pdf --out /p/a.json")).unwrap();
        let (dir, stem, canonical, metrics) = targets(&args, Path::new("/g/a/source.pdf"));
        assert_eq!((dir, stem.as_str()), (PathBuf::from("/p"), "a"));
        assert_eq!(
            (canonical, metrics),
            (
                PathBuf::from("/p/a.json"),
                PathBuf::from("/p/a.metrics.json")
            )
        );
        let args = parse(&argv("run /in/scan.png --out /o")).unwrap();
        let (_, stem, canonical, metrics) = targets(&args, Path::new("/in/scan.png"));
        assert_eq!(stem, "scan");
        assert_eq!(
            (canonical, metrics),
            (
                PathBuf::from("/o/scan.json"),
                PathBuf::from("/o/scan.metrics.json")
            )
        );
    }
}
