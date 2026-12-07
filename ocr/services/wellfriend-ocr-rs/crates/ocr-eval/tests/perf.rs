//! Geometry speed on a full A4 page at 300 dpi (2480 x 3508).
//!
//! Run in release mode:
//! `cargo test --release -p ocr-eval --test perf -- --ignored --nocapture`
//! The budget is "well under 2 s" end to end (plan phase B); the test fails
//! above 1 s for the analysis pass.

use std::time::Instant;

use ocr_eval::synth::degrade::Degradation;
use ocr_eval::synth::{FontLibrary, Layout, SynthScript, SynthSpec, generate};
use ocr_vision::{AnalyzeOptions, PreprocessOptions, analyze_page, preprocess};

fn best_of<T>(n: usize, mut f: impl FnMut() -> T) -> (f64, T) {
    let mut best = f64::MAX;
    let mut out = None;
    for _ in 0..n {
        let t = Instant::now();
        let r = f();
        best = best.min(t.elapsed().as_secs_f64());
        out = Some(r);
    }
    (best, out.expect("ran"))
}

#[test]
#[ignore = "timing: run with --release"]
fn a4_at_300_dpi_is_analyzed_well_under_two_seconds() {
    let lib = FontLibrary::load_default();
    for layout in [Layout::TwoColumns, Layout::RuledTable] {
        let clean = generate(&SynthSpec::clean(9, layout, 300.0), &lib).expect("fonts");
        assert_eq!((clean.image.width, clean.image.height), (2480, 3508));
        let (analyze, a) = best_of(3, || analyze_page(&clean.image, &AnalyzeOptions::default()));
        let (raw, _) = best_of(3, || {
            analyze_page(
                &clean.image,
                &AnalyzeOptions {
                    skip_prepare: true,
                    ..AnalyzeOptions::default()
                },
            )
        });
        let skewed = generate(
            &SynthSpec {
                seed: 9,
                layout,
                script: SynthScript::Latin,
                dpi: 300.0,
                degradations: vec![Degradation::Skew { degrees: 3.0 }],
            },
            &lib,
        )
        .expect("fonts");
        let (pre, p) = best_of(2, || {
            preprocess(&skewed.image, &PreprocessOptions::default())
        });
        println!(
            "{layout:?} 2480x3508: analyze (illumination+contrast, binarize, rulings, components, layout, lines, words, checkboxes) {:.0} ms; without illumination {:.0} ms; preprocess (perspective, orientation, deskew) {:.0} ms; {} words, {} lines, {} regions; skew {:.2}",
            analyze * 1000.0,
            raw * 1000.0,
            pre * 1000.0,
            a.words.len(),
            a.lines.len(),
            a.regions.len(),
            p.skew_degrees
        );
        assert!(analyze < 1.0, "{analyze} s");
        assert!(analyze + pre < 2.0, "{} s", analyze + pre);
    }
}
