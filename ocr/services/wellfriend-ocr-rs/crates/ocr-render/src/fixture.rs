//! The hand-built document every renderer test uses: an invoice page with
//! furniture, headings, a list, a key-value pair, a table with a merged
//! cell, two checkboxes, a handwritten word, a signature and a stamp; a page
//! of Latin, Devanagari, Arabic (right to left) and CJK lines (with a
//! character outside the BMP); and a blank page.

use ocr_core::*;
use serde_json::{Map, Value, json};

fn geo(x0: f32, y0: f32, x1: f32, y1: f32) -> Geometry {
    Geometry::from_box(BoxN::new(x0, y0, x1, y1))
}

fn union(gs: impl IntoIterator<Item = Geometry>) -> Geometry {
    let b = gs
        .into_iter()
        .map(|g| g.bbox)
        .reduce(|a, b| a.union(&b))
        .unwrap_or(BoxN::new(0.0, 0.0, 0.0, 0.0));
    Geometry::from_box(b)
}

fn word(text: &str, x0: f32, x1: f32, y0: f32, y1: f32, text_type: TextType) -> Word {
    Word {
        text: text.into(),
        geometry: geo(x0, y0, x1, y1),
        confidence: 0.97,
        text_type,
        symbols: vec![],
        provenance: Provenance {
            source: TextSource::ModelRead,
            reads: 1,
            agreement: 1.0,
        },
    }
}

/// A line of `(text, x0, x1)` words between `y0` and `y1`.
pub fn line(words: &[(&str, f32, f32)], y0: f32, y1: f32, direction: Direction) -> Line {
    line_typed(words, y0, y1, direction, TextType::Printed)
}

fn line_typed(
    words: &[(&str, f32, f32)],
    y0: f32,
    y1: f32,
    direction: Direction,
    tt: TextType,
) -> Line {
    let words: Vec<Word> = words
        .iter()
        .map(|(t, x0, x1)| word(t, *x0, *x1, y0, y1, tt))
        .collect();
    Line {
        geometry: union(words.iter().map(|w| w.geometry.clone())),
        words,
        direction,
    }
}

fn para(lines: Vec<Line>) -> Paragraph {
    Paragraph {
        geometry: union(lines.iter().map(|l| l.geometry.clone())),
        lines,
    }
}

fn block(page: u32, index: usize, kind: BlockKind, paragraphs: Vec<Paragraph>) -> Block {
    Block {
        id: format!("p{page}-b{index}"),
        kind,
        geometry: union(paragraphs.iter().map(|p| p.geometry.clone())),
        paragraphs,
        confidence: 0.95,
        label: None,
    }
}

fn mark(page: u32, index: usize, kind: BlockKind, g: Geometry, label: Option<&str>) -> Block {
    Block {
        id: format!("p{page}-b{index}"),
        kind,
        geometry: g,
        paragraphs: vec![],
        confidence: 0.9,
        label: label.map(Into::into),
    }
}

fn source(page_in_file: u32) -> SourceRef {
    SourceRef {
        file_name: "invoice.pdf".into(),
        path_in_archive: None,
        file_index: 0,
        page_in_file,
    }
}

fn size(w: u32, h: u32) -> PageSize {
    PageSize {
        width_px: w,
        height_px: h,
        dpi: Some(144.0),
        rotation: 0,
        skew_degrees: 0.0,
        pdf_points: None,
    }
}

fn wr(block: u32, line: u32, word: u32) -> WordRef {
    WordRef {
        block,
        paragraph: 0,
        line,
        word,
    }
}

#[allow(clippy::too_many_arguments)]
fn cell(
    row: u32,
    col: u32,
    col_span: u32,
    header: bool,
    text: &str,
    x: (f32, f32),
    y: (f32, f32),
    refs: Vec<WordRef>,
) -> Cell {
    Cell {
        row,
        col,
        row_span: 1,
        col_span,
        header,
        text: text.into(),
        word_refs: refs,
        geometry: geo(x.0, y.0, x.1, y.1),
        confidence: 0.96,
    }
}

