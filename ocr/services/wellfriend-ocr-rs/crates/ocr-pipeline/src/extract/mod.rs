//! Extract mode (architecture §9–§11, plan §6.11): split the job into
//! documents and classify them (`classify`), extract each with its schema
//! (`extract`; built-in types, custom schemas or questions), check the
//! values in code on fixed-point decimals, repair failed checks with small
//! targeted calls (`repair`, at most two rounds, then the fallback model,
//! then `document_inconsistent`), ground every value to word boxes, and
//! score confidence by the §11.3 rules. Re-reads and repairs share the cost
//! guard's capped allowance (30 % of first-pass spend).

pub mod calendar;
pub mod checks;
pub mod decimal;
pub mod schemas;

use std::sync::Arc;

use ocr_core::{BlockKind, BoxN, CheckResult, ExtractedDocument, Page, PageUnit};
use ocr_models::{CallContext, Engine, ImagePart, ModelError, ModelErrorKind, Role};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::calls::{self, CallStats, Caller};
use crate::normalize::ILLEGIBLE;
use crate::prompts;
use decimal::{Decimal, NumberFormat};
use schemas::{DocSchema, FieldKind, SchemaError};

/// What to extract.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "value")]
pub enum SchemaSpec {
    /// The built-in schema of each document's type.
    #[default]
    BuiltIn,
    /// A custom JSON schema (validated with [`schemas::validate_custom`]).
    Custom(Value),
    /// Questions instead of a schema.
    Queries(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExtractOptions {
    /// Forces the document type (the user's override).
    #[serde(default)]
    pub doc_type: Option<String>,
    #[serde(default)]
    pub schema: SchemaSpec,
    /// Repair rounds before the fallback model (architecture: 2).
    #[serde(default = "two")]
    pub max_repair_rounds: u32,
    /// Below this classification confidence a document uses `generic`.
    #[serde(default = "seventy")]
    pub min_type_confidence: f32,
    /// Pages per classify call, and pages repeated from the previous batch.
    #[serde(default = "fifty")]
    pub classify_batch: usize,
    #[serde(default = "three")]
    pub classify_overlap: usize,
    /// Prompt size (tokens) above which extraction runs in page windows.
    #[serde(default = "eighty_k")]
    pub window_tokens: usize,
}

fn two() -> u32 {
    2
}
fn seventy() -> f32 {
    0.7
}
fn fifty() -> usize {
    50
}
fn three() -> usize {
    3
}
fn eighty_k() -> usize {
    80_000
}

impl Default for ExtractOptions {
    fn default() -> Self {
        ExtractOptions {
            doc_type: None,
            schema: SchemaSpec::BuiltIn,
            max_repair_rounds: 2,
            min_type_confidence: 0.7,
            classify_batch: 50,
            classify_overlap: 3,
            window_tokens: 80_000,
        }
    }
}

/// A page as Extract sees it: Page Markdown and its words with boxes.
struct PageText {
    page_no: u32,
    markdown: String,
    /// Words in reading order: (text, box, block index).
    words: Vec<(String, BoxN, usize)>,
    illegible_blocks: Vec<usize>,
}

fn page_text(p: &Page) -> PageText {
    let mut md = String::new();
    let mut words = Vec::new();
    let mut illegible_blocks = Vec::new();
    let mut table_i = 0usize;
    for (bi, b) in p.blocks.iter().enumerate() {
        if !md.is_empty() {
            md.push_str("\n\n");
        }
        for para in &b.paragraphs {
            for line in &para.lines {
                for w in &line.words {
                    words.push((w.text.clone(), w.geometry.bbox, bi));
                    if w.text == ILLEGIBLE && !illegible_blocks.contains(&bi) {
                        illegible_blocks.push(bi);
                    }
                }
            }
        }
        if b.kind == BlockKind::Table
            && let Some(t) = p.tables.get(table_i)
        {
            table_i += 1;
            // Each slot's first cell, looked up once (a sheet has up to a
            // million slots, and its empty ones have no cell).
            let mut at: std::collections::HashMap<(u32, u32), &str> =
                std::collections::HashMap::with_capacity(t.cells.len());
            for x in &t.cells {
                at.entry((x.row, x.col)).or_insert(&x.text);
            }
            let grid = (0..t.rows)
                .map(|r| {
                    let cells: Vec<&str> = (0..t.cols)
                        .map(|c| at.get(&(r, c)).copied().unwrap_or_default())
                        .collect();
                    format!("| {} |", cells.join(" | "))
                })
                .collect::<Vec<_>>()
                .join("\n");
            md.push_str(&grid);
            continue;
        }
        let prefix = match b.kind {
            BlockKind::Title => "# ",
            BlockKind::SectionHeader => "## ",
            _ => "",
        };
        let lines: Vec<String> = b
            .paragraphs
            .iter()
            .flat_map(|p| p.lines.iter())
            .map(|l| {
                l.words
                    .iter()
                    .map(|w| w.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect();
        md.push_str(prefix);
        md.push_str(&lines.join("\n"));
        if let Some(label) = &b.label {
            md.push_str(&format!(
                "[{}: {label}]",
                format!("{:?}", b.kind).to_lowercase()
            ));
        }
    }
    PageText {
        page_no: p.page_no,
        markdown: md,
        words,
        illegible_blocks,
    }
}

/// One document found by classification.
#[derive(Clone, Debug, PartialEq)]
pub struct DocSpan {
    pub first: u32,
    pub last: u32,
    pub doc_type: String,
    pub confidence: f32,
}

fn head_tail(t: &PageText) -> String {
    let lines: Vec<&str> = t
        .markdown
        .lines()
        .filter(|l| !l.trim().is_empty())
        .collect();
    if lines.len() <= 12 {
        return lines.join("\n");
    }
    format!(
        "{}\n...\n{}",
        lines[..8].join("\n"),
        lines[lines.len() - 4..].join("\n")
    )
}

fn classify_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["documents"],
        "properties": {
            "documents": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["first_page", "last_page", "type", "confidence"],
                    "properties": {
                        "first_page": {"type": "integer"},
                        "last_page": {"type": "integer"},
                        "type": {"type": "string", "enum": schemas::DOC_TYPES},
                        "confidence": {"type": "number"}
                    }
                }
            }
        }
    })
}

