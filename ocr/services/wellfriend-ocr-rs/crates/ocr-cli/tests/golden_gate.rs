//! The CI stand-in for "the gate runs on the golden set with the mock
//! model": `ocr-eval run` drives the built `wellfriend-ocr` binary over the
//! committed golden example with `--mock-truth {doc_dir}` (every pipeline
//! stage runs; only the model's answers come from the truth), the
//! predictions are scored, and the regression gate compares the score with
//! the committed baseline report.
//!
//! The baseline (`crates/ocr-eval/baselines/golden-example.pipeline-mock-truth.json`)
//! leaves out the latency metrics, which depend on the machine. The gate
//! runs with the ship-target floors: the example's 50–100 dpi pages (an
//! upside-down table at 50 dpi, a blurred form at 50 dpi) must meet them,
//! and the invoice `inv-0001` carries Extract truth, so classify, extract,
//! the checks and repair run end to end on the truth model. When the engine
//! improves, refresh the baseline:
//!
//! ```text
//! ocr-eval run --truth crates/ocr-eval/golden-example --out /tmp/preds --label pipeline-mock-truth \
//!     --engine-cmd "wellfriend-ocr run {source} --out {out} --mock-truth {doc_dir}"
//! ocr-eval score --truth crates/ocr-eval/golden-example --pred /tmp/preds --label pipeline-mock-truth --out report.json
//! # then drop the *latency* fields and the documents' `metrics` and commit it as the baseline
//! ```

use std::path::{Path, PathBuf};

use ocr_eval::compare::{EngineSource, SourceKind};
use ocr_eval::gate::{self, Tolerances};
use ocr_eval::golden::GoldenSet;
use ocr_eval::run::{self, PredictionSource};
use ocr_eval::score::{Report, ScoreOptions};

fn eval_crate() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../ocr-eval")
}

#[test]
fn the_pipeline_with_the_truth_model_passes_the_gate_on_the_golden_example() {
    let set =
        GoldenSet::load(&eval_crate().join("golden-example")).expect("the golden example loads");
    let preds = std::env::temp_dir().join(format!("wf-ocr-golden-gate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&preds);
    let template = format!(
        "{} run {{source}} --out {{out}} --mock-truth {{doc_dir}}",
        env!("CARGO_BIN_EXE_wellfriend-ocr")
    );
    let runs = run::run_engine(&set, &template, &preds).unwrap();
    assert_eq!(runs.len(), set.docs.len());
    for r in &runs {
        assert!(r.ok, "{}: {}", r.id, r.message);
    }

    let label = "pipeline-mock-truth";
    let source = PredictionSource::Engine(EngineSource {
        label: label.into(),
        kind: SourceKind::Canonical,
        dir: preds.clone(),
    });
    let candidate = run::score_set(&set, &source, label, &ScoreOptions::default()).unwrap();
    let all = &candidate.buckets["all"];
    assert_eq!(
        (
            all.documents,
            all.pages,
            all.missing_predictions,
            all.failed_pages
        ),
        (4, 4, 0, 0)
    );
    // Extract ran end to end on the invoice.
    assert_eq!(all.field_exact_match, Some(1.0), "every invoice field");
    assert_eq!(all.line_item_row_match, Some(1.0), "every line item");
    assert_eq!(all.check_pass_rate, Some(1.0), "the checks pass");
    assert_eq!(all.hallucinated_values, Some(0.0));

    let baseline_path = eval_crate().join("baselines/golden-example.pipeline-mock-truth.json");
    let baseline: Report = serde_json::from_slice(&std::fs::read(&baseline_path).unwrap())
        .expect("the baseline is a report");
    assert!(
        baseline
            .buckets
            .values()
            .all(|b| b.page_latency_p50_ms.is_none() && b.doc_latency_p50_ms.is_none()),
        "the committed baseline leaves out machine-dependent latency"
    );
    let tolerances = Tolerances::default_file();
    let outcome = gate::run(&baseline, &candidate, &tolerances, true);
    println!("{}", outcome.render(false));
    assert!(outcome.passed(), "{}", outcome.render(false));
    assert!(
        outcome.checks.len() > 190,
        "every bucket, metric and floor is checked"
    );
    assert!(
        outcome
            .checks
            .iter()
            .any(|c| c.metric == "key_field_exact_match"),
        "the Extract floors are in the gate"
    );
    let _ = std::fs::remove_dir_all(&preds);
}
