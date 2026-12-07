//! Word confidence (plan §6.9): a feature vector per word, a logistic score
//! with default heuristic weights, and a calibration hook: an isotonic
//! table (loaded from JSON) that `ocr-eval calibrate` fits on the golden set
//! so that 0.9 means about 90 % of such words are correct.

use serde::{Deserialize, Serialize};

use crate::normalize::ILLEGIBLE;

/// What the pipeline measured about one word.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WordFeatures {
    /// Share of read weight that agreed on the word (1 for a single read).
    pub consensus_agreement: f32,
    /// 1 when a re-read confirmed the word, 0 when it changed it; `None` when not re-read.
    pub reread_agreement: Option<f32>,
    /// Width-fit cost of the word's box match (0 = perfect).
    pub alignment_cost: f32,
    /// Ink in the word's box relative to a typical word on the page, 0–1.
    pub ink_match: f32,
    /// An `[illegible]` mark sits on the same line.
    pub illegible_nearby: bool,
    /// The model's own legibility estimate for the region, 0–1.
    pub legibility: f32,
    /// Character-class plausibility of the text, 0–1 ([`plausibility`]).
    pub plausibility: f32,
    /// The box was estimated rather than measured.
    pub estimated_box: bool,
}

impl WordFeatures {
    pub fn perfect() -> WordFeatures {
        WordFeatures {
            consensus_agreement: 1.0,
            reread_agreement: None,
            alignment_cost: 0.0,
            ink_match: 1.0,
            illegible_nearby: false,
            legibility: 1.0,
            plausibility: 1.0,
            estimated_box: false,
        }
    }
}

/// Logistic weights. `z = bias + Σ wᵢ·fᵢ` with every feature centred so a
/// perfect word scores `bias`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Weights {
    pub bias: f32,
    pub consensus: f32,
    pub reread: f32,
    pub alignment_cost: f32,
    pub ink: f32,
    pub illegible: f32,
    pub legibility: f32,
    pub plausibility: f32,
    pub estimated_box: f32,
}

impl Default for Weights {
    /// Heuristic weights until the first calibration: a clean single read
    /// scores about 0.985.
    fn default() -> Self {
        Weights {
            bias: 4.2,
            consensus: 4.0,
            reread: 1.5,
            alignment_cost: 0.8,
            ink: 2.5,
            illegible: 1.0,
            legibility: 2.0,
            plausibility: 2.5,
            estimated_box: 0.7,
        }
    }
}

/// An isotonic calibration table: points `(raw, calibrated)` with raw
/// strictly increasing and calibrated non-decreasing; scores between points
/// interpolate linearly, scores outside clamp to the ends.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Calibration {
    pub points: Vec<(f32, f32)>,
}

impl Calibration {
    /// Parses `{"points": [[raw, calibrated], ...]}` and checks it is isotonic.
    pub fn from_json(text: &str) -> Result<Calibration, String> {
        let c: Calibration =
            serde_json::from_str(text).map_err(|e| format!("not a calibration table: {e}"))?;
        if c.points.len() < 2 {
            return Err("a calibration table needs at least two points".into());
        }
        for w in c.points.windows(2) {
            if w[1].0 <= w[0].0 || w[1].0.is_nan() || w[1].1 < w[0].1 {
                return Err("calibration points must increase in raw score and never decrease in calibrated score".into());
            }
        }
        if c.points
            .iter()
            .any(|p| !(0.0..=1.0).contains(&p.0) || !(0.0..=1.0).contains(&p.1))
        {
            return Err("calibration points must lie in 0..1".into());
        }
        Ok(c)
    }