/// Validates one classify reply for pages `first..=last`: contiguous,
/// covering every page once. `None` when it is not.
fn parse_spans(v: &Value, first: u32, last: u32) -> Option<Vec<DocSpan>> {
    let mut spans: Vec<DocSpan> = v
        .get("documents")?
        .as_array()?
        .iter()
        .map(|d| {
            Some(DocSpan {
                first: d.get("first_page")?.as_u64()? as u32,
                last: d.get("last_page")?.as_u64()? as u32,
                doc_type: d.get("type")?.as_str()?.to_owned(),
                confidence: d.get("confidence")?.as_f64()?.clamp(0.0, 1.0) as f32,
            })
        })
        .collect::<Option<_>>()?;
    spans.sort_by_key(|s| s.first);
    let mut expect = first;
    for s in &spans {
        if s.first != expect || s.last < s.first || s.last > last {
            return None;
        }
        expect = s.last + 1;
    }
    (expect == last + 1).then_some(spans)
}

/// Splits pages into documents in batches (with overlap) and labels them.
async fn classify(
    caller: &mut Caller<'_>,
    texts: &[PageText],
    opts: &ExtractOptions,
) -> Vec<DocSpan> {
    let n = texts.len();
    let mut spans: Vec<DocSpan> = Vec::new();
    let overlap = opts.classify_overlap;
    let batch = opts.classify_batch.max(overlap + 1);
    let mut start = 0usize;
    while start < n {
        let from = if start == 0 {
            0
        } else {
            start.saturating_sub(overlap)
        };
        let to = (from + batch).min(n).max(start + 1);
        let window = &texts[from..to];
        let (first, last) = (window[0].page_no, window[window.len() - 1].page_no);
        let body = window
            .iter()
            .map(|t| format!("=== Page {} ===\n{}", t.page_no, head_tail(t)))
            .collect::<Vec<_>>()
            .join("\n");
        let continuity = if from < start {
            format!(
                " Pages {first} to {} repeat the previous batch, for continuity.",
                texts[start - 1].page_no
            )
        } else {
            String::new()
        };
        let text = format!(
            "Pages {first} to {last} of the job; each shows its first 8 and last 4 lines.{continuity}\n{}",
            prompts::wrap_document(&body)
        );
        let reply = caller
            .run(Role::Classify, 0, |_, prompt| {
                Ok(calls::request(Role::Classify, prompt)
                    .text(text)
                    .with_schema("classification", classify_schema()))
            })
            .await;
        let mut got = reply
            .ok()
            .and_then(|r| r.json)
            .and_then(|v| parse_spans(&v, first, last))
            .unwrap_or_else(|| {
                vec![DocSpan {
                    first,
                    last,
                    doc_type: "generic".into(),
                    confidence: 0.0,
                }]
            });
        // Pages already assigned keep their document; a document reaching
        // back into the overlap continues the previous one when types agree.
        let boundary = texts[start].page_no;
        got.retain(|s| s.last >= boundary);
        for s in got.iter_mut() {
            if s.first < boundary {
                if let Some(prev) = spans.last_mut()
                    && prev.doc_type == s.doc_type
                {
                    prev.last = s.last;
                    s.first = u32::MAX;
                    continue;
                }
                s.first = boundary;
            }
        }
        spans.extend(got.into_iter().filter(|s| s.first != u32::MAX));
        start = to;
    }
    spans
}

/// One extracted value.
#[derive(Clone, Debug, PartialEq)]
struct FieldVal {
    value: Option<String>,
    source: Option<String>,
    page: Option<u32>,
    confidence: f32,
    repaired: bool,
    grounded: Option<(u32, BoxN, bool)>,
    flags: Vec<String>,
}

impl FieldVal {
    fn from_json(v: &Value) -> FieldVal {
        let s = |k: &str| {
            v.get(k)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .filter(|x| !x.trim().is_empty())
        };
        FieldVal {
            value: s("value"),
            source: s("source").map(|x| x.chars().take(80).collect()),
            page: v.get("page").and_then(Value::as_u64).map(|p| p as u32),
            confidence: v
                .get("confidence")
                .and_then(Value::as_f64)
                .unwrap_or(0.5)
                .clamp(0.0, 1.0) as f32,
            repaired: false,
            grounded: None,
            flags: Vec::new(),
        }
    }
}

struct Extraction {
    fields: Vec<(String, FieldVal)>,
    items: Vec<Vec<(String, FieldVal)>>,
}

