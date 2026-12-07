//! The Textract and Vision renderers as they were (each response built as
//! a JSON tree, then written), kept unchanged as the oracle of the tests
//! that pin the streaming renderers to the same bytes.

#![allow(dead_code)]

pub mod vision {
    //! Vision-compatible JSON (the `DOCUMENT_TEXT_DETECTION` response shape):
    //! one `responses[]` entry per page, each with a `fullTextAnnotation` holding
    //! that page (`blocks → paragraphs → words → symbols`, normalized vertices,
    //! confidences, detected languages and breaks) and its `text`, plus
    //! `context.pageNumber` as file annotation responses carry.
    //!
    //! Breaks follow the documented meaning: `SPACE` between words,
    //! `EOL_SURE_SPACE` at a line wrap inside a paragraph, `LINE_BREAK` at the end
    //! of a paragraph. `text` is the symbols joined with those breaks (a space,
    //! or a newline for the two line-ending kinds).

    use ocr_core::{BlockKind, BoxN, Direction, Geometry, Line, OcrDocument, Page, Word};
    use serde_json::{Value, json};
    use unicode_segmentation::UnicodeSegmentation;

    use crate::util::{polygon, round, unit, wide};

    /// Renders the document as Vision-compatible JSON bytes.
    pub fn render(doc: &OcrDocument) -> Vec<u8> {
        serde_json::to_vec(&to_value(doc)).expect("JSON values always serialize")
    }

    /// The Vision-compatible response as a JSON value.
    pub fn to_value(doc: &OcrDocument) -> Value {
        let responses: Vec<Value> = doc.pages.iter().map(page_response).collect();
        json!({ "responses": responses })
    }

    fn vertices(g: &Geometry) -> Value {
        let points: Vec<Value> = polygon(g)
            .iter()
            .map(|p| json!({ "x": round(wide(p.x), 6), "y": round(wide(p.y), 6) }))
            .collect();
        json!({ "normalizedVertices": points })
    }

    fn conf(c: f32) -> f64 {
        round(unit(c), 4)
    }

