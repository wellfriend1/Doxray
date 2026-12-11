//! Bind fields to exact text spans in positioned OCR lines.

use std::{collections::BTreeSet, sync::LazyLock};

use regex::Regex;

use super::Quote;
use crate::extraction::{Citation, Field, FieldType, FieldValue, Fields, LocalSpanPart, Plan};
use crate::local_ocr::{Line, Receipt};

#[path = "positioned/receipt_header.rs"]
mod receipt_header;

static AMOUNT: LazyLock<Regex> = LazyLock::new(|| Regex::new(
    r"(?i)^(?:[-+−]\s*|\(\s*)?(?:(?:RM|MYR|RP\.?|IDR|USD|EUR|SGD|GBP|AUD|CAD|JPY|THB|[$€£¥])\s*)?[-+−]?[0-9]+(?:[.,][0-9]+)*(?:\s*(?:RM|MYR|RP|IDR|USD|EUR|SGD|GBP|JPY|THB|CR|DR))?\)?$",
).expect("fixed amount pattern"));
static DATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(
    r"(?i)\b(?:[12][0-9]{3}[-/.][0-9]{1,2}[-/.][0-9]{1,2}|[0-9]{1,2}[-/.][0-9]{1,2}[-/.](?:[12][0-9]{3}|[0-9]{2})|[0-9]{1,2}[- /.]+(?:jan(?:uary|uari)?|feb(?:ruary|ruari)?|mar(?:ch|et)?|apr(?:il)?|may|mei|jun(?:e|i)?|jul(?:y|i)?|aug(?:ust)?|agustus|sep(?:t(?:ember)?)?|oct(?:ober)?|okt(?:ober)?|nov(?:ember)?|dec(?:ember)?|dis(?:ember)?|des(?:ember)?)[- /.]+(?:[12][0-9]{3}|[0-9]{2}))\b",
).expect("fixed date pattern"));
static ORGANIZATION: LazyLock<Regex> = LazyLock::new(|| Regex::new(
    r"(?i)\b(?:sdn\.?\s*bhd\.?|berhad|ltd\.?|limited|llc|inc\.?|plc|gmbh|sarl|pte\.?\s+ltd\.?|pt\.?\s+\p{L}|cv\.?\s+\p{L})\b",
).expect("fixed organization pattern"));
static ADDRESS: LazyLock<Regex> = LazyLock::new(|| Regex::new(
    r"(?i)\b(?:jalan|jln|jl|lorong|persiaran|avenue|ave|street|road|ruko|blok|komplek|taman|bandar|no|lot)\b",
).expect("fixed address pattern"));
static POSTAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(
    r"(?i)\b[0-9]{5}\s+\p{L}",
).expect("fixed postal pattern"));
static CONTACT: LazyLock<Regex> = LazyLock::new(|| Regex::new(
    r"(?i)\b(?:tel|phone|fax|cashier|date|tax|receipt|total|invoice|gst|npwp|struk)\b|@",
).expect("fixed contact pattern"));
static RECEIPT_TOTAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(
    r"(?ix)^(?:
      (?P<final>grand\s*total|total\s+(?:payable|to\s+pay|bayar)|amount\s+(?:payable|due)|net\s+total\s+rounded)\b
      |(?P<inclusive>total\s+(?:sales\s+)?(?:after\s+adj\.?\s+)?\(?\s*(?:
        gst\s+incl\b\.?|inc(?:l(?:usive)?)?\.?\s+(?:of\s+)?(?:gst|tax)\b
      )(?:\s*@\s*[0-9]+(?:[.,][0-9]+)?\s*%)?\s*\)?)
      |(?P<net>net\s+total)\b
      |(?P<plain>(?:[0-9]{1,2}\s+)?total)\b
    )",
).expect("fixed receipt-total labels"));
static LABEL_CURRENCY: LazyLock<Regex> = LazyLock::new(|| Regex::new(
    r"(?i)^(?:\(\s*(?:RM|MYR|RP\.?|IDR|USD|EUR|SGD|GBP)\s*\)?|(?:RM|MYR|RP\.?|IDR|USD|EUR|SGD|GBP)\s*$)",
).expect("fixed receipt label currency"));

