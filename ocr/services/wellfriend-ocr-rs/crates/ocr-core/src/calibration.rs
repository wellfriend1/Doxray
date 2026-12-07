//! Confidence calibration tables (docs/ocr/rust-engine-plan.md §6.9).
//!
//! `ocr-eval calibrate` fits an isotonic map from a raw word confidence to
//! the probability that the word is correct, measured on the golden set, and
//! writes it as JSON in this shape. The pipeline loads it here, so it never
//! depends on the evaluation crate.
//!
//! ```json
//! {
//!   "format": "wellfriend-ocr-confidence-calibration",
//!   "version": 1,
//!   "method": "isotonic-pav",
//!   "breakpoints": [[0.2, 0.05], [0.6, 0.41], [0.95, 0.97]],
//!   "metadata": { "samples": 1834, "ece_before": 0.12, "ece_after": 0.01 }
//! }
//! ```
//!
//! `breakpoints` are `[raw, calibrated]` pairs sorted by `raw`, with
//! non-decreasing `calibrated`. A raw value between two breakpoints is
//! interpolated linearly; outside them it takes the nearest end value.

use serde::{Deserialize, Serialize};

/// A fitted calibration map.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConfidenceCalibration {
    /// Always [`ConfidenceCalibration::FORMAT`].
    pub format: String,
    /// Always [`ConfidenceCalibration::VERSION`].
    pub version: u32,
    /// How the map was fitted, e.g. `isotonic-pav`.
    pub method: String,
    /// `[raw, calibrated]` pairs, sorted by raw confidence.
    pub breakpoints: Vec<[f32; 2]>,
    /// Fit statistics (sample counts, calibration error before and after).
    #[serde(default)]
    pub metadata: serde_json::Map<String, serde_json::Value>,
}

impl ConfidenceCalibration {
    pub const FORMAT: &'static str = "wellfriend-ocr-confidence-calibration";
    pub const VERSION: u32 = 1;

    /// Parses and validates a calibration file.
    pub fn from_json(bytes: &[u8]) -> Result<Self, String> {
        let table: ConfidenceCalibration =
            serde_json::from_slice(bytes).map_err(|e| format!("calibration JSON: {e}"))?;
        table.validate()?;
        Ok(table)
    }

    /// Checks the format marker, the version and the breakpoints: at least
    /// one, all finite and within 0..=1, raw strictly increasing, calibrated
    /// non-decreasing.
    pub fn validate(&self) -> Result<(), String> {
        if self.format != Self::FORMAT {
            return Err(format!(
                "format is {:?}, expected {:?}",
                self.format,
                Self::FORMAT
            ));
        }
        if self.version != Self::VERSION {
            return Err(format!(
                "version {} is not supported (expected {})",
                self.version,
                Self::VERSION
            ));
        }
        if self.breakpoints.is_empty() {
            return Err("no breakpoints".into());
        }
        for (i, [raw, cal]) in self.breakpoints.iter().enumerate() {
            let in_range = |v: f32| v.is_finite() && (0.0..=1.0).contains(&v);
            if !in_range(*raw) || !in_range(*cal) {
                return Err(format!("breakpoint {i} is outside 0..=1: [{raw}, {cal}]"));
            }
            if i > 0 {
                let [prev_raw, prev_cal] = self.breakpoints[i - 1];
                if *raw <= prev_raw {
                    return Err(format!("breakpoint {i}: raw values must strictly increase"));
                }
                if *cal < prev_cal {
                    return Err(format!(
                        "breakpoint {i}: calibrated values must not decrease"
                    ));
                }
            }
        }
        Ok(())
    }

    /// The calibrated probability for a raw confidence.
    pub fn apply(&self, raw: f32) -> f32 {
        let points = &self.breakpoints;
        let (Some(first), Some(last)) = (points.first(), points.last()) else {
            return raw;
        };
        if !raw.is_finite() || raw <= first[0] {
            return first[1];
        }
        if raw >= last[0] {
            return last[1];
        }
        let upper = points.partition_point(|p| p[0] < raw);
        let ([x0, y0], [x1, y1]) = (points[upper - 1], points[upper]);
        if x1 <= x0 {
            return y1;
        }
        y0 + (y1 - y0) * (raw - x0) / (x1 - x0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(points: Vec<[f32; 2]>) -> ConfidenceCalibration {
        ConfidenceCalibration {
            format: ConfidenceCalibration::FORMAT.into(),
            version: ConfidenceCalibration::VERSION,
            method: "isotonic-pav".into(),
            breakpoints: points,
            metadata: Default::default(),
        }
    }

    #[test]
    fn calibration_interpolates_between_breakpoints_and_clamps_outside() {
        let t = table(vec![[0.2, 0.1], [0.6, 0.5], [0.9, 0.95]]);
        assert!(t.validate().is_ok());
        assert_eq!(t.apply(0.0), 0.1);
        assert_eq!(t.apply(1.0), 0.95);
        assert!((t.apply(0.4) - 0.3).abs() < 1e-6);
        assert!((t.apply(0.75) - 0.725).abs() < 1e-6);
        assert_eq!(t.apply(f32::NAN), 0.1);
        let json = serde_json::to_vec(&t).unwrap();
        assert_eq!(ConfidenceCalibration::from_json(&json).unwrap(), t);
    }

    #[test]
    fn calibration_tables_that_are_not_monotone_are_refused() {
        assert!(table(vec![]).validate().is_err());
        assert!(table(vec![[0.5, 0.5], [0.4, 0.6]]).validate().is_err());
        assert!(table(vec![[0.4, 0.6], [0.5, 0.5]]).validate().is_err());
        assert!(table(vec![[0.4, 1.5]]).validate().is_err());
        let mut wrong = table(vec![[0.4, 0.5]]);
        wrong.format = "other".into();
        assert!(wrong.validate().is_err());
    }
}