    fn block_type(kind: BlockKind) -> &'static str {
        match kind {
            BlockKind::Table => "TABLE",
            BlockKind::Figure | BlockKind::Stamp | BlockKind::Logo | BlockKind::Signature => {
                "PICTURE"
            }
            _ => "TEXT",
        }
    }

    /// A word's symbols: its own when present, else its grapheme clusters with
    /// the word box split evenly (right to left on right-to-left lines).
    fn symbols(word: &Word, rtl: bool) -> Vec<(String, Geometry, f32)> {
        if !word.symbols.is_empty() {
            return word
                .symbols
                .iter()
                .map(|s| (s.text.clone(), s.geometry.clone(), s.confidence))
                .collect();
        }
        let clusters: Vec<&str> = word.text.graphemes(true).collect();
        let n = clusters.len().max(1) as f32;
        let b = word.geometry.bbox;
        let step = b.width() / n;
        clusters
            .iter()
            .enumerate()
            .map(|(i, g)| {
                let i = if rtl { n - 1.0 - i as f32 } else { i as f32 };
                (
                    (*g).to_owned(),
                    Geometry::from_box(BoxN::new(
                        b.x0 + i * step,
                        b.y0,
                        b.x0 + (i + 1.0) * step,
                        b.y1,
                    )),
                    word.confidence,
                )
            })
            .collect()
    }

    fn word_value(word: &Word, rtl: bool, brk: Option<&str>, text: &mut String) -> Value {
        let syms = symbols(word, rtl);
        let count = syms.len();
        let symbols: Vec<Value> = syms
            .into_iter()
            .enumerate()
            .map(|(i, (t, g, c))| {
                text.push_str(&t);
                let mut s = serde_json::Map::new();
                if i + 1 == count
                    && let Some(kind) = brk
                {
                    s.insert(
                        "property".into(),
                        json!({ "detectedBreak": { "type": kind } }),
                    );
                    text.push_str(if kind == "SPACE" { " " } else { "\n" });
                }
                s.insert("boundingBox".into(), vertices(&g));
                s.insert("text".into(), t.into());
                s.insert("confidence".into(), conf(c).into());
                Value::Object(s)
            })
            .collect();
        json!({ "boundingBox": vertices(&word.geometry), "symbols": symbols, "confidence": conf(word.confidence) })
    }

    fn lines_words(lines: &[Line], text: &mut String) -> (Vec<Value>, f64) {
        let mut words = Vec::new();
        let mut sum = 0.0;
        let nonempty: Vec<&Line> = lines.iter().filter(|l| !l.words.is_empty()).collect();
        for (li, line) in nonempty.iter().enumerate() {
            let rtl = line.direction == Direction::Rtl;
            for (wi, w) in line.words.iter().enumerate() {
                let brk = if wi + 1 < line.words.len() {
                    "SPACE"
                } else if li + 1 < nonempty.len() {
                    "EOL_SURE_SPACE"
                } else {
                    "LINE_BREAK"
                };
                sum += unit(w.confidence);
                words.push(word_value(w, rtl, Some(brk), text));
            }
        }
        (words, sum)
    }

    fn page_response(page: &Page) -> Value {
        let mut text = String::new();
        let mut blocks = Vec::new();
        for block in &page.blocks {
            let mut paragraphs = Vec::new();
            for para in &block.paragraphs {
                let (words, sum) = lines_words(&para.lines, &mut text);
                if words.is_empty() {
                    continue;
                }
                let mean = sum / words.len() as f64;
                paragraphs.push(json!({ "boundingBox": vertices(&para.geometry), "words": words, "confidence": round(mean, 4) }));
            }
            blocks.push(json!({
                "boundingBox": vertices(&block.geometry),
                "paragraphs": paragraphs,
                "blockType": block_type(block.kind),
                "confidence": conf(block.confidence),
            }));
        }
        let languages: Vec<Value> = page
            .languages
            .iter()
            .map(|l| json!({ "languageCode": l, "confidence": conf(page.confidence) }))
            .collect();
        let page_value = json!({
            "property": { "detectedLanguages": languages },
            "width": page.size.width_px,
            "height": page.size.height_px,
            "blocks": blocks,
            "confidence": conf(page.confidence),
        });
        json!({
            "fullTextAnnotation": { "pages": [page_value], "text": text },
            "context": { "pageNumber": page.page_no },
        })
    }
}

pub mod textract {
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

    use ocr_core::{BlockKind, BoxN, Geometry, OcrDocument, Page, TextType, WordRef};
    use serde_json::{Map, Value, json};

    use crate::layout::{grid, line_text};
    use crate::util::{polygon, round, stable_id, unit, wide};

    /// Renders the document as Textract-compatible JSON bytes.
    pub fn render(doc: &OcrDocument) -> Vec<u8> {
        serde_json::to_vec(&to_value(doc)).expect("JSON values always serialize")
    }

    /// The Textract-compatible response as a JSON value.
    pub fn to_value(doc: &OcrDocument) -> Value {
        let mut blocks = Vec::new();
        for page in &doc.pages {
            page_blocks(page, &mut blocks);
        }
        json!({ "DocumentMetadata": { "Pages": doc.pages.len() }, "Blocks": blocks })
    }

    fn coord(v: f32) -> f64 {
        round(wide(v), 6)
    }

