//! Resolve issuer fields from a mailing block in the receipt header.

use std::sync::LazyLock;

use regex::Regex;

use super::{CONTACT, DATE, ORGANIZATION, Positioned, cite_address};
use crate::extraction::{Field, FieldValue, MAX_LOCAL_OCR_SPAN_LINES};

static STREET: LazyLock<Regex> = LazyLock::new(|| Regex::new(
    r"(?i)\b(?:jalan|jln|jl|lorong|persiaran|avenue|ave|street|road|ruko|blok|komplek|taman|bandar|lot|floor|flo?r|unit|suite)\b|\bno\.?\s*[0-9]",
).expect("fixed address anchor"));
static POSTCODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(
    r"(?i)\b[0-9]{5}(?:[\s,.]+\p{L}|\s*$)",
).expect("fixed postcode pattern"));
static HEADER_END: LazyLock<Regex> = LazyLock::new(|| Regex::new(
    r"(?i)^\s*(?:(?:bill|ship|sold|deliver)\s+to\b|(?:customer|buyer|purchaser)\s*(?:[:：]|address\b)|(?:receipt|order|(?:cash\s+)?inv(?:oice)?)\s*(?:no\.?\b|number\b|[#:]|[0-9])|(?:date|tarikh|tanggal)\b)",
).expect("fixed receipt header boundary"));
static NAME_EXCLUSION: LazyLock<Regex> = LazyLock::new(|| Regex::new(
    r"(?i)\b(?:registration|reg|ssm|fka|owned\s+by|thank\s+you|for\s+shopping|welcome|website|www)\b",
).expect("fixed issuer name exclusion"));
static LEGAL_SUFFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(
    r"(?i)\b(?:bhd|sb|company|enterprise)\.?\s*$",
).expect("fixed issuer suffix"));
static REGISTRATION: LazyLock<Regex> = LazyLock::new(|| Regex::new(
    r"(?i)\s*\(\s*[0-9][0-9a-z./\s-]{2,}\s*\)(?:\s*fka\b.*)?\s*$",
).expect("fixed registration suffix"));
static PREMISES: LazyLock<Regex> = LazyLock::new(|| Regex::new(
    r"(?i)\b(?:floor|flo?r|level|unit|suite|lot)\b",
).expect("fixed building and unit pattern"));
static CONTACT_START: LazyLock<Regex> = LazyLock::new(|| Regex::new(
    r"(?i)^\s*(?:tel(?:ephone)?|fax|phone|mobile|whatsapp|gst\s+(?:id|reg(?:istration)?))\b",
).expect("fixed receipt contact anchors"));