fn parse_extraction(v: &Value, schema: &DocSchema) -> Extraction {
    let empty = || FieldVal::from_json(&Value::Null);
    let fields = schema
        .fields
        .iter()
        .map(|f| {
            (
                f.name.clone(),
                v.get("fields")
                    .and_then(|x| x.get(&f.name))
                    .map(FieldVal::from_json)
                    .unwrap_or_else(empty),
            )
        })
        .collect();
    let items = v
        .get("line_items")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .map(|r| {
                    schema
                        .items
                        .iter()
                        .map(|c| {
                            (
                                c.name.clone(),
                                r.get(&c.name)
                                    .map(FieldVal::from_json)
                                    .unwrap_or_else(empty),
                            )
                        })
                        .collect()
                })
                .collect()
        })
        .unwrap_or_default();
    Extraction { fields, items }
}

/// Normalizes a value by kind: money and numbers as canonical decimals,
/// dates must be ISO (others are kept as printed and flagged). A date
/// written in another calendar (architecture §8.5) is converted to ISO in
/// code, from the source snippet the model read it from (else from the
/// value): the printed text stays in `source` and the confidence is
/// multiplied by 0.9 (once; the flag `calendar_converted` marks it).
fn normalize_value(kind: FieldKind, f: &mut FieldVal, format: NumberFormat) {
    let Some(v) = f.value.clone() else { return };
    match kind {
        FieldKind::Money | FieldKind::Number => {
            match Decimal::parse_with(&v, format).or_else(|| Decimal::parse(&v)) {
                Some(d) => f.value = Some(d.to_string()),
                None => {
                    if !f.flags.iter().any(|x| x == "not_a_number") {
                        f.flags.push("not_a_number".into());
                    }
                }
            }
        }
        FieldKind::Date => {
            if f.flags.iter().any(|x| x == CALENDAR_CONVERTED) {
                return;
            }
            let converted = f
                .source
                .as_deref()
                .and_then(calendar::to_iso)
                .or_else(|| calendar::to_iso(&v));
            if let Some(date) = converted {
                if f.source.is_none() {
                    f.source = Some(v.chars().take(80).collect());
                }
                f.value = Some(date.iso());
                f.confidence *= 0.9;
                f.flags.retain(|x| x != "date_not_iso");
                f.flags.push(CALENDAR_CONVERTED.into());
                return;
            }
            if checks::parse_iso_date(&v).is_none() && !f.flags.iter().any(|x| x == "date_not_iso")
            {
                f.flags.push("date_not_iso".into());
                f.confidence *= 0.9;
            }
        }
        FieldKind::Boolean => {
            let l = v.to_lowercase();
            if ["true", "yes", "x", "[x]", "checked"].contains(&l.as_str()) {
                f.value = Some("true".into());
            } else if ["false", "no", "[ ]", "unchecked"].contains(&l.as_str()) {
                f.value = Some("false".into());
            }
        }
        _ => {}
    }
}

/// The flag of a date converted from another calendar.
const CALENDAR_CONVERTED: &str = "calendar_converted";

fn squash(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_lowercase()
}

/// Character similarity (1 − Levenshtein / longer length).
fn char_similarity(a: &str, b: &str) -> f64 {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            cur[j] = (prev[j] + 1)
                .min(cur[j - 1] + 1)
                .min(prev[j - 1] + (a[i - 1] != b[j - 1]) as usize);
        }
        prev = cur;
    }
    1.0 - prev[b.len()] as f64 / a.len().max(b.len()) as f64
}

/// Finds a source snippet among the document's words: exact, then
/// whitespace-insensitive, then fuzzy at 90 % or better. Returns the page,
/// the box of the matched words and whether their block holds `[illegible]`.
fn ground(snippet: &str, page_hint: Option<u32>, texts: &[&PageText]) -> Option<(u32, BoxN, bool)> {
    let target = squash(snippet);
    if target.is_empty() {
        return None;
    }
    let mut order: Vec<&PageText> = texts.to_vec();
    order.sort_by_key(|t| (Some(t.page_no) != page_hint) as u8);
    let found = |t: &PageText, s: usize, e: usize| -> (u32, BoxN, bool) {
        let b = t.words[s..e]
            .iter()
            .map(|w| w.1)
            .reduce(|a, b| a.union(&b))
            .expect("non-empty");
        let ill = t.words[s..e]
            .iter()
            .any(|w| t.illegible_blocks.contains(&w.2));
        (t.page_no, b, ill)
    };
    // Exact (case and spacing aside): the shortest run of words containing the snippet.
    for t in &order {
        let n = t.words.len();
        let sq: Vec<String> = t.words.iter().map(|w| squash(&w.0)).collect();
        for s in 0..n {
            let mut acc = String::new();
            for e in s..n {
                acc.push_str(&sq[e]);
                if acc.contains(&target) {
                    // Shrink from the left while the run still contains it.
                    let mut s2 = s;
                    while s2 < e && sq[s2 + 1..=e].concat().contains(&target) {
                        s2 += 1;
                    }
                    return Some(found(t, s2, e + 1));
                }
                if acc.len() > target.len() + 64 {
                    break;
                }
            }
        }
    }
    // Fuzzy: the best window of words at 90 % or better.
    let mut best: Option<(f64, (u32, BoxN, bool))> = None;
    for t in &order {
        let n = t.words.len();
        let sq: Vec<String> = t.words.iter().map(|w| squash(&w.0)).collect();
        for s in 0..n {
            let mut acc = String::new();
            for word in sq.iter().take(n.min(s + 40)).skip(s).enumerate() {
                let (k, w) = word;
                acc.push_str(w);
                if (acc.chars().count() as f64) < target.chars().count() as f64 * 0.85 {
                    continue;
                }
                if acc.chars().count() as f64 > target.chars().count() as f64 * 1.15 + 2.0 {
                    break;
                }
                let sim = char_similarity(&acc, &target);
                if sim >= 0.9 && best.as_ref().is_none_or(|b| sim > b.0) {
                    best = Some((sim, found(t, s, s + k + 1)));
                }
            }
        }
    }
    best.map(|b| b.1)
}

