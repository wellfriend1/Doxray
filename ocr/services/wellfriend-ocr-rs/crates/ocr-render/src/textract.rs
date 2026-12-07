//! Textract-compatible JSON (`AnalyzeDocument` with TABLES, FORMS,
//! SIGNATURES and LAYOUT), so existing Textract parsers read it unchanged.
//!
//! Semantics kept from Textract's documentation:
//! - Blocks are grouped by page, each group starting with its `PAGE` block;
//!   every block carries `Page`.
//! - `PAGE` → `CHILD` lines, tables, key-value sets, free checkboxes,
//!   signatures and top-level layout blocks. `LINE` → `CHILD` words.
//! - `TABLE` → `CHILD` every base `CELL` (row-major, 1x1, 1-based
//!   `RowIndex`/`ColumnIndex`) and `MERGED_CELL` → the merged cells, each of
//!   which has `CHILD` the base cells it covers. Cells hold their words and
//!   checkboxes.
//! - `KEY_VALUE_SET` with `EntityTypes ["KEY"]` → `VALUE` its value set and
//!   `CHILD` its words; the `VALUE` set → `CHILD` its words and checkboxes.
//! - `LAYOUT_*` → `CHILD` their lines (`LAYOUT_LIST` → one `LAYOUT_TEXT` per
//!   item paragraph).
//! - Confidence is 0–100; geometry is page-relative.
//!
//! As in Textract, a word is a child of its line and also of its cell or key,
//! so the relationship graph is a DAG whose only roots are `PAGE` blocks,
//! not a strict tree.

use std::collections::HashMap;

use ocr_core::{BlockKind, BoxN, Geometry, OcrDocument, Page, PointN, TextType, WordRef};
use serde::ser::{Serialize, SerializeMap, SerializeSeq, Serializer};
use serde_json::Value;

use crate::layout::{grid, line_text};
use crate::util::{polygon, round, stable_id, unit, wide};

/// Renders the document as Textract-compatible JSON bytes. Blocks are
/// written page by page as they are made, never built as a JSON tree first
/// (a tree costs about 20 times the bytes it writes: a sheet of 100,000
/// values needed 1.6 GB for 89 MB of JSON).
pub fn render(doc: &OcrDocument) -> Vec<u8> {
    serde_json::to_vec(&Response(doc)).expect("the response always serializes")
}

/// The Textract-compatible response as a JSON value.
pub fn to_value(doc: &OcrDocument) -> Value {
    serde_json::to_value(Response(doc)).expect("the response always serializes")
}

/// `{"DocumentMetadata": {"Pages": n}, "Blocks": [...]}`.
struct Response<'a>(&'a OcrDocument);

impl Serialize for Response<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        struct Metadata(usize);
        impl Serialize for Metadata {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                let mut m = s.serialize_map(Some(1))?;
                m.serialize_entry("Pages", &self.0)?;
                m.end()
            }
        }
        struct Blocks<'a>(&'a [Page]);
        impl Serialize for Blocks<'_> {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                let mut seq = s.serialize_seq(None)?;
                for page in self.0 {
                    // One page's blocks at a time.
                    for blk in page_blocks(page) {
                        seq.serialize_element(&blk)?;
                    }
                }
                seq.end()
            }
        }
        let mut m = s.serialize_map(Some(2))?;
        m.serialize_entry("DocumentMetadata", &Metadata(self.0.pages.len()))?;
        m.serialize_entry("Blocks", &Blocks(&self.0.pages))?;
        m.end()
    }
}

fn coord(v: f32) -> f64 {
    round(wide(v), 6)
}

/// A block's geometry (written by [`GeometryValue`]).
fn geometry(g: &Geometry) -> Geometry {
    g.clone()
}

/// `{"BoundingBox": {...}, "Polygon": [{"X", "Y"}, ...]}`.
struct GeometryValue<'a>(&'a Geometry);