fn invoice_page() -> Page {
    let ltr = Direction::Ltr;
    let blocks = vec![
        block(
            1,
            0,
            BlockKind::Header,
            vec![para(vec![line(
                &[("ACME", 0.05, 0.15), ("Corp", 0.16, 0.25)],
                0.02,
                0.04,
                ltr,
            )])],
        ),
        block(
            1,
            1,
            BlockKind::Title,
            vec![para(vec![line(
                &[("TAX", 0.30, 0.42), ("INVOICE", 0.44, 0.70)],
                0.06,
                0.10,
                ltr,
            )])],
        ),
        block(
            1,
            2,
            BlockKind::SectionHeader,
            vec![para(vec![line(
                &[("Bill", 0.05, 0.10), ("to", 0.11, 0.14)],
                0.12,
                0.14,
                ltr,
            )])],
        ),
        block(
            1,
            3,
            BlockKind::Text,
            vec![
                para(vec![line(
                    &[
                        ("Steel", 0.05, 0.12),
                        ("&", 0.13, 0.14),
                        ("bolts", 0.15, 0.22),
                        ("<supplier>", 0.23, 0.36),
                    ],
                    0.16,
                    0.18,
                    ltr,
                )]),
                para(vec![line(
                    &[
                        ("#1", 0.05, 0.08),
                        ("Thank", 0.09, 0.16),
                        ("you", 0.17, 0.21),
                    ],
                    0.20,
                    0.22,
                    ltr,
                )]),
            ],
        ),
        block(
            1,
            4,
            BlockKind::KeyValue,
            vec![para(vec![line(
                &[
                    ("Invoice", 0.05, 0.13),
                    ("No:", 0.14, 0.18),
                    ("INV-2041", 0.20, 0.32),
                ],
                0.24,
                0.26,
                ltr,
            )])],
        ),
        block(
            1,
            5,
            BlockKind::List,
            vec![para(vec![
                line(
                    &[("•", 0.05, 0.06), ("Brackets", 0.07, 0.17)],
                    0.28,
                    0.30,
                    ltr,
                ),
                line(&[("•", 0.05, 0.06), ("Bolts", 0.07, 0.13)], 0.31, 0.33, ltr),
            ])],
        ),
        block(
            1,
            6,
            BlockKind::Table,
            vec![para(vec![
                line(
                    &[
                        ("Item", 0.06, 0.12),
                        ("Qty", 0.40, 0.45),
                        ("Amount", 0.70, 0.80),
                    ],
                    0.365,
                    0.395,
                    ltr,
                ),
                line(
                    &[
                        ("Bracket", 0.06, 0.15),
                        ("100", 0.40, 0.44),
                        ("10000.00", 0.70, 0.82),
                    ],
                    0.405,
                    0.435,
                    ltr,
                ),
                line(
                    &[("Subtotal", 0.06, 0.17), ("11800.00", 0.70, 0.82)],
                    0.445,
                    0.475,
                    ltr,
                ),
            ])],
        ),
        block(
            1,
            7,
            BlockKind::Text,
            vec![para(vec![
                line(&[("Paid", 0.10, 0.16)], 0.50, 0.52, ltr),
                line(&[("Pending", 0.10, 0.19)], 0.53, 0.55, ltr),
            ])],
        ),
        block(
            1,
            8,
            BlockKind::Handwriting,
            vec![para(vec![line_typed(
                &[("Approved", 0.10, 0.30)],
                0.58,
                0.62,
                ltr,
                TextType::Handwriting,
            )])],
        ),
        mark(
            1,
            9,
            BlockKind::Signature,
            geo(0.60, 0.80, 0.90, 0.88),
            None,
        ),
        mark(
            1,
            10,
            BlockKind::Stamp,
            geo(0.70, 0.50, 0.85, 0.56),
            Some("PAID"),
        ),
        block(
            1,
            11,
            BlockKind::PageNumber,
            vec![para(vec![line(
                &[("Page", 0.45, 0.50), ("1", 0.51, 0.52)],
                0.95,
                0.97,
                ltr,
            )])],
        ),
    ];
    let (cx, ry) = (
        [(0.05, 0.35), (0.35, 0.65), (0.65, 0.95)],
        [(0.36, 0.40), (0.40, 0.44), (0.44, 0.48)],
    );
    let table = Table {
        geometry: geo(0.05, 0.36, 0.95, 0.48),
        rows: 3,
        cols: 3,
        cells: vec![
            cell(0, 0, 1, true, "Item", cx[0], ry[0], vec![wr(6, 0, 0)]),
            cell(0, 1, 1, true, "Qty", cx[1], ry[0], vec![wr(6, 0, 1)]),
            cell(0, 2, 1, true, "Amount", cx[2], ry[0], vec![wr(6, 0, 2)]),
            cell(1, 0, 1, false, "Bracket", cx[0], ry[1], vec![wr(6, 1, 0)]),
            cell(1, 1, 1, false, "100", cx[1], ry[1], vec![wr(6, 1, 1)]),
            cell(1, 2, 1, false, "10000.00", cx[2], ry[1], vec![wr(6, 1, 2)]),
            cell(
                2,
                0,
                2,
                false,
                "Subtotal",
                (0.05, 0.65),
                ry[2],
                vec![wr(6, 2, 0)],
            ),
            cell(2, 2, 1, false, "11800.00", cx[2], ry[2], vec![wr(6, 2, 1)]),
        ],
        has_ruling: true,
        confidence: 0.94,
    };
    Page {
        page_no: 1,
        source: source(1),
        kind: PageKind::Scanned,
        size: size(1000, 1400),
        languages: vec!["en".into()],
        language_tier: Some(1),
        scripts: vec!["Latn".into()],
        direction: Direction::Ltr,
        blocks,
        tables: vec![table],
        key_values: vec![KeyValue {
            key: "Invoice No:".into(),
            value: "INV-2041".into(),
            key_refs: vec![wr(4, 0, 0), wr(4, 0, 1)],
            value_refs: vec![wr(4, 0, 2)],
            key_geometry: Some(geo(0.05, 0.24, 0.18, 0.26)),
            value_geometry: Some(geo(0.20, 0.24, 0.32, 0.26)),
            confidence: 0.93,
        }],
        selection_elements: vec![
            SelectionElement {
                geometry: geo(0.05, 0.50, 0.08, 0.52),
                selected: true,
                confidence: 0.99,
            },
            SelectionElement {
                geometry: geo(0.05, 0.53, 0.08, 0.55),
                selected: false,
                confidence: 0.98,
            },
        ],
        alignment: AlignmentQuality::Exact,
        confidence: 0.95,
        flags: vec![],
        charged: true,
    }
}

