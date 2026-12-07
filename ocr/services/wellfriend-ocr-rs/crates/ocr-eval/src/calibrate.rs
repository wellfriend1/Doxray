//! Confidence calibration (plan §6.9): isotonic regression from raw word
//! confidence to the probability that the word is correct.
//!
//! Samples come from a scoring run: every predicted word with its raw
//! confidence, correct when it is matched to a truth word with IoU at or
//! above the threshold and equal normalized text (spurious words are
//! incorrect). The pool-adjacent-violators algorithm fits a non-decreasing
//! step function; its blocks become `[raw, calibrated]` breakpoints (both
//! ends of each block), which the pipeline interpolates linearly
//! (`ocr_core::ConfidenceCalibration`).
//!
//! Calibration quality is the expected calibration error (ECE): words are
//! put in equal-width confidence bins and `ECE = Σ (n_b / N) · |accuracy_b −
//! mean confidence_b|`. It is reported before and after on the fitting data,
//! and on a held-out fifth of the samples (every fifth sample) with the map
//! fitted on the other four fifths.

use ocr_core::ConfidenceCalibration;
use serde_json::{Map, Value, json};

/// One PAV block: the raw-confidence range it covers and its mean.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IsoBlock {
    pub lo: f64,
    pub hi: f64,
    pub value: f64,
    pub weight: f64,
}

/// Pool adjacent violators over `(raw, correct)` samples. Equal raw values
/// are pooled first, so blocks cover disjoint, increasing raw ranges.
pub fn pav(samples: &[(f32, bool)]) -> Vec<IsoBlock> {
    let mut points: Vec<(f64, bool)> = samples
        .iter()
        .filter(|s| s.0.is_finite())
        .map(|&(r, c)| (f64::from(r.clamp(0.0, 1.0)), c))
        .collect();
    points.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut blocks: Vec<IsoBlock> = Vec::new();
    let mut i = 0;
    while i < points.len() {
        let x = points[i].0;
        let (mut sum, mut n) = (0.0, 0.0);
        while i < points.len() && points[i].0 == x {
            sum += f64::from(u8::from(points[i].1));
            n += 1.0;
            i += 1;
        }
        blocks.push(IsoBlock {
            lo: x,
            hi: x,
            value: sum / n,
            weight: n,
        });
        while blocks.len() >= 2 && blocks[blocks.len() - 2].value > blocks[blocks.len() - 1].value {
            let b = blocks.pop().expect("two blocks");
            let a = blocks.last_mut().expect("two blocks");
            let w = a.weight + b.weight;
            a.value = (a.value * a.weight + b.value * b.weight) / w;
            a.weight = w;
            a.hi = b.hi;
        }
    }
    blocks
}

/// Breakpoints from PAV blocks: each block's low and high end at its value.
pub fn breakpoints(blocks: &[IsoBlock]) -> Vec<[f32; 2]> {
    let mut out: Vec<[f32; 2]> = Vec::new();
    for b in blocks {
        for x in [b.lo, b.hi] {
            let p = [x as f32, b.value.clamp(0.0, 1.0) as f32];
            match out.last() {
                Some(last) if last[0] >= p[0] => {}
                _ => out.push(p),
            }
        }
    }
    out
}

