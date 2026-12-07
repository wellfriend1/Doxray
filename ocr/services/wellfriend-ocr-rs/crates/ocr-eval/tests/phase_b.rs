//! Phase B exit checks (docs/ocr/rust-engine-plan.md §11) on the synthetic
//! set: deskew error, orientation, binarization ink retention, word
//! segmentation F1, checkboxes and blank pages. Each test prints the
//! measured numbers (`cargo test -p ocr-eval --test phase_b -- --nocapture`).

use std::sync::OnceLock;

use ocr_core::PixelBox;
use ocr_eval::synth::degrade::Degradation;
use ocr_eval::synth::{FontLibrary, Layout, SynthPage, SynthScript, SynthSpec, generate};
use ocr_vision::{
    AnalyzeOptions, Gray, Homography, PreprocessOptions, analyze_page, binarize_auto, box_iou,
    check_blank, prepare_page, preprocess,
};
use rayon::prelude::*;

const DPI: f64 = 200.0;

fn fonts() -> &'static FontLibrary {
    static LIB: OnceLock<FontLibrary> = OnceLock::new();
    LIB.get_or_init(FontLibrary::load_default)
}

fn page(spec: SynthSpec) -> SynthPage {
    generate(&spec, fonts()).expect("repository Latin fonts are present")
}

fn pixel_box(r: [f64; 4]) -> PixelBox {
    PixelBox {
        x0: r[0].floor().max(0.0) as u32,
        y0: r[1].floor().max(0.0) as u32,
        x1: r[2].ceil() as u32,
        y1: r[3].ceil() as u32,
    }
}

/// One-to-one matches at IoU >= 0.5 (greedy by IoU): (true positives, predicted, truth).
fn match_boxes(pred: &[PixelBox], truth: &[PixelBox]) -> (usize, usize, usize) {
    let mut pairs: Vec<(f64, usize, usize)> = Vec::new();
    for (i, p) in pred.iter().enumerate() {
        for (j, t) in truth.iter().enumerate() {
            if p.x0 < t.x1 && t.x0 < p.x1 && p.y0 < t.y1 && t.y0 < p.y1 {
                let iou = box_iou(p, t);
                if iou >= 0.5 {
                    pairs.push((iou, i, j));
                }
            }
        }
    }
    pairs.sort_by(|a, b| b.0.total_cmp(&a.0));
    let (mut used_p, mut used_t) = (vec![false; pred.len()], vec![false; truth.len()]);
    let mut tp = 0;
    for (_, i, j) in pairs {
        if !used_p[i] && !used_t[j] {
            used_p[i] = true;
            used_t[j] = true;
            tp += 1;
        }
    }
    (tp, pred.len(), truth.len())
}

fn f1(tp: usize, pred: usize, truth: usize) -> f64 {
    if pred + truth == 0 {
        1.0
    } else {
        2.0 * tp as f64 / (pred + truth) as f64
    }
}

/// Predicted word boxes on a page, mapped to the clean frame.
fn predicted_words_clean(p: &SynthPage, correct: bool) -> (Vec<PixelBox>, Vec<(PixelBox, bool)>) {
    let (image, to_original) = if correct {
        let pre = preprocess(&p.image, &PreprocessOptions::default());
        (pre.image, pre.to_original)
    } else {
        (p.image.clone(), Homography::IDENTITY)
    };
    let analysis = analyze_page(&image, &AnalyzeOptions::default());
    let back = p
        .to_output
        .inverse()
        .expect("invertible")
        .compose(&to_original);
    let map = |b: PixelBox| {
        let pts = [(b.x0, b.y0), (b.x1, b.y0), (b.x1, b.y1), (b.x0, b.y1)]
            .map(|(x, y)| back.apply(x as f64, y as f64));
        let xs = pts.iter().map(|p| p.0);
        let ys = pts.iter().map(|p| p.1);
        pixel_box([
            xs.clone().fold(f64::MAX, f64::min),
            ys.clone().fold(f64::MAX, f64::min),
            xs.fold(f64::MIN, f64::max),
            ys.fold(f64::MIN, f64::max),
        ])
    };
    let words = analysis.words.iter().map(|w| map(w.bbox)).collect();
    let boxes = analysis
        .checkboxes
        .iter()
        .map(|c| (map(c.bbox), c.selected))
        .collect();
    (words, boxes)
}

