//! Model calls, image bytes and estimated input tokens per page for golden
//! documents, run through the real pipeline with the truth model (as
//! `wellfriend-ocr run --mock-truth` does), so cost changes can be measured:
//!
//! ```text
//! cargo run -p ocr-cli --example model_cost -- crates/ocr-eval/golden-example/*
//! ```
//!
//! Prints one line per document (calls by role, image bytes, the largest
//! image edge, estimated input tokens) and the totals per page.
//!
//! Forced misbehaviour, to measure the recovery paths:
//! - `WF_COST_TRUNCATE=1`: transcriptions list only 40 % of the regions
//!   (a complete but short reply; `Behaviour::Truncate`);
//! - `WF_COST_OUTPUT_CAP=N`: transcriptions holding more than N words stop
//!   at the output cap (`Behaviour::OutputCap`);
//! - `WF_COST_STRONG=1`: a second model step on the transcribe, reread and
//!   table chains (`testing::routes(true)`), which never misbehaves.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use ocr_intake::IntakeOptions;
use ocr_models::{Engine, MockModel, ModelDescriptor, ProviderKind, RecordingSleeper};
use ocr_pipeline::testing::Behaviour;
use ocr_worker::engine::{JobOptions, Mode, PageEngine, RunContext};
use ocr_worker::pipeline::PipelineEngine;

#[derive(Default, Clone)]
struct Tally {
    calls: u64,
    by_role: BTreeMap<String, u64>,
    image_bytes: u64,
    images: u64,
    max_edge: u32,
    input_tokens: u64,
    /// Expected words found in the result (multiset), and expected words.
    words_found: u64,
    words_expected: u64,
    /// Pages flagged `truncated`.
    truncated_pages: u64,
}

impl Tally {
    fn add(&mut self, o: &Tally) {
        self.calls += o.calls;
        for (k, v) in &o.by_role {
            *self.by_role.entry(k.clone()).or_default() += v;
        }
        self.image_bytes += o.image_bytes;
        self.images += o.images;
        self.max_edge = self.max_edge.max(o.max_edge);
        self.input_tokens += o.input_tokens;
        self.words_found += o.words_found;
        self.words_expected += o.words_expected;
        self.truncated_pages += o.truncated_pages;
    }

    fn recall(&self) -> f64 {
        self.words_found as f64 / self.words_expected.max(1) as f64
    }
}

async fn run_doc(dir: &Path) -> Result<(usize, Tally), String> {
    let source = std::fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.file_stem().is_some_and(|s| s == "source"))
        .ok_or("no source file")?;
    let bytes = std::fs::read(&source).map_err(|e| e.to_string())?;
    let expected = std::fs::read(dir.join("expected.json")).map_err(|e| e.to_string())?;
    let pages = ocr_pipeline::testing::parse_expected(&expected)?;
    let documents = ocr_pipeline::testing::parse_expected_documents(&expected)?;
    let name = source.file_name().unwrap().to_string_lossy().into_owned();
    let units = ocr_intake::intake_file(&name, &bytes, &IntakeOptions::default())
        .map_err(|e| e.code.as_str().to_owned())?
        .units;
    let settings = ocr_pipeline::PreprocessSettings::default();
    let mut oracle = ocr_pipeline::testing::truth_oracle(&pages, &units, &settings)?;
    oracle.documents = documents.clone();
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    if env("WF_COST_TRUNCATE").is_some() {
        oracle.behaviours.push(Behaviour::Truncate {
            model: "mock/haiku".into(),
        });
    }
    if let Some(words) = env("WF_COST_OUTPUT_CAP").and_then(|v| v.parse().ok()) {
        oracle.behaviours.push(Behaviour::OutputCap {
            model: "mock/haiku".into(),
            words,
        });
    }
    let strong = env("WF_COST_STRONG").is_some();
    let oracle = Arc::new(oracle);
    let tally = Arc::new(Mutex::new(Tally::default()));
    let counted = |key: &str| {
        let mut d = ModelDescriptor::claude_haiku_5_5();
        d.key = key.into();
        d.provider = ProviderKind::Mock;
        let (o, t, k) = (oracle.clone(), tally.clone(), key.to_owned());
        Arc::new(MockModel::new(d).with_fallback(move |req, _| {
            let mut t = t.lock().unwrap();
            t.calls += 1;
            *t.by_role.entry(req.role.as_str().to_owned()).or_default() += 1;
            for i in req.images() {
                t.images += 1;
                t.image_bytes += i.bytes.len() as u64;
                t.max_edge = t.max_edge.max(i.long_edge());
            }
            t.input_tokens += req.estimate_input_tokens();
            o.reply(req, &k)
        }))
    };
    let models = Arc::new(
        Engine::builder()
            .model(counted("mock/haiku"))
            .model(counted("mock/strong"))
            .routes(ocr_pipeline::testing::routes(strong))
            .sleeper(Arc::new(RecordingSleeper::default()))
            .build()
            .map_err(|e| e.detail)?,
    );
    let engine = PipelineEngine::new(models);
    let n = units.len();
    let options = JobOptions {
        mode: if documents.is_empty() {
            Mode::Read
        } else {
            Mode::Extract
        },
        ..JobOptions::default()
    };
    let cx = RunContext {
        job_id: "cost".into(),
        user_id: None,
        page_count: Some(n as u32),
        budget: None,
        checkpoints: None,
        max_concurrent_pages: 4,
        units: None,
        model: None,
    };
    let run = engine
        .run_document(units.into(), &options, &cx)
        .await
        .map_err(|e| e.code.as_str().to_owned())?;
    let mut t = tally.lock().unwrap().clone();
    for want in &pages {
        let mut left: BTreeMap<String, u64> = BTreeMap::new();
        if let Some(got) = run
            .document
            .pages
            .iter()
            .find(|p| p.page_no == want.page_no)
        {
            for w in got.text().split_whitespace() {
                *left.entry(w.to_owned()).or_default() += 1;
            }
            if got.flags.contains(&ocr_core::PageFlag::Truncated) {
                t.truncated_pages += 1;
            }
        }
        for w in want.text().split_whitespace() {
            t.words_expected += 1;
            if let Some(n) = left.get_mut(w).filter(|n| **n > 0) {
                *n -= 1;
                t.words_found += 1;
            }
        }
    }
    Ok((n, t))
}

#[tokio::main]
async fn main() {
    let mut total = Tally::default();
    let mut pages = 0usize;
    for arg in std::env::args().skip(1) {
        let dir = Path::new(&arg);
        match run_doc(dir).await {
            Ok((n, t)) => {
                println!(
                    "{}: pages={n} calls={} {:?} images={} image_bytes={} max_edge={} input_tokens~{} recall={:.4} truncated_pages={}",
                    dir.display(),
                    t.calls,
                    t.by_role,
                    t.images,
                    t.image_bytes,
                    t.max_edge,
                    t.input_tokens,
                    t.recall(),
                    t.truncated_pages
                );
                pages += n;
                total.add(&t);
            }
            Err(e) => println!("{}: {e}", dir.display()),
        }
    }
    let p = pages.max(1) as f64;
    println!(
        "TOTAL pages={pages} calls={} ({:.2}/page) {:?} image_bytes={} ({:.0}/page) input_tokens~{} ({:.0}/page) recall={:.4} truncated_pages={}",
        total.calls,
        total.calls as f64 / p,
        total.by_role,
        total.image_bytes,
        total.image_bytes as f64 / p,
        total.input_tokens,
        total.input_tokens as f64 / p,
        total.recall(),
        total.truncated_pages
    );
}
