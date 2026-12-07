//! Reading-order structure shared by the document-style renderers (TXT,
//! Markdown, DOCX, HTML, XLSX): table grids, where each table sits in the
//! reading order, and where each checkbox belongs.

use std::collections::HashMap;

use ocr_core::{Block, BlockKind, BoxN, Line, Page, Table};

/// A table expanded to a full grid. Text sits in each cell's origin; the
/// cells a span covers stay empty.
#[derive(Clone, Debug, PartialEq)]
pub struct Grid {
    pub rows: usize,
    pub cols: usize,
    pub text: Vec<Vec<String>>,
    /// `(row0, col0, row1, col1)`, inclusive, for every cell spanning more than one slot.
    pub merges: Vec<(usize, usize, usize, usize)>,
    /// Leading rows made only of header cells.
    pub header_rows: usize,
    /// The canonical cell covering each slot.
    pub owner: Vec<Vec<Option<usize>>>,
}

/// Expands a table (0-based `row`/`col`, spans ≥ 1). Later cells never
/// overwrite slots an earlier cell already covers.
pub fn grid(table: &Table) -> Grid {
    let span = |v: u32| v.max(1) as usize;
    let rows = table
        .cells
        .iter()
        .map(|c| c.row as usize + span(c.row_span))
        .max()
        .unwrap_or(0)
        .max(table.rows as usize);
    let cols = table
        .cells
        .iter()
        .map(|c| c.col as usize + span(c.col_span))
        .max()
        .unwrap_or(0)
        .max(table.cols as usize);
    // Guard against absurd spans from a bad read.
    let (rows, cols) = (rows.min(10_000), cols.min(1_000));
    let mut text = vec![vec![String::new(); cols]; rows];
    let mut owner = vec![vec![None; cols]; rows];
    let mut merges = Vec::new();
    for (i, cell) in table.cells.iter().enumerate() {
        let (r0, c0) = (cell.row as usize, cell.col as usize);
        if r0 >= rows || c0 >= cols || owner[r0][c0].is_some() {
            continue;
        }
        let (r1, c1) = (
            (r0 + span(cell.row_span)).min(rows) - 1,
            (c0 + span(cell.col_span)).min(cols) - 1,
        );
        for row in owner.iter_mut().take(r1 + 1).skip(r0) {
            for slot in row.iter_mut().take(c1 + 1).skip(c0) {
                slot.get_or_insert(i);
            }
        }
        text[r0][c0] = cell.text.clone();
        if r1 > r0 || c1 > c0 {
            merges.push((r0, c0, r1, c1));
        }
    }
    let header_rows = (0..rows)
        .take_while(|&r| {
            let owners: Vec<usize> = owner[r].iter().flatten().copied().collect();
            !owners.is_empty() && owners.iter().all(|&i| table.cells[i].header)
        })
        .count();
    Grid {
        rows,
        cols,
        text,
        merges,
        header_rows,
        owner,
    }
}

/// Whether the block is page furniture (dropped when headers and footers are
/// not wanted).
pub fn is_furniture(kind: BlockKind) -> bool {
    matches!(
        kind,
        BlockKind::Header | BlockKind::Footer | BlockKind::PageNumber
    )
}

/// One thing in a page's reading order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    /// A block; `table` is the page table it shows, for table blocks.
    Block { index: usize, table: Option<usize> },
    /// A table no block stands for, placed by its top edge.
    Table(usize),
}

fn table_block_match(page: &Page) -> (Vec<Option<usize>>, Vec<usize>) {
    let mut by_block = vec![None; page.blocks.len()];
    let mut loose = Vec::new();
    for (t, table) in page.tables.iter().enumerate() {
        let tb = &table.geometry.bbox;
        let best = page
            .blocks
            .iter()
            .enumerate()
            .filter(|(i, b)| b.kind == BlockKind::Table && by_block[*i].is_none())
            .map(|(i, b)| {
                let bb = &b.geometry.bbox;
                let c = tb.center();
                let contains = c.x >= bb.x0 && c.x <= bb.x1 && c.y >= bb.y0 && c.y <= bb.y1;
                (
                    i,
                    if contains {
                        1.0 + bb.iou(tb)
                    } else {
                        bb.iou(tb)
                    },
                )
            })
            .filter(|(_, score)| *score >= 0.3)
            .max_by(|a, b| a.1.total_cmp(&b.1).then(b.0.cmp(&a.0)));
        match best {
            Some((i, _)) => by_block[i] = Some(t),
            None => loose.push(t),
        }
    }
    (by_block, loose)
}

