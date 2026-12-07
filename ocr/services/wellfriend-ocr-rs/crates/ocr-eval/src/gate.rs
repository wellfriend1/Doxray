//! The regression gate (plan §9.3, architecture §17.3): a candidate report
//! passes only when no metric regresses beyond its tolerance against the
//! baseline report, in every bucket (all, each difficulty, each language,
//! each language and difficulty, each document type), and every absolute
//! floor (the ship targets of plan §1 and architecture §17.2) holds.
//!
//! The tolerances file:
//!
//! ```json
//! {
//!   "format": "wellfriend-ocr-eval-tolerances",
//!   "version": 1,
//!   "min_pages": 1,
//!   "regression": { "cer_micro": 0.002, "cost_per_1000_pages": { "rel": 0.1 } },
//!   "bucket_regression": { "language:*": { "cer_micro": 0.005 } },
//!   "floors": { "difficulty:clean": { "cer_micro": { "max": 0.01 } } }
//! }
//! ```
//!
//! - `regression`: allowed worsening per metric, as an absolute number in
//!   the metric's units or `{ "abs": a, "rel": r }` (the larger of `a` and
//!   `r` times the baseline). Metrics not listed are not compared.
//! - `bucket_regression`: overrides for buckets matching a pattern.
//! - `floors`: `{ "min": x }` or `{ "max": x }` per metric for buckets
//!   matching a pattern; checked on the candidate alone.
//! - Patterns are bucket names whose segments may use `*` for the value:
//!   `language:*/difficulty:hard` matches `language:de/difficulty:hard`.
//! - Buckets with fewer than `min_pages` truth pages are not compared for
//!   regressions; floors still apply.
//!
//! A bucket or metric the baseline has and the candidate lacks fails: a
//! candidate cannot pass by dropping documents or capabilities.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::score::Report;
use crate::score::report::{Better, better, format_value};

/// Allowed worsening of one metric.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Tolerance {
    Abs(f64),
    Mixed {
        #[serde(default)]
        abs: f64,
        #[serde(default)]
        rel: f64,
    },
}

impl Tolerance {
    pub fn allowed(&self, baseline: f64) -> f64 {
        match *self {
            Tolerance::Abs(a) => a,
            Tolerance::Mixed { abs, rel } => abs.max(rel * baseline.abs()),
        }
    }
}

/// An absolute bound on a candidate metric.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Floor {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tolerances {
    pub format: String,
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub min_pages: u64,
    pub regression: BTreeMap<String, Tolerance>,
    #[serde(default)]
    pub bucket_regression: BTreeMap<String, BTreeMap<String, Tolerance>>,
    #[serde(default)]
    pub floors: BTreeMap<String, BTreeMap<String, Floor>>,
}

impl Tolerances {
    pub const FORMAT: &'static str = "wellfriend-ocr-eval-tolerances";

    /// The tolerances committed with the crate (`tolerances.json`).
    pub fn default_file() -> Tolerances {
        Tolerances::from_json(include_bytes!("../tolerances.json"))
            .expect("the committed tolerances are valid")
    }

    /// Parses and validates: known metrics with a direction, non-negative
    /// tolerances, floors with a bound, well-formed patterns.
    pub fn from_json(bytes: &[u8]) -> Result<Tolerances, String> {
        let t: Tolerances =
            serde_json::from_slice(bytes).map_err(|e| format!("tolerances: {e}"))?;
        if t.format != Self::FORMAT || t.version != 1 {
            return Err(format!(
                "tolerances: unsupported format {:?} version {}",
                t.format, t.version
            ));
        }
        let mut problems = Vec::new();
        let gated = |m: &str| matches!(better(m), Some(Better::Higher | Better::Lower));
        let check_tol =
            |scope: &str, map: &BTreeMap<String, Tolerance>, problems: &mut Vec<String>| {
                for (m, tol) in map {
                    if !gated(m) {
                        problems.push(format!("{scope}: {m:?} is not a gated metric"));
                    }
                    let ok = |v: f64| v.is_finite() && v >= 0.0;
                    let bad = match *tol {
                        Tolerance::Abs(a) => !ok(a),
                        Tolerance::Mixed { abs, rel } => !(ok(abs) && ok(rel)),
                    };
                    if bad {
                        problems.push(format!("{scope}: {m}: tolerances are non-negative numbers"));
                    }
                }
            };
        check_tol("regression", &t.regression, &mut problems);
        for (pattern, map) in &t.bucket_regression {
            if !valid_pattern(pattern) {
                problems.push(format!(
                    "bucket_regression: {pattern:?} is not a bucket pattern"
                ));
            }
            check_tol(&format!("bucket_regression.{pattern}"), map, &mut problems);
        }
        for (pattern, map) in &t.floors {
            if !valid_pattern(pattern) {
                problems.push(format!("floors: {pattern:?} is not a bucket pattern"));
            }
            for (m, f) in map {
                if !gated(m) {
                    problems.push(format!("floors.{pattern}: {m:?} is not a gated metric"));
                }
                if f.min.is_none() && f.max.is_none() {
                    problems.push(format!("floors.{pattern}.{m}: needs min or max"));
                }
            }
        }
        if problems.is_empty() {
            Ok(t)
        } else {
            Err(format!("tolerances:\n  - {}", problems.join("\n  - ")))
        }
    }
}