fn round4(v: f32) -> f64 {
    ((v as f64) * 10_000.0).round() / 10_000.0
}

fn field_json(f: &FieldVal) -> Value {
    let mut m = Map::new();
    m.insert(
        "value".into(),
        f.value.clone().map(Value::String).unwrap_or(Value::Null),
    );
    m.insert("confidence".into(), json!(round4(f.confidence)));
    if let Some(p) = f.grounded.map(|g| g.0).or(f.page) {
        m.insert("page".into(), json!(p));
    }
    if let Some(s) = &f.source {
        m.insert("source".into(), json!(s));
    }
    if let Some((_, b, _)) = f.grounded {
        m.insert(
            "box".into(),
            json!([round4(b.x0), round4(b.y0), round4(b.x1), round4(b.y1)]),
        );
    }
    if !f.flags.is_empty() {
        m.insert("flags".into(), json!(f.flags));
    }
    Value::Object(m)
}

fn repair_schema() -> Value {
    let fv = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["name", "index", "value", "source", "page", "confidence"],
        "properties": {
            "name": {"type": "string"},
            "index": {"type": ["integer", "null"]},
            "value": {"type": ["string", "null"]},
            "source": {"type": ["string", "null"]},
            "page": {"type": ["integer", "null"]},
            "confidence": {"type": "number"}
        }
    });
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["fields", "document_inconsistent"],
        "properties": {"fields": {"type": "array", "items": fv}, "document_inconsistent": {"type": "boolean"}}
    })
}

/// A crop of a page image around boxes (5 % padding), at full resolution
/// within the step's long edge.
fn crop_image(unit: &PageUnit, boxes: &[BoxN], long_edge: u32) -> Option<ImagePart> {
    let img = unit.image.as_ref()?;
    let gray = crate::prepare::decode_gray(&img.bytes).ok()?;
    let b = boxes.iter().copied().reduce(|a, b| a.union(&b))?;
    let b = BoxN::new(b.x0 - 0.05, b.y0 - 0.05, b.x1 + 0.05, b.y1 + 0.05);
    let crop = gray.crop(b.to_pixels(gray.width, gray.height));
    crate::prepare::model_jpeg(&crop, long_edge, 1.0)
        .ok()
        .map(|(part, _)| part)
}

struct DocRun<'a> {
    schema: DocSchema,
    texts: Vec<&'a PageText>,
    format: NumberFormat,
}

impl DocRun<'_> {
    fn kind_of(&self, name: &str) -> FieldKind {
        self.schema
            .fields
            .iter()
            .chain(&self.schema.items)
            .find(|f| f.name == name)
            .map(|f| f.kind)
            .unwrap_or(FieldKind::Text)
    }
}

fn run_checks(doc: &DocRun<'_>, ex: &Extraction) -> Vec<checks::Check> {
    let items: Vec<Vec<(String, Option<String>)>> = ex
        .items
        .iter()
        .map(|r| {
            r.iter()
                .map(|(k, f)| (k.clone(), f.value.clone()))
                .collect()
        })
        .collect();
    let lookup = |n: &str| {
        ex.fields
            .iter()
            .find(|(k, _)| k == n)
            .and_then(|(_, f)| f.value.clone())
    };
    let printed = |path: &str| {
        let f = match path.strip_prefix("line_items[") {
            Some(rest) => {
                let (i, name) = rest.split_once("].")?;
                let i: usize = i.parse().ok()?;
                ex.items
                    .get(i)?
                    .iter()
                    .find(|(k, _)| k == name)
                    .map(|(_, f)| f)
            }
            None => ex.fields.iter().find(|(k, _)| k == path).map(|(_, f)| f),
        };
        f.and_then(|f| f.source.clone())
    };
    checks::run(&checks::CheckInput {
        doc_type: &doc.schema.doc_type,
        fields: &lookup,
        items: &items,
        format: doc.format,
        printed: &printed,
    })
}

fn field_mut<'e>(ex: &'e mut Extraction, path: &str) -> Option<&'e mut FieldVal> {
    if let Some(rest) = path.strip_prefix("line_items[") {
        let (i, name) = rest.split_once("].")?;
        let i: usize = i.parse().ok()?;
        return ex
            .items
            .get_mut(i)?
            .iter_mut()
            .find(|(k, _)| k == name)
            .map(|(_, f)| f);
    }
    ex.fields
        .iter_mut()
        .find(|(k, _)| k == path)
        .map(|(_, f)| f)
}

