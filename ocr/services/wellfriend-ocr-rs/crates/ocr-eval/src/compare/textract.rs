//! Amazon Textract JSON (`DetectDocumentText`, `AnalyzeDocument`, and the
//! paginated `Get…` results of the async APIs) to canonical pages.
//!
//! Read from the documented response shape:
//! - `Blocks[]` with `BlockType` `PAGE`, `LINE`, `WORD`, `TABLE`, `CELL`,
//!   `MERGED_CELL`, `KEY_VALUE_SET`, `SELECTION_ELEMENT` (other types are
//!   ignored), `Id`, `Page` (1 when absent), `Text`, `Confidence` (0–100),
//!   `TextType`, `Geometry.BoundingBox {Left, Top, Width, Height}` and
//!   `Geometry.Polygon [{X, Y}]` in page-relative units, and `Relationships
//!   [{Type, Ids}]`.
//! - `PAGE` → `CHILD` lines in reading order, `LINE` → `CHILD` words.
//! - `TABLE` → `CHILD` cells (1-based `RowIndex`/`ColumnIndex`, `RowSpan`,
//!   `ColumnSpan`, `EntityTypes` with `COLUMN_HEADER`), and `MERGED_CELL` →
//!   `CHILD` the cells it covers; a merged cell becomes one canonical cell
//!   with spans. Cell text is its child words.
//! - `KEY_VALUE_SET` with `EntityTypes ["KEY"]` → `VALUE` its value set;
//!   key and value text are their child words.
//! - `SELECTION_ELEMENT` → `SelectionStatus` `SELECTED` / `NOT_SELECTED`.
//!
//! Textract reports no paragraphs or layout blocks in `DetectDocumentText`,
//! so each page becomes one text block with one paragraph holding every line
//! in Textract's order. Page pixel sizes are unknown (Textract geometry is
//! page-relative) and are left at 0 unless the caller fills them in.

use std::collections::HashMap;

use ocr_core::{
    AlignmentQuality, Block, BlockKind, BoxN, Cell, Direction, Geometry, KeyValue, Line, Page,
    PageKind, PageSize, Paragraph, PointN, Provenance, SelectionElement, SourceRef, Table,
    TextSource, TextType, Word,
};
use serde_json::Value;

use crate::golden::Capabilities;

fn s<'a>(b: &'a Value, k: &str) -> Option<&'a str> {
    b.get(k).and_then(Value::as_str)
}

fn u(b: &Value, k: &str) -> Option<u32> {
    b.get(k).and_then(Value::as_u64).map(|v| v as u32)
}

fn geometry(b: &Value) -> Geometry {
    let g = b.get("Geometry");
    let bb = g.and_then(|g| g.get("BoundingBox"));
    let f = |k: &str| {
        bb.and_then(|b| b.get(k))
            .and_then(Value::as_f64)
            .unwrap_or(0.0) as f32
    };
    let (left, top, width, height) = (f("Left"), f("Top"), f("Width"), f("Height"));
    let bbox = BoxN::new(left, top, left + width, top + height);
    let polygon: Vec<PointN> = g
        .and_then(|g| g.get("Polygon"))
        .and_then(Value::as_array)
        .map(|pts| {
            pts.iter()
                .map(|p| PointN {
                    x: p.get("X").and_then(Value::as_f64).unwrap_or(0.0) as f32,
                    y: p.get("Y").and_then(Value::as_f64).unwrap_or(0.0) as f32,
                })
                .collect()
        })
        .unwrap_or_default();
    if polygon.len() >= 3 {
        Geometry {
            bbox,
            polygon: polygon.into(),
        }
    } else {
        Geometry::from_box(bbox)
    }
}

fn confidence(b: &Value) -> f32 {
    (b.get("Confidence").and_then(Value::as_f64).unwrap_or(0.0) / 100.0).clamp(0.0, 1.0) as f32
}