#[derive(Clone, Copy)]
struct Positioned<'a> {
    quote: &'a Quote,
    receipt: &'a Receipt,
    index: usize,
    line: &'a Line,
}

impl Positioned<'_> {
    fn cite(&self, value: &str) -> Option<FieldValue> {
        let start = self.line.text.find(value)?;
        if self.line.text.rfind(value) != Some(start) {
            return None;
        }
        let end = start + value.len();
        if value.is_empty() || value.len() > 512
            || !self.line.words.iter().any(|word| word.start < end && start < word.end)
            || self.line.words.iter().any(|word| word.start < end && start < word.end && word.confidence < 55)
        {
            return None;
        }
        let mut evidence = self.quote.evidence.clone();
        let Citation::LocalOcr { start: first, end: last, .. } = &mut evidence else {
            return None;
        };
        *first = start;
        *last = end;
        Some(FieldValue { value: value.into(), evidence })
    }

    fn top(&self, percent: u32) -> bool {
        self.receipt.crop == [0, 0, self.receipt.size[0], self.receipt.size[1]]
            && self.line.bounds[1] * 100 <= self.receipt.size[1] * percent
    }
}

pub(super) fn extract(
    quotes: &[Quote], plan: &Plan, receipts: &[Receipt], recognition_profile: u32,
) -> (Fields, BTreeSet<String>) {
    let lines: Vec<_> = quotes.iter().filter_map(|quote| {
        let Citation::LocalOcr { receipt_id, line, .. } = &quote.evidence else {
            return None;
        };
        let receipt = receipts.iter().find(|receipt| receipt.id == *receipt_id)?;
        Some(Positioned { quote, receipt, index: *line, line: receipt.lines.get(*line)? })
    }).collect();
    let mut fields = Fields::new();
    let mut conflicts = BTreeSet::new();
    for field in &plan.fields {
        let receipt_total = recognition_profile >= 17 && plan.receipt_layout
            && field.id == "total" && field.kind == FieldType::Money;
        let labeled = labeled_values(&lines, field, receipt_total);
        let candidates = if labeled.is_empty() && plan.receipt_layout {
            let header = if recognition_profile >= 18 && field.kind == FieldType::Text
                && matches!(field.id.as_str(), "company" | "address")
            {
                receipt_header::candidates(&lines, field, recognition_profile >= 20)
            } else {
                Vec::new()
            };
            if header.is_empty() { receipt_values(&lines, field) } else { header }
        } else {
            labeled
        };
        let mut resolved = if receipt_total && lines.iter().any(|line| line.receipt.uses_hybrid_ppocr()) {
            reconcile_total(&lines, candidates)
        } else {
            unique(candidates)
        };
        if !matches!(resolved, Ok(Some(_))) && plan.receipt_layout && field.kind == FieldType::Text
            && matches!(field.id.as_str(), "company" | "address")
            && let Some(value) = unique(receipt_header::graph_candidates(&lines, field)).ok().flatten()
        {
            resolved = Ok(Some(value));
        }
        match resolved {
            Ok(Some(value)) => { fields.insert(field.id.clone(), value); }
            Ok(None) => {}
            Err(()) => { conflicts.insert(field.id.clone()); }
        }
    }
    (fields, conflicts)
}