/// Extracts one document's fields and line items, in page windows when the
/// prompt would be too long (architecture §9.3).
async fn extract_doc(
    caller: &mut Caller<'_>,
    doc: &DocRun<'_>,
    opts: &ExtractOptions,
) -> Result<Extraction, ModelError> {
    let total: usize = doc.texts.iter().map(|t| t.markdown.len()).sum::<usize>() / 4
        + schemas::describe(&doc.schema).len() / 4;
    let windows: Vec<Vec<&PageText>> = if total <= opts.window_tokens || doc.texts.len() == 1 {
        vec![doc.texts.clone()]
    } else {
        let limit = opts.window_tokens * 3 / 4;
        let mut out: Vec<Vec<&PageText>> = vec![Vec::new()];
        let mut size = 0usize;
        for t in &doc.texts {
            let s = t.markdown.len() / 4;
            if size + s > limit && !out.last().is_none_or(Vec::is_empty) {
                out.push(Vec::new());
                size = 0;
            }
            if let Some(w) = out.last_mut() {
                w.push(*t);
            }
            size += s;
        }
        out
    };
    let mut merged = Extraction {
        fields: Vec::new(),
        items: Vec::new(),
    };
    let nw = windows.len();
    for (wi, w) in windows.into_iter().enumerate() {
        let body = w
            .iter()
            .map(|t| format!("=== Page {} ===\n{}", t.page_no, t.markdown))
            .collect::<Vec<_>>()
            .join("\n\n");
        let mut text = format!(
            "Document type: {}.\n{}",
            doc.schema.doc_type,
            schemas::describe(&doc.schema)
        );
        if nw > 1 {
            text.push_str(&format!(
                "\nThis is window {} of {} of a long document.",
                wi + 1,
                nw
            ));
            let tail = &merged.items[merged.items.len().saturating_sub(2)..];
            if !tail.is_empty() {
                let rows: Vec<String> = tail
                    .iter()
                    .map(|r| {
                        r.iter()
                            .map(|(k, f)| format!("{k}={}", f.value.clone().unwrap_or_default()))
                            .collect::<Vec<_>>()
                            .join("; ")
                    })
                    .collect();
                text.push_str(&format!(
                    " The previous window ended with these rows; continue after them without repeating them:\n{}",
                    rows.join("\n")
                ));
            }
        }
        text.push('\n');
        text.push_str(&prompts::wrap_document(&body));
        let schema = schemas::output_schema(&doc.schema);
        let out = caller
            .run(Role::Extract, 0, |_, prompt| {
                Ok(calls::request(Role::Extract, prompt)
                    .text(text)
                    .with_schema("extraction", schema))
            })
            .await?;
        let v = out
            .json
            .ok_or_else(|| ModelError::invalid_output("extraction was not JSON"))?;
        let ex = parse_extraction(&v, &doc.schema);
        // Fields: the first window wins, except totals and closing figures from the last.
        let late = [
            "total",
            "subtotal",
            "tax_total",
            "closing_balance",
            "total_amount",
            "discount_total",
        ];
        for (k, f) in ex.fields {
            match merged.fields.iter_mut().find(|(n, _)| *n == k) {
                Some((_, old))
                    if old.value.is_none() || (late.contains(&k.as_str()) && f.value.is_some()) =>
                {
                    *old = f
                }
                Some(_) => {}
                None => merged.fields.push((k, f)),
            }
        }
        // Rows: drop a duplicate of the previous window's last row at the seam.
        let mut rows = ex.items;
        let key = |r: &Vec<(String, FieldVal)>| {
            r.iter().map(|(_, f)| f.value.clone()).collect::<Vec<_>>()
        };
        if let (Some(last), Some(first)) = (merged.items.last(), rows.first())
            && key(last) == key(first)
        {
            rows.remove(0);
        }
        merged.items.extend(rows);
    }
    Ok(merged)
}

/// Repairs failed checks: one call per check with the fields involved and a
/// crop of the page around their grounding boxes. Returns whether the model
/// said the document itself is inconsistent.
async fn repair_round(
    caller: &mut Caller<'_>,
    doc: &DocRun<'_>,
    ex: &mut Extraction,
    failing: &[checks::Check],
    units: &[PageUnit],
    escalation: usize,
) -> Result<bool, ModelError> {
    let mut inconsistent = false;
    for check in failing {
        let mut listed = Vec::new();
        let mut boxes: Vec<(u32, BoxN)> = Vec::new();
        for path in &check.fields {
            if let Some(f) = field_mut(ex, path) {
                listed.push(format!(
                    "- {path}: value {:?}, source {:?}",
                    f.value.clone().unwrap_or_default(),
                    f.source.clone().unwrap_or_default()
                ));
                if let Some((p, b, _)) = f.grounded {
                    boxes.push((p, b));
                }
            }
        }
        let page = boxes.first().map(|b| b.0);
        let unit = page.and_then(|p| units.iter().find(|u| u.page_no == p));
        let page_boxes: Vec<BoxN> = boxes
            .iter()
            .filter(|b| Some(b.0) == page)
            .map(|b| b.1)
            .collect();
        let evidence = doc
            .texts
            .iter()
            .filter(|t| page.is_none() || Some(t.page_no) == page)
            .map(|t| format!("=== Page {} ===\n{}", t.page_no, t.markdown))
            .collect::<Vec<_>>()
            .join("\n\n");
        let text = format!(
            "Failed check: {}\nFields to look at again (return only these; line item fields with their index):\n{}\n{}",
            check.detail.clone().unwrap_or_else(|| check.name.clone()),
            listed.join("\n"),
            prompts::wrap_document(&evidence)
        );
        let out = caller
            .run(Role::Repair, escalation, |step, prompt| {
                let mut req = calls::request(Role::Repair, prompt)
                    .text(text)
                    .with_schema("repair", repair_schema());
                if let Some(img) =
                    unit.and_then(|u| crop_image(u, &page_boxes, step.image_long_edge))
                {
                    req = req.image(img);
                }
                Ok(req)
            })
            .await?;
        let Some(v) = out.json else { continue };
        inconsistent |= v
            .get("document_inconsistent")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        for item in v
            .get("fields")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let name = item.get("name").and_then(Value::as_str).unwrap_or("");
            let leaf = name.rsplit('.').next().unwrap_or(name);
            let path = match item.get("index").and_then(Value::as_u64) {
                Some(i) => format!("line_items[{i}].{leaf}"),
                None => name.to_owned(),
            };
            // Only the listed fields may change.
            if !check.fields.contains(&path) {
                continue;
            }
            let kind = doc.kind_of(leaf);
            let format = doc.format;
            if let Some(f) = field_mut(ex, &path) {
                let mut nf = FieldVal::from_json(item);
                normalize_value(kind, &mut nf, format);
                if nf.value != f.value {
                    nf.repaired = true;
                    nf.flags.push("repaired".into());
                    *f = nf;
                }
            }
        }
    }
    Ok(inconsistent)
}