/// The page in reading order: its blocks (furniture optional), with tables
/// that no block stands for placed before the first block that starts below
/// them.
pub fn page_items(page: &Page, include_furniture: bool) -> Vec<Item> {
    let (by_block, loose) = table_block_match(page);
    let mut items: Vec<Item> = Vec::new();
    let mut pending: Vec<usize> = loose;
    pending.sort_by(|a, b| {
        page.tables[*a]
            .geometry
            .bbox
            .y0
            .total_cmp(&page.tables[*b].geometry.bbox.y0)
            .then(a.cmp(b))
    });
    let mut pending = pending.into_iter().peekable();
    for (index, block) in page.blocks.iter().enumerate() {
        while let Some(&t) = pending.peek() {
            if page.tables[t].geometry.bbox.y0 < block.geometry.bbox.y0 {
                items.push(Item::Table(t));
                pending.next();
            } else {
                break;
            }
        }
        if !include_furniture && is_furniture(block.kind) {
            continue;
        }
        items.push(Item::Block {
            index,
            table: by_block[index],
        });
    }
    items.extend(pending.map(Item::Table));
    items
}

/// The text of a line: its words joined by single spaces.
pub fn line_text(line: &Line) -> String {
    line.words
        .iter()
        .map(|w| w.text.as_str())
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// A block's paragraphs, each as its lines' text.
pub fn block_paragraphs(block: &Block) -> Vec<Vec<String>> {
    block
        .paragraphs
        .iter()
        .map(|p| {
            p.lines
                .iter()
                .map(line_text)
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
        })
        .filter(|p: &Vec<String>| !p.is_empty())
        .collect()
}

/// A checkbox state placed in the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark {
    pub selected: bool,
    /// Written before the text (the box is left of it) or after.
    pub before: bool,
}

/// Where every selection element of a page goes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Marks {
    /// Keyed by `(block, paragraph, line)`.
    pub lines: HashMap<(usize, usize, usize), Vec<Mark>>,
    /// Keyed by `(table, cell)`.
    pub cells: HashMap<(usize, usize), Vec<Mark>>,
    /// Elements that sit by no text.
    pub loose: Vec<bool>,
}

fn inside(b: &BoxN, x: f32, y: f32) -> bool {
    x >= b.x0 && x <= b.x1 && y >= b.y0 && y <= b.y1
}

/// Assigns each checkbox to the table cell it sits in, else to the nearest
/// line on the same row of text (non-table blocks), else to the page.
pub fn marks(page: &Page) -> Marks {
    let mut marks = Marks::default();
    for el in &page.selection_elements {
        let c = el.geometry.bbox.center();
        let in_cell = page.tables.iter().enumerate().find_map(|(t, table)| {
            table
                .cells
                .iter()
                .position(|cell| inside(&cell.geometry.bbox, c.x, c.y))
                .map(|i| (t, i))
        });
        if let Some(key) = in_cell {
            marks.cells.entry(key).or_default().push(Mark {
                selected: el.selected,
                before: true,
            });
            continue;
        }
        let mut best: Option<((usize, usize, usize), f32, bool)> = None;
        for (bi, block) in page.blocks.iter().enumerate() {
            if block.kind == BlockKind::Table {
                continue;
            }
            for (pi, para) in block.paragraphs.iter().enumerate() {
                for (li, line) in para.lines.iter().enumerate() {
                    let lb = &line.geometry.bbox;
                    let slack = lb.height() * 0.25;
                    if c.y < lb.y0 - slack || c.y > lb.y1 + slack || line.words.is_empty() {
                        continue;
                    }
                    let eb = &el.geometry.bbox;
                    let gap = if eb.x1 < lb.x0 {
                        lb.x0 - eb.x1
                    } else if eb.x0 > lb.x1 {
                        eb.x0 - lb.x1
                    } else {
                        0.0
                    };
                    if best.is_none_or(|(_, g, _)| gap < g) {
                        best = Some(((bi, pi, li), gap, c.x <= lb.center().x));
                    }
                }
            }
        }
        match best {
            Some((key, _, before)) => marks.lines.entry(key).or_default().push(Mark {
                selected: el.selected,
                before,
            }),
            None => marks.loose.push(el.selected),
        }
    }
    marks
}

/// Text with its checkbox marks around it.
pub fn with_marks(text: &str, marks: Option<&Vec<Mark>>, on: &str, off: &str) -> String {
    let Some(marks) = marks else {
        return text.to_owned();
    };
    let label = |m: &Mark| if m.selected { on } else { off };
    let before: Vec<&str> = marks.iter().filter(|m| m.before).map(label).collect();
    let after: Vec<&str> = marks.iter().filter(|m| !m.before).map(label).collect();
    let mut parts = before;
    if !text.is_empty() {
        parts.push(text);
    }
    parts.extend(after);
    parts.join(" ")
}

/// A list item split from a list block: its marker kind and its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListItem {
    pub ordered: bool,
    /// The printed number of an ordered item.
    pub number: Option<u32>,
    pub text: String,
}

/// Strips a leading bullet or number; returns `(ordered, number, rest)`.
pub fn list_marker(line: &str) -> Option<(bool, Option<u32>, &str)> {
    let t = line.trim_start();
    for bullet in [
        '•', '·', '◦', '▪', '‣', '–', '—', '-', '*', '+', '●', '○', '■', '□',
    ] {
        if let Some(rest) = t.strip_prefix(bullet)
            && (rest.starts_with(' ') || rest.is_empty())
        {
            return Some((false, None, rest.trim_start()));
        }
    }
    let digits = t.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 && digits <= 4 {
        let rest = &t[digits..];
        if let Some(rest) = rest.strip_prefix('.').or_else(|| rest.strip_prefix(')'))
            && (rest.starts_with(' ') || rest.is_empty())
        {
            return Some((true, t[..digits].parse().ok(), rest.trim_start()));
        }
    }
    None
}

