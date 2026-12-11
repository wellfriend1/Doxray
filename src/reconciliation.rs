//! Conservative match proposals and durable reviewer decisions.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

use crate::RunError;
use crate::extraction::{Citation, Entity, FieldType, Plan, Record, Results};
use crate::store::Result;

pub type RecordId = (u64, usize);
type Pair = (RecordId, RecordId);

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkAction {
    Link,
    KeepSeparate,
    Clear,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LinkDecision {
    pub left: RecordId,
    pub right: RecordId,
    pub action: LinkAction,
}

impl LinkDecision {
    fn pair(&self) -> Pair {
        (self.left.min(self.right), self.left.max(self.right))
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Suggestion {
    pub left: RecordId,
    pub right: RecordId,
    pub matching_fields: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub similar_fields: Vec<String>,
    pub conflicting_fields: Vec<String>,
}

impl Results {
    pub(crate) fn apply_links(&mut self, updates: &[LinkDecision]) -> Result<()> {
        let mut changed = BTreeSet::new();
        for update in updates {
            let pair = update.pair();
            if pair.0 == pair.1
                || !changed.insert(pair)
                || [pair.0, pair.1].iter().any(|&(occurrence, index)| {
                    !self.sources.iter().any(|source| {
                        source.occurrence == occurrence && index < source.records.len()
                    })
                })
            {
                return Err(RunError::Invalid(
                    "invalid or repeated record match target".into(),
                ));
            }
            self.link_decisions.retain(|prior| prior.pair() != pair);
            if update.action != LinkAction::Clear {
                self.link_decisions.push(LinkDecision {
                    left: pair.0,
                    right: pair.1,
                    action: update.action,
                });
            }
        }
        if self.link_decisions.len() > 512 {
            return Err(RunError::Invalid("too many record match decisions".into()));
        }
        self.link_decisions.sort_by_key(LinkDecision::pair);
        Ok(())
    }

    pub(crate) fn reconcile(&mut self) -> Result<()> {
        let records: BTreeMap<_, _> = self
            .sources
            .iter()
            .flat_map(|source| {
                source
                    .records
                    .iter()
                    .enumerate()
                    .map(|(index, record)| ((source.occurrence, index), record))
            })
            .collect();
        let identity_field = self.plan.identity_field.as_deref();
        let identities: BTreeMap<RecordId, &str> = self
            .sources
            .iter()
            .flat_map(|source| {
                let allow_source = source.allows_unreviewed_fields();
                source.records.iter().enumerate().filter_map(move |(index, record)| {
                    if !source.document_scope_resolved(record.logical_document) {
                        return None;
                    }
                    let field = identity_field?;
                    let value = record.fields.get(field)?;
                    let source_review = record.needs_source_review();
                    let accepted = source.field_review_accepted(index, record, field, value);
                    (accepted || allow_source && !source_review && matches!(value.evidence, Citation::Native { .. }))
                        .then_some(((source.occurrence, index), value.value.as_str()))
                })
            })
            .collect();
        let mut groups = Groups {
            parent: records.keys().map(|&id| (id, id)).collect(),
            identities: identities.clone(),
            separate: self
                .link_decisions
                .iter()
                .filter(|decision| decision.action == LinkAction::KeepSeparate)
                .map(LinkDecision::pair)
                .collect(),
        };
        for decision in self
            .link_decisions
            .iter()
            .filter(|decision| decision.action == LinkAction::Link)
        {
            if !groups.merge(decision.left, decision.right) {
                return Err(RunError::Conflict(
                    "record link disagrees with stable identifiers or a keep-separate decision"
                        .into(),
                ));
            }
        }
        let mut representatives: BTreeMap<&str, Vec<RecordId>> = BTreeMap::new();
        for (id, value) in identities {
            let groups_for_id = representatives.entry(value).or_default();
            if !groups_for_id.iter().any(|&other| groups.merge(other, id)) {
                groups_for_id.push(id);
            }
        }
        let mut entities = BTreeMap::new();
        for (&id, record) in &records {
            let root = groups.root(id);
            let entity = entities.entry(root).or_insert_with(|| Entity {
                identity: groups.identities.get(&root).map_or_else(
                    || format!("reviewed {}:{}", root.0, root.1),
                    |value| (*value).into(),
                ),
                members: Vec::new(),
                fields: BTreeMap::new(),
            });
            entity.members.push(id);
            for (field, candidate) in &record.fields {
                let alternatives = entity.fields.entry(field.clone()).or_default();
                if !alternatives
                    .iter()
                    .any(|value| value.value == candidate.value)
                {
                    alternatives.push(candidate.clone());
                }
            }
        }
        self.entities = entities
            .into_iter()
            .filter_map(|(root, entity)| {
                (groups.identities.contains_key(&root) || entity.members.len() > 1)
                    .then_some(entity)
            })
            .collect();
        self.entities.sort_by(|left, right| {
            left.identity
                .cmp(&right.identity)
                .then_with(|| left.members.cmp(&right.members))
        });
        self.match_suggestions = suggestions(&records, &self.plan, &groups);
        Ok(())
    }
}

struct Groups<'a> {
    parent: BTreeMap<RecordId, RecordId>,
    identities: BTreeMap<RecordId, &'a str>,
    separate: BTreeSet<Pair>,
}

impl Groups<'_> {
    fn root(&self, mut id: RecordId) -> RecordId {
        while let Some(&parent) = self.parent.get(&id) {
            if parent == id {
                break;
            }
            id = parent;
        }
        id
    }

    fn available(&self, a: RecordId, b: RecordId) -> bool {
        !(self
            .identities
            .get(&a)
            .zip(self.identities.get(&b))
            .is_some_and(|(left, right)| left != right)
            || self.separate.iter().any(|&(left, right)| {
                let (left, right) = (self.root(left), self.root(right));
                (left == a && right == b) || (left == b && right == a)
            }))
    }

    fn merge(&mut self, a: RecordId, b: RecordId) -> bool {
        if !self.parent.contains_key(&a) || !self.parent.contains_key(&b) {
            return false;
        }
        let (a, b) = (self.root(a), self.root(b));
        if a == b {
            return true;
        }
        if !self.available(a, b) {
            return false;
        }
        let (first, second) = (a.min(b), a.max(b));
        self.parent.insert(second, first);
        if let Some(id) = self.identities.remove(&second) {
            self.identities.entry(first).or_insert(id);
        }
        true
    }
}

fn normalize(value: &str) -> String {
    value
        .split_whitespace()
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

fn suggestions(
    records: &BTreeMap<RecordId, &Record>,
    plan: &Plan,
    groups: &Groups<'_>,
) -> Vec<Suggestion> {
    let mut pairs = BTreeMap::<Pair, MatchFields>::new();
    for field in plan
        .fields
        .iter()
        .filter(|field| plan.match_fields.contains(&field.id))
    {
        let mut exact = BTreeMap::<String, Vec<RecordId>>::new();
        let mut approximate = BTreeMap::<String, Vec<RecordId>>::new();
        let mut keys = BTreeMap::new();
        for (&id, record) in records {
            if let Some(value) = record.fields.get(&field.id) {
                let plain = normalize(&value.value);
                if plain.len() < 3 || !plain.chars().any(char::is_alphanumeric) {
                    continue;
                }
                add_index(&mut exact, plain.clone(), id);
                let fuzzy = match field.kind {
                    FieldType::Date => canonical_date(&plain),
                    FieldType::Text => canonical_text(&plain),
                    _ => None,
                };
                if let Some(key) = &fuzzy {
                    add_index(&mut approximate, key.clone(), id);
                    if field.kind == FieldType::Text && key.chars().count() >= 6 {
                        for offset in key.char_indices().map(|(offset, _)| offset) {
                            let end = offset + key[offset..].chars().next().unwrap().len_utf8();
                            let mut shorter = key[..offset].to_owned();
                            shorter.push_str(&key[end..]);
                            add_index(&mut approximate, shorter, id);
                        }
                    }
                }
                keys.insert(id, (plain, fuzzy));
            }
        }
        for pair in candidate_pairs(exact, groups) {
            pairs
                .entry(pair)
                .or_default()
                .exact
                .insert(field.id.as_str());
        }
        for (left, right) in candidate_pairs(approximate, groups) {
            let (left_plain, left_key) = &keys[&left];
            let (right_plain, right_key) = &keys[&right];
            let (Some(left_key), Some(right_key)) = (left_key, right_key) else {
                continue;
            };
            if left_plain != right_plain
                && (left_key == right_key
                    || (field.kind == FieldType::Text
                        && left_key.chars().count().min(right_key.chars().count()) >= 6
                        && one_edit(left_key, right_key)))
            {
                pairs
                    .entry((left, right))
                    .or_default()
                    .similar
                    .insert(field.id.as_str());
            }
        }
    }
    let mut pairs: Vec<_> = pairs.into_iter().collect();
    pairs.sort_by_key(|(pair, fields)| {
        (
            std::cmp::Reverse(fields.exact.len()),
            std::cmp::Reverse(fields.similar.len()),
            *pair,
        )
    });
    pairs
        .into_iter()
        .take(256)
        .map(|((left, right), fields)| {
            let conflicting_fields = records[&left]
                .fields
                .iter()
                .filter_map(|(field, candidate)| {
                    let other = records[&right].fields.get(field)?;
                    (!fields.similar.contains(field.as_str())
                        && normalize(&other.value) != normalize(&candidate.value))
                    .then(|| field.clone())
                })
                .collect();
            Suggestion {
                left,
                right,
                matching_fields: fields.exact.into_iter().map(str::to_owned).collect(),
                similar_fields: fields.similar.into_iter().map(str::to_owned).collect(),
                conflicting_fields,
            }
        })
        .collect()
}

#[derive(Default)]
struct MatchFields<'a> {
    exact: BTreeSet<&'a str>,
    similar: BTreeSet<&'a str>,
}

fn add_index(index: &mut BTreeMap<String, Vec<RecordId>>, key: String, id: RecordId) {
    let bucket = index.entry(key).or_default();
    if bucket.len() <= 16 && bucket.last() != Some(&id) {
        bucket.push(id);
    }
}

fn candidate_pairs(index: BTreeMap<String, Vec<RecordId>>, groups: &Groups<'_>) -> BTreeSet<Pair> {
    let mut candidates = BTreeSet::new();
    for bucket in index.into_values().filter(|entries| entries.len() <= 16) {
        for (offset, &left) in bucket.iter().enumerate() {
            for &right in &bucket[offset + 1..] {
                let (a, b) = (groups.root(left), groups.root(right));
                if a != b && groups.available(a, b) {
                    candidates.insert((left, right));
                }
            }
        }
    }
    candidates
}

fn canonical_text(value: &str) -> Option<String> {
    let mut key = String::new();
    let mut count = 0;
    for character in value
        .nfkd()
        .filter(|character| !is_combining_mark(*character))
    {
        if character.is_alphabetic() {
            key.extend(character.to_lowercase());
            count += 1;
        } else if !(character.is_whitespace()
            || matches!(character, '-' | '\'' | '’' | '.' | ',' | '‐' | '‑'))
        {
            return None; // Free text containing digits may be a reference, money, or another identifier.
        }
        if count > 48 {
            return None;
        }
    }
    (count >= 4).then_some(key)
}

fn canonical_date(value: &str) -> Option<String> {
    let parts: Vec<_> = value.split(['-', '/', '.']).collect();
    let [first, second, third] = parts.as_slice() else {
        return None;
    };
    if parts
        .iter()
        .any(|part| part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return None;
    }
    let (year, month, day) = if first.len() == 4 {
        (*first, *second, *third)
    } else if third.len() == 4 && first.parse::<u8>().ok()? > 12 {
        (*third, *second, *first)
    } else if third.len() == 4 && second.parse::<u8>().ok()? > 12 {
        (*third, *first, *second)
    } else {
        return None;
    };
    let (y, m, d) = (
        year.parse::<u16>().ok()?,
        month.parse::<u8>().ok()?,
        day.parse::<u8>().ok()?,
    );
    let max_day = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
        2 => 28,
        _ => return None,
    };
    (y != 0 && (1..=max_day).contains(&d)).then(|| format!("{y:04}-{m:02}-{d:02}"))
}