pub(super) fn candidates(
    lines: &[Positioned<'_>], field: &Field, extend_address: bool,
) -> Vec<(usize, FieldValue)> {
    let registered = format!("{} {}", field.label, field.description)
        .split(|character: char| !character.is_alphabetic())
        .any(|term| term.eq_ignore_ascii_case("legal") || term.eq_ignore_ascii_case("registered"));
    let mut candidates = Vec::new();
    for page in lines.chunk_by(|left, right| left.receipt.id == right.receipt.id) {
        let header: Vec<_> = page.iter()
            .take_while(|line| !HEADER_END.is_match(&line.line.text))
            .filter(|line| line.top(48))
            .copied()
            .collect();
        for (end, postal) in header.iter().enumerate() {
            if !address_text(&postal.line.text) || !POSTCODE.is_match(&postal.line.text) {
                continue;
            }
            let mut start = end;
            while start > 0 && end - start < 3
                && address_text(&header[start - 1].line.text)
                && !POSTCODE.is_match(&header[start - 1].line.text)
                && vertically_adjacent(&header[start - 1], &header[start])
            {
                start -= 1;
            }
            let Some(mut first_street) = (start..=end).find(|&index| STREET.is_match(&header[index].line.text)) else {
                continue;
            };
            if extend_address && first_street > 1 {
                // A unit/floor line can precede a venue name and a separate
                // street line. Don't promote the intervening venue to issuer.
                let preceding = first_street - 1;
                let unit = preceding - 1;
                if address_text(&header[unit].line.text)
                    && PREMISES.is_match(&header[unit].line.text)
                    && address_text(&header[preceding].line.text)
                    && !STREET.is_match(&header[preceding].line.text)
                    && vertically_adjacent(&header[unit], &header[preceding])
                    && vertically_adjacent(&header[preceding], &header[first_street])
                    && end - unit < MAX_LOCAL_OCR_SPAN_LINES
                {
                    first_street = unit;
                }
            }
            let issuer = header[..first_street].iter().rev().take(4)
                .take_while(|line| !CONTACT.is_match(&line.line.text))
                .find_map(|line| issuer_name(line, postal, registered));
            // A postcode alone is not sufficient to identify the issuer.
            if let Some(issuer) = issuer {
                let value = if field.id == "company" {
                    Some(issuer)
                } else {
                    cite_address(&header[first_street..=end])
                };
                if let Some(value) = value {
                    candidates.push((1, value));
                }
            }
        }
        if extend_address && field.id == "address" && !header.iter().any(|line| POSTCODE.is_match(&line.line.text)) {
            candidates.extend(contact_bounded_addresses(&header));
        }
    }
    candidates
}

/// Use geometry when an intervening OCR line breaks the ordinary header
/// sequence. Keep every address component in its original receipt order.
pub(super) fn graph_candidates(lines: &[Positioned<'_>], field: &Field) -> Vec<(usize, FieldValue)> {
    let mut candidates = Vec::new();
    for page in lines.chunk_by(|left, right| left.receipt.id == right.receipt.id) {
        if !page[0].receipt.uses_issuer_graph() {
            continue;
        }
        let cutoff = page.iter().filter(|line| HEADER_END.is_match(&line.line.text))
            .map(|line| line.line.bounds[1]).min().unwrap_or(u32::MAX);
        let header: Vec<_> = page.iter().copied()
            .filter(|line| line.top(48) && line.line.bounds[3] <= cutoff).collect();
        for postal in header.iter().filter(|line| {
            POSTCODE.is_match(&line.line.text) && address_text(&line.line.text)
        }) {
            let mut block = vec![*postal];
            while block.len() < MAX_LOCAL_OCR_SPAN_LINES {
                let below = block.last().expect("the postal anchor starts the block");
                let prior = header.iter().filter(|line| {
                    address_text(&line.line.text) && !POSTCODE.is_match(&line.line.text)
                        && graph_gap(line, below, 2).is_some()
                }).min_by_key(|line| graph_gap(line, below, 2));
                let Some(prior) = prior else { break };
                block.push(*prior);
                if STREET.is_match(&prior.line.text) {
                    break;
                }
            }
            let street = block.last().expect("the postal anchor starts the block");
            if !STREET.is_match(&street.line.text) {
                continue;
            }
            // Require a nearby printed legal issuer in the same column.
            // A visually prominent shop name alone does not identify it.
            let issuer = header.iter().filter_map(|line| {
                Some((graph_gap(line, street, 3)?, issuer_name(line, postal, true)?))
            }).min_by_key(|(gap, _)| *gap);
            let Some((_, issuer)) = issuer else { continue };
            if field.id == "company" {
                candidates.push((1, issuer));
            } else {
                block.reverse();
                if let Some(address) = cite_address(&block) {
                    candidates.push((1, address));
                }
            }
        }
    }
    candidates
}

fn graph_gap(above: &Positioned<'_>, below: &Positioned<'_>, max_heights: u32) -> Option<(u32, u32)> {
    let [left, top, right, bottom] = above.line.bounds;
    let [other_left, other_top, other_right, other_bottom] = below.line.bounds;
    let height = (bottom - top).min(other_bottom - other_top).max(1);
    let overlap = right.min(other_right).saturating_sub(left.max(other_left));
    let gap = other_top.saturating_sub(bottom);
    (above.index < below.index && top < other_top && bottom <= other_top.saturating_add(height / 4)
        && gap <= max_heights * height
        && overlap * 2 >= (right - left).min(other_right - other_left))
        .then_some((gap, left.abs_diff(other_left)))
}

fn contact_bounded_addresses(header: &[Positioned<'_>]) -> Vec<(usize, FieldValue)> {
    let mut candidates = Vec::new();
    for (start, line) in header.iter().enumerate() {
        if !address_text(&line.line.text) || !STREET.is_match(&line.line.text) || start == 0
            || issuer_name(&header[start - 1], line, true).is_none()
        {
            continue;
        }
        let tail = &header[start..];
        let Some(end) = tail.iter().take(MAX_LOCAL_OCR_SPAN_LINES + 1)
            .position(|line| CONTACT_START.is_match(&line.line.text))
        else {
            continue;
        };
        let block = &tail[..end];
        if block.iter().all(|line| address_text(&line.line.text))
            && block.windows(2).all(|pair| vertically_adjacent(&pair[0], &pair[1]))
            && let Some(value) = cite_address(block)
        {
            candidates.push((1, value));
        }
    }
    candidates
}

fn address_text(text: &str) -> bool {
    text.chars().filter(|character| character.is_alphabetic()).take(3).count() == 3
        && !CONTACT.is_match(text) && !ORGANIZATION.is_match(text)
        && !NAME_EXCLUSION.is_match(text) && !DATE.is_match(text)
}

fn vertically_adjacent(above: &Positioned<'_>, below: &Positioned<'_>) -> bool {
    let [left, top, right, bottom] = above.line.bounds;
    let [next_left, next_top, next_right, next_bottom] = below.line.bounds;
    let height = (bottom - top).max(next_bottom - next_top);
    let intersection = right.min(next_right).saturating_sub(left.max(next_left));
    below.index == above.index + 1 && next_top > top
        && next_top.saturating_sub(bottom) <= height
        && intersection * 2 >= (right - left).min(next_right - next_left)
}

fn issuer_name(line: &Positioned<'_>, postal: &Positioned<'_>, registered: bool) -> Option<FieldValue> {
    let raw = line.line.text.trim();
    if !address_text(raw) && !ORGANIZATION.is_match(raw)
        || STREET.is_match(raw) || POSTCODE.is_match(raw)
        || line.line.bounds[3] >= postal.line.bounds[1]
        || NAME_EXCLUSION.is_match(raw)
    {
        return None;
    }
    let suffix = REGISTRATION.find(raw);
    let name = suffix.map_or(raw, |registration| raw[..registration.start()].trim());
    let corporate = ORGANIZATION.is_match(name) || LEGAL_SUFFIX.is_match(name);
    if registered && !corporate
        || !corporate && (name.split_whitespace().count() < 2
            || name.chars().filter(char::is_ascii_digit).count() * 4 > name.chars().count())
    {
        return None;
    }
    line.cite(name)
}