/// Splits a list block into items: a line with a bullet or number, or the
/// first line of a paragraph, starts an item; other lines continue it.
/// `decorate(paragraph, line, text)` rewrites each line's text after its
/// marker is removed (e.g. to add checkbox marks).
pub fn list_items(block: &Block, decorate: impl Fn(usize, usize, &str) -> String) -> Vec<ListItem> {
    let mut items: Vec<ListItem> = Vec::new();
    for (pi, para) in block.paragraphs.iter().enumerate() {
        let mut first = true;
        for (li, line) in para.lines.iter().enumerate() {
            let text = line_text(line);
            if text.is_empty() {
                continue;
            }
            match list_marker(&text) {
                Some((ordered, number, rest)) => items.push(ListItem {
                    ordered,
                    number,
                    text: decorate(pi, li, rest),
                }),
                None if first || items.is_empty() => items.push(ListItem {
                    ordered: false,
                    number: None,
                    text: decorate(pi, li, &text),
                }),
                None => {
                    let last = items.last_mut().expect("an item");
                    last.text.push(' ');
                    last.text.push_str(&decorate(pi, li, &text));
                }
            }
            first = false;
        }
    }
    items
}

/// The value of an extracted field or line-item column as text: the edited
/// value when there is one, else `value`; plain JSON values as they are.
pub fn field_text(v: &serde_json::Value) -> String {
    use serde_json::Value;
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Array(items) => items
            .iter()
            .map(field_text)
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join("; "),
        Value::Object(m) => match m
            .get("edited_value")
            .filter(|v| !v.is_null())
            .or_else(|| m.get("value"))
        {
            Some(inner) => field_text(inner),
            None => serde_json::to_string(v).unwrap_or_default(),
        },
    }
}

/// Column names of a document's line items, in order of first appearance.
pub fn line_item_columns(items: &[serde_json::Map<String, serde_json::Value>]) -> Vec<String> {
    let mut cols: Vec<String> = Vec::new();
    for item in items {
        for key in item.keys() {
            if !cols.contains(key) {
                cols.push(key.clone());
            }
        }
    }
    cols
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture;

    #[test]
    fn grid_expands_spans_and_counts_header_rows() {
        let doc = fixture::document();
        let g = grid(&doc.pages[0].tables[0]);
        assert_eq!((g.rows, g.cols), (3, 3));
        assert_eq!(g.text[0], ["Item", "Qty", "Amount"]);
        assert_eq!(g.text[2], ["Subtotal", "", "11800.00"]);
        assert_eq!(g.merges, [(2, 0, 2, 1)]);
        assert_eq!(g.header_rows, 1);
        assert_eq!(g.owner[2][1], g.owner[2][0]);
    }

    #[test]
    fn page_items_follow_reading_order_and_place_tables() {
        let doc = fixture::document();
        let page = &doc.pages[0];
        let items = page_items(page, true);
        let table_block = page
            .blocks
            .iter()
            .position(|b| b.kind == BlockKind::Table)
            .unwrap();
        assert!(items.contains(&Item::Block {
            index: table_block,
            table: Some(0)
        }));
        let without = page_items(page, false);
        assert!(without.len() < items.len());
    }

    #[test]
    fn checkboxes_attach_to_their_line() {
        let doc = fixture::document();
        let m = marks(&doc.pages[0]);
        assert_eq!(m.lines.values().flatten().count(), 2);
        assert!(m.loose.is_empty());
        assert_eq!(
            with_marks(
                "Paid",
                Some(&vec![Mark {
                    selected: true,
                    before: true
                }]),
                "[x]",
                "[ ]"
            ),
            "[x] Paid"
        );
    }

    #[test]
    fn list_markers_are_recognised() {
        assert_eq!(list_marker("• Apples"), Some((false, None, "Apples")));
        assert_eq!(list_marker("2) Pears"), Some((true, Some(2), "Pears")));
        assert_eq!(list_marker("-5.00"), None);
        assert_eq!(list_marker("2026 report"), None);
        let doc = fixture::document();
        let items = list_items(&doc.pages[0].blocks[5], |_, _, t| t.to_owned());
        assert_eq!(
            items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(),
            ["Brackets", "Bolts"]
        );
    }

    #[test]
    fn field_text_prefers_the_edited_value() {
        use serde_json::json;
        assert_eq!(field_text(&json!({"value": "1", "edited_value": "2"})), "2");
        assert_eq!(
            field_text(&json!({"value": "1", "edited_value": null})),
            "1"
        );
        assert_eq!(field_text(&json!(12.5)), "12.5");
        assert_eq!(field_text(&json!(["a", {"value": "b"}])), "a; b");
        assert_eq!(field_text(&json!({"x": 1})), "{\"x\":1}");
    }
}
