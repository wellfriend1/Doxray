//! Offline scoring for frozen, externally labeled evaluation results.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::RunError;
use crate::store::Result;

#[derive(Clone, Copy, Deserialize, Serialize)]
pub struct CriticalFields {
    pub eligible: u64,
    pub accepted: u64,
    pub correct: u64,
    pub resolvable: u64,
    /// Independent eligible acceptances, selected by a preregistered
    /// sampling protocol. Repeated fields are not independent by default.
    pub independent_accepted: u64,
    pub independent_correct: u64,
}

#[derive(Serialize)]
pub struct Quality {
    pub precision: Option<f64>,
    pub coverage: Option<f64>,
    pub correct_yield: Option<f64>,
    pub evidence_resolution: Option<f64>,
    pub lower_precision_95: Option<f64>,
    pub meets_gate: bool,
}

impl CriticalFields {
    pub fn score(self, coverage_floor: f64) -> Result<Quality> {
        if !(0.0..=1.0).contains(&coverage_floor)
            || self.accepted > self.eligible
            || self.correct > self.accepted
            || self.resolvable > self.accepted
            || self.independent_accepted > self.accepted
            || self.independent_correct > self.independent_accepted
            || self.independent_correct > self.correct
            || self.independent_accepted - self.independent_correct > self.accepted - self.correct
            || self.independent_accepted > 1_000_000
        {
            return Err(RunError::Invalid(
                "inconsistent field denominators or coverage floor".into(),
            ));
        }
        let coverage = ratio(self.accepted, self.eligible);
        let lower = lower_precision(self.independent_correct, self.independent_accepted);
        Ok(Quality {
            precision: ratio(self.correct, self.accepted),
            coverage,
            correct_yield: ratio(self.correct, self.eligible),
            evidence_resolution: ratio(self.resolvable, self.accepted),
            lower_precision_95: lower,
            meets_gate: self.resolvable == self.accepted
                && coverage.is_some_and(|value| value >= coverage_floor)
                && lower.is_some_and(|bound| bound >= 0.995),
        })
    }
}

fn ratio(numerator: u64, denominator: u64) -> Option<f64> {
    (denominator != 0).then(|| numerator as f64 / denominator as f64)
}

/// Invert an exact upper binomial tail. Sum the smaller of the two sides in
/// log space. This computes a bound; it does not establish independence.
fn lower_precision(successes: u64, trials: u64) -> Option<f64> {
    if trials == 0 {
        return None;
    }
    if successes == 0 {
        return Some(0.0);
    }
    let failures = trials - successes;
    if failures == 0 {
        return Some(0.05_f64.powf(1.0 / trials as f64));
    }
    let mut lo = 0.0;
    let mut hi = 1.0;
    for _ in 0..52 {
        let p = (lo + hi) * 0.5;
        let tail = if failures < successes {
            binomial_prefix(trials, failures, 1.0 - p)
        } else {
            1.0 - binomial_prefix(trials, successes - 1, p)
        };
        if tail >= 0.05 {
            hi = p;
        } else {
            lo = p;
        }
    }
    Some(lo)
}

fn binomial_prefix(trials: u64, cutoff: u64, p: f64) -> f64 {
    let not = (-p).ln_1p();
    let odds = p.ln() - not;
    let mut term = trials as f64 * not;
    let mut sum = term;
    for k in 1..=cutoff {
        term += ((trials - k + 1) as f64).ln() - (k as f64).ln() + odds;
        let largest = sum.max(term);
        sum = largest + (-((sum - term).abs())).exp().ln_1p();
    }
    sum.exp().min(1.0)
}

#[derive(Serialize)]
pub struct PacketQuality {
    pub false_splits: usize,
    pub false_merges: usize,
    pub exact: bool,
    pub f1: Option<f64>,
}

pub fn packet_metrics(
    pages: usize,
    predicted: &BTreeSet<usize>,
    gold: &BTreeSet<usize>,
) -> Result<PacketQuality> {
    if pages == 0
        || predicted
            .iter()
            .chain(gold)
            .any(|page| !(2..=pages).contains(page))
    {
        return Err(RunError::Invalid(
            "packet cut sets must contain internal 1-based page starts".into(),
        ));
    }
    let common = predicted.intersection(gold).count();
    Ok(PacketQuality {
        false_splits: predicted.len() - common,
        false_merges: gold.len() - common,
        exact: predicted == gold,
        f1: ratio((2 * common) as u64, (predicted.len() + gold.len()) as u64),
    })
}