/// Latin, Devanagari, Arabic (right to left, words in logical order) and
/// CJK lines; `𠀋` is outside the BMP.
pub fn scripts_page() -> Page {
    let blocks = vec![
        block(
            2,
            0,
            BlockKind::Text,
            vec![para(vec![line(
                &[("Hello", 0.10, 0.30), ("world", 0.33, 0.55)],
                0.10,
                0.14,
                Direction::Ltr,
            )])],
        ),
        block(
            2,
            1,
            BlockKind::Text,
            vec![para(vec![line(
                &[("नमस्ते", 0.10, 0.35), ("दुनिया", 0.38, 0.60)],
                0.20,
                0.24,
                Direction::Ltr,
            )])],
        ),
        block(
            2,
            2,
            BlockKind::Text,
            vec![para(vec![line(
                &[("مرحبا", 0.65, 0.90), ("بالعالم", 0.30, 0.60)],
                0.30,
                0.34,
                Direction::Rtl,
            )])],
        ),
        block(
            2,
            3,
            BlockKind::Text,
            vec![para(vec![line(
                &[
                    ("東京", 0.10, 0.20),
                    ("都庁", 0.21, 0.31),
                    ("𠀋", 0.32, 0.37),
                ],
                0.40,
                0.44,
                Direction::Ltr,
            )])],
        ),
    ];
    Page {
        page_no: 2,
        source: source(2),
        kind: PageKind::Scanned,
        size: size(800, 1000),
        languages: vec!["en".into(), "hi".into(), "ar".into(), "ja".into()],
        language_tier: Some(1),
        scripts: vec!["Latn".into(), "Deva".into(), "Arab".into(), "Jpan".into()],
        direction: Direction::Mixed,
        blocks,
        tables: vec![],
        key_values: vec![],
        selection_elements: vec![],
        alignment: AlignmentQuality::Exact,
        confidence: 0.9,
        flags: vec![],
        charged: true,
    }
}

fn blank_page() -> Page {
    Page {
        page_no: 3,
        source: source(3),
        kind: PageKind::Blank,
        size: size(800, 1000),
        languages: vec![],
        language_tier: None,
        scripts: vec![],
        direction: Direction::Ltr,
        blocks: vec![],
        tables: vec![],
        key_values: vec![],
        selection_elements: vec![],
        alignment: AlignmentQuality::Exact,
        confidence: 1.0,
        flags: vec![],
        charged: false,
    }
}

fn field(value: &str) -> Value {
    json!({ "value": value, "confidence": 1.0 })
}

pub fn document() -> OcrDocument {
    let mut fields = Map::new();
    fields.insert("invoice_number".into(), field("INV-2041"));
    fields.insert("total".into(), field("11800.00"));
    fields.insert("note".into(), field("=1+2"));
    fields.insert("po_number".into(), field("007"));
    let mut item = Map::new();
    item.insert("description".into(), field("Steel bracket"));
    item.insert("qty".into(), field("100"));
    item.insert("amount".into(), field("10000.00"));
    OcrDocument {
        job_id: "ocrjob_fixture".into(),
        engine: EngineVersion::ExtractV1,
        pages: vec![invoice_page(), scripts_page(), blank_page()],
        documents: vec![ExtractedDocument {
            doc_type: "invoice".into(),
            type_confidence: 0.97,
            pages: vec![1],
            fields,
            line_items: vec![item],
            checks: vec![CheckResult {
                name: "items_sum_to_subtotal".into(),
                passed: true,
                detail: None,
            }],
            document_inconsistent: false,
            flags: vec![],
        }],
        failed_pages: vec![],
        usage: Usage {
            pages_charged: 2,
            pages_free: 1,
        },
        shaping: None,
    }
}