    pub fn apply(&self, raw: f32) -> f32 {
        let p = &self.points;
        if raw <= p[0].0 {
            return p[0].1;
        }
        for w in p.windows(2) {
            if raw <= w[1].0 {
                let t = (raw - w[0].0) / (w[1].0 - w[0].0);
                return w[0].1 + t * (w[1].1 - w[0].1);
            }
        }
        p[p.len() - 1].1
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ConfidenceModel {
    pub weights: Weights,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calibration: Option<Calibration>,
}

impl ConfidenceModel {
    /// The uncalibrated logistic score.
    pub fn raw(&self, f: &WordFeatures) -> f32 {
        let w = &self.weights;
        let z = w.bias
            + w.consensus * (f.consensus_agreement.clamp(0.0, 1.0) - 1.0)
            + w.reread * (f.reread_agreement.unwrap_or(1.0).clamp(0.0, 1.0) - 1.0)
            - w.alignment_cost * f.alignment_cost.clamp(0.0, 3.0)
            - w.ink * (1.0 - f.ink_match.clamp(0.0, 1.0))
            - if f.illegible_nearby { w.illegible } else { 0.0 }
            + w.legibility * (f.legibility.clamp(0.0, 1.0) - 1.0)
            - w.plausibility * (1.0 - f.plausibility.clamp(0.0, 1.0))
            - if f.estimated_box {
                w.estimated_box
            } else {
                0.0
            };
        1.0 / (1.0 + (-z).exp())
    }

    /// The calibrated score.
    pub fn score(&self, f: &WordFeatures) -> f32 {
        let raw = self.raw(f);
        let s = self.calibration.as_ref().map_or(raw, |c| c.apply(raw));
        (s * 10_000.0).round() / 10_000.0
    }
}

/// Character-class plausibility: words of one class (letters, digits),
/// numbers with separators, codes and dates are plausible; a digit inside a
/// run of letters (or a letter O/l/I inside digits) is the classic misread.
pub fn plausibility(word: &str) -> f32 {
    if word == ILLEGIBLE {
        return 0.0;
    }
    let core: Vec<char> = word
        .trim_matches(|c: char| c.is_ascii_punctuation())
        .chars()
        .collect();
    if core.is_empty() {
        return 1.0;
    }
    let letters = core.iter().filter(|c| c.is_alphabetic()).count();
    let digits = core.iter().filter(|c| c.is_numeric()).count();
    if letters == 0 || digits == 0 {
        return 1.0;
    }
    // Codes like AX-0042, INV2041, 3rd, 10kg are plausible: letters and
    // digits in separate runs.
    let mut runs = 0;
    let mut prev: Option<bool> = None;
    for c in &core {
        if c.is_alphanumeric() {
            let is_digit = c.is_numeric();
            if prev != Some(is_digit) {
                runs += 1;
            }
            prev = Some(is_digit);
        } else {
            prev = None;
        }
    }
    if runs <= 2 {
        return 1.0;
    }
    let confusable = core
        .iter()
        .any(|c| matches!(c, '0' | '1' | '5' | '8' | 'O' | 'o' | 'l' | 'I' | 'S' | 'B'));
    if confusable { 0.55 } else { 0.8 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clean_word_scores_high_and_each_feature_lowers_it() {
        let m = ConfidenceModel::default();
        let p = WordFeatures::perfect();
        let base = m.score(&p);
        assert!(base > 0.98, "{base}");
        let worse = [
            WordFeatures {
                consensus_agreement: 0.5,
                ..p
            },
            WordFeatures {
                reread_agreement: Some(0.0),
                ..p
            },
            WordFeatures {
                alignment_cost: 1.5,
                ..p
            },
            WordFeatures {
                ink_match: 0.0,
                ..p
            },
            WordFeatures {
                illegible_nearby: true,
                ..p
            },
            WordFeatures {
                legibility: 0.3,
                ..p
            },
            WordFeatures {
                plausibility: 0.55,
                ..p
            },
            WordFeatures {
                estimated_box: true,
                ..p
            },
        ];
        for f in worse {
            assert!(m.score(&f) < base, "{f:?}");
        }
    }

    #[test]
    fn calibration_is_isotonic_and_interpolates() {
        let c = Calibration::from_json(
            r#"{"points": [[0.0, 0.0], [0.5, 0.3], [0.9, 0.85], [1.0, 0.99]]}"#,
        )
        .unwrap();
        assert!((c.apply(0.7) - 0.575).abs() < 1e-6);
        assert_eq!(c.apply(1.0), 0.99);
        assert!(Calibration::from_json(r#"{"points": [[0.0, 0.5], [0.5, 0.3]]}"#).is_err());
        assert!(Calibration::from_json(r#"{"points": [[0.0, 0.5]]}"#).is_err());
        let m = ConfidenceModel {
            calibration: Some(c),
            ..ConfidenceModel::default()
        };
        assert!(m.score(&WordFeatures::perfect()) < 0.99);
    }

    #[test]
    fn plausibility_flags_mixed_class_misreads() {
        assert_eq!(plausibility("Invoice"), 1.0);
        assert_eq!(plausibility("1,234.56"), 1.0);
        assert_eq!(plausibility("AX-0042"), 1.0);
        assert_eq!(plausibility("3rd"), 1.0);
        assert!(plausibility("he11o") < 0.6);
        assert!(plausibility("1O0O") < 0.6);
        assert_eq!(plausibility(ILLEGIBLE), 0.0);
    }
}