/// Builds a custom schema from a plain-English request (one `build_schema`
/// call), then validates it in code.
pub async fn build_schema(
    engine: &Arc<Engine>,
    ctx: &CallContext<'_>,
    description: &str,
) -> Result<DocSchema, SchemaError> {
    let v = build_schema_raw(engine, ctx, description)
        .await
        .map_err(|e| {
            SchemaError(format!(
                "the schema could not be built ({})",
                e.code().as_str()
            ))
        })?;
    schemas::validate_custom("custom", &v)
}

/// The one `build_schema` call: the model's field list (`{"fields": [...]}`,
/// [`schemas::build_schema_output`]) as it answered, not yet validated, for
/// a caller that stores it (the OCR worker building a saved template checks
/// it with the API's schema rules). A model failure keeps its kind, so the
/// caller can tell a busy engine from a refusal or unusable output.
pub async fn build_schema_raw(
    engine: &Arc<Engine>,
    ctx: &CallContext<'_>,
    description: &str,
) -> Result<serde_json::Value, ModelError> {
    let mut caller = Caller::new(engine, ctx, ocr_core::sha256_hex(description.as_bytes()));
    let text = format!(
        "The user's description of what to extract:\n{}",
        prompts::wrap_document(description)
    );
    let out = caller
        .run(Role::BuildSchema, 0, |_, prompt| {
            Ok(calls::request(Role::BuildSchema, prompt)
                .text(text)
                .with_schema("schema", schemas::build_schema_output()))
        })
        .await?;
    out.json
        .ok_or_else(|| ModelError::invalid_output("build_schema answered no JSON"))
}

const ARITHMETIC: [&str; 4] = [
    "items_sum_to_subtotal",
    "totals_add_up",
    "running_balance",
    "quantity_times_rate",
];

fn flag_once(flags: &mut Vec<String>, f: &str) {
    if !flags.iter().any(|x| x == f) {
        flags.push(f.to_owned());
    }
}

/// Normalizes and grounds every value not yet grounded.
fn ground_all(doc: &DocRun<'_>, ex: &mut Extraction) {
    let fix = |kind: FieldKind, f: &mut FieldVal| {
        normalize_value(kind, f, doc.format);
        if f.value.is_some() && f.grounded.is_none() {
            f.grounded = f
                .source
                .as_deref()
                .and_then(|s| ground(s, f.page, &doc.texts));
        }
    };
    for (k, f) in ex.fields.iter_mut() {
        fix(doc.kind_of(k), f);
    }
    for row in &mut ex.items {
        for (k, f) in row.iter_mut() {
            fix(doc.kind_of(k), f);
        }
    }
}

/// Confidence by architecture §11.3.
fn score(path: &str, f: &mut FieldVal, proven: &[String]) {
    let mut c = f.confidence;
    if f.value.is_some() && f.grounded.is_none() {
        c = (c * 0.5).min(0.4);
        flag_once(&mut f.flags, "ungrounded");
    }
    if f.repaired {
        c *= 0.7;
    }
    if f.grounded.is_some_and(|g| g.2) {
        c *= 0.8;
    }
    if f.grounded.is_some() && proven.iter().any(|p| p == path) {
        c = 1.0;
    }
    f.confidence = c.clamp(0.0, 1.0);
}

