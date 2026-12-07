//! Key-value pairs and selection elements (checkboxes).

use ocr_core::{BoxN, KeyValue, SelectionElement};
use serde::{Deserialize, Serialize};

use super::text::normalize;
use super::words::greedy_match;

/// True positives against both sides, for precision and recall.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrCounts {
    pub true_positives: u64,
    pub predicted: u64,
    pub truth: u64,
}

impl PrCounts {
    pub fn add(&mut self, o: &PrCounts) {
        self.true_positives += o.true_positives;
        self.predicted += o.predicted;
        self.truth += o.truth;
    }

    /// Precision; 1 when nothing was predicted and nothing was expected.
    pub fn precision(&self) -> Option<f64> {
        match (self.predicted, self.truth) {
            (0, 0) => Some(1.0),
            (0, _) => Some(0.0),
            (p, _) => Some(self.true_positives as f64 / p as f64),
        }
    }

    /// Recall; 1 when nothing was expected.
    pub fn recall(&self) -> Option<f64> {
        if self.truth == 0 {
            Some(1.0)
        } else {
            Some(self.true_positives as f64 / self.truth as f64)
        }
    }

    pub fn f1(&self) -> Option<f64> {
        let (p, r) = (self.precision()?, self.recall()?);
        Some(if p + r == 0.0 {
            0.0
        } else {
            2.0 * p * r / (p + r)
        })
    }
}

/// A predicted pair counts when an unused truth pair has the same
/// normalized key and value (one-to-one).
pub fn score_key_values(truth: &[KeyValue], pred: &[KeyValue], case_fold: bool) -> PrCounts {
    let norm = |kv: &KeyValue| {
        (
            normalize(&kv.key, case_fold),
            normalize(&kv.value, case_fold),
        )
    };
    let mut remaining: Vec<(String, String)> = truth.iter().map(norm).collect();
    let mut tp = 0;
    for kv in pred {
        let key = norm(kv);
        if let Some(i) = remaining.iter().position(|t| *t == key) {
            remaining.swap_remove(i);
            tp += 1;
        }
    }
    PrCounts {
        true_positives: tp,
        predicted: pred.len() as u64,
        truth: truth.len() as u64,
    }
}

/// A predicted checkbox counts when it overlaps a truth checkbox with IoU at
/// or above the threshold (greedy one-to-one) and has the same state.
pub fn score_selection(
    truth: &[SelectionElement],
    pred: &[SelectionElement],
    threshold: f32,
) -> PrCounts {
    let tb: Vec<BoxN> = truth.iter().map(|s| s.geometry.bbox).collect();
    let pb: Vec<BoxN> = pred.iter().map(|s| s.geometry.bbox).collect();
    let pairs = greedy_match(&tb, &pb, 0.0, |t, p| truth[t].selected == pred[p].selected);
    let tp = pairs
        .iter()
        .filter(|p| p.iou >= threshold && truth[p.truth].selected == pred[p.pred].selected)
        .count();
    PrCounts {
        true_positives: tp as u64,
        predicted: pred.len() as u64,
        truth: truth.len() as u64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocr_core::Geometry;

    fn kv(k: &str, v: &str) -> KeyValue {
        KeyValue {
            key: k.into(),
            value: v.into(),
            key_refs: vec![],
            value_refs: vec![],
            key_geometry: None,
            value_geometry: None,
            confidence: 1.0,
        }
    }

    fn cb(b: [f32; 4], selected: bool) -> SelectionElement {
        SelectionElement {
            geometry: Geometry::from_box(b.into()),
            selected,
            confidence: 1.0,
        }
    }

    #[test]
    fn key_values_and_checkboxes_score_precision_and_recall() {
        let truth = [kv("Name:", "Ada  Lovelace"), kv("Date:", "1843-07-10")];
        let pred = [
            kv("Name:", "Ada Lovelace"),
            kv("Date:", "1843-07-01"),
            kv("Extra", "x"),
        ];
        let c = score_key_values(&truth, &pred, false);
        assert_eq!((c.true_positives, c.predicted, c.truth), (1, 3, 2));
        assert!((c.precision().unwrap() - 1.0 / 3.0).abs() < 1e-9);
        assert_eq!(c.recall(), Some(0.5));

        let truth = [
            cb([0.1, 0.1, 0.12, 0.12], true),
            cb([0.1, 0.2, 0.12, 0.22], false),
        ];
        let pred = [
            cb([0.1, 0.1, 0.12, 0.12], true),
            cb([0.1, 0.2, 0.12, 0.22], true),
        ];
        let c = score_selection(&truth, &pred, 0.5);
        assert_eq!((c.true_positives, c.predicted, c.truth), (1, 2, 2));
        assert_eq!(PrCounts::default().f1(), Some(1.0));
    }
}