impl Serialize for GeometryValue<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        struct BoundingBox(BoxN);
        impl Serialize for BoundingBox {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                let b = self.0;
                let mut m = s.serialize_map(Some(4))?;
                m.serialize_entry("Width", &round(wide(b.x1) - wide(b.x0), 6))?;
                m.serialize_entry("Height", &round(wide(b.y1) - wide(b.y0), 6))?;
                m.serialize_entry("Left", &coord(b.x0))?;
                m.serialize_entry("Top", &coord(b.y0))?;
                m.end()
            }
        }
        struct Points<'a>(&'a [PointN]);
        impl Serialize for Points<'_> {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                struct Point(PointN);
                impl Serialize for Point {
                    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                        let mut m = s.serialize_map(Some(2))?;
                        m.serialize_entry("X", &coord(self.0.x))?;
                        m.serialize_entry("Y", &coord(self.0.y))?;
                        m.end()
                    }
                }
                let mut seq = s.serialize_seq(Some(self.0.len()))?;
                for p in self.0 {
                    seq.serialize_element(&Point(*p))?;
                }
                seq.end()
            }
        }
        let points = polygon(self.0);
        let mut m = s.serialize_map(Some(2))?;
        m.serialize_entry("BoundingBox", &BoundingBox(self.0.bbox))?;
        m.serialize_entry("Polygon", &Points(&points))?;
        m.end()
    }
}

fn confidence(c: f32) -> f64 {
    round(unit(c) * 100.0, 4)
}

/// One block, written with Textract's key order.
#[derive(Default)]
struct Blk {
    block_type: &'static str,
    confidence: Option<f64>,
    text: Option<String>,
    text_type: Option<&'static str>,
    cell: Option<[u32; 4]>,
    geometry: Option<Geometry>,
    id: String,
    relationships: Vec<(&'static str, Vec<String>)>,
    entity_types: Vec<&'static str>,
    selection: Option<&'static str>,
    page: u32,
}

impl Serialize for Blk {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        struct Relationship<'a>(&'static str, &'a [String]);
        impl Serialize for Relationship<'_> {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                let mut m = s.serialize_map(Some(2))?;
                m.serialize_entry("Type", self.0)?;
                m.serialize_entry("Ids", self.1)?;
                m.end()
            }
        }
        struct Relationships<'a>(&'a [(&'static str, Vec<String>)]);
        impl Serialize for Relationships<'_> {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                let mut seq = s.serialize_seq(None)?;
                for (t, ids) in self.0.iter().filter(|(_, ids)| !ids.is_empty()) {
                    seq.serialize_element(&Relationship(t, ids))?;
                }
                seq.end()
            }
        }
        let mut m = s.serialize_map(None)?;
        m.serialize_entry("BlockType", self.block_type)?;
        if let Some(c) = self.confidence {
            m.serialize_entry("Confidence", &c)?;
        }
        if let Some(t) = &self.text {
            m.serialize_entry("Text", t)?;
        }
        if let Some(t) = self.text_type {
            m.serialize_entry("TextType", t)?;
        }
        if let Some([row, col, row_span, col_span]) = self.cell {
            m.serialize_entry("RowIndex", &row)?;
            m.serialize_entry("ColumnIndex", &col)?;
            m.serialize_entry("RowSpan", &row_span)?;
            m.serialize_entry("ColumnSpan", &col_span)?;
        }
        if let Some(g) = &self.geometry {
            m.serialize_entry("Geometry", &GeometryValue(g))?;
        }
        m.serialize_entry("Id", &self.id)?;
        if self.relationships.iter().any(|(_, ids)| !ids.is_empty()) {
            m.serialize_entry("Relationships", &Relationships(&self.relationships))?;
        }
        if !self.entity_types.is_empty() {
            m.serialize_entry("EntityTypes", &self.entity_types)?;
        }
        if let Some(sel) = self.selection {
            m.serialize_entry("SelectionStatus", sel)?;
        }
        m.serialize_entry("Page", &self.page)?;
        m.end()
    }
}