/// Runs Extract over the job's pages.
pub async fn run(
    pages: &[Page],
    units: &[PageUnit],
    opts: &ExtractOptions,
    engine: &Arc<Engine>,
    ctx: &CallContext<'_>,
    job: &str,
) -> (Vec<ExtractedDocument>, CallStats) {
    let mut caller = Caller::new(
        engine,
        ctx,
        ocr_core::sha256_hex(format!("extract:{job}").as_bytes()),
    );
    let texts: Vec<PageText> = pages
        .iter()
        .filter(|p| p.charged && !p.blocks.is_empty())
        .map(page_text)
        .collect();
    if texts.is_empty() {
        return (Vec::new(), caller.stats);
    }
    let spans = if texts.len() == 1 && opts.doc_type.is_some() {
        vec![DocSpan {
            first: texts[0].page_no,
            last: texts[0].page_no,
            doc_type: opts.doc_type.clone().unwrap_or_default(),
            confidence: 1.0,
        }]
    } else {
        classify(&mut caller, &texts, opts).await
    };
    let mut docs = Vec::new();
    for span in spans {
        let doc_texts: Vec<&PageText> = texts
            .iter()
            .filter(|t| t.page_no >= span.first && t.page_no <= span.last)
            .collect();
        let (doc_type, type_confidence) = match &opts.doc_type {
            Some(t) => (t.clone(), 1.0),
            None if span.confidence < opts.min_type_confidence => {
                ("generic".to_owned(), span.confidence)
            }
            None => (span.doc_type.clone(), span.confidence),
        };
        // The calls from here on are for this document (live monitoring).
        ocr_models::call_log::note_document(docs.len(), &doc_type);
        let mut flags: Vec<String> = Vec::new();
        let schema = match &opts.schema {
            SchemaSpec::BuiltIn => schemas::builtin(&doc_type),
            SchemaSpec::Queries(q) => schemas::queries(&doc_type, q),
            SchemaSpec::Custom(v) => match schemas::validate_custom(&doc_type, v) {
                Ok(s) => s,
                Err(e) => {
                    flags.push(e.to_string());
                    schemas::builtin("generic")
                }
            },
        };
        let printed: Vec<&str> = doc_texts
            .iter()
            .flat_map(|t| t.words.iter().map(|w| w.0.as_str()))
            .filter(|w| w.chars().any(|c| c.is_ascii_digit()))
            .collect();
        let doc = DocRun {
            schema,
            format: decimal::guess_format(&printed),
            texts: doc_texts,
        };
        let pages_of: Vec<u32> = doc.texts.iter().map(|t| t.page_no).collect();
        let mut ex = match extract_doc(&mut caller, &doc, opts).await {
            Ok(ex) => ex,
            Err(e) => {
                flags.push(if e.kind == ModelErrorKind::BudgetExceeded {
                    "cost_limit_reached".into()
                } else {
                    format!("extract_failed:{}", e.code().as_str())
                });
                docs.push(ExtractedDocument {
                    doc_type: doc.schema.doc_type.clone(),
                    type_confidence,
                    pages: pages_of,
                    fields: Map::new(),
                    line_items: vec![],
                    checks: vec![],
                    document_inconsistent: false,
                    flags,
                });
                continue;
            }
        };
        ground_all(&doc, &mut ex);
        // Validate and repair: two rounds, then the fallback model once.
        let (mut inconsistent_claim, mut rounds, mut fallback_used, mut budget_out) =
            (false, 0u32, false, false);
        let mut results = run_checks(&doc, &ex);
        loop {
            let failing: Vec<checks::Check> = results
                .iter()
                .filter(|c| !c.passed && c.repairable)
                .cloned()
                .collect();
            if failing.is_empty() || budget_out {
                break;
            }
            let escalation = if rounds < opts.max_repair_rounds {
                0
            } else if !fallback_used && caller.step(Role::Repair, 0).map(|s| s.1).unwrap_or(false) {
                fallback_used = true;
                1
            } else {
                break;
            };
            match repair_round(&mut caller, &doc, &mut ex, &failing, units, escalation).await {
                Ok(claim) => inconsistent_claim |= claim,
                Err(e) if e.kind == ModelErrorKind::BudgetExceeded => {
                    budget_out = true;
                    flag_once(&mut flags, "repair_budget_exhausted");
                }
                Err(_) => {}
            }
            rounds += 1;
            ground_all(&doc, &mut ex);
            results = run_checks(&doc, &ex);
        }
        // Still failing: values stay as printed; arithmetic makes the
        // document inconsistent, other checks flag their fields for review.
        let still: Vec<checks::Check> = results.iter().filter(|c| !c.passed).cloned().collect();
        let document_inconsistent = still
            .iter()
            .any(|c| ARITHMETIC.contains(&checks::base_name(&c.name)))
            && (inconsistent_claim || rounds > 0 || budget_out);
        for c in &still {
            flag_once(&mut flags, &c.name);
            for path in &c.fields {
                if let Some(f) = field_mut(&mut ex, path) {
                    flag_once(&mut f.flags, "review");
                }
            }
        }
        // Proven: inside a passing cross-check and in no failing check.
        let doubted: Vec<String> = still.iter().flat_map(|c| c.fields.clone()).collect();
        let proven: Vec<String> = results
            .iter()
            .filter(|c| c.passed && ARITHMETIC.contains(&checks::base_name(&c.name)))
            .flat_map(|c| c.fields.clone())
            .filter(|f| !doubted.contains(f))
            .collect();
        for (k, f) in ex.fields.iter_mut() {
            score(k, f, &proven);
        }
        for (i, row) in ex.items.iter_mut().enumerate() {
            for (k, f) in row.iter_mut() {
                score(&format!("line_items[{i}].{k}"), f, &proven);
            }
        }
        if ex
            .fields
            .iter()
            .chain(ex.items.iter().flatten())
            .any(|(_, f)| f.flags.iter().any(|x| x == "ungrounded"))
        {
            flag_once(&mut flags, "ungrounded_fields");
        }
        docs.push(ExtractedDocument {
            doc_type: doc.schema.doc_type.clone(),
            type_confidence,
            pages: pages_of,
            fields: ex
                .fields
                .iter()
                .map(|(k, f)| (k.clone(), field_json(f)))
                .collect(),
            line_items: ex
                .items
                .iter()
                .map(|r| r.iter().map(|(k, f)| (k.clone(), field_json(f))).collect())
                .collect(),
            checks: results
                .iter()
                .map(|c| CheckResult {
                    name: c.name.clone(),
                    passed: c.passed,
                    detail: c.detail.clone(),
                })
                .collect(),
            document_inconsistent,
            flags,
        });
    }
    (docs, caller.stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(words: &[&str]) -> PageText {
        PageText {
            page_no: 1,
            markdown: words.join(" "),
            words: words
                .iter()
                .enumerate()
                .map(|(i, w)| {
                    (
                        w.to_string(),
                        BoxN::new(i as f32 * 0.1, 0.1, i as f32 * 0.1 + 0.08, 0.12),
                        0,
                    )
                })
                .collect(),
            illegible_blocks: vec![],
        }
    }

    #[test]
    fn grounding_finds_exact_spaced_and_fuzzy_snippets() {
        let t = pt(&["Invoice", "No:", "INV-2041", "Total", "11,800.00"]);
        let (p, b, _) = ground("Invoice No: INV-2041", Some(1), &[&t]).unwrap();
        assert_eq!(p, 1);
        assert_eq!(b, BoxN::new(0.0, 0.1, 0.28, 0.12));
        let (_, b2, _) = ground("Total11,800.00", None, &[&t]).unwrap();
        assert!(
            (b2.x0 - 0.3).abs() < 1e-6 && (b2.x1 - 0.48).abs() < 1e-6,
            "whitespace-insensitive, the matching words only: {b2:?}"
        );
        assert!(
            ground("Totai 11,800.00", None, &[&t]).is_some(),
            "fuzzy at 90 %"
        );
        assert!(ground("Grand total 99", None, &[&t]).is_none());
    }

    #[test]
    fn classification_replies_must_cover_the_pages_once() {
        let ok = json!({"documents": [{"first_page": 1, "last_page": 2, "type": "invoice", "confidence": 0.9}, {"first_page": 3, "last_page": 3, "type": "receipt", "confidence": 0.8}]});
        assert_eq!(parse_spans(&ok, 1, 3).unwrap().len(), 2);
        let gap = json!({"documents": [{"first_page": 1, "last_page": 1, "type": "invoice", "confidence": 0.9}, {"first_page": 3, "last_page": 3, "type": "receipt", "confidence": 0.8}]});
        assert!(parse_spans(&gap, 1, 3).is_none());
    }

    #[test]
    fn values_normalize_by_kind() {
        let mut f = FieldVal::from_json(
            &json!({"value": "1.234,50", "source": "x", "page": 1, "confidence": 0.9}),
        );
        normalize_value(FieldKind::Money, &mut f, NumberFormat::CommaDecimal);
        assert_eq!(f.value.as_deref(), Some("1234.50"));
        let mut d = FieldVal::from_json(
            &json!({"value": "14/03/2026", "source": null, "page": null, "confidence": 0.9}),
        );
        normalize_value(FieldKind::Date, &mut d, NumberFormat::DotDecimal);
        assert!(d.flags.contains(&"date_not_iso".to_owned()));
    }

    #[test]
    fn other_calendars_become_iso_with_the_source_kept_and_confidence_times_0_9() {
        // The model returned the printed date; code converts it.
        let mut thai = FieldVal::from_json(
            &json!({"value": "14 มีนาคม 2567", "source": null, "page": 1, "confidence": 1.0}),
        );
        normalize_value(FieldKind::Date, &mut thai, NumberFormat::DotDecimal);
        assert_eq!(thai.value.as_deref(), Some("2024-03-14"));
        assert_eq!(thai.source.as_deref(), Some("14 มีนาคม 2567"));
        assert!((thai.confidence - 0.9).abs() < 1e-6);
        assert_eq!(thai.flags, ["calendar_converted"]);
        // The model converted it itself (wrongly): the source decides.
        let mut era = FieldVal::from_json(
            &json!({"value": "2024-03-15", "source": "令和6年3月14日", "page": 1, "confidence": 0.8}),
        );
        normalize_value(FieldKind::Date, &mut era, NumberFormat::DotDecimal);
        assert_eq!(era.value.as_deref(), Some("2024-03-14"));
        assert_eq!(era.source.as_deref(), Some("令和6年3月14日"));
        assert!((era.confidence - 0.72).abs() < 1e-6);
        // Normalizing again (after a repair round) changes nothing.
        normalize_value(FieldKind::Date, &mut era, NumberFormat::DotDecimal);
        assert!((era.confidence - 0.72).abs() < 1e-6);
        assert_eq!(era.flags, ["calendar_converted"]);
        // A Gregorian date is left alone.
        let mut plain = FieldVal::from_json(
            &json!({"value": "2024-03-14", "source": "14 March 2024", "page": 1, "confidence": 0.9}),
        );
        normalize_value(FieldKind::Date, &mut plain, NumberFormat::DotDecimal);
        assert_eq!(plain.value.as_deref(), Some("2024-03-14"));
        assert!(plain.flags.is_empty() && (plain.confidence - 0.9).abs() < 1e-6);
    }

    #[test]
    fn confidence_rules_follow_the_architecture() {
        let base = || FieldVal {
            value: Some("1".into()),
            source: Some("1".into()),
            page: Some(1),
            confidence: 0.9,
            repaired: false,
            grounded: None,
            flags: vec![],
        };
        let mut ungrounded = base();
        score("total", &mut ungrounded, &[]);
        assert!(
            ungrounded.confidence <= 0.4 && ungrounded.flags.contains(&"ungrounded".to_owned())
        );
        let mut repaired = FieldVal {
            repaired: true,
            grounded: Some((1, BoxN::new(0.0, 0.0, 0.1, 0.1), false)),
            ..base()
        };
        score("total", &mut repaired, &[]);
        assert!((repaired.confidence - 0.63).abs() < 1e-6);
        let mut illegible = FieldVal {
            grounded: Some((1, BoxN::new(0.0, 0.0, 0.1, 0.1), true)),
            ..base()
        };
        score("total", &mut illegible, &[]);
        assert!((illegible.confidence - 0.72).abs() < 1e-6);
        let mut proven = FieldVal {
            grounded: Some((1, BoxN::new(0.0, 0.0, 0.1, 0.1), false)),
            ..base()
        };
        score("total", &mut proven, &["total".to_owned()]);
        assert_eq!(proven.confidence, 1.0);
    }
}