fn one_edit(left: &str, right: &str) -> bool {
    let left: Vec<_> = left.chars().collect();
    let right: Vec<_> = right.chars().collect();
    let common = left.iter().zip(&right).take_while(|(a, b)| a == b).count();
    let left = &left[common..];
    let right = &right[common..];
    match (left, right) {
        ([a, b, a_rest @ ..], [c, d, b_rest @ ..]) if a == d && b == c && a_rest == b_rest => true,
        ([_a, a_rest @ ..], [_b, b_rest @ ..]) if a_rest == b_rest => true,
        ([_a, a_rest @ ..], b_rest) if a_rest == b_rest => true,
        (a_rest, [_b, b_rest @ ..]) => a_rest == b_rest,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{canonical_date, canonical_text, one_edit};

    #[test]
    fn fuzzy_matching_keeps_numeric_references_and_ambiguous_dates_out() {
        assert_eq!(canonical_text("María-José"), canonical_text("Maria Jose"));
        assert!(one_edit("johnson", "jonhson"));
        assert!(one_edit("johnson", "johson"));
        assert!(!one_edit("johnson", "jackson"));
        assert!(canonical_text("REF-123456").is_none());
        assert_eq!(canonical_date("2024-02-29"), canonical_date("29/02/2024"));
        assert!(canonical_date("03/04/2024").is_none());
        assert!(canonical_date("2023-02-29").is_none());
    }
}
