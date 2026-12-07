//! Tables and forms (plan §6.10).
//!
//! - **Ruled tables:** the grid comes from ocr-vision's ruling lines; a
//!   missing internal line between two slots merges them (row and column
//!   spans); aligned words go to the cell under their centre; the cells are
//!   cross-checked against the model's pipe table (shape and text).
//! - **Borderless tables:** rows and cells come from the model's table
//!   structure; columns are found by clustering the cells' word x-intervals,
//!   and a cell outside its column's cluster marks the table reshaped.
//! - **Key-value pairs:** the model pairs keys and values; both sides are
//!   grounded to word boxes by text match. Pairs not found on the page are
//!   dropped and the page is flagged.
//! - **Checkboxes:** the pixel measure and the model's `[x]` / `[ ]` mark
//!   must agree; disagreement lowers confidence (the pixels decide).

use ocr_core::{Block, BoxN, Cell, Geometry, KeyValue, SelectionElement, Table, WordRef};

use crate::align::{AlignedLine, Rect};
use crate::geom::Frame;
use crate::normalize::{MdLine, MdTable};
use crate::prepare::{CheckboxGeom, GridGeom};
use crate::read::KvRead;

fn union(a: &Rect, b: &Rect) -> Rect {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

fn cluster(mut v: Vec<f64>, tol: f64) -> Vec<f64> {
    v.sort_by(f64::total_cmp);
    let mut out: Vec<(f64, usize)> = Vec::new();
    for x in v {
        match out.last_mut() {
            Some((c, n)) if x - *c / *n as f64 <= tol => {
                *c += x;
                *n += 1;
            }
            _ => out.push((x, 1)),
        }
    }
    out.into_iter().map(|(c, n)| c / n as f64).collect()
}

/// One row of a table block: the aligned line and the model line.
pub struct Row<'a> {
    pub aligned: &'a AlignedLine,
    pub md: &'a MdLine,
}

/// A built table and whether its model structure had to be reshaped.
pub struct BuiltTable {
    pub table: Table,
    pub reshaped: bool,
}

fn word_ref(block: u32, row: usize, word: usize) -> WordRef {
    WordRef {
        block,
        paragraph: row as u32,
        line: 0,
        word: word as u32,
    }
}