fn word_counts(p: &SynthPage, correct: bool) -> (usize, usize, usize) {
    let (pred, _) = predicted_words_clean(p, correct);
    let truth: Vec<PixelBox> = p.clean_word_boxes().into_iter().map(pixel_box).collect();
    match_boxes(&pred, &truth)
}

fn specs(
    layouts: &[Layout],
    per_layout: u64,
    degradations: impl Fn(u64) -> Vec<Degradation>,
) -> Vec<SynthSpec> {
    layouts
        .iter()
        .enumerate()
        .flat_map(|(li, &layout)| {
            let d = &degradations;
            (0..per_layout).map(move |k| {
                let seed = 1000 + li as u64 * 100 + k;
                SynthSpec {
                    seed,
                    layout,
                    script: SynthScript::Latin,
                    dpi: DPI,
                    degradations: d(seed),
                }
            })
        })
        .collect()
}

#[test]
fn binarization_keeps_99_percent_of_text_ink_on_clean_pages() {
    let results: Vec<(Layout, f64, f64)> = specs(&Layout::ALL, 2, |_| vec![])
        .into_par_iter()
        .map(|spec| {
            let p = page(spec.clone());
            let keep = |img: &Gray| {
                let b = binarize_auto(img).binary;
                let total = p.text_ink.data.iter().filter(|&&v| v != 0).count() as f64;
                let kept = p
                    .text_ink
                    .data
                    .iter()
                    .zip(&b.data)
                    .filter(|(t, b)| **t != 0 && **b != 0)
                    .count() as f64;
                kept / total
            };
            (
                spec.layout,
                keep(&p.image),
                keep(&prepare_page(&p.image, None)),
            )
        })
        .collect();
    for (layout, direct, prepared) in &results {
        println!(
            "ink retention {layout:?}: sauvola {:.4}, with illumination+contrast {:.4}",
            direct, prepared
        );
        assert!(
            *direct >= 0.99 && *prepared >= 0.99,
            "{layout:?}: {direct} / {prepared}"
        );
    }
}

#[test]
fn word_segmentation_f1_on_clean_pages() {
    let all: Vec<(Layout, (usize, usize, usize))> = specs(&Layout::ALL, 3, |_| vec![])
        .into_par_iter()
        .map(|s| (s.layout, word_counts(&page(s.clone()), false)))
        .collect();
    let (mut tp, mut np, mut nt) = (0, 0, 0);
    for layout in Layout::ALL {
        let (a, b, c) = all
            .iter()
            .filter(|r| r.0 == layout)
            .fold((0, 0, 0), |acc, r| {
                (acc.0 + r.1.0, acc.1 + r.1.1, acc.2 + r.1.2)
            });
        println!(
            "word F1 clean {layout:?}: {:.4} ({a} matched, {b} predicted, {c} truth)",
            f1(a, b, c)
        );
        assert!(f1(a, b, c) >= 0.97, "{layout:?}");
        tp += a;
        np += b;
        nt += c;
    }
    println!("word F1 clean, all layouts: {:.4}", f1(tp, np, nt));
}