    fn geometry(g: &Geometry) -> Value {
        let b = g.bbox;
        let points: Vec<Value> = polygon(g)
            .iter()
            .map(|p| json!({ "X": coord(p.x), "Y": coord(p.y) }))
            .collect();
        json!({
            "BoundingBox": {
                "Width": round(wide(b.x1) - wide(b.x0), 6),
                "Height": round(wide(b.y1) - wide(b.y0), 6),
                "Left": coord(b.x0),
                "Top": coord(b.y0),
            },
            "Polygon": points,
        })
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
        geometry: Option<Value>,
        id: String,
        relationships: Vec<(&'static str, Vec<String>)>,
        entity_types: Vec<&'static str>,
        selection: Option<&'static str>,
        page: u32,
    }

    impl Blk {
        fn value(self) -> Value {
            let mut m = Map::new();
            m.insert("BlockType".into(), self.block_type.into());
            if let Some(c) = self.confidence {
                m.insert("Confidence".into(), c.into());
            }
            if let Some(t) = self.text {
                m.insert("Text".into(), t.into());
            }
            if let Some(t) = self.text_type {
                m.insert("TextType".into(), t.into());
            }
            if let Some([row, col, row_span, col_span]) = self.cell {
                m.insert("RowIndex".into(), row.into());
                m.insert("ColumnIndex".into(), col.into());
                m.insert("RowSpan".into(), row_span.into());
                m.insert("ColumnSpan".into(), col_span.into());
            }
            if let Some(g) = self.geometry {
                m.insert("Geometry".into(), g);
            }
            m.insert("Id".into(), self.id.into());
            let rels: Vec<Value> = self
                .relationships
                .into_iter()
                .filter(|(_, ids)| !ids.is_empty())
                .map(|(t, ids)| json!({ "Type": t, "Ids": ids }))
                .collect();
            if !rels.is_empty() {
                m.insert("Relationships".into(), rels.into());
            }
            if !self.entity_types.is_empty() {
                m.insert("EntityTypes".into(), self.entity_types.into());
            }
            if let Some(s) = self.selection {
                m.insert("SelectionStatus".into(), s.into());
            }
            m.insert("Page".into(), self.page.into());
            Value::Object(m)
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

    fn page_blocks(page: &Page, out: &mut Vec<Value>) {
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
                            let (dr, dc) =
                                ((r as u32 - cell.row) as f32, (c as u32 - cell.col) as f32);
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
                        confidence: Some(confidence(
                            owner.map_or(table.confidence, |c| c.confidence),
                        )),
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

        out.push(
            Blk {
                block_type: "PAGE",
                geometry: Some(geometry(&Geometry::from_box(BoxN::new(0.0, 0.0, 1.0, 1.0)))),
                id: page_id,
                relationships: vec![("CHILD", children)],
                page: pn,
                ..Blk::default()
            }
            .value(),
        );
        for group in [
            lines,
            words,
            table_blocks,
            kv_blocks,
            selection_blocks,
            signatures,
            layouts,
        ] {
            out.extend(group.into_iter().map(Blk::value));
        }
    }
}

#[cfg(test)]
mod tests {
    use ocr_core::*;

    use crate::fixture;

    /// A sheet page as `cells_page` lays it out: one table, one word per
    /// token on an even grid, one paragraph per row with values.
    pub(crate) fn sheet_page(rows: usize, cols: usize) -> Page {
        let (cw, rh) = (1.0 / cols as f32, 1.0 / rows as f32);
        let provenance = Provenance {
            source: TextSource::Native,
            reads: 1,
            agreement: 1.0,
        };
        let mut paragraphs = Vec::new();
        let mut cells = Vec::new();
        for r in 0..rows {
            let mut words = Vec::new();
            for c in 0..cols {
                let text = match (r + c) % 4 {
                    0 => format!("r{r}c{c}"),
                    1 => format!("{} x", r * cols + c),
                    2 => "مرحبا".to_string(),
                    _ => "नमस्ते".to_string(),
                };
                let cb = BoxN::new(
                    c as f32 * cw,
                    r as f32 * rh,
                    (c + 1) as f32 * cw,
                    (r + 1) as f32 * rh,
                );
                let toks: Vec<&str> = text.split_whitespace().collect();
                let start = words.len();
                for (k, t) in toks.iter().enumerate() {
                    let n = toks.len() as f32;
                    words.push(Word {
                        text: (*t).to_owned(),
                        geometry: Geometry::from_box(BoxN::new(
                            cb.x0 + cb.width() * k as f32 / n,
                            cb.y0,
                            cb.x0 + cb.width() * (k + 1) as f32 / n,
                            cb.y1,
                        )),
                        confidence: 1.0,
                        text_type: TextType::Printed,
                        symbols: vec![],
                        provenance: provenance.clone(),
                    });
                }
                cells.push(Cell {
                    row: r as u32,
                    col: c as u32,
                    row_span: 1,
                    col_span: 1,
                    header: r == 0,
                    text: toks.join(" "),
                    word_refs: (start..words.len())
                        .map(|w| WordRef {
                            block: 0,
                            paragraph: r as u32,
                            line: 0,
                            word: w as u32,
                        })
                        .collect(),
                    geometry: Geometry::from_box(cb),
                    confidence: 1.0,
                });
            }
            let rb = Geometry::from_box(BoxN::new(0.0, r as f32 * rh, 1.0, (r + 1) as f32 * rh));
            paragraphs.push(Paragraph {
                geometry: rb.clone(),
                lines: vec![Line {
                    geometry: rb,
                    words,
                    direction: Direction::Ltr,
                }],
            });
        }
        let all = Geometry::from_box(BoxN::new(0.0, 0.0, 1.0, 1.0));
        let mut page = fixture::document().pages[0].clone();
        page.kind = PageKind::Cells;
        page.blocks = vec![Block {
            id: "p1-b0".into(),
            kind: BlockKind::Table,
            geometry: all.clone(),
            paragraphs,
            confidence: 1.0,
            label: None,
        }];
        page.tables = vec![Table {
            geometry: all,
            rows: rows as u32,
            cols: cols as u32,
            cells,
            has_ruling: false,
            confidence: 1.0,
        }];
        page.key_values = vec![];
        page.selection_elements = vec![];
        page
    }

    fn same_bytes(doc: &OcrDocument) {
        assert_eq!(
            crate::vision::render(doc),
            serde_json::to_vec(&super::vision::to_value(doc)).unwrap(),
            "vision"
        );
        assert_eq!(
            crate::textract::render(doc),
            serde_json::to_vec(&super::textract::to_value(doc)).unwrap(),
            "textract"
        );
        assert_eq!(crate::vision::to_value(doc), super::vision::to_value(doc));
        assert_eq!(
            crate::textract::to_value(doc),
            super::textract::to_value(doc)
        );
    }

    #[test]
    fn textract_and_vision_stream_the_bytes_their_json_trees_wrote() {
        // Every page of the fixture: tables with merged cells, key-value
        // pairs, checkboxes, signatures, lists, scripts, an empty page.
        let doc = fixture::document();
        same_bytes(&doc);
        // A sheet page.
        let mut sheet = doc.clone();
        sheet.pages = vec![sheet_page(40, 30)];
        same_bytes(&sheet);
        // Odd values: confidences out of range and not numbers, a polygon
        // that is not a quadrilateral, a word with its own symbols, an
        // empty document.
        let mut odd = doc.clone();
        let page = &mut odd.pages[0];
        page.confidence = f32::NAN;
        page.blocks[1].confidence = f32::INFINITY;
        let word = &mut page.blocks[1].paragraphs[0].lines[0].words[0];
        word.confidence = -3.0;
        word.geometry.polygon = vec![
            PointN { x: 0.1, y: 0.1 },
            PointN { x: 0.2, y: 0.1 },
            PointN { x: 0.2, y: 0.15 },
            PointN { x: 0.15, y: 0.2 },
            PointN { x: 0.1, y: 0.15 },
        ]
        .into();
        word.symbols = vec![Symbol {
            text: word.text.clone(),
            geometry: Geometry {
                bbox: word.geometry.bbox,
                polygon: vec![].into(),
            },
            confidence: f32::NAN,
        }];
        same_bytes(&odd);
        odd.pages.clear();
        same_bytes(&odd);
    }
}