fn reconcile_total(
    lines: &[Positioned<'_>], mut candidates: Vec<(usize, FieldValue)>,
) -> Result<Option<FieldValue>, ()> {
    let Some(highest_rank) = candidates.iter().map(|(rank, _)| *rank).max() else {
        return Ok(None);
    };
    candidates.retain(|(rank, _)| *rank == highest_rank);
    if candidates.iter().all(|(_, value)| value.value == candidates[0].1.value) {
        return unique(candidates);
    }
    let Citation::LocalOcr { receipt_id, .. } = &candidates[0].1.evidence else {
        return Err(());
    };
    if candidates.iter().any(|(_, value)| {
        !matches!(&value.evidence, Citation::LocalOcr { receipt_id: other, .. } if other == receipt_id)
    }) {
        return Err(());
    }
    let page: Vec<_> = lines.iter().copied().filter(|line| line.receipt.id == *receipt_id).collect();
    let component = |label: &str, aliases: &[&str]| {
        let field = Field {
            id: label.to_lowercase(),
            label: label.into(),
            kind: FieldType::Money,
            description: String::new(),
            aliases: aliases.iter().map(|alias| (*alias).into()).collect(),
        };
        let value = unique(labeled_values(&page, &field, false)).ok()?;
        match value {
            Some(value) => Some(Some(printed_decimal(&value.value)?)),
            // An observed component without a usable amount is not zero.
            None if page.iter().any(|line| label_prefix(line.line.text.trim(), &field).is_some()) => None,
            None => Some(None),
        }
    };
    let result = (|| {
        let subtotal = component("Subtotal", &["Sub Total", "Sub-total"])??;
        let tax = component("Tax", &["Sales Tax", "GST", "VAT"])?;
        let discount = component("Discount", &["Total Discount"])?;
        if tax.is_none() && discount.is_none() {
            return None;
        }
        let operands = [Some(subtotal), tax, discount];
        let currency = operands.iter().flatten().find_map(|(_, currency)| *currency);
        if operands.iter().flatten().any(|(_, unit)| *unit != currency) {
            return None;
        }
        let expected = subtotal.0.checked_add(tax.map_or(0, |amount| amount.0))?
            .checked_sub(discount.map_or(0, |amount| amount.0))?;
        Some((expected, currency))
    })();
    let Some(expected) = result else {
        return unique(candidates);
    };
    let matches: Vec<_> = candidates.iter()
        .filter(|(_, value)| printed_decimal(&value.value) == Some(expected))
        .cloned().collect();
    if matches.is_empty() {
        return unique(candidates);
    }
    // Resolve only among the already cited alternatives. The arithmetic is
    // supporting evidence, not authorization to verify or rewrite OCR text.
    unique(matches)
}

fn printed_decimal(value: &str) -> Option<(i128, Option<&'static str>)> {
    let value = value.trim();
    let currency = [("MYR", "MYR"), ("RM", "MYR"), ("USD", "USD"), ("EUR", "EUR"), ("GBP", "GBP")]
        .into_iter().find_map(|(code, unit)| value.strip_prefix(code).map(|rest| (rest.trim(), unit)));
    let (value, unit) = currency.map_or((value, None), |(rest, unit)| (rest, Some(unit)));
    let (_, fraction) = value.split_once('.')?;
    if fraction.len() != 2 {
        return None;
    }
    let amount = crate::money::Decimal::parse(value, 2)?.minor_units(2)?;
    Some((amount, unit))
}

fn labeled_values(lines: &[Positioned<'_>], field: &Field, receipt_total: bool) -> Vec<(usize, FieldValue)> {
    let mut candidates = Vec::new();
    for line in lines {
        let text = line.line.text.trim();
        let ordinary_label = label_prefix(text, field);
        let receipt_label = receipt_total.then(|| receipt_total_prefix(text)).flatten();
        let Some((rank, tail, separator)) = ordinary_label.into_iter().chain(receipt_label)
            .max_by_key(|(rank, tail, _)| (*rank, usize::MAX - tail.len()))
        else {
            continue;
        };
        if !tail.is_empty() {
            if (field.kind != FieldType::Text || separator)
                && let Some(value) = typed_excerpt(tail, field.kind).and_then(|value| line.cite(value))
            {
                candidates.push((rank, value));
            }
            continue;
        }
        if line.line.confidence < 50 {
            continue;
        }
        let peers = lines.iter().filter_map(|peer| {
            let distance = if receipt_total {
                amount_row_distance(line, peer)?
            } else {
                same_row(line, peer).then_some(0)?
            };
            let value = typed_excerpt(peer.line.text.trim(), field.kind).and_then(|value| peer.cite(value))?;
            Some((distance, value))
        }).collect::<Vec<_>>();
        let height = line.line.bounds[3] - line.line.bounds[1];
        if let Some(nearest) = peers.iter().map(|(distance, _)| *distance).min() {
            candidates.extend(peers.into_iter().filter(|(distance, _)| *distance <= nearest + height / 2)
                .map(|(_, value)| (rank, value)));
        }
    }
    candidates
}

fn receipt_total_prefix(text: &str) -> Option<(usize, &str, bool)> {
    let matched = RECEIPT_TOTAL.captures(text)?;
    let label = matched.get(0)?;
    let tail = text[label.end()..].trim_start_matches(|c: char| {
        c.is_whitespace() || matches!(c, ':' | '：' | '=' | '.')
    });
    let rank = if matched.name("final").is_some() {
        5
    } else if matched.name("net").is_some() {
        4
    } else if matched.name("inclusive").is_some() {
        3
    } else {
        1
    };
    let tail = if let Some(currency) = LABEL_CURRENCY.find(tail) {
        tail[currency.end()..].trim_start_matches(|c: char| {
            c.is_whitespace() || matches!(c, ':' | '：' | '=')
        })
    } else {
        tail
    };
    Some((rank, tail, true))
}

fn label_prefix<'a>(text: &'a str, field: &Field) -> Option<(usize, &'a str, bool)> {
    std::iter::once(&field.label).chain(&field.aliases).filter_map(|label| {
        let label = label.trim();
        let head = text.get(..label.len())?;
        let tail = &text[label.len()..];
        if head.to_lowercase() != label.to_lowercase()
            || !tail.is_empty() && !tail.starts_with(|c: char| c.is_whitespace() || matches!(c, ':' | '：' | '='))
        {
            return None;
        }
        let tail = tail.trim_start();
        let without_separator = tail.trim_start_matches([':', '：', '=']);
        // An explicit "grand total" or "amount due" alias is more specific
        // than a generic "total" label elsewhere on a tax/payment summary.
        let rank = label.split_whitespace().count();
        Some((rank, without_separator.trim(), tail.len() != without_separator.len()))
    }).max_by_key(|(rank, tail, _)| (*rank, usize::MAX - tail.len()))
}

pub(super) fn typed_excerpt(raw: &str, kind: FieldType) -> Option<&str> {
    match kind {
        FieldType::Text => (!raw.is_empty()).then_some(raw),
        FieldType::Money => {
            let signs = raw.chars().filter(|character| matches!(character, '+' | '-' | '−')).count();
            (AMOUNT.is_match(raw) && signs <= 1 && raw.contains('(') == raw.ends_with(')')
                && !(raw.contains('(') && signs != 0)).then_some(raw)
        }
        FieldType::Date => {
            let first = DATE.find(raw)?;
            (first.start() == 0 && DATE.find(&raw[first.end()..]).is_none()).then_some(first.as_str())
        }
        FieldType::Number => crate::money::Decimal::parse(raw, 6).map(|_| raw),
    }
}

fn same_row(left: &Positioned<'_>, right: &Positioned<'_>) -> bool {
    let [_, top, end, bottom] = left.line.bounds;
    let [start, other_top, _, other_bottom] = right.line.bounds;
    let height = (bottom - top).max(other_bottom - other_top);
    left.receipt.id == right.receipt.id
        && end <= start && start - end <= height.saturating_mul(18)
        && bottom.min(other_bottom).saturating_sub(top.max(other_top)) * 2 >= height
}

fn amount_row_distance(label: &Positioned<'_>, amount: &Positioned<'_>) -> Option<u32> {
    let [_, top, end, bottom] = label.line.bounds;
    let [start, amount_top, _, amount_bottom] = amount.line.bounds;
    let label_height = bottom - top;
    let amount_height = amount_bottom - amount_top;
    let overlap = bottom.min(amount_bottom).saturating_sub(top.max(amount_top));
    (label.receipt.id == amount.receipt.id
        && end <= start
        && start - end <= label_height.max(amount_height).saturating_mul(24)
        && overlap * 2 >= label_height.min(amount_height))
        .then_some((top + bottom).abs_diff(amount_top + amount_bottom))
}

fn unique(candidates: Vec<(usize, FieldValue)>) -> Result<Option<FieldValue>, ()> {
    let rank = candidates.iter().map(|(rank, _)| *rank).max();
    let mut selected = candidates.into_iter().filter(|(priority, _)| Some(*priority) == rank).map(|(_, value)| value);
    let Some(first) = selected.next() else {
        return Ok(None);
    };
    let normalized = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    let key = normalized(&first.value);
    if selected.any(|candidate| normalized(&candidate.value) != key) {
        return Err(());
    }
    Ok(Some(first))
}

fn receipt_values(lines: &[Positioned<'_>], field: &Field) -> Vec<(usize, FieldValue)> {
    match (field.id.as_str(), field.kind) {
        ("company", FieldType::Text) => lines.iter().filter(|line| line.top(33) && !CONTACT.is_match(&line.line.text))
            .filter_map(|line| {
                let raw = line.line.text.trim();
                let marker = ORGANIZATION.find(raw)?;
                // Keep the printed entity name; exclude a separated registration reference.
                let value = if raw[marker.end()..].trim_start().starts_with('(') {
                    raw[..marker.end()].trim()
                } else {
                    raw
                };
                (value.chars().count() >= 8).then(|| line.cite(value)).flatten().map(|value| (1, value))
            }).collect(),
        ("date", FieldType::Date) => lines.iter().filter(|line| line.top(55))
            .flat_map(|line| DATE.find_iter(&line.line.text).filter_map(|date| line.cite(date.as_str())))
            .map(|value| (1, value)).collect(),
        ("address", FieldType::Text) => receipt_addresses(lines),
        _ => Vec::new(),
    }
}

fn receipt_addresses(lines: &[Positioned<'_>]) -> Vec<(usize, FieldValue)> {
    let address_like = |line: &Positioned<'_>| {
        line.top(48) && !CONTACT.is_match(&line.line.text) && !ORGANIZATION.is_match(&line.line.text)
            && (ADDRESS.is_match(&line.line.text) || POSTAL.is_match(&line.line.text))
    };
    let adjacent = |above: &Positioned<'_>, below: &Positioned<'_>| {
        let [x, top, _, bottom] = above.line.bounds;
        let [next_x, next_top, _, _] = below.line.bounds;
        let height = bottom - top;
        above.receipt.id == below.receipt.id && below.index == above.index + 1
            && next_top > top && next_top.saturating_sub(bottom) <= height
            && x.abs_diff(next_x) <= height.saturating_mul(3)
    };
    let mut results = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        if !address_like(&lines[index]) {
            index += 1;
            continue;
        }
        let start = index;
        index += 1;
        while index < lines.len() && index - start < 4 && address_like(&lines[index])
            && adjacent(&lines[index - 1], &lines[index])
        {
            index += 1;
        }
        let block = &lines[start..index];
        if let Some(value) = cite_address(block) {
            results.push((1, value));
        }
    }
    results
}

fn cite_address(block: &[Positioned<'_>]) -> Option<FieldValue> {
    let first = block.first()?;
    let values = block.iter().map(|line| line.cite(line.line.text.trim())).collect::<Option<Vec<_>>>()?;
    if values.len() == 1 {
        let value = values.into_iter().next()?;
        return (value.value.chars().count() >= 12).then_some(value);
    }
    let value = values.iter().map(|field| field.value.as_str()).collect::<Vec<_>>().join(" ");
    if value.len() > 512 {
        return None;
    }
    let parts = values.into_iter().map(|field| match field.evidence {
        Citation::LocalOcr { line, start, end, text_sha256, .. } => Some(LocalSpanPart { line, start, end, text_sha256 }),
        _ => None,
    }).collect::<Option<Vec<_>>>()?;
    Some(FieldValue {
        value,
        evidence: Citation::LocalOcrSpan {
            receipt_id: first.receipt.id.clone(),
            occurrence: match &first.quote.evidence { Citation::LocalOcr { occurrence, .. } => *occurrence, _ => return None },
            page: first.receipt.page,
            parts,
        },
    })
}
