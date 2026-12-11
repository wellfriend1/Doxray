//! Scoped MinHash candidates followed by monotone landmark verification.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::RunError;
use crate::store::Result;

const BANDS: usize = 16;
const ROWS: usize = 4;
const MAX_RECIPES: usize = 512;
const MAX_ANCHORS: usize = 96;
const MAX_CANDIDATES: usize = 64;
const MAX_COORDINATE: u16 = 10_000;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Anchor {
    /// Static label, not the changing value printed beside it.
    pub label: String,
    pub role: String,
    pub zone: u8,
    pub x: u16,
    pub y: u16,
    pub required: bool,
}

#[derive(Deserialize, Serialize)]
pub struct Recipe {
    pub id: String,
    pub anchors: Vec<Anchor>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
pub struct Thresholds {
    pub max_residual: u16,
    pub max_mean_cost: u16,
    pub min_margin: u16,
}

#[derive(Debug, Serialize)]
pub struct Match {
    pub suggested: Option<String>,
    pub reason: &'static str,
    pub candidates: usize,
    pub score: Option<u32>,
    pub margin: Option<u32>,
    pub fresh_values_required: bool,
}

pub struct Index {
    recipes: BTreeMap<String, Vec<Anchor>>,
    postings: BTreeMap<(usize, [u64; ROWS]), Vec<String>>,
}

impl Index {
    /// The owning application must use a separate index per workspace, schema
    /// and page role; no document values or evidence are stored in the index.
    pub fn build(recipes: Vec<Recipe>) -> Result<Self> {
        if recipes.len() > MAX_RECIPES {
            return Err(RunError::Invalid(
                "layout cohort exceeds the experimental limit".into(),
            ));
        }
        let mut result = Self {
            recipes: BTreeMap::new(),
            postings: BTreeMap::new(),
        };
        for recipe in recipes {
            let anchors = normalize(recipe.anchors)?;
            if recipe.id.is_empty()
                || recipe.id.len() > 128
                || result.recipes.contains_key(&recipe.id)
                || anchors.iter().filter(|anchor| anchor.required).count() < 3
            {
                return Err(RunError::Invalid(
                    "duplicate, invalid or weak layout recipe".into(),
                ));
            }
            let signature = signature(&anchors);
            for key in bands(&signature) {
                result
                    .postings
                    .entry(key)
                    .or_default()
                    .push(recipe.id.clone());
            }
            result.recipes.insert(recipe.id, anchors);
        }
        Ok(result)
    }