#[test]
fn word_segmentation_f1_on_degraded_pages_is_reported() {
    let profiles: Vec<(&str, Vec<Degradation>)> = vec![
        (
            "noise+jpeg",
            vec![
                Degradation::Noise { sigma: 10.0 },
                Degradation::Jpeg { quality: 40 },
            ],
        ),
        ("blur", vec![Degradation::Blur { sigma: 1.0 }]),
        ("skew 5", vec![Degradation::Skew { degrees: 5.0 }]),
        ("rotate 90", vec![Degradation::Rotate { degrees: 90 }]),
        (
            "perspective",
            vec![Degradation::Perspective { strength: 0.7 }],
        ),
        (
            "illumination",
            vec![Degradation::Illumination { strength: 0.45 }],
        ),
        (
            "low contrast",
            vec![Degradation::LowContrast {
                ink: 130,
                paper: 215,
            }],
        ),
        (
            "combined",
            vec![
                Degradation::Skew { degrees: -3.0 },
                Degradation::Noise { sigma: 8.0 },
                Degradation::Blur { sigma: 0.8 },
                Degradation::Jpeg { quality: 50 },
            ],
        ),
    ];
    let mut overall = (0, 0, 0);
    for (name, degr) in &profiles {
        let r: Vec<(usize, usize, usize)> = specs(&Layout::ALL, 1, |_| degr.clone())
            .into_par_iter()
            .map(|s| word_counts(&page(s), true))
            .collect();
        let (a, b, c) = r
            .iter()
            .fold((0, 0, 0), |acc, r| (acc.0 + r.0, acc.1 + r.1, acc.2 + r.2));
        println!(
            "word F1 degraded [{name}]: {:.4} ({a}/{b}/{c})",
            f1(a, b, c)
        );
        overall = (overall.0 + a, overall.1 + b, overall.2 + c);
        assert!(f1(a, b, c) >= 0.80, "{name}: degraded F1 collapsed");
    }
    println!(
        "word F1 degraded, all profiles: {:.4}",
        f1(overall.0, overall.1, overall.2)
    );
}

#[test]
fn deskew_error_is_under_a_fifth_of_a_degree() {
    // Off the 0.05-degree search grid on purpose; every other page also noisy.
    let angles = [
        -6.97, -5.23, -3.31, -1.68, -0.62, -0.13, 0.37, 1.12, 2.93, 4.41, 6.08, 6.99, -4.77, 3.58,
        5.52,
    ];
    let layouts = [
        Layout::SingleColumn,
        Layout::TwoColumns,
        Layout::RuledTable,
        Layout::Form,
        Layout::BorderlessTable,
    ];
    let errors: Vec<(f64, Layout, f64)> = angles
        .par_iter()
        .enumerate()
        .map(|(i, &a)| {
            let layout = layouts[i % layouts.len()];
            let mut degradations = vec![Degradation::Skew { degrees: a }];
            if i % 2 == 1 {
                degradations.extend([
                    Degradation::Noise { sigma: 8.0 },
                    Degradation::Jpeg { quality: 50 },
                ]);
            }
            let p = page(SynthSpec {
                seed: 50 + i as u64,
                layout,
                script: SynthScript::Latin,
                dpi: DPI,
                degradations,
            });
            let pre = preprocess(
                &p.image,
                &PreprocessOptions {
                    perspective: false,
                    ..PreprocessOptions::default()
                },
            );
            assert_eq!(pre.rotation, 0, "{a} {layout:?}");
            (a, layout, (pre.skew_degrees - a).abs())
        })
        .collect();
    let worst = errors.iter().map(|e| e.2).fold(0.0, f64::max);
    for (a, l, e) in &errors {
        println!("deskew {a:+.2} deg {l:?}: error {e:.3}");
    }
    println!(
        "deskew worst error {worst:.3} deg, mean {:.3}",
        errors.iter().map(|e| e.2).sum::<f64>() / errors.len() as f64
    );
    assert!(worst < 0.2, "worst {worst}");
}

#[test]
fn orientation_is_corrected_on_rotated_pages() {
    let cases: Vec<(u16, Layout, u64)> = [90u16, 180, 270]
        .iter()
        .flat_map(|&d| {
            Layout::ALL
                .iter()
                .enumerate()
                .map(move |(i, &l)| (d, l, 70 + i as u64 + d as u64))
        })
        .collect();
    let results: Vec<(u16, Layout, u16, f64)> = cases
        .par_iter()
        .map(|&(d, l, seed)| {
            let p = page(SynthSpec {
                seed,
                layout: l,
                script: SynthScript::Latin,
                dpi: DPI,
                degradations: vec![Degradation::Rotate { degrees: d }],
            });
            let pre = preprocess(
                &p.image,
                &PreprocessOptions {
                    perspective: false,
                    ..PreprocessOptions::default()
                },
            );
            (
                d,
                l,
                pre.rotation,
                pre.orientation.map(|o| o.confidence).unwrap_or(0.0),
            )
        })
        .collect();
    let mut wrong = 0;
    for (d, l, got, conf) in &results {
        let want = (360 - d) % 360;
        println!("rotated {d}: {l:?} -> turn {got} (want {want}), confidence {conf:.2}");
        wrong += (*got != want) as usize;
    }
    assert_eq!(wrong, 0);
    // Upright pages stay upright.
    for (i, l) in Layout::ALL.iter().enumerate() {
        let p = page(SynthSpec::clean(90 + i as u64, *l, DPI));
        assert_eq!(
            preprocess(&p.image, &PreprocessOptions::default()).rotation,
            0,
            "{l:?}"
        );
    }
}