/// Per-page ID source: one counter per block type.
struct Ids {
    page: u32,
    counters: HashMap<&'static str, usize>,
}

impl Ids {
    fn next(&mut self, kind: &'static str) -> String {
        let n = self.counters.entry(kind).or_insert(0);
        *n += 1;
        stable_id(self.page, kind, *n - 1)
    }
}

fn layout_type(kind: BlockKind) -> &'static str {
    match kind {
        BlockKind::Title => "LAYOUT_TITLE",
        BlockKind::SectionHeader => "LAYOUT_SECTION_HEADER",
        BlockKind::Header => "LAYOUT_HEADER",
        BlockKind::Footer => "LAYOUT_FOOTER",
        BlockKind::PageNumber => "LAYOUT_PAGE_NUMBER",
        BlockKind::List => "LAYOUT_LIST",
        BlockKind::Table => "LAYOUT_TABLE",
        BlockKind::KeyValue => "LAYOUT_KEY_VALUE",
        BlockKind::Figure | BlockKind::Stamp | BlockKind::Logo | BlockKind::Signature => {
            "LAYOUT_FIGURE"
        }
        BlockKind::Text | BlockKind::Handwriting => "LAYOUT_TEXT",
    }
}

fn contains(b: &BoxN, g: &Geometry) -> bool {
    let c = g.bbox.center();
    c.x >= b.x0 && c.x <= b.x1 && c.y >= b.y0 && c.y <= b.y1
}

fn words_box(page: &Page, refs: &[WordRef]) -> Option<Geometry> {
    refs.iter()
        .filter_map(|r| page.word(*r))
        .map(|w| w.geometry.bbox)
        .reduce(|a, b| a.union(&b))
        .map(Geometry::from_box)
}