    pub fn suggest(&self, observed: Vec<Anchor>, policy: Thresholds) -> Result<Match> {
        if policy.max_residual == 0
            || policy.max_residual > 600
            || policy.min_margin == 0
            || policy.max_mean_cost > 900
        {
            return Err(RunError::Invalid(
                "invalid layout verification thresholds".into(),
            ));
        }
        let observed = normalize(observed)?;
        if observed.len() < 3 {
            return Ok(declined("insufficient_anchors", 0));
        }
        let signature = signature(&observed);
        let mut retrieved = BTreeSet::new();
        for key in bands(&signature) {
            if let Some(postings) = self.postings.get(&key) {
                retrieved.extend(postings.iter().map(String::as_str));
            }
        }
        let candidates = retrieved.len();
        if candidates == 0 {
            return Ok(declined("no_candidate", 0));
        }
        // LSH does not prove uniqueness. Verify the entire small cohort for
        // a suggestion, or return an explicit incomplete-search result.
        if self.recipes.len() > MAX_CANDIDATES {
            return Ok(declined("cohort_requires_bounded_fallback", candidates));
        }
        let mut scores: Vec<_> = self
            .recipes
            .iter()
            .filter_map(|(id, recipe)| {
                let score = best_alignment(recipe, &observed, policy)?;
                Some((score, id))
            })
            .collect();
        scores.sort_unstable();
        let Some(&(score, winner)) = scores.first() else {
            return Ok(declined("structural_drift", candidates));
        };
        if score > u32::from(policy.max_mean_cost) || !retrieved.contains(winner.as_str()) {
            return Ok(declined("score_or_retrieval_gate", candidates));
        }
        let margin = scores.get(1).map(|other| other.0 - score);
        if margin.is_some_and(|margin| margin < u32::from(policy.min_margin)) {
            return Ok(declined("ambiguous_alignment", candidates));
        }
        Ok(Match {
            suggested: Some(winner.clone()),
            reason: "unique_structural_suggestion",
            candidates,
            score: Some(score),
            margin,
            fresh_values_required: true,
        })
    }
}

fn declined(reason: &'static str, candidates: usize) -> Match {
    Match {
        suggested: None,
        reason,
        candidates,
        score: None,
        margin: None,
        fresh_values_required: true,
    }
}

fn normalize(mut anchors: Vec<Anchor>) -> Result<Vec<Anchor>> {
    if anchors.len() > MAX_ANCHORS {
        return Err(RunError::Invalid("too many layout anchors".into()));
    }
    for anchor in &mut anchors {
        if anchor.x > MAX_COORDINATE
            || anchor.y > MAX_COORDINATE
            || anchor.label.len() > 128
            || anchor.role.is_empty()
            || anchor.role.len() > 48
        {
            return Err(RunError::Invalid("invalid layout anchor".into()));
        }
        anchor.label = normalize_label(&anchor.label);
        if anchor.label.is_empty() {
            return Err(RunError::Invalid("empty layout label".into()));
        }
    }
    anchors.sort_by(|a, b| {
        (a.zone, a.y, a.x, &a.role, &a.label).cmp(&(b.zone, b.y, b.x, &b.role, &b.label))
    });
    if anchors.windows(2).any(|pair| {
        pair[0].zone == pair[1].zone
            && pair[0].role == pair[1].role
            && pair[0].label == pair[1].label
            && pair[0].x == pair[1].x
            && pair[0].y == pair[1].y
    }) {
        return Err(RunError::Invalid(
            "duplicate landmark at the same position".into(),
        ));
    }
    Ok(anchors)
}

pub(crate) fn normalize_label(label: &str) -> String {
    label
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn signature(anchors: &[Anchor]) -> [u64; BANDS * ROWS] {
    let mut minima = [u64::MAX; BANDS * ROWS];
    let mut features = BTreeSet::new();
    for anchor in anchors {
        let label = (&anchor.label, &anchor.role, anchor.zone);
        features.insert(serde_json::to_vec(&(0, label)).expect("string feature"));
        features.insert(
            serde_json::to_vec(&(1, label, anchor.x / 500, anchor.y / 500))
                .expect("position feature"),
        );
    }
    for pair in anchors
        .windows(2)
        .filter(|pair| pair[0].zone == pair[1].zone)
    {
        features.insert(
            serde_json::to_vec(&(2, pair[0].zone, &pair[0].label, &pair[1].label))
                .expect("adjacency feature"),
        );
    }
    for feature in features {
        for (seed, minimum) in minima.iter_mut().enumerate() {
            let mut hash = Sha256::new();
            hash.update(b"doxray-layout-minhash-v1\0");
            hash.update((seed as u32).to_le_bytes());
            hash.update(&feature);
            let hash = hash.finalize();
            let sample = u64::from_le_bytes(hash[..8].try_into().expect("eight hash bytes"));
            *minimum = (*minimum).min(sample);
        }
    }
    minima
}

fn bands(signature: &[u64; BANDS * ROWS]) -> impl Iterator<Item = (usize, [u64; ROWS])> + '_ {
    signature
        .chunks_exact(ROWS)
        .enumerate()
        .map(|(band, values)| (band, values.try_into().expect("complete band")))
}

fn best_alignment(recipe: &[Anchor], observed: &[Anchor], policy: Thresholds) -> Option<u32> {
    let mut transforms = BTreeSet::from([(0, 0)]);
    for expected in recipe.iter().filter(|anchor| anchor.required).take(3) {
        for actual in observed
            .iter()
            .filter(|actual| compatible(expected, actual))
            .take(4)
        {
            let dx = i32::from(actual.x) - i32::from(expected.x);
            let dy = i32::from(actual.y) - i32::from(expected.y);
            if dx.unsigned_abs().max(dy.unsigned_abs()) <= u32::from(policy.max_residual) {
                transforms.insert((dx, dy));
            }
        }
    }
    transforms
        .into_iter()
        .filter_map(|shift| monotone(recipe, observed, shift, u32::from(policy.max_residual)))
        .min()
        .map(|cost| cost.div_ceil(recipe.len() as u32))
}

fn compatible(left: &Anchor, right: &Anchor) -> bool {
    left.zone == right.zone && left.role == right.role && left.label == right.label
}

fn monotone(recipe: &[Anchor], observed: &[Anchor], shift: (i32, i32), limit: u32) -> Option<u32> {
    let mut previous: Vec<_> = (0..=observed.len())
        .map(|index| Some(index as u32 * 20))
        .collect();
    for expected in recipe {
        let mut row = vec![None; observed.len() + 1];
        if !expected.required {
            row[0] = previous[0].map(|cost| cost + 100);
        }
        for (j, actual) in observed.iter().enumerate() {
            let extra = row[j].map(|cost| cost + 20);
            let miss = if expected.required {
                None
            } else {
                previous[j + 1].map(|cost| cost + 100)
            };
            let residual = (i32::from(expected.x) + shift.0 - i32::from(actual.x))
                .unsigned_abs()
                .max((i32::from(expected.y) + shift.1 - i32::from(actual.y)).unsigned_abs());
            let matched = previous[j]
                .filter(|_| compatible(expected, actual) && residual <= limit)
                .map(|cost| cost + residual);
            row[j + 1] = [extra, miss, matched].into_iter().flatten().min();
        }
        previous = row;
    }
    previous[observed.len()]
}