#[test]
fn checkboxes_are_found_with_their_state() {
    let (mut found, mut state_ok, mut truth_n, mut extra) = (0, 0, 0, 0);
    for seed in 0..4u64 {
        for degr in [
            vec![],
            vec![
                Degradation::Noise { sigma: 8.0 },
                Degradation::Jpeg { quality: 60 },
            ],
        ] {
            let p = page(SynthSpec {
                seed: 300 + seed,
                layout: Layout::Form,
                script: SynthScript::Latin,
                dpi: DPI,
                degradations: degr,
            });
            let (_, boxes) = predicted_words_clean(&p, false);
            let truth: Vec<(PixelBox, bool)> = p
                .clean
                .checkboxes
                .iter()
                .map(|c| (pixel_box(c.rect), c.selected))
                .collect();
            truth_n += truth.len();
            let mut matched = vec![false; boxes.len()];
            for (t, sel) in &truth {
                if let Some(i) = boxes.iter().position(|(b, _)| box_iou(b, t) >= 0.5) {
                    matched[i] = true;
                    found += 1;
                    state_ok += (boxes[i].1 == *sel) as usize;
                }
            }
            for (i, m) in matched.iter().enumerate() {
                if !m {
                    println!("false checkbox on form seed {}: {:?}", 300 + seed, boxes[i]);
                    extra += 1;
                }
            }
        }
    }
    println!(
        "checkboxes: {found}/{truth_n} found, {state_ok} with the right state, {extra} false detections"
    );
    assert_eq!(found, truth_n);
    assert_eq!(state_ok, truth_n);
    assert_eq!(extra, 0);
}

#[test]
fn blank_detection_separates_blank_from_sparse_pages() {
    use ocr_eval::synth::degrade::apply;
    use ocr_eval::synth::rng::Rng;
    for seed in 0..4u64 {
        // Blank paper under uneven light with scanner noise and JPEG.
        let paper = Gray::new(1654, 2339);
        let (img, _) = apply(
            paper,
            &[
                Degradation::Illumination { strength: 0.4 },
                Degradation::Noise { sigma: 9.0 },
                Degradation::Jpeg { quality: 50 },
            ],
            &mut Rng::new(seed),
        );
        let r = check_blank(&img);
        println!(
            "blank paper {seed}: ink {:.5}, marks {}",
            r.ink_fraction, r.marks
        );
        assert!(r.blank, "{r:?}");
    }
    // A clean text page and a page with a single short line are not blank.
    let text = page(SynthSpec::clean(400, Layout::SingleColumn, DPI));
    assert!(!check_blank(&text.image).blank);
    let mut sparse = Gray::new(1654, 2339);
    for y in 0..60 {
        for x in 0..sparse.width {
            let v = text.image.get(x, 160 + y);
            sparse.set(x, 1100 + y, v);
        }
    }
    let r = check_blank(&sparse);
    println!(
        "one title line: ink {:.5}, marks {}",
        r.ink_fraction, r.marks
    );
    assert!(r.ink_fraction < 0.005 && !r.blank, "{r:?}");
}

