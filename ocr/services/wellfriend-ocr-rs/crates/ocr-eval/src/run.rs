//! Running an engine over the golden set and scoring a prediction source.
//!
//! `ocr-eval run` either executes an engine command once per golden
//! document ([`run_engine`]; the pipeline's is `wellfriend-ocr run`) or
//! reads predictions an engine already wrote to a directory. Either
//! way the predictions are canonical JSON files `<out>/<doc-id>.json`, and
//! scoring never links the pipeline: it only reads those files.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use serde_json::{Map, json};

use crate::compare::{self, EngineSource};
use crate::golden::{GoldenSet, Prediction, RunMetrics, mock_prediction};
use crate::score::{Report, ScoreOptions, score_document};

/// Where predictions come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PredictionSource {
    /// The truth replayed as the prediction (the mock engine).
    Mock,
    Engine(EngineSource),
}

impl PredictionSource {
    pub fn label(&self) -> String {
        match self {
            PredictionSource::Mock => "mock".into(),
            PredictionSource::Engine(e) => e.label.clone(),
        }
    }

    fn load(&self, doc: &crate::golden::GoldenDoc) -> Result<Option<Prediction>, String> {
        match self {
            PredictionSource::Mock => Ok(Some(mock_prediction(doc))),
            PredictionSource::Engine(e) => compare::load(e, doc),
        }
    }
}

/// Prediction files in a directory whose id is not in the golden set.
pub fn stray_predictions(set: &GoldenSet, dir: &Path) -> Vec<String> {
    let ids: BTreeSet<&str> = set.docs.iter().map(|d| d.id.as_str()).collect();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return vec![];
    };
    let mut stray: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let id = name
                .strip_suffix(".metrics.json")
                .or_else(|| name.strip_suffix(".json"))
                .unwrap_or(&name)
                .to_string();
            (!ids.contains(id.as_str())).then_some(name)
        })
        .collect();
    stray.sort();
    stray
}

/// Scores every golden document against a prediction source. A missing
/// prediction scores as an empty result; an unreadable one is an error.
pub fn score_set(
    set: &GoldenSet,
    source: &PredictionSource,
    label: &str,
    opts: &ScoreOptions,
) -> Result<Report, String> {
    let mut docs = Vec::new();
    let mut errors = Vec::new();
    for doc in &set.docs {
        match source.load(doc) {
            Ok(pred) => docs.push(score_document(doc, pred.as_ref(), opts)),
            Err(e) => errors.push(e),
        }
    }
    if errors.is_empty() {
        Ok(Report::build(label, opts, docs))
    } else {
        Err(errors.join("\n"))
    }
}

/// Calibration samples: each predicted word's raw confidence and whether it
/// is correct, over every golden page.
pub fn calibration_samples(
    set: &GoldenSet,
    source: &PredictionSource,
    opts: &ScoreOptions,
) -> Result<Vec<(f32, bool)>, String> {
    use crate::score::words::{page_words, word_outcomes};
    let mut samples = Vec::new();
    for doc in &set.docs {
        let Some(pred) = source.load(doc)? else {
            continue;
        };
        for page in &pred.content.pages {
            let truth = page_words(doc.expected.page(page.page_no));
            let words = page_words(Some(page));
            samples.extend(word_outcomes(
                &truth,
                &words,
                opts.case_fold,
                opts.iou_threshold,
            ));
        }
    }
    Ok(samples)
}

/// Fit metadata describing where calibration samples came from.
pub fn calibration_metadata(
    set: &GoldenSet,
    source: &PredictionSource,
    opts: &ScoreOptions,
) -> Map<String, serde_json::Value> {
    let mut m = Map::new();
    m.insert("golden_documents".into(), json!(set.docs.len()));
    m.insert("predictions".into(), json!(source.label()));
    m.insert("iou_threshold".into(), json!(opts.iou_threshold));
    m.insert("case_fold".into(), json!(opts.case_fold));
    m
}

/// The outcome of running an engine command on one document.
#[derive(Clone, Debug, PartialEq)]
pub struct EngineRun {
    pub id: String,
    pub ok: bool,
    pub millis: f64,
    pub message: String,
}

/// Splits an engine command template into arguments and fills the
/// placeholders `{source}` (the golden source file), `{out}` (the
/// prediction file to write), `{metrics}` (the optional sidecar path),
/// `{id}` and `{doc_dir}`. Arguments are split on whitespace; no shell is
/// involved.
pub fn engine_args(
    template: &str,
    source: &Path,
    out: &Path,
    metrics: &Path,
    id: &str,
    doc_dir: &Path,
) -> Vec<String> {
    template
        .split_whitespace()
        .map(|a| {
            a.replace("{source}", &source.to_string_lossy())
                .replace("{out}", &out.to_string_lossy())
                .replace("{metrics}", &metrics.to_string_lossy())
                .replace("{id}", id)
                .replace("{doc_dir}", &doc_dir.to_string_lossy())
        })
        .collect()
}

/// Runs the engine command once per golden document, sequentially, writing
/// predictions to `out_dir/<id>.json`. When the engine writes no metrics
/// sidecar, one with the measured wall time is written.
pub fn run_engine(
    set: &GoldenSet,
    template: &str,
    out_dir: &Path,
) -> Result<Vec<EngineRun>, String> {
    std::fs::create_dir_all(out_dir).map_err(|e| format!("{}: {e}", out_dir.display()))?;
    if template.split_whitespace().next().is_none() {
        return Err("empty engine command".into());
    }
    let mut runs = Vec::new();
    for doc in &set.docs {
        let out: PathBuf = out_dir.join(format!("{}.json", doc.id));
        let metrics: PathBuf = out_dir.join(format!("{}.metrics.json", doc.id));
        let _ = std::fs::remove_file(&out);
        let _ = std::fs::remove_file(&metrics);
        let args = engine_args(template, &doc.source, &out, &metrics, &doc.id, &doc.dir);
        let started = Instant::now();
        let status = Command::new(&args[0]).args(&args[1..]).status();
        let millis = started.elapsed().as_secs_f64() * 1000.0;
        let (ok, message) = match status {
            Ok(s) if s.success() && out.is_file() => (true, String::new()),
            Ok(s) if s.success() => (false, format!("exited 0 but wrote no {}", out.display())),
            Ok(s) => (false, format!("exited with {s}")),
            Err(e) => (false, format!("cannot start {:?}: {e}", args[0])),
        };
        if ok && !metrics.exists() {
            let m = RunMetrics {
                latency_ms: Some(millis),
                ..Default::default()
            };
            std::fs::write(
                &metrics,
                serde_json::to_vec_pretty(&m).map_err(|e| e.to_string())?,
            )
            .map_err(|e| format!("{}: {e}", metrics.display()))?;
        }
        runs.push(EngineRun {
            id: doc.id.clone(),
            ok,
            millis,
            message,
        });
    }
    Ok(runs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_command_placeholders_are_filled_without_a_shell() {
        let args = engine_args(
            "wf-ocr-cli read --input {source} --output {out} --job {id}",
            Path::new("/g/a/source.pdf"),
            Path::new("/p/a.json"),
            Path::new("/p/a.metrics.json"),
            "a",
            Path::new("/g/a"),
        );
        assert_eq!(
            args,
            [
                "wf-ocr-cli",
                "read",
                "--input",
                "/g/a/source.pdf",
                "--output",
                "/p/a.json",
                "--job",
                "a"
            ]
        );
    }
}
