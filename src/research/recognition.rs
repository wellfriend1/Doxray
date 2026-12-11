use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::RunError;
use crate::store::Result;

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct Rect(pub [f64; 4]);

impl Rect {
    pub fn valid(self) -> bool {
        let [x0, y0, x1, y1] = self.0;
        self.0.into_iter().all(f64::is_finite) && x0 < x1 && y0 < y1
    }

    fn area(self) -> f64 {
        (self.0[2] - self.0[0]) * (self.0[3] - self.0[1])
    }

    fn overlap(self, other: Self) -> f64 {
        let [x0, y0, x1, y1] = self.0;
        let [a0, b0, a1, b1] = other.0;
        (x1.min(a1) - x0.max(a0)).max(0.0) * (y1.min(b1) - y0.max(b0)).max(0.0)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ReadAction {
    pub id: String,
    /// Weighted incremental correctly verified fields, in millionths.
    pub gain: i64,
    /// Positive cost in pinned, common equivalent units.
    pub cost: u64,
    pub pixels: u64,
    pub tokens: u64,
    pub charge: u64,
    /// Roles the action can attempt. A successful read does not prove coverage.
    pub attempts: Vec<String>,
    pub allowed: bool,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
pub struct Budget {
    pub pixels: u64,
    pub tokens: u64,
    pub charge: u64,
}

#[derive(Serialize)]
pub struct Selection {
    pub selected: Option<String>,
    pub blocked: Vec<String>,
}

/// Select one action, then rerun after observations and costs are committed.
/// Unreachable obligations remain visible, in deterministic order.
pub fn select(
    required: &BTreeSet<String>,
    actions: &[ReadAction],
    budget: Budget,
) -> Result<Selection> {
    let unique: BTreeSet<_> = actions.iter().map(|action| &action.id).collect();
    if unique.len() != actions.len()
        || actions.len() > 1024
        || actions
            .iter()
            .any(|action| action.id.is_empty() || action.cost == 0)
    {
        return Err(RunError::Invalid(
            "invalid or duplicate recognition action".into(),
        ));
    }
    let feasible = |action: &&ReadAction| {
        action.allowed
            && action.pixels <= budget.pixels
            && action.tokens <= budget.tokens
            && action.charge <= budget.charge
    };
    let mut blocked = Vec::new();
    for role in required {
        if let Some(action) = actions
            .iter()
            .filter(feasible)
            .filter(|action| action.attempts.contains(role))
            .max_by(|left, right| priority(left, right))
        {
            return Ok(Selection {
                selected: Some(action.id.clone()),
                blocked,
            });
        }
        blocked.push(role.clone());
    }
    let selected = actions
        .iter()
        .filter(feasible)
        .filter(|action| action.gain > 0)
        .max_by(|left, right| priority(left, right))
        .map(|action| action.id.clone());
    Ok(Selection { selected, blocked })
}

fn priority(left: &ReadAction, right: &ReadAction) -> std::cmp::Ordering {
    let lhs = i128::from(left.gain) * i128::from(right.cost);
    let rhs = i128::from(right.gain) * i128::from(left.cost);
    lhs.cmp(&rhs).then_with(|| right.id.cmp(&left.id))
}

/// Trustworthy mask support divided by text-like support. Empty support is
/// unknown. Callers must keep confidence and missing obligations separately.
pub fn coverage(text_like: &[bool], readable: &[bool]) -> Result<Option<f64>> {
    if text_like.len() != readable.len() {
        return Err(RunError::Invalid(
            "coverage masks have different frames".into(),
        ));
    }
    let mut total = 0;
    let mut covered = 0;
    for (&ink, &seen) in text_like.iter().zip(readable) {
        total += ink as usize;
        covered += (ink && seen) as usize;
    }
    Ok((total > 0).then(|| covered as f64 / total as f64))
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Line {
    pub page: u32,
    pub bounds: Rect,
    pub text: String,
    pub direction: String,
}

#[derive(Debug, Serialize)]
pub struct Alignment {
    pub agreeing: BTreeMap<usize, usize>,
    pub conflicts: BTreeMap<usize, Vec<usize>>,
}

/// Link only unique, mutually coincident lines which also agree on exact
/// characters (including signs). Keep conflicting observations as alternatives.
pub fn align(native: &[Line], read: &[Line]) -> Result<Alignment> {
    if native.len() > 512
        || read.len() > 512
        || native.iter().chain(read).any(|line| !line.bounds.valid())
    {
        return Err(RunError::Invalid(
            "line alignment exceeded its geometry or size bounds".into(),
        ));
    }
    let mut candidates = BTreeMap::<usize, Vec<usize>>::new();
    let mut reverse = BTreeMap::<usize, usize>::new();
    for (i, left) in native.iter().enumerate() {
        for (j, right) in read.iter().enumerate() {
            if left.page != right.page || left.direction != right.direction {
                continue;
            }
            let intersection = left.bounds.overlap(right.bounds);
            let union = left.bounds.area() + right.bounds.area() - intersection;
            if intersection >= union * 0.70 && union.is_finite() {
                candidates.entry(i).or_default().push(j);
                *reverse.entry(j).or_default() += 1;
            }
        }
    }
    let mut result = Alignment {
        agreeing: BTreeMap::new(),
        conflicts: BTreeMap::new(),
    };
    for (i, matches) in candidates {
        if let [j] = matches.as_slice()
            && reverse[j] == 1
            && native[i]
                .text
                .split_whitespace()
                .eq(read[*j].text.split_whitespace())
        {
            result.agreeing.insert(i, *j);
        } else {
            result.conflicts.insert(i, matches);
        }
    }
    Ok(result)
}