#[test]
fn standard_set_at_150_and_300_dpi_is_reported() {
    use ocr_eval::synth::standard_set;
    for (dpi, count) in [(150.0, 45usize), (300.0, 10)] {
        let specs = standard_set(count, 7, dpi, fonts());
        // Latin pages are the exit check; Devanagari and Arabic pages (system
        // fonts, when present) are reported only.
        let r: Vec<(bool, bool, (usize, usize, usize))> = specs
            .into_par_iter()
            .filter_map(|s| {
                generate(&s, fonts()).map(|p| {
                    (
                        p.spec.script == SynthScript::Latin,
                        p.spec.is_clean(),
                        word_counts(&p, true),
                    )
                })
            })
            .collect();
        let other = r.iter().filter(|x| !x.0).fold((0, 0, 0), |acc, x| {
            (acc.0 + x.2.0, acc.1 + x.2.1, acc.2 + x.2.2)
        });
        if other.2 > 0 {
            println!(
                "standard set @{dpi} dpi, non-Latin pages (report only): word F1 {:.4} ({}/{}/{})",
                f1(other.0, other.1, other.2),
                other.0,
                other.1,
                other.2
            );
        }
        for clean in [true, false] {
            let (a, b, c) = r
                .iter()
                .filter(|x| x.0 && x.1 == clean)
                .fold((0, 0, 0), |acc, x| {
                    (acc.0 + x.2.0, acc.1 + x.2.1, acc.2 + x.2.2)
                });
            println!(
                "standard set @{dpi} dpi, {} pages: word F1 {:.4} ({a}/{b}/{c})",
                if clean { "clean" } else { "degraded" },
                f1(a, b, c)
            );
            assert!(
                f1(a, b, c) >= if clean { 0.97 } else { 0.9 },
                "{dpi} {clean}"
            );
        }
    }
}

#[test]
fn headline_and_baseline_scripts_orient_with_a_hint() {
    use ocr_vision::UpDownHint;
    for (script, hint) in [
        (SynthScript::Devanagari, UpDownHint::Headline),
        (SynthScript::Arabic, UpDownHint::Baseline),
    ] {
        if !fonts().has_script(script) {
            println!("{script:?}: no font installed, skipped");
            continue;
        }
        for degrees in [0u16, 180] {
            let degradations = if degrees == 0 {
                vec![]
            } else {
                vec![Degradation::Rotate { degrees }]
            };
            let p = page(SynthSpec {
                seed: 600,
                layout: Layout::SingleColumn,
                script,
                dpi: DPI,
                degradations,
            });
            let auto = preprocess(
                &p.image,
                &PreprocessOptions {
                    perspective: false,
                    ..PreprocessOptions::default()
                },
            );
            let hinted = preprocess(
                &p.image,
                &PreprocessOptions {
                    perspective: false,
                    updown_hint: hint,
                    ..PreprocessOptions::default()
                },
            );
            println!(
                "{script:?} turned {degrees}: auto {} (confidence {:.2}), hinted {}",
                auto.rotation,
                auto.orientation.map(|o| o.confidence).unwrap_or(0.0),
                hinted.rotation
            );
            assert_eq!(hinted.rotation, degrees, "{script:?}");
            // Without a hint an upright page is never turned.
            if degrees == 0 {
                assert_eq!(auto.rotation, 0, "{script:?}");
            }
        }
    }
}

#[test]
fn headline_pages_orient_without_a_hint_at_every_resolution() {
    // Devanagari read upside down by the ascender cue at every resolution
    // and was always sent to the model; the headlines now decide, and with
    // six or more agreeing they are trusted even on a 4x upscale (50 dpi).
    if !fonts().has_script(SynthScript::Devanagari) {
        println!("Devanagari: no font installed, skipped");
        return;
    }
    for dpi in [200.0, 100.0, 50.0] {
        for degrees in [0u16, 90, 180, 270] {
            let degradations = if degrees == 0 {
                vec![]
            } else {
                vec![Degradation::Rotate { degrees }]
            };
            let p = page(SynthSpec {
                seed: 600,
                layout: Layout::SingleColumn,
                script: SynthScript::Devanagari,
                dpi,
                degradations,
            });
            let out = preprocess(
                &p.image,
                &PreprocessOptions {
                    perspective: false,
                    ..PreprocessOptions::default()
                },
            );
            let o = out.orientation.expect("measured");
            println!(
                "Devanagari @{dpi} turned {degrees}: rotation {} confidence {:.2} headlines {} corroborated {}",
                out.rotation, o.confidence, o.updown.headline_lines, o.corroborated
            );
            assert_eq!(
                out.rotation,
                (360 - degrees) % 360,
                "@{dpi} turned {degrees}"
            );
            assert!(o.confidence >= 0.5, "@{dpi} turned {degrees}: {o:?}");
        }
    }
}