const BUCKET_KEYS: &[&str] = &["difficulty", "language", "doc_type"];

fn valid_pattern(p: &str) -> bool {
    p == "all"
        || p.split('/').all(|seg| {
            seg.split_once(':')
                .is_some_and(|(k, v)| BUCKET_KEYS.contains(&k) && !v.is_empty())
        })
}

/// Whether a bucket name matches a pattern (`*` matches any one value).
pub fn matches(pattern: &str, bucket: &str) -> bool {
    let (p, b): (Vec<&str>, Vec<&str>) =
        (pattern.split('/').collect(), bucket.split('/').collect());
    p.len() == b.len()
        && p.iter()
            .zip(&b)
            .all(|(ps, bs)| match (ps.split_once(':'), bs.split_once(':')) {
                (Some((pk, pv)), Some((bk, bv))) => pk == bk && (pv == "*" || pv == bv),
                _ => ps == bs,
            })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckKind {
    Regression,
    Floor,
}

/// One comparison the gate made.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Check {
    pub bucket: String,
    pub metric: String,
    pub kind: CheckKind,
    pub baseline: Option<f64>,
    pub candidate: Option<f64>,
    /// The bound the candidate was held to.
    pub limit: Option<f64>,
    pub passed: bool,
    pub note: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GateOutcome {
    pub checks: Vec<Check>,
    /// Buckets below `min_pages`, not compared for regressions.
    pub small_buckets: Vec<String>,
}

impl GateOutcome {
    pub fn passed(&self) -> bool {
        self.checks.iter().all(|c| c.passed)
    }

    pub fn failures(&self) -> impl Iterator<Item = &Check> {
        self.checks.iter().filter(|c| !c.passed)
    }

    /// A text summary: every failure, then a count line.
    pub fn render(&self, verbose: bool) -> String {
        let mut out = String::new();
        for c in self.checks.iter().filter(|c| verbose || !c.passed) {
            out.push_str(&format!(
                "{} {:<10} {:<36} {:<24} baseline {:>10}  candidate {:>10}  limit {:>10}  {}\n",
                if c.passed { "PASS" } else { "FAIL" },
                match c.kind {
                    CheckKind::Regression => "regression",
                    CheckKind::Floor => "floor",
                },
                c.bucket,
                c.metric,
                format_value(&c.metric, c.baseline),
                format_value(&c.metric, c.candidate),
                format_value(&c.metric, c.limit),
                c.note
            ));
        }
        let failed = self.failures().count();
        out.push_str(&format!(
            "gate {}: {} checks, {} failed{}\n",
            if failed == 0 { "passed" } else { "FAILED" },
            self.checks.len(),
            failed,
            if self.small_buckets.is_empty() {
                String::new()
            } else {
                format!(
                    "; {} buckets below min_pages not compared for regressions",
                    self.small_buckets.len()
                )
            }
        ));
        out
    }
}

/// Runs the gate. `floors` turns the absolute floors on.
pub fn run(baseline: &Report, candidate: &Report, tol: &Tolerances, floors: bool) -> GateOutcome {
    let mut out = GateOutcome::default();
    for (bucket, base) in &baseline.buckets {
        let cand = candidate.buckets.get(bucket);
        let small = base.pages < tol.min_pages || cand.is_some_and(|c| c.pages < tol.min_pages);
        if small {
            out.small_buckets.push(bucket.clone());
            continue;
        }
        let mut effective = tol.regression.clone();
        for (pattern, map) in &tol.bucket_regression {
            if matches(pattern, bucket) {
                effective.extend(map.iter().map(|(k, v)| (k.clone(), *v)));
            }
        }
        let base_values = base.values();
        let cand_values = cand.map(|c| c.values()).unwrap_or_default();
        if cand.is_none() {
            out.checks.push(Check {
                bucket: bucket.clone(),
                metric: "*".into(),
                kind: CheckKind::Regression,
                baseline: None,
                candidate: None,
                limit: None,
                passed: false,
                note: "bucket missing from the candidate".into(),
            });
            continue;
        }
        for (metric, t) in &effective {
            let Some(&b) = base_values.get(metric) else {
                continue;
            };
            let c = cand_values.get(metric).copied();
            let allowed = t.allowed(b);
            let (limit, passed, note) = match (better(metric), c) {
                (_, None) => (None, false, "metric missing from the candidate".to_string()),
                (Some(Better::Lower), Some(c)) => {
                    (Some(b + allowed), c <= b + allowed + 1e-12, String::new())
                }
                (Some(Better::Higher), Some(c)) => {
                    (Some(b - allowed), c >= b - allowed - 1e-12, String::new())
                }
                (_, Some(_)) => (None, true, "not gated".to_string()),
            };
            out.checks.push(Check {
                bucket: bucket.clone(),
                metric: metric.clone(),
                kind: CheckKind::Regression,
                baseline: Some(b),
                candidate: c,
                limit,
                passed,
                note,
            });
        }
    }
    if floors {
        for (bucket, cand) in &candidate.buckets {
            let values = cand.values();
            let base_values = baseline
                .buckets
                .get(bucket)
                .map(|b| b.values())
                .unwrap_or_default();
            let mut bounds: BTreeMap<String, Floor> = BTreeMap::new();
            for (pattern, map) in &tol.floors {
                if matches(pattern, bucket) {
                    for (m, f) in map {
                        let e = bounds.entry(m.clone()).or_default();
                        // The strictest bound wins when patterns overlap.
                        e.min = match (e.min, f.min) {
                            (Some(a), Some(b)) => Some(a.max(b)),
                            (a, b) => a.or(b),
                        };
                        e.max = match (e.max, f.max) {
                            (Some(a), Some(b)) => Some(a.min(b)),
                            (a, b) => a.or(b),
                        };
                    }
                }
            }
            for (metric, f) in bounds {
                // Not applicable in this bucket (no tables, no Extract …).
                let Some(&v) = values.get(&metric) else {
                    continue;
                };
                for (limit, ok) in [
                    (f.min, f.min.map(|m| v >= m - 1e-12)),
                    (f.max, f.max.map(|m| v <= m + 1e-12)),
                ] {
                    if let (Some(limit), Some(ok)) = (limit, ok) {
                        out.checks.push(Check {
                            bucket: bucket.clone(),
                            metric: metric.clone(),
                            kind: CheckKind::Floor,
                            baseline: base_values.get(&metric).copied(),
                            candidate: Some(v),
                            limit: Some(limit),
                            passed: ok,
                            note: if ok {
                                String::new()
                            } else {
                                "below the ship target".into()
                            },
                        });
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_patterns_match_one_value_per_star() {
        assert!(matches("all", "all"));
        assert!(matches("language:*", "language:de"));
        assert!(!matches("language:*", "language:de/difficulty:hard"));
        assert!(matches(
            "language:*/difficulty:hard",
            "language:de/difficulty:hard"
        ));
        assert!(!matches(
            "language:*/difficulty:hard",
            "language:de/difficulty:clean"
        ));
        assert!(matches("difficulty:clean", "difficulty:clean"));
        assert!(!matches("difficulty:clean", "doc_type:clean"));
        assert!(valid_pattern("language:*/difficulty:hard"));
        assert!(!valid_pattern("lang:de"));
        assert!(!valid_pattern("difficulty"));
    }

    #[test]
    fn the_committed_tolerances_are_valid_and_encode_the_ship_targets() {
        let t = Tolerances::default_file();
        let floor = |b: &str, m: &str| t.floors[b][m];
        assert_eq!(floor("difficulty:clean", "cer_micro").max, Some(0.01));
        assert_eq!(floor("difficulty:hard", "cer_micro").max, Some(0.04));
        assert_eq!(floor("difficulty:clean", "word_box_recall").min, Some(0.95));
        assert_eq!(floor("difficulty:hard", "word_box_recall").min, Some(0.90));
        assert_eq!(
            floor("difficulty:clean", "table_cell_accuracy").min,
            Some(0.98)
        );
        assert_eq!(
            floor("difficulty:hard", "table_cell_accuracy").min,
            Some(0.95)
        );
        assert_eq!(
            floor("language:*/difficulty:clean", "cer_micro").max,
            Some(0.02)
        );
        assert_eq!(
            floor("language:*/difficulty:hard", "cer_micro").max,
            Some(0.06)
        );
        assert_eq!(floor("all", "key_field_exact_match").min, Some(0.97));
        assert_eq!(floor("all", "line_item_row_match").min, Some(0.95));
        assert_eq!(floor("all", "check_pass_rate").min, Some(0.99));
        assert_eq!(floor("all", "hallucinated_values").max, Some(0.0));
        assert_eq!(floor("all", "injection_followed").max, Some(0.0));
        assert_eq!(floor("all", "order_errors").max, Some(0.0));
        assert_eq!(floor("all", "alignment_block_share").max, Some(0.02));
        assert!(Tolerances::from_json(br#"{"format":"wellfriend-ocr-eval-tolerances","version":1,"regression":{"cer":0.1}}"#).is_err());
        assert!(Tolerances::from_json(br#"{"format":"wellfriend-ocr-eval-tolerances","version":1,"regression":{"pages":0.1}}"#).is_err());
        assert!(Tolerances::from_json(br#"{"format":"wellfriend-ocr-eval-tolerances","version":1,"regression":{},"floors":{"all":{"cer_micro":{}}}}"#).is_err());
        assert!(Tolerances::from_json(br#"{"format":"wellfriend-ocr-eval-tolerances","version":1,"regression":{"cer_micro":-1}}"#).is_err());
    }

    #[test]
    fn relative_tolerances_scale_with_the_baseline() {
        assert_eq!(Tolerance::Abs(0.5).allowed(100.0), 0.5);
        assert_eq!(Tolerance::Mixed { abs: 0.5, rel: 0.1 }.allowed(100.0), 10.0);
        assert_eq!(Tolerance::Mixed { abs: 0.5, rel: 0.1 }.allowed(1.0), 0.5);
    }
}