fn related<'a>(b: &'a Value, kind: &str) -> Vec<&'a str> {
    b.get("Relationships")
        .and_then(Value::as_array)
        .map(|rels| {
            rels.iter()
                .filter(|r| s(r, "Type") == Some(kind))
                .flat_map(|r| {
                    r.get("Ids")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn entity(b: &Value, kind: &str) -> bool {
    b.get("EntityTypes")
        .and_then(Value::as_array)
        .is_some_and(|e| e.iter().any(|x| x.as_str() == Some(kind)))
}

fn word(b: &Value) -> Word {
    Word {
        text: s(b, "Text").unwrap_or_default().to_string(),
        geometry: geometry(b),
        confidence: confidence(b),
        text_type: if s(b, "TextType") == Some("HANDWRITING") {
            TextType::Handwriting
        } else {
            TextType::Printed
        },
        symbols: vec![],
        provenance: Provenance {
            source: TextSource::ModelRead,
            reads: 1,
            agreement: 1.0,
        },
    }
}

fn union(geos: impl Iterator<Item = BoxN>) -> Geometry {
    let b = geos
        .reduce(|a, b| a.union(&b))
        .unwrap_or(BoxN::new(0.0, 0.0, 0.0, 0.0));
    Geometry::from_box(b)
}

/// Every block of one or more Textract responses (async results arrive as
/// several pages of `Blocks`).
pub fn collect_blocks(responses: &[Value]) -> Result<Vec<Value>, String> {
    let mut blocks = Vec::new();
    for (i, r) in responses.iter().enumerate() {
        let b = r
            .get("Blocks")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("response {i} has no Blocks list"))?;
        blocks.extend(b.iter().cloned());
    }
    Ok(blocks)
}

/// What the responses can show: `DetectDocumentText` results carry
/// `DetectDocumentTextModelVersion` and have no tables or forms.
pub fn capabilities(responses: &[Value]) -> Capabilities {
    let detect_only = responses
        .iter()
        .any(|r| r.get("DetectDocumentTextModelVersion").is_some())
        && !responses
            .iter()
            .any(|r| r.get("AnalyzeDocumentModelVersion").is_some());
    Capabilities {
        tables: !detect_only,
        key_values: !detect_only,
        selection_elements: !detect_only,
        extract: false,
    }
}

/// Converts Textract responses into canonical pages, sorted by page number.
pub fn to_pages(responses: &[Value], file_name: &str) -> Result<Vec<Page>, String> {
    let blocks = collect_blocks(responses)?;
    let by_id: HashMap<&str, &Value> = blocks
        .iter()
        .filter_map(|b| Some((s(b, "Id")?, b)))
        .collect();
    let get = |id: &str| by_id.get(id).copied();
    let words_text = |b: &Value| -> String {
        related(b, "CHILD")
            .into_iter()
            .filter_map(get)
            .filter(|c| s(c, "BlockType") == Some("WORD"))
            .filter_map(|c| s(c, "Text"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let mut page_nos: Vec<u32> = blocks
        .iter()
        .filter(|b| s(b, "BlockType") == Some("PAGE"))
        .map(|b| u(b, "Page").unwrap_or(1))
        .collect();
    page_nos.sort_unstable();
    page_nos.dedup();
    if page_nos.is_empty() {
        return Err("no PAGE blocks".into());
    }
    let mut pages = Vec::new();
    for page_no in page_nos {
        let on_page = |b: &&Value| u(b, "Page").unwrap_or(1) == page_no;
        let of_type = |t: &'static str| {
            blocks
                .iter()
                .filter(on_page)
                .filter(move |b| s(b, "BlockType") == Some(t))
        };
        let page_block = of_type("PAGE").next().expect("page exists");
        // Lines in the PAGE's CHILD order, then any line it does not list.
        let mut line_ids: Vec<&str> = related(page_block, "CHILD")
            .into_iter()
            .filter(|id| get(id).is_some_and(|b| s(b, "BlockType") == Some("LINE")))
            .collect();
        for l in of_type("LINE") {
            if let Some(id) = s(l, "Id")
                && !line_ids.contains(&id)
            {
                line_ids.push(id);
            }
        }
        let mut lines = Vec::new();
        for id in line_ids {
            let l = get(id).expect("listed line exists");
            let words: Vec<Word> = related(l, "CHILD")
                .into_iter()
                .filter_map(get)
                .filter(|w| s(w, "BlockType") == Some("WORD"))
                .map(word)
                .collect();
            if words.is_empty() {
                continue;
            }
            lines.push(Line {
                geometry: geometry(l),
                words,
                direction: Direction::Ltr,
            });
        }
        let blocks_out = if lines.is_empty() {
            vec![]
        } else {
            let g = union(lines.iter().map(|l| l.geometry.bbox));
            vec![Block {
                id: format!("p{page_no}-b0"),
                kind: BlockKind::Text,
                geometry: g.clone(),
                paragraphs: vec![Paragraph { geometry: g, lines }],
                confidence: confidence(page_block),
                label: None,
            }]
        };
        let tables = of_type("TABLE")
            .map(|t| table(t, &get, &words_text))
            .collect();
        let key_values = of_type("KEY_VALUE_SET")
            .filter(|b| entity(b, "KEY"))
            .map(|k| {
                let value = related(k, "VALUE").into_iter().filter_map(get).next();
                KeyValue {
                    key: words_text(k),
                    value: value.map(&words_text).unwrap_or_default(),
                    key_refs: vec![],
                    value_refs: vec![],
                    key_geometry: Some(geometry(k)),
                    value_geometry: value.map(geometry),
                    confidence: confidence(k),
                }
            })
            .collect();
        let selection_elements = of_type("SELECTION_ELEMENT")
            .map(|b| SelectionElement {
                geometry: geometry(b),
                selected: s(b, "SelectionStatus") == Some("SELECTED"),
                confidence: confidence(b),
            })
            .collect();
        pages.push(Page {
            page_no,
            source: SourceRef {
                file_name: file_name.into(),
                path_in_archive: None,
                file_index: 0,
                page_in_file: page_no,
            },
            kind: PageKind::Scanned,
            size: PageSize {
                width_px: 0,
                height_px: 0,
                dpi: None,
                rotation: 0,
                skew_degrees: 0.0,
                pdf_points: None,
            },
            languages: vec![],
            language_tier: None,
            scripts: vec![],
            direction: Direction::Ltr,
            blocks: blocks_out,
            tables,
            key_values,
            selection_elements,
            alignment: AlignmentQuality::Exact,
            confidence: confidence(page_block),
            flags: vec![],
            charged: true,
        });
    }
    Ok(pages)
}

fn table<'a>(
    t: &'a Value,
    get: &impl Fn(&str) -> Option<&'a Value>,
    words_text: &impl Fn(&Value) -> String,
) -> Table {
    let children: Vec<&Value> = related(t, "CHILD").into_iter().filter_map(get).collect();
    let mut cells: Vec<(Cell, &str)> = children
        .iter()
        .filter(|c| s(c, "BlockType") == Some("CELL"))
        .map(|c| {
            (
                Cell {
                    row: u(c, "RowIndex").unwrap_or(1).saturating_sub(1),
                    col: u(c, "ColumnIndex").unwrap_or(1).saturating_sub(1),
                    row_span: u(c, "RowSpan").unwrap_or(1).max(1),
                    col_span: u(c, "ColumnSpan").unwrap_or(1).max(1),
                    header: entity(c, "COLUMN_HEADER"),
                    text: words_text(c),
                    word_refs: vec![],
                    geometry: geometry(c),
                    confidence: confidence(c),
                },
                s(c, "Id").unwrap_or(""),
            )
        })
        .collect();
    // Merged cells listed under the table or as its MERGED_CELL relationship.
    let merged: Vec<&Value> = children
        .iter()
        .copied()
        .chain(related(t, "MERGED_CELL").into_iter().filter_map(get))
        .filter(|c| s(c, "BlockType") == Some("MERGED_CELL"))
        .collect();
    for m in merged {
        let covered = related(m, "CHILD");
        let parts: Vec<&(Cell, &str)> = cells
            .iter()
            .filter(|(_, id)| covered.contains(id))
            .collect();
        if parts.is_empty() {
            continue;
        }
        let mut sorted = parts.clone();
        sorted.sort_by_key(|(c, _)| (c.row, c.col));
        let text = sorted
            .iter()
            .map(|(c, _)| c.text.as_str())
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let header = sorted.iter().all(|(c, _)| c.header) || entity(m, "COLUMN_HEADER");
        let cell = Cell {
            row: u(m, "RowIndex").unwrap_or(1).saturating_sub(1),
            col: u(m, "ColumnIndex").unwrap_or(1).saturating_sub(1),
            row_span: u(m, "RowSpan").unwrap_or(1).max(1),
            col_span: u(m, "ColumnSpan").unwrap_or(1).max(1),
            header,
            text,
            word_refs: vec![],
            geometry: geometry(m),
            confidence: confidence(m),
        };
        cells.retain(|(_, id)| !covered.contains(id));
        cells.push((cell, ""));
    }
    let mut cells: Vec<Cell> = cells.into_iter().map(|(c, _)| c).collect();
    cells.sort_by_key(|c| (c.row, c.col));
    Table {
        geometry: geometry(t),
        rows: cells.iter().map(|c| c.row + c.row_span).max().unwrap_or(0),
        cols: cells.iter().map(|c| c.col + c.col_span).max().unwrap_or(0),
        cells,
        has_ruling: false,
        confidence: confidence(t),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn bb(left: f64, top: f64, w: f64, h: f64) -> Value {
        json!({
            "BoundingBox": { "Width": w, "Height": h, "Left": left, "Top": top },
            "Polygon": [
                { "X": left, "Y": top }, { "X": left + w, "Y": top },
                { "X": left + w, "Y": top + h }, { "X": left, "Y": top + h }
            ]
        })
    }

    /// A hand-written AnalyzeDocument (TABLES, FORMS) response in the
    /// documented shape: a page with two lines, a 2x2 table whose header row
    /// is one merged cell, a key-value pair and a checkbox.
    fn fixture() -> Value {
        json!({
            "DocumentMetadata": { "Pages": 1 },
            "AnalyzeDocumentModelVersion": "1.0",
            "Blocks": [
                { "BlockType": "PAGE", "Id": "p", "Geometry": bb(0.0, 0.0, 1.0, 1.0),
                  "Relationships": [{ "Type": "CHILD", "Ids": ["l1", "l2", "t", "k", "s"] }] },
                { "BlockType": "LINE", "Id": "l1", "Confidence": 99.1, "Text": "Invoice 42", "Geometry": bb(0.1, 0.1, 0.3, 0.03),
                  "Relationships": [{ "Type": "CHILD", "Ids": ["w1", "w2"] }] },
                { "BlockType": "WORD", "Id": "w1", "Confidence": 99.5, "Text": "Invoice", "TextType": "PRINTED", "Geometry": bb(0.1, 0.1, 0.18, 0.03) },
                { "BlockType": "WORD", "Id": "w2", "Confidence": 80.0, "Text": "42", "TextType": "HANDWRITING", "Geometry": bb(0.3, 0.1, 0.1, 0.03) },
                { "BlockType": "LINE", "Id": "l2", "Confidence": 97.0, "Text": "Total: 9.50", "Geometry": bb(0.1, 0.2, 0.3, 0.03),
                  "Relationships": [{ "Type": "CHILD", "Ids": ["w3", "w4"] }] },
                { "BlockType": "WORD", "Id": "w3", "Confidence": 97.0, "Text": "Total:", "TextType": "PRINTED", "Geometry": bb(0.1, 0.2, 0.12, 0.03) },
                { "BlockType": "WORD", "Id": "w4", "Confidence": 97.0, "Text": "9.50", "TextType": "PRINTED", "Geometry": bb(0.25, 0.2, 0.1, 0.03) },
                { "BlockType": "TABLE", "Id": "t", "Confidence": 95.0, "Geometry": bb(0.1, 0.4, 0.6, 0.2),
                  "Relationships": [{ "Type": "CHILD", "Ids": ["c11", "c12", "c21", "c22"] }, { "Type": "MERGED_CELL", "Ids": ["m1"] }] },
                { "BlockType": "CELL", "Id": "c11", "RowIndex": 1, "ColumnIndex": 1, "RowSpan": 1, "ColumnSpan": 1, "EntityTypes": ["COLUMN_HEADER"],
                  "Geometry": bb(0.1, 0.4, 0.3, 0.1), "Relationships": [{ "Type": "CHILD", "Ids": ["w5"] }] },
                { "BlockType": "CELL", "Id": "c12", "RowIndex": 1, "ColumnIndex": 2, "RowSpan": 1, "ColumnSpan": 1, "EntityTypes": ["COLUMN_HEADER"],
                  "Geometry": bb(0.4, 0.4, 0.3, 0.1) },
                { "BlockType": "CELL", "Id": "c21", "RowIndex": 2, "ColumnIndex": 1, "RowSpan": 1, "ColumnSpan": 1,
                  "Geometry": bb(0.1, 0.5, 0.3, 0.1), "Relationships": [{ "Type": "CHILD", "Ids": ["w6"] }] },
                { "BlockType": "CELL", "Id": "c22", "RowIndex": 2, "ColumnIndex": 2, "RowSpan": 1, "ColumnSpan": 1,
                  "Geometry": bb(0.4, 0.5, 0.3, 0.1), "Relationships": [{ "Type": "CHILD", "Ids": ["w7"] }] },
                { "BlockType": "MERGED_CELL", "Id": "m1", "RowIndex": 1, "ColumnIndex": 1, "RowSpan": 1, "ColumnSpan": 2,
                  "Geometry": bb(0.1, 0.4, 0.6, 0.1), "Relationships": [{ "Type": "CHILD", "Ids": ["c11", "c12"] }] },
                { "BlockType": "WORD", "Id": "w5", "Confidence": 90.0, "Text": "Items", "Geometry": bb(0.12, 0.42, 0.1, 0.03) },
                { "BlockType": "WORD", "Id": "w6", "Confidence": 90.0, "Text": "Pen", "Geometry": bb(0.12, 0.52, 0.1, 0.03) },
                { "BlockType": "WORD", "Id": "w7", "Confidence": 90.0, "Text": "2", "Geometry": bb(0.42, 0.52, 0.05, 0.03) },
                { "BlockType": "KEY_VALUE_SET", "Id": "k", "EntityTypes": ["KEY"], "Confidence": 88.0, "Geometry": bb(0.1, 0.2, 0.12, 0.03),
                  "Relationships": [{ "Type": "VALUE", "Ids": ["v"] }, { "Type": "CHILD", "Ids": ["w3"] }] },
                { "BlockType": "KEY_VALUE_SET", "Id": "v", "EntityTypes": ["VALUE"], "Confidence": 88.0, "Geometry": bb(0.25, 0.2, 0.1, 0.03),
                  "Relationships": [{ "Type": "CHILD", "Ids": ["w4"] }] },
                { "BlockType": "SELECTION_ELEMENT", "Id": "s", "SelectionStatus": "SELECTED", "Confidence": 99.0, "Geometry": bb(0.8, 0.8, 0.02, 0.02) }
            ]
        })
    }

    #[test]
    fn textract_blocks_become_canonical_pages() {
        let pages = to_pages(&[fixture()], "a.pdf").unwrap();
        assert_eq!(pages.len(), 1);
        let p = &pages[0];
        assert_eq!(p.text(), "Invoice 42\nTotal: 9.50");
        let words: Vec<&Word> = p.words().map(|(_, w)| w).collect();
        assert_eq!(words.len(), 4);
        assert_eq!(words[1].text_type, TextType::Handwriting);
        assert!((words[1].confidence - 0.8).abs() < 1e-6);
        assert!((words[0].geometry.bbox.x1 - 0.28).abs() < 1e-6);
        let t = &p.tables[0];
        assert_eq!((t.rows, t.cols, t.cells.len()), (2, 2, 3));
        assert_eq!(
            (
                t.cells[0].col_span,
                t.cells[0].header,
                t.cells[0].text.as_str()
            ),
            (2, true, "Items")
        );
        assert_eq!(
            (t.cells[2].row, t.cells[2].col, t.cells[2].text.as_str()),
            (1, 1, "2")
        );
        assert_eq!(
            (p.key_values[0].key.as_str(), p.key_values[0].value.as_str()),
            ("Total:", "9.50")
        );
        assert!(p.selection_elements[0].selected);
        assert!(capabilities(&[fixture()]).tables);
    }

    #[test]
    fn detect_document_text_results_have_no_tables_or_forms() {
        let mut r = fixture();
        r.as_object_mut()
            .unwrap()
            .remove("AnalyzeDocumentModelVersion");
        r["DetectDocumentTextModelVersion"] = json!("1.0");
        let caps = capabilities(&[r]);
        assert!(!caps.tables && !caps.key_values && !caps.selection_elements);
        assert!(to_pages(&[json!({"Blocks": []})], "x").is_err());
        assert!(to_pages(&[json!({})], "x").is_err());
    }
}