/// A ruled table from its grid.
pub fn ruled(
    frame: &Frame,
    grid: &GridGeom,
    th: f64,
    block: u32,
    rows_in: &[Row<'_>],
    md: Option<&MdTable>,
    confidence: f32,
) -> BuiltTable {
    let gw = grid.bbox.width() as f64;
    let gh = grid.bbox.height() as f64;
    let ys = cluster(
        grid.h_segments
            .iter()
            .filter(|s| s.width() as f64 >= 0.5 * gw)
            .map(|s| (s.y0 + s.y1) as f64 / 2.0)
            .collect(),
        0.5 * th,
    );
    let xs = cluster(
        grid.v_segments
            .iter()
            .filter(|s| s.height() as f64 >= 0.5 * gh)
            .map(|s| (s.x0 + s.x1) as f64 / 2.0)
            .collect(),
        0.5 * th,
    );
    let (nr, nc) = (ys.len().saturating_sub(1), xs.len().saturating_sub(1));
    if nr == 0 || nc == 0 {
        return borderless(frame, block, rows_in, md, confidence);
    }
    // Internal boundaries present per slot: a rule segment must cover most of the slot edge.
    let v_cover = |x: f64, y0: f64, y1: f64| -> bool {
        let need = 0.6 * (y1 - y0);
        let got: f64 = grid
            .v_segments
            .iter()
            .filter(|s| ((s.x0 + s.x1) as f64 / 2.0 - x).abs() <= th)
            .map(|s| (s.y1 as f64).min(y1) - (s.y0 as f64).max(y0))
            .filter(|d| *d > 0.0)
            .sum();
        got >= need
    };
    let h_cover = |y: f64, x0: f64, x1: f64| -> bool {
        let need = 0.6 * (x1 - x0);
        let got: f64 = grid
            .h_segments
            .iter()
            .filter(|s| ((s.y0 + s.y1) as f64 / 2.0 - y).abs() <= th)
            .map(|s| (s.x1 as f64).min(x1) - (s.x0 as f64).max(x0))
            .filter(|d| *d > 0.0)
            .sum();
        got >= need
    };
    // Union-find over slots.
    let mut parent: Vec<usize> = (0..nr * nc).collect();
    fn root(p: &mut [usize], mut x: usize) -> usize {
        while p[x] != x {
            p[x] = p[p[x]];
            x = p[x];
        }
        x
    }
    for r in 0..nr {
        for c in 0..nc {
            if c + 1 < nc && !v_cover(xs[c + 1], ys[r], ys[r + 1]) {
                let (a, b) = (
                    root(&mut parent, r * nc + c),
                    root(&mut parent, r * nc + c + 1),
                );
                parent[b.max(a)] = b.min(a);
            }
            if r + 1 < nr && !h_cover(ys[r + 1], xs[c], xs[c + 1]) {
                let (a, b) = (
                    root(&mut parent, r * nc + c),
                    root(&mut parent, (r + 1) * nc + c),
                );
                parent[b.max(a)] = b.min(a);
            }
        }
    }
    // Cells: each root's slot rectangle (non-rectangular merges fall back to single slots).
    let roots: Vec<usize> = (0..nr * nc).map(|s| root(&mut parent, s)).collect();
    let mut cells: Vec<(usize, usize, usize, usize)> = Vec::new(); // r0, c0, r1, c1 inclusive
    let mut owner = vec![usize::MAX; nr * nc];
    for r in 0..nr {
        for c in 0..nc {
            let k = r * nc + c;
            if owner[k] != usize::MAX {
                continue;
            }
            let rt = roots[k];
            let members: Vec<usize> = (0..nr * nc)
                .filter(|&s| roots[s] == rt && owner[s] == usize::MAX)
                .collect();
            let (r0, c0) = (
                members.iter().map(|s| s / nc).min().unwrap_or(r),
                members.iter().map(|s| s % nc).min().unwrap_or(c),
            );
            let (r1, c1) = (
                members.iter().map(|s| s / nc).max().unwrap_or(r),
                members.iter().map(|s| s % nc).max().unwrap_or(c),
            );
            let rect_ok = members.len() == (r1 - r0 + 1) * (c1 - c0 + 1) && r0 == r && c0 == c;
            if rect_ok {
                for s in &members {
                    owner[*s] = cells.len();
                }
                cells.push((r0, c0, r1, c1));
            } else {
                owner[k] = cells.len();
                cells.push((r, c, r, c));
            }
        }
    }
    // Words to cells by centre.
    let mut cell_words: Vec<Vec<(usize, usize)>> = vec![Vec::new(); cells.len()];
    for (ri, row) in rows_in.iter().enumerate() {
        for (wi, w) in row.aligned.words.iter().enumerate() {
            let (cx, cy) = ((w.rect[0] + w.rect[2]) / 2.0, (w.rect[1] + w.rect[3]) / 2.0);
            let r = ys.windows(2).position(|p| cy >= p[0] && cy < p[1]);
            let c = xs.windows(2).position(|p| cx >= p[0] && cx < p[1]);
            if let (Some(r), Some(c)) = (r, c) {
                cell_words[owner[r * nc + c]].push((ri, wi));
            }
        }
    }
    let shape_matches =
        md.is_some_and(|t| t.rows.len() == nr && t.cols == nc && cells.len() == nr * nc);
    let header_rows = md.map(|t| t.header_rows).unwrap_or(0);
    let mut mismatched = 0usize;
    let out_cells: Vec<Cell> = cells
        .iter()
        .enumerate()
        .map(|(i, &(r0, c0, r1, c1))| {
            let words: Vec<&str> = cell_words[i]
                .iter()
                .map(|&(ri, wi)| rows_in[ri].aligned.words[wi].text.as_str())
                .collect();
            let text = words.join(" ");
            if shape_matches && let Some(t) = md {
                let model = t.rows[r0][c0]
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if model != text {
                    mismatched += 1;
                }
            }
            Cell {
                row: r0 as u32,
                col: c0 as u32,
                row_span: (r1 - r0 + 1) as u32,
                col_span: (c1 - c0 + 1) as u32,
                header: r0 < header_rows,
                text,
                word_refs: cell_words[i]
                    .iter()
                    .map(|&(ri, wi)| word_ref(block, ri, wi))
                    .collect(),
                geometry: frame.geometry_f([xs[c0], ys[r0], xs[c1 + 1], ys[r1 + 1]]),
                confidence: confidence * if shape_matches { 1.0 } else { 0.9 },
            }
        })
        .collect();
    let agreement = if shape_matches {
        1.0 - mismatched as f32 / out_cells.len().max(1) as f32
    } else {
        0.8
    };
    BuiltTable {
        table: Table {
            geometry: frame.geometry_f([xs[0], ys[0], xs[nc], ys[nr]]),
            rows: nr as u32,
            cols: nc as u32,
            cells: out_cells,
            has_ruling: true,
            confidence: (confidence * agreement).clamp(0.0, 1.0),
        },
        reshaped: md.is_some() && !shape_matches,
    }
}

/// A table without ruling: rows and cells from the model, columns from the
/// cells' word x-intervals.
pub fn borderless(
    frame: &Frame,
    block: u32,
    rows_in: &[Row<'_>],
    md: Option<&MdTable>,
    confidence: f32,
) -> BuiltTable {
    let cols = md
        .map(|t| t.cols)
        .unwrap_or(1)
        .max(rows_in.iter().map(|r| r.md.cells.len()).max().unwrap_or(1))
        .max(1);
    // Cell rectangles per row from the words in each model cell.
    let mut slots: Vec<Vec<Option<Rect>>> = Vec::new();
    for row in rows_in {
        let mut v = vec![None; cols];
        let ranges: Vec<(usize, usize)> = if row.md.cells.is_empty() {
            vec![(0, row.md.words.len())]
        } else {
            row.md.cells.clone()
        };
        for (c, &(a, b)) in ranges.iter().enumerate().take(cols) {
            v[c] = row
                .aligned
                .words
                .get(a..b.min(row.aligned.words.len()))
                .and_then(|ws| ws.iter().map(|w| w.rect).reduce(|x, y| union(&x, &y)));
        }
        slots.push(v);
    }
    // Column clusters: x-interval union per column; a cell outside its own
    // column's span while inside another's is a misplaced cell.
    let col_span: Vec<Option<(f64, f64)>> = (0..cols)
        .map(|c| {
            slots
                .iter()
                .filter_map(|r| r[c])
                .map(|r| (r[0], r[2]))
                .reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))
        })
        .collect();
    let mut reshaped = false;
    for w in col_span.windows(2) {
        if let (Some(a), Some(b)) = (w[0], w[1])
            && a.1 > b.0 + 1.0
        {
            reshaped = true;
        }
    }
    let row_rects: Vec<Rect> = rows_in.iter().map(|r| r.aligned.rect).collect();
    let n = rows_in.len();
    let row_band = |i: usize| -> (f64, f64) {
        let top = if i == 0 {
            row_rects[0][1]
        } else {
            (row_rects[i - 1][3] + row_rects[i][1]) / 2.0
        };
        let bottom = if i + 1 == n {
            row_rects[i][3]
        } else {
            (row_rects[i][3] + row_rects[i + 1][1]) / 2.0
        };
        (top, bottom)
    };
    let x_left = col_span
        .iter()
        .flatten()
        .map(|s| s.0)
        .fold(f64::MAX, f64::min);
    let x_right = col_span
        .iter()
        .flatten()
        .map(|s| s.1)
        .fold(f64::MIN, f64::max);
    let col_x = |c: usize| -> (f64, f64) {
        let left = if c == 0 {
            x_left
        } else {
            col_span[..c]
                .iter()
                .rev()
                .flatten()
                .next()
                .map(|p| p.1)
                .unwrap_or(x_left)
                .max(col_span[c].map(|s| s.0).unwrap_or(x_left) - 1.0)
        };
        let start = col_span[c].map(|s| s.0).unwrap_or(left);
        let end = col_span[c].map(|s| s.1).unwrap_or(start);
        let right = if c + 1 == cols {
            x_right
        } else {
            col_span[c + 1..]
                .iter()
                .flatten()
                .next()
                .map(|p| (end + p.0) / 2.0)
                .unwrap_or(x_right)
        };
        let left = if c == 0 { x_left } else { (left + start) / 2.0 };
        (left.min(start), right.max(end))
    };
    let header_rows = md.map(|t| t.header_rows).unwrap_or(0);
    let mut cells = Vec::new();
    for (ri, row) in rows_in.iter().enumerate() {
        let ranges: Vec<(usize, usize)> = if row.md.cells.is_empty() {
            vec![(0, row.md.words.len())]
        } else {
            row.md.cells.clone()
        };
        let (y0, y1) = row_band(ri);
        for c in 0..cols {
            let (a, b) = ranges.get(c).copied().unwrap_or((0, 0));
            let words: Vec<usize> = (a..b.min(row.aligned.words.len())).collect();
            let (x0, x1) = col_x(c);
            cells.push(Cell {
                row: ri as u32,
                col: c as u32,
                row_span: 1,
                col_span: 1,
                header: ri < header_rows,
                text: words
                    .iter()
                    .map(|&w| row.aligned.words[w].text.as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
                word_refs: words.iter().map(|&w| word_ref(block, ri, w)).collect(),
                geometry: frame.geometry_f([x0, y0, x1, y1]),
                confidence: confidence * if reshaped { 0.85 } else { 1.0 },
            });
        }
    }
    let bounds = if n > 0 && x_left < x_right {
        [x_left, row_band(0).0, x_right, row_band(n - 1).1]
    } else {
        row_rects
            .iter()
            .copied()
            .reduce(|a, b| union(&a, &b))
            .unwrap_or([0.0; 4])
    };
    BuiltTable {
        table: Table {
            geometry: frame.geometry_f(bounds),
            rows: n as u32,
            cols: cols as u32,
            cells,
            has_ruling: false,
            confidence: confidence * if reshaped { 0.85 } else { 1.0 },
        },
        reshaped,
    }
}

fn norm_token(t: &str) -> String {
    t.trim_matches(|c: char| c.is_ascii_punctuation() && c != '%' && c != '$')
        .to_lowercase()
}

/// Finds `tokens` as a run of consecutive page words, exact first, then
/// ignoring case and edge punctuation; prefers runs inside `prefer`, then
/// runs starting at or after `after`.
fn find_run(
    words: &[(WordRef, String, BoxN, f32)],
    tokens: &[String],
    prefer: &[u32],
    after: Option<usize>,
) -> Option<usize> {
    if tokens.is_empty() || tokens.len() > words.len() {
        return None;
    }
    let mut candidates: Vec<(usize, u8)> = Vec::new();
    for strict in [true, false] {
        for s in 0..=words.len() - tokens.len() {
            let ok = tokens.iter().enumerate().all(|(k, t)| {
                let w = &words[s + k].1;
                if strict {
                    w == t
                } else {
                    norm_token(w) == norm_token(t) && !norm_token(t).is_empty()
                }
            });
            if ok {
                let score = prefer.contains(&words[s].0.block) as u8 * 2
                    + after.is_some_and(|a| s >= a) as u8;
                candidates.push((s, score));
            }
        }
        if !candidates.is_empty() {
            break;
        }
    }
    candidates
        .iter()
        .max_by_key(|(s, score)| (*score, std::cmp::Reverse(*s)))
        .map(|c| c.0)
}

fn geometry_of(
    words: &[(WordRef, String, BoxN, f32)],
    range: std::ops::Range<usize>,
) -> Option<Geometry> {
    words[range]
        .iter()
        .map(|w| w.2)
        .reduce(|a, b| a.union(&b))
        .map(Geometry::from_box)
}

/// Grounds the model's key-value pairs to word boxes. Returns the pairs and
/// whether any pair was dropped.
pub fn key_values(
    blocks: &[Block],
    kvs: &[KvRead],
    region_blocks: &[(String, Vec<u32>)],
) -> (Vec<KeyValue>, bool) {
    let mut words: Vec<(WordRef, String, BoxN, f32)> = Vec::new();
    for (bi, b) in blocks.iter().enumerate() {
        for (pi, p) in b.paragraphs.iter().enumerate() {
            for (li, l) in p.lines.iter().enumerate() {
                for (wi, w) in l.words.iter().enumerate() {
                    let r = WordRef {
                        block: bi as u32,
                        paragraph: pi as u32,
                        line: li as u32,
                        word: wi as u32,
                    };
                    words.push((r, w.text.clone(), w.geometry.bbox, w.confidence));
                }
            }
        }
    }
    let mut out = Vec::new();
    let mut dropped = false;
    for kv in kvs {
        let prefer: Vec<u32> = region_blocks
            .iter()
            .find(|(id, _)| *id == kv.region)
            .map(|(_, b)| b.clone())
            .unwrap_or_default();
        let key: Vec<String> = kv.key.split_whitespace().map(str::to_owned).collect();
        let value: Vec<String> = kv.value.split_whitespace().map(str::to_owned).collect();
        let Some(ks) = find_run(&words, &key, &prefer, None) else {
            dropped = true;
            continue;
        };
        let ke = ks + key.len();
        let vs = if value.is_empty() {
            Some(ke)
        } else {
            find_run(&words, &value, &prefer, Some(ke))
        };
        let Some(vs) = vs else {
            dropped = true;
            continue;
        };
        let ve = vs + value.len();
        let conf: f32 = words[ks..ke]
            .iter()
            .chain(&words[vs..ve])
            .map(|w| w.3)
            .sum::<f32>()
            / (ke - ks + ve - vs).max(1) as f32;
        out.push(KeyValue {
            key: key.join(" "),
            value: value.join(" "),
            key_refs: words[ks..ke].iter().map(|w| w.0).collect(),
            value_refs: words[vs..ve].iter().map(|w| w.0).collect(),
            key_geometry: geometry_of(&words, ks..ke),
            value_geometry: geometry_of(&words, vs..ve),
            confidence: (conf * 10_000.0).round() / 10_000.0,
        });
    }
    (out, dropped)
}

/// Checkboxes: pixels decide the state; the model's marks on the same line
/// confirm it or lower confidence.
pub fn selection_elements(
    frame: &Frame,
    boxes: &[CheckboxGeom],
    marked: &[(&AlignedLine, &MdLine)],
    th: f64,
) -> Vec<SelectionElement> {
    let mut used = vec![false; boxes.len()];
    let mut agreement: Vec<Option<bool>> = vec![None; boxes.len()];
    for (line, md) in marked {
        if md.marks.is_empty() {
            continue;
        }
        let band = (line.rect[1] - 0.5 * th, line.rect[3] + 0.5 * th);
        let mut cands: Vec<usize> = (0..boxes.len())
            .filter(|&i| !used[i])
            .filter(|&i| {
                let cy = (boxes[i].bbox.y0 + boxes[i].bbox.y1) as f64 / 2.0;
                cy >= band.0 && cy <= band.1
            })
            .collect();
        cands.sort_by_key(|&i| boxes[i].bbox.x0);
        if line.rtl {
            cands.reverse();
        }
        for (k, m) in md.marks.iter().enumerate() {
            // The box nearest before the word the mark precedes; in order when counts match.
            let pick = if cands.len() == md.marks.len() {
                Some(cands[k])
            } else {
                let x = line
                    .words
                    .iter()
                    .find(|w| w.source == m.before)
                    .or_else(|| line.words.get(m.before))
                    .map(|w| if line.rtl { w.rect[2] } else { w.rect[0] });
                cands
                    .iter()
                    .copied()
                    .filter(|&i| !used[i])
                    .min_by(|&a, &b| {
                        let d = |i: usize| x.map_or(0.0, |x| ((boxes[i].bbox.x1 as f64) - x).abs());
                        d(a).total_cmp(&d(b))
                    })
            };
            if let Some(i) = pick {
                used[i] = true;
                agreement[i] = Some(boxes[i].selected == m.checked);
            }
        }
    }
    boxes
        .iter()
        .zip(&agreement)
        .map(|(b, a)| {
            let factor = match a {
                Some(true) => 1.0,
                Some(false) => 0.5,
                None => 0.8,
            };
            SelectionElement {
                geometry: frame.geometry(&b.bbox),
                selected: b.selected,
                confidence: ((b.confidence * factor) * 10_000.0).round() / 10_000.0,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::align::AlignedWord;
    use crate::geom::px;
    use crate::normalize::{CheckMark, normalize};

    fn word(t: &str, r: Rect) -> AlignedWord {
        AlignedWord {
            text: t.into(),
            rect: r,
            exact: true,
            cost: 0.0,
            symbols: vec![],
            source: 0,
        }
    }

    #[test]
    fn ruled_grid_with_a_missing_rule_makes_a_column_span() {
        // 2 rows x 3 cols; the rule between cols 0 and 1 is missing in row 1.
        let grid = GridGeom {
            bbox: px(0, 0, 300, 100),
            h_segments: vec![px(0, 0, 300, 2), px(0, 49, 300, 51), px(0, 98, 300, 100)],
            v_segments: vec![
                px(0, 0, 2, 100),
                px(99, 0, 101, 50),
                px(199, 0, 201, 100),
                px(298, 0, 300, 100),
            ],
        };
        let l0 = AlignedLine {
            model_line: 0,
            vision: Some(0),
            rect: [10.0, 10.0, 290.0, 40.0],
            rtl: false,
            words: vec![
                word("A", [10.0, 10.0, 30.0, 40.0]),
                word("B", [110.0, 10.0, 130.0, 40.0]),
                word("C", [210.0, 10.0, 230.0, 40.0]),
            ],
        };
        let l1 = AlignedLine {
            model_line: 1,
            vision: Some(1),
            rect: [10.0, 60.0, 290.0, 90.0],
            rtl: false,
            words: vec![
                word("Subtotal", [10.0, 60.0, 90.0, 90.0]),
                word("9", [210.0, 60.0, 230.0, 90.0]),
            ],
        };
        let md = normalize("| A | B | C |\n|---|---|---|\n| Subtotal | | 9 |");
        let lines: Vec<&MdLine> = md.lines().collect();
        let rows = vec![
            Row {
                aligned: &l0,
                md: lines[0],
            },
            Row {
                aligned: &l1,
                md: lines[1],
            },
        ];
        let t = ruled(
            &Frame::identity(300, 100),
            &grid,
            10.0,
            3,
            &rows,
            md.blocks[0].table.as_ref(),
            0.9,
        );
        assert_eq!((t.table.rows, t.table.cols), (2, 3));
        let sub = t.table.cells.iter().find(|c| c.text == "Subtotal").unwrap();
        assert_eq!((sub.row, sub.col, sub.col_span), (1, 0, 2));
        assert_eq!(t.table.cells.len(), 5);
        assert!(t.table.cells[0].header);
        assert_eq!(
            sub.word_refs,
            vec![WordRef {
                block: 3,
                paragraph: 1,
                line: 0,
                word: 0
            }]
        );
    }

    #[test]
    fn checkbox_marks_must_agree_with_pixels() {
        let boxes = vec![
            CheckboxGeom {
                bbox: px(10, 10, 30, 30),
                selected: true,
                confidence: 0.9,
            },
            CheckboxGeom {
                bbox: px(100, 10, 120, 30),
                selected: false,
                confidence: 0.9,
            },
        ];
        let line = AlignedLine {
            model_line: 0,
            vision: Some(0),
            rect: [35.0, 10.0, 200.0, 30.0],
            rtl: false,
            words: vec![
                word("Yes", [35.0, 10.0, 80.0, 30.0]),
                word("No", [125.0, 10.0, 160.0, 30.0]),
            ],
        };
        let mut md = MdLine::from_text("Yes No");
        md.marks = vec![
            CheckMark {
                before: 0,
                checked: true,
            },
            CheckMark {
                before: 1,
                checked: true,
            },
        ];
        let els = selection_elements(&Frame::identity(300, 100), &boxes, &[(&line, &md)], 20.0);
        assert!(els[0].selected && !els[1].selected, "pixels decide");
        assert_eq!(els[0].confidence, 0.9);
        assert_eq!(els[1].confidence, 0.45, "disagreement lowers confidence");
    }
}