/// Expected calibration error over equal-width bins.
pub fn ece(samples: &[(f64, bool)], bins: usize) -> f64 {
    let bins = bins.max(1);
    let mut acc = vec![(0.0f64, 0.0f64, 0u64); bins];
    for &(p, c) in samples {
        let p = if p.is_finite() {
            p.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let b = ((p * bins as f64) as usize).min(bins - 1);
        acc[b].0 += p;
        acc[b].1 += f64::from(u8::from(c));
        acc[b].2 += 1;
    }
    let n = samples.len().max(1) as f64;
    acc.iter()
        .filter(|b| b.2 > 0)
        .map(|b| (b.2 as f64 / n) * ((b.1 - b.0) / b.2 as f64).abs())
        .sum()
}

fn table(points: Vec<[f32; 2]>, metadata: Map<String, Value>) -> ConfidenceCalibration {
    ConfidenceCalibration {
        format: ConfidenceCalibration::FORMAT.into(),
        version: ConfidenceCalibration::VERSION,
        method: "isotonic-pav".into(),
        breakpoints: points,
        metadata,
    }
}

fn eval(t: &ConfidenceCalibration, samples: &[(f32, bool)], bins: usize) -> (f64, f64) {
    let raw: Vec<(f64, bool)> = samples.iter().map(|&(r, c)| (f64::from(r), c)).collect();
    let cal: Vec<(f64, bool)> = samples
        .iter()
        .map(|&(r, c)| (f64::from(t.apply(r)), c))
        .collect();
    (ece(&raw, bins), ece(&cal, bins))
}

/// Fits the calibration table and records the fit statistics in its
/// metadata. `extra` is merged into the metadata (source, options).
pub fn fit(
    samples: &[(f32, bool)],
    bins: usize,
    extra: Map<String, Value>,
) -> Result<ConfidenceCalibration, String> {
    let samples: Vec<(f32, bool)> = samples
        .iter()
        .copied()
        .filter(|s| s.0.is_finite())
        .collect();
    if samples.is_empty() {
        return Err("no predicted words to calibrate on".into());
    }
    let full = table(breakpoints(&pav(&samples)), Map::new());
    let (before, after) = eval(&full, &samples, bins);
    let (train, holdout): (Vec<_>, Vec<_>) =
        samples.iter().enumerate().partition(|(i, _)| i % 5 != 0);
    let train: Vec<(f32, bool)> = train.into_iter().map(|(_, s)| *s).collect();
    let holdout: Vec<(f32, bool)> = holdout.into_iter().map(|(_, s)| *s).collect();
    let mut metadata = Map::new();
    let positives = samples.iter().filter(|s| s.1).count();
    metadata.insert("samples".into(), json!(samples.len()));
    metadata.insert("positives".into(), json!(positives));
    metadata.insert(
        "accuracy".into(),
        json!(positives as f64 / samples.len() as f64),
    );
    metadata.insert("bins".into(), json!(bins));
    metadata.insert("ece_before".into(), json!(before));
    metadata.insert("ece_after".into(), json!(after));
    if !train.is_empty() && !holdout.is_empty() {
        let held = table(breakpoints(&pav(&train)), Map::new());
        let (hb, ha) = eval(&held, &holdout, bins);
        metadata.insert("holdout_samples".into(), json!(holdout.len()));
        metadata.insert("holdout_ece_before".into(), json!(hb));
        metadata.insert("holdout_ece_after".into(), json!(ha));
    }
    metadata.extend(extra);
    let t = table(full.breakpoints, metadata);
    t.validate()?;
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth::rng::Rng;

    #[test]
    fn pav_pools_violators_into_monotone_blocks() {
        let blocks = pav(&[
            (0.1, true),
            (0.2, false),
            (0.3, true),
            (0.4, true),
            (0.4, false),
        ]);
        let values: Vec<(f64, f64, f64)> = blocks.iter().map(|b| (b.lo, b.hi, b.value)).collect();
        let r = |v: f32| f64::from(v);
        assert_eq!(
            values,
            vec![(r(0.1), r(0.2), 0.5), (r(0.3), r(0.4), 2.0 / 3.0)]
        );
        let points = breakpoints(&blocks);
        assert_eq!(points.len(), 4);
        assert!(
            points
                .windows(2)
                .all(|w| w[0][0] < w[1][0] && w[0][1] <= w[1][1])
        );
    }

    #[test]
    fn isotonic_fit_recovers_a_known_mapping_and_lowers_ece() {
        // Words are correct with probability raw², so raw confidence is
        // overconfident everywhere except at 0 and 1.
        let mut rng = Rng::new(7);
        let samples: Vec<(f32, bool)> = (0..40_000)
            .map(|_| {
                let raw = rng.f64();
                (raw as f32, rng.chance(raw * raw))
            })
            .collect();
        let t = fit(&samples, 10, Map::new()).unwrap();
        for x in [0.2f32, 0.5, 0.8, 0.95] {
            let want = x * x;
            assert!(
                (t.apply(x) - want).abs() < 0.05,
                "calibrated({x}) = {} want {want}",
                t.apply(x)
            );
        }
        let m = &t.metadata;
        let get = |k: &str| m[k].as_f64().unwrap();
        assert!(get("ece_before") > 0.12, "{m:?}");
        assert!(get("ece_after") < 0.02, "{m:?}");
        assert!(
            get("holdout_ece_before") > 0.12 && get("holdout_ece_after") < 0.03,
            "{m:?}"
        );
        // The map is monotone and loads back through ocr-core.
        let json = serde_json::to_vec(&t).unwrap();
        assert_eq!(ConfidenceCalibration::from_json(&json).unwrap(), t);
    }

    #[test]
    fn calibrated_confidences_stay_put_when_already_calibrated() {
        let mut rng = Rng::new(11);
        let samples: Vec<(f32, bool)> = (0..40_000)
            .map(|_| {
                let raw = rng.f64();
                (raw as f32, rng.chance(raw))
            })
            .collect();
        let t = fit(&samples, 10, Map::new()).unwrap();
        assert!(t.metadata["ece_before"].as_f64().unwrap() < 0.02);
        for x in [0.3f32, 0.6, 0.9] {
            assert!(
                (t.apply(x) - x).abs() < 0.05,
                "calibrated({x}) = {}",
                t.apply(x)
            );
        }
        assert!(fit(&[], 10, Map::new()).is_err());
    }

    #[test]
    fn ece_is_zero_for_perfect_confidence_and_large_for_overconfidence() {
        let perfect: Vec<(f64, bool)> = (0..100)
            .map(|i| (if i < 50 { 0.0 } else { 1.0 }, i >= 50))
            .collect();
        assert_eq!(ece(&perfect, 10), 0.0);
        let over: Vec<(f64, bool)> = (0..100).map(|_| (0.95, false)).collect();
        assert!((ece(&over, 10) - 0.95).abs() < 1e-9);
    }
}