/// A page's blocks in output order: `PAGE`, lines, words, tables, key-value
/// sets, checkboxes, signatures, layout.
fn page_blocks(page: &Page) -> Vec<Blk> {
    let pn = page.page_no;
    let mut ids = Ids {
        page: pn,
        counters: HashMap::new(),
    };
    let page_id = ids.next("PAGE");
    let mut children: Vec<String> = Vec::new();

    // Lines and words.
    let (mut lines, mut words) = (Vec::new(), Vec::new());
    let mut word_ids: HashMap<WordRef, String> = HashMap::new();
    let mut block_lines: Vec<Vec<Vec<String>>> = Vec::new();
    for (bi, block) in page.blocks.iter().enumerate() {
        let mut paras = Vec::new();
        for (pi, para) in block.paragraphs.iter().enumerate() {
            let mut para_lines = Vec::new();
            for (li, line) in para.lines.iter().enumerate() {
                if line.words.is_empty() {
                    continue;
                }
                let line_id = ids.next("LINE");
                let mut child = Vec::new();
                for (wi, w) in line.words.iter().enumerate() {
                    let id = ids.next("WORD");
                    word_ids.insert(
                        WordRef {
                            block: bi as u32,
                            paragraph: pi as u32,
                            line: li as u32,
                            word: wi as u32,
                        },
                        id.clone(),
                    );
                    child.push(id.clone());
                    words.push(Blk {
                        block_type: "WORD",
                        confidence: Some(confidence(w.confidence)),
                        text: Some(w.text.clone()),
                        text_type: Some(match w.text_type {
                            TextType::Printed => "PRINTED",
                            TextType::Handwriting => "HANDWRITING",
                        }),
                        geometry: Some(geometry(&w.geometry)),
                        id,
                        page: pn,
                        ..Blk::default()
                    });
                }
                let mean = line.words.iter().map(|w| unit(w.confidence)).sum::<f64>()
                    / line.words.len() as f64;
                lines.push(Blk {
                    block_type: "LINE",
                    confidence: Some(round(mean * 100.0, 4)),
                    text: Some(line_text(line)),
                    geometry: Some(geometry(&line.geometry)),
                    id: line_id.clone(),
                    relationships: vec![("CHILD", child)],
                    page: pn,
                    ..Blk::default()
                });
                children.push(line_id.clone());
                para_lines.push(line_id);
            }
            paras.push(para_lines);
        }
        block_lines.push(paras);
    }
    let refs = |rs: &[WordRef]| -> Vec<String> {
        rs.iter().filter_map(|r| word_ids.get(r).cloned()).collect()
    };

    // Checkboxes: inside a table cell, else inside a value, else on the page.
    let selection_ids: Vec<String> = page
        .selection_elements
        .iter()
        .map(|_| ids.next("SELECTION_ELEMENT"))
        .collect();
    let mut placed = vec![false; page.selection_elements.len()];

    // Tables.
    let mut table_blocks = Vec::new();
    for table in &page.tables {
        let g = grid(table);
        let table_id = ids.next("TABLE");
        let tb = table.geometry.bbox;
        let mut slot_ids = vec![vec![String::new(); g.cols]; g.rows];
        let mut cells = Vec::new();
        for (r, row_ids) in slot_ids.iter_mut().enumerate() {
            for (c, slot_id) in row_ids.iter_mut().enumerate() {
                let id = ids.next("CELL");
                *slot_id = id.clone();
                let owner = g.owner[r][c].map(|i| &table.cells[i]);
                let slot = match owner {
                    Some(cell) => {
                        let (rs, cs) =
                            ((cell.row_span.max(1)) as f32, (cell.col_span.max(1)) as f32);
                        let b = cell.geometry.bbox;
                        let (dr, dc) = ((r as u32 - cell.row) as f32, (c as u32 - cell.col) as f32);
                        let (h, w) = (b.height() / rs, b.width() / cs);
                        if rs == 1.0 && cs == 1.0 {
                            cell.geometry.clone()
                        } else {
                            Geometry::from_box(BoxN::new(
                                b.x0 + dc * w,
                                b.y0 + dr * h,
                                b.x0 + (dc + 1.0) * w,
                                b.y0 + (dr + 1.0) * h,
                            ))
                        }
                    }
                    None => {
                        let (h, w) = (tb.height() / g.rows as f32, tb.width() / g.cols as f32);
                        Geometry::from_box(BoxN::new(
                            tb.x0 + c as f32 * w,
                            tb.y0 + r as f32 * h,
                            tb.x0 + (c + 1) as f32 * w,
                            tb.y0 + (r + 1) as f32 * h,
                        ))
                    }
                };
                let mut child = Vec::new();
                if let Some(cell) = owner {
                    let (rs, cs) = (cell.row_span.max(1), cell.col_span.max(1));
                    let b = cell.geometry.bbox;
                    for wr in &cell.word_refs {
                        let (Some(w), Some(id)) = (page.word(*wr), word_ids.get(wr)) else {
                            continue;
                        };
                        let center = w.geometry.bbox.center();
                        let pick = |v: f32, lo: f32, len: f32, n: u32| -> u32 {
                            if len <= 0.0 {
                                0
                            } else {
                                (((v - lo) / len * n as f32).floor().max(0.0) as u32).min(n - 1)
                            }
                        };
                        let (wr_row, wr_col) = (
                            cell.row + pick(center.y, b.y0, b.height(), rs),
                            cell.col + pick(center.x, b.x0, b.width(), cs),
                        );
                        if (wr_row as usize, wr_col as usize) == (r, c) {
                            child.push(id.clone());
                        }
                    }
                }
                for (i, el) in page.selection_elements.iter().enumerate() {
                    if !placed[i] && contains(&slot.bbox, &el.geometry) {
                        placed[i] = true;
                        child.push(selection_ids[i].clone());
                    }
                }
                cells.push(Blk {
                    block_type: "CELL",
                    confidence: Some(confidence(owner.map_or(table.confidence, |c| c.confidence))),
                    cell: Some([r as u32 + 1, c as u32 + 1, 1, 1]),
                    geometry: Some(geometry(&slot)),
                    id,
                    relationships: vec![("CHILD", child)],
                    entity_types: if owner.is_some_and(|c| c.header) {
                        vec!["COLUMN_HEADER"]
                    } else {
                        vec![]
                    },
                    page: pn,
                    ..Blk::default()
                });
            }
        }
        let mut merged = Vec::new();
        for &(r0, c0, r1, c1) in &g.merges {
            let cell = &table.cells[g.owner[r0][c0].expect("a merge has an owner")];
            let child: Vec<String> = (r0..=r1)
                .flat_map(|r| (c0..=c1).map(move |c| (r, c)))
                .map(|(r, c)| slot_ids[r][c].clone())
                .collect();
            merged.push(Blk {
                block_type: "MERGED_CELL",
                confidence: Some(confidence(cell.confidence)),
                cell: Some([
                    r0 as u32 + 1,
                    c0 as u32 + 1,
                    (r1 - r0 + 1) as u32,
                    (c1 - c0 + 1) as u32,
                ]),
                geometry: Some(geometry(&cell.geometry)),
                id: ids.next("MERGED_CELL"),
                relationships: vec![("CHILD", child)],
                entity_types: if cell.header {
                    vec!["COLUMN_HEADER"]
                } else {
                    vec![]
                },
                page: pn,
                ..Blk::default()
            });
        }
        table_blocks.push(Blk {
            block_type: "TABLE",
            confidence: Some(confidence(table.confidence)),
            geometry: Some(geometry(&table.geometry)),
            id: table_id.clone(),
            relationships: vec![
                ("CHILD", cells.iter().map(|c| c.id.clone()).collect()),
                ("MERGED_CELL", merged.iter().map(|c| c.id.clone()).collect()),
            ],
            entity_types: vec!["STRUCTURED_TABLE"],
            page: pn,
            ..Blk::default()
        });
        table_blocks.extend(cells);
        table_blocks.extend(merged);
        children.push(table_id);
    }

    // Key-value sets.
    let mut kv_blocks = Vec::new();
    for kv in &page.key_values {
        let (key_id, value_id) = (ids.next("KEY"), ids.next("VALUE"));
        let empty = Geometry::from_box(BoxN::new(0.0, 0.0, 0.0, 0.0));
        let key_geo = kv
            .key_geometry
            .clone()
            .or_else(|| words_box(page, &kv.key_refs));
        let value_geo = kv
            .value_geometry
            .clone()
            .or_else(|| words_box(page, &kv.value_refs));
        let mut value_child = refs(&kv.value_refs);
        if let Some(vg) = &value_geo {
            for (i, el) in page.selection_elements.iter().enumerate() {
                if !placed[i] && contains(&vg.bbox, &el.geometry) {
                    placed[i] = true;
                    value_child.push(selection_ids[i].clone());
                }
            }
        }
        kv_blocks.push(Blk {
            block_type: "KEY_VALUE_SET",
            confidence: Some(confidence(kv.confidence)),
            geometry: Some(geometry(
                key_geo.as_ref().or(value_geo.as_ref()).unwrap_or(&empty),
            )),
            id: key_id.clone(),
            relationships: vec![
                ("VALUE", vec![value_id.clone()]),
                ("CHILD", refs(&kv.key_refs)),
            ],
            entity_types: vec!["KEY"],
            page: pn,
            ..Blk::default()
        });
        kv_blocks.push(Blk {
            block_type: "KEY_VALUE_SET",
            confidence: Some(confidence(kv.confidence)),
            geometry: Some(geometry(
                value_geo.as_ref().or(key_geo.as_ref()).unwrap_or(&empty),
            )),
            id: value_id.clone(),
            relationships: vec![("CHILD", value_child)],
            entity_types: vec!["VALUE"],
            page: pn,
            ..Blk::default()
        });
        children.push(key_id);
        children.push(value_id);
    }

    let mut selection_blocks = Vec::new();
    for (i, el) in page.selection_elements.iter().enumerate() {
        if !placed[i] {
            children.push(selection_ids[i].clone());
        }
        selection_blocks.push(Blk {
            block_type: "SELECTION_ELEMENT",
            confidence: Some(confidence(el.confidence)),
            geometry: Some(geometry(&el.geometry)),
            id: selection_ids[i].clone(),
            selection: Some(if el.selected {
                "SELECTED"
            } else {
                "NOT_SELECTED"
            }),
            page: pn,
            ..Blk::default()
        });
    }

    // Signatures and layout.
    let (mut signatures, mut layouts) = (Vec::new(), Vec::new());
    for (bi, block) in page.blocks.iter().enumerate() {
        let block_line_ids: Vec<String> = block_lines[bi].iter().flatten().cloned().collect();
        if block.kind == BlockKind::Signature {
            let id = ids.next("SIGNATURE");
            children.push(id.clone());
            signatures.push(Blk {
                block_type: "SIGNATURE",
                confidence: Some(confidence(block.confidence)),
                geometry: Some(geometry(&block.geometry)),
                id,
                page: pn,
                ..Blk::default()
            });
            if block_line_ids.is_empty() {
                continue;
            }
        }
        let id = ids.next("LAYOUT");
        let child = if block.kind == BlockKind::List {
            let mut items = Vec::new();
            for (pi, para_lines) in block_lines[bi].iter().enumerate() {
                if para_lines.is_empty() {
                    continue;
                }
                let item_id = ids.next("LAYOUT");
                layouts.push(Blk {
                    block_type: "LAYOUT_TEXT",
                    confidence: Some(confidence(block.confidence)),
                    geometry: Some(geometry(&block.paragraphs[pi].geometry)),
                    id: item_id.clone(),
                    relationships: vec![("CHILD", para_lines.clone())],
                    page: pn,
                    ..Blk::default()
                });
                items.push(item_id);
            }
            items
        } else {
            block_line_ids
        };
        children.push(id.clone());
        layouts.push(Blk {
            block_type: layout_type(block.kind),
            confidence: Some(confidence(block.confidence)),
            geometry: Some(geometry(&block.geometry)),
            id,
            relationships: vec![("CHILD", child)],
            page: pn,
            ..Blk::default()
        });
    }

    let mut out = vec![Blk {
        block_type: "PAGE",
        geometry: Some(geometry(&Geometry::from_box(BoxN::new(0.0, 0.0, 1.0, 1.0)))),
        id: page_id,
        relationships: vec![("CHILD", children)],
        page: pn,
        ..Blk::default()
    }];
    for group in [
        lines,
        words,
        table_blocks,
        kv_blocks,
        selection_blocks,
        signatures,
        layouts,
    ] {
        out.extend(group);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture;
    use serde_json::json;
    use std::collections::{BTreeSet, HashSet};

    fn blocks(v: &Value) -> &Vec<Value> {
        v["Blocks"].as_array().unwrap()
    }

    fn rel_ids<'a>(b: &'a Value, kind: Option<&str>) -> Vec<&'a str> {
        b["Relationships"]
            .as_array()
            .map(|rels| {
                rels.iter()
                    .filter(|r| kind.is_none_or(|k| r["Type"] == k))
                    .flat_map(|r| {
                        r["Ids"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|i| i.as_str().unwrap())
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn relationships_resolve_and_form_a_dag_rooted_at_pages() {
        let doc = fixture::document();
        let v = to_value(&doc);
        assert_eq!(v["DocumentMetadata"]["Pages"], 3);
        let all = blocks(&v);
        let by_id: HashMap<&str, &Value> =
            all.iter().map(|b| (b["Id"].as_str().unwrap(), b)).collect();
        assert_eq!(by_id.len(), all.len(), "IDs are unique");
        let mut parents: HashMap<&str, usize> = HashMap::new();
        for b in all {
            for id in rel_ids(b, None) {
                let target = by_id.get(id).unwrap_or_else(|| panic!("dangling {id}"));
                assert_ne!(target["BlockType"], "PAGE", "nothing points at a PAGE");
                assert_eq!(
                    target["Page"], b["Page"],
                    "relationships stay on their page"
                );
                *parents.entry(id).or_default() += 1;
            }
        }
        // Every non-PAGE block is reachable from its PAGE, and there are no cycles.
        for page in all.iter().filter(|b| b["BlockType"] == "PAGE") {
            let mut seen: HashSet<&str> = HashSet::new();
            let mut stack = vec![(
                page["Id"].as_str().unwrap(),
                vec![page["Id"].as_str().unwrap()],
            )];
            while let Some((id, path)) = stack.pop() {
                seen.insert(id);
                for child in rel_ids(by_id[id], None) {
                    assert!(!path.contains(&child), "cycle through {child}");
                    let mut p = path.clone();
                    p.push(child);
                    stack.push((child, p));
                }
            }
            let on_page: Vec<&Value> = all.iter().filter(|b| b["Page"] == page["Page"]).collect();
            for b in on_page {
                assert!(
                    seen.contains(b["Id"].as_str().unwrap()),
                    "{} unreachable",
                    b["BlockType"]
                );
            }
        }
        for b in all.iter().filter(|b| b["BlockType"] != "PAGE") {
            assert!(
                parents.contains_key(b["Id"].as_str().unwrap()),
                "{} has no parent",
                b["BlockType"]
            );
        }
        // Each page group starts with its PAGE block.
        let mut current = 0;
        for b in all {
            if b["BlockType"] == "PAGE" {
                current = b["Page"].as_u64().unwrap();
            }
            assert_eq!(b["Page"].as_u64().unwrap(), current);
        }
    }

    #[test]
    fn has_every_block_type_with_textract_fields() {
        let doc = fixture::document();
        let v = to_value(&doc);
        let types: BTreeSet<&str> = blocks(&v)
            .iter()
            .map(|b| b["BlockType"].as_str().unwrap())
            .collect();
        for t in [
            "PAGE",
            "LINE",
            "WORD",
            "TABLE",
            "CELL",
            "MERGED_CELL",
            "KEY_VALUE_SET",
            "SELECTION_ELEMENT",
            "SIGNATURE",
            "LAYOUT_TITLE",
            "LAYOUT_HEADER",
            "LAYOUT_SECTION_HEADER",
            "LAYOUT_PAGE_NUMBER",
            "LAYOUT_LIST",
            "LAYOUT_TABLE",
            "LAYOUT_KEY_VALUE",
            "LAYOUT_FIGURE",
            "LAYOUT_TEXT",
        ] {
            assert!(types.contains(t), "missing {t}");
        }
        for b in blocks(&v) {
            if let Some(c) = b.get("Confidence") {
                let c = c.as_f64().unwrap();
                assert!((0.0..=100.0).contains(&c));
            }
            let bb = &b["Geometry"]["BoundingBox"];
            for k in ["Width", "Height", "Left", "Top"] {
                let x = bb[k].as_f64().unwrap();
                assert!((0.0..=1.0).contains(&x), "{k}={x}");
            }
            assert_eq!(b["Geometry"]["Polygon"].as_array().unwrap().len(), 4);
            assert!(b["Id"].as_str().unwrap().len() == 36);
        }
        let words: Vec<&Value> = blocks(&v)
            .iter()
            .filter(|b| b["BlockType"] == "WORD")
            .collect();
        assert!(
            words
                .iter()
                .all(|w| w["TextType"] == "PRINTED" || w["TextType"] == "HANDWRITING")
        );
        let hand: Vec<&Value> = words
            .iter()
            .filter(|w| w["TextType"] == "HANDWRITING")
            .copied()
            .collect();
        assert_eq!(hand.len(), 1);
        assert_eq!(hand[0]["Text"], "Approved");
        let line = blocks(&v)
            .iter()
            .find(|b| b["BlockType"] == "LINE" && b["Text"] == "TAX INVOICE")
            .unwrap();
        assert_eq!(rel_ids(line, Some("CHILD")).len(), 2);
    }

    #[test]
    fn tables_use_one_based_base_cells_and_merged_cells() {
        let doc = fixture::document();
        let v = to_value(&doc);
        let all = blocks(&v);
        let by_id: HashMap<&str, &Value> =
            all.iter().map(|b| (b["Id"].as_str().unwrap(), b)).collect();
        let table = all.iter().find(|b| b["BlockType"] == "TABLE").unwrap();
        let cells = rel_ids(table, Some("CHILD"));
        assert_eq!(cells.len(), 9);
        let first = by_id[cells[0]];
        assert_eq!(
            (first["RowIndex"].as_u64(), first["ColumnIndex"].as_u64()),
            (Some(1), Some(1))
        );
        assert_eq!(first["EntityTypes"], json!(["COLUMN_HEADER"]));
        let text = |cell: &Value| -> String {
            rel_ids(cell, Some("CHILD"))
                .iter()
                .map(|id| by_id[id]["Text"].as_str().unwrap_or("").to_owned())
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert_eq!(text(by_id[cells[5]]), "10000.00");
        assert_eq!(text(by_id[cells[6]]), "Subtotal");
        assert_eq!(
            text(by_id[cells[7]]),
            "",
            "the covered slot of the merged cell is empty"
        );
        let merged = rel_ids(table, Some("MERGED_CELL"));
        assert_eq!(merged.len(), 1);
        let m = by_id[merged[0]];
        assert_eq!(
            (
                m["RowIndex"].as_u64(),
                m["ColumnIndex"].as_u64(),
                m["RowSpan"].as_u64(),
                m["ColumnSpan"].as_u64()
            ),
            (Some(3), Some(1), Some(1), Some(2))
        );
        assert_eq!(rel_ids(m, Some("CHILD")), [cells[6], cells[7]]);
    }

    #[test]
    fn forms_link_key_to_value_and_checkboxes_report_status() {
        let doc = fixture::document();
        let v = to_value(&doc);
        let all = blocks(&v);
        let by_id: HashMap<&str, &Value> =
            all.iter().map(|b| (b["Id"].as_str().unwrap(), b)).collect();
        let key = all
            .iter()
            .find(|b| b["EntityTypes"] == json!(["KEY"]))
            .unwrap();
        let value = by_id[rel_ids(key, Some("VALUE"))[0]];
        assert_eq!(value["EntityTypes"], json!(["VALUE"]));
        let words = |b: &Value| {
            rel_ids(b, Some("CHILD"))
                .iter()
                .map(|id| by_id[id]["Text"].as_str().unwrap())
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert_eq!(words(key), "Invoice No:");
        assert_eq!(words(value), "INV-2041");
        let statuses: Vec<&str> = all
            .iter()
            .filter(|b| b["BlockType"] == "SELECTION_ELEMENT")
            .map(|b| b["SelectionStatus"].as_str().unwrap())
            .collect();
        assert_eq!(statuses, ["SELECTED", "NOT_SELECTED"]);
        let list = all
            .iter()
            .find(|b| b["BlockType"] == "LAYOUT_LIST")
            .unwrap();
        assert!(
            rel_ids(list, Some("CHILD"))
                .iter()
                .all(|id| by_id[id]["BlockType"] == "LAYOUT_TEXT")
        );
    }

    #[test]
    fn blank_page_has_a_lone_page_block_and_output_is_deterministic() {
        let doc = fixture::document();
        let v = to_value(&doc);
        let page3: Vec<&Value> = blocks(&v).iter().filter(|b| b["Page"] == 3).collect();
        assert_eq!(page3.len(), 1);
        assert!(page3[0].get("Relationships").is_none());
        assert_eq!(render(&doc), render(&doc));
    }
}
