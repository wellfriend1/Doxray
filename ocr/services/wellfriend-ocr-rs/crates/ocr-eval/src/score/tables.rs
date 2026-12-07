//! Table scores: TEDS (tree edit distance similarity, the PubTabNet
//! definition) and cell exact match.
//!
//! A table becomes the tree of its HTML: `table` → `thead` (the leading rows
//! whose cells are all headers, when there are any) and `tbody` → `tr` →
//! `td`. Each `td` carries its `colspan`, `rowspan` and its content as
//! characters of the normalized cell text. Edit costs are PubTabNet's: insert
//! and delete cost 1; renaming costs 1 when the tags or spans differ,
//! otherwise the normalized Levenshtein distance between the two cells'
//! contents for `td` and 0 for other tags. Then
//! `TEDS = 1 - TED / max(|T_truth|, |T_pred|)`. The structure-only variant
//! ignores contents.
//!
//! The tree edit distance is Zhang and Shasha's algorithm (1989).

use ocr_core::{BoxN, Table};
use serde::{Deserialize, Serialize};

use super::text::{normalize, normalized_distance};
use super::words::greedy_match;

/// An ordered tree stored by node, children in order.
#[derive(Clone, Debug)]
pub struct Tree<L> {
    pub labels: Vec<L>,
    pub children: Vec<Vec<usize>>,
    pub root: usize,
}

impl<L> Tree<L> {
    pub fn new(root_label: L) -> Self {
        Tree {
            labels: vec![root_label],
            children: vec![vec![]],
            root: 0,
        }
    }

    /// Adds a child under `parent` and returns its index.
    pub fn push(&mut self, parent: usize, label: L) -> usize {
        self.labels.push(label);
        self.children.push(vec![]);
        let id = self.labels.len() - 1;
        self.children[parent].push(id);
        id
    }

    pub fn len(&self) -> usize {
        self.labels.len()
    }

    pub fn is_empty(&self) -> bool {
        self.labels.is_empty()
    }
}

/// A tree in postorder with each node's leftmost leaf descendant and the
/// keyroots.
struct Postorder<'a, L> {
    labels: Vec<&'a L>,
    lmd: Vec<usize>,
    keyroots: Vec<usize>,
}

fn postorder<L>(tree: &Tree<L>) -> Postorder<'_, L> {
    let (mut labels, mut lmd) = (
        Vec::with_capacity(tree.len()),
        Vec::with_capacity(tree.len()),
    );
    // Iterative postorder: (node, next child index, leftmost leaf in postorder).
    let mut stack: Vec<(usize, usize, Option<usize>)> = vec![(tree.root, 0, None)];
    while let Some((node, next, left)) = stack.pop() {
        if let Some(&child) = tree.children[node].get(next) {
            stack.push((node, next + 1, left));
            stack.push((child, 0, None));
        } else {
            let idx = labels.len();
            labels.push(&tree.labels[node]);
            let leftmost = left.unwrap_or(idx);
            lmd.push(leftmost);
            if let Some(parent) = stack.last_mut()
                && parent.2.is_none()
            {
                parent.2 = Some(leftmost);
            }
        }
    }
    let n = labels.len();
    // A keyroot is the highest node with a given leftmost leaf.
    let mut seen = vec![false; n];
    let mut keyroots = Vec::new();
    for i in (0..n).rev() {
        if !seen[lmd[i]] {
            seen[lmd[i]] = true;
            keyroots.push(i);
        }
    }
    keyroots.sort_unstable();
    Postorder {
        labels,
        lmd,
        keyroots,
    }
}

/// Zhang–Shasha tree edit distance with unit insert and delete costs and the
/// given rename cost.
pub fn tree_edit_distance<L>(a: &Tree<L>, b: &Tree<L>, rename: impl Fn(&L, &L) -> f64) -> f64 {
    let (pa, pb) = (postorder(a), postorder(b));
    let (n, m) = (pa.labels.len(), pb.labels.len());
    if n == 0 || m == 0 {
        return n.max(m) as f64;
    }
    let mut rename_cache = vec![f64::NAN; n * m];
    let mut td = vec![0.0f64; n * m];
    let mut fd = vec![0.0f64; (n + 1) * (m + 1)];
    let w = m + 1;
    for &i in &pa.keyroots {
        for &j in &pb.keyroots {
            let (li, lj) = (pa.lmd[i], pb.lmd[j]);
            let (rows, cols) = (i - li + 2, j - lj + 2);
            fd[0] = 0.0;
            for x in 1..rows {
                fd[x * w] = fd[(x - 1) * w] + 1.0;
            }
            for y in 1..cols {
                fd[y] = fd[y - 1] + 1.0;
            }
            for x in 1..rows {
                let ii = li + x - 1;
                for y in 1..cols {
                    let jj = lj + y - 1;
                    let del = fd[(x - 1) * w + y] + 1.0;
                    let ins = fd[x * w + y - 1] + 1.0;
                    if pa.lmd[ii] == li && pb.lmd[jj] == lj {
                        let cache = &mut rename_cache[ii * m + jj];
                        if cache.is_nan() {
                            *cache = rename(pa.labels[ii], pb.labels[jj]);
                        }
                        let v = del.min(ins).min(fd[(x - 1) * w + y - 1] + *cache);
                        fd[x * w + y] = v;
                        td[ii * m + jj] = v;
                    } else {
                        let (px, py) = (pa.lmd[ii] - li, pb.lmd[jj] - lj);
                        fd[x * w + y] = del.min(ins).min(fd[px * w + py] + td[ii * m + jj]);
                    }
                }
            }
        }
    }
    td[(n - 1) * m + (m - 1)]
}

/// A node of a table's HTML tree.
#[derive(Clone, Debug, PartialEq)]
pub enum HtmlNode {
    Table,
    Thead,
    Tbody,
    Tr,
    Td {
        colspan: u32,
        rowspan: u32,
        content: Vec<char>,
    },
}

/// The table's HTML tree (see the module notes).
pub fn table_tree(table: &Table, case_fold: bool) -> Tree<HtmlNode> {
    let mut tree = Tree::new(HtmlNode::Table);
    let rows = table.rows.max(
        table
            .cells
            .iter()
            .map(|c| c.row + c.row_span.max(1))
            .max()
            .unwrap_or(0),
    );
    let mut by_row: Vec<Vec<&ocr_core::Cell>> = vec![Vec::new(); rows as usize];
    for c in &table.cells {
        by_row[c.row as usize].push(c);
    }
    for r in &mut by_row {
        r.sort_by_key(|c| c.col);
    }
    let header_rows = by_row
        .iter()
        .take_while(|r| !r.is_empty() && r.iter().all(|c| c.header))
        .count();
    let thead = (header_rows > 0).then(|| tree.push(0, HtmlNode::Thead));
    let tbody = (header_rows < by_row.len()).then(|| tree.push(0, HtmlNode::Tbody));
    for (ri, cells) in by_row.iter().enumerate() {
        let parent = if ri < header_rows { thead } else { tbody }.expect("section exists");
        let tr = tree.push(parent, HtmlNode::Tr);
        for c in cells {
            let content = normalize(&c.text, case_fold).chars().collect();
            tree.push(
                tr,
                HtmlNode::Td {
                    colspan: c.col_span.max(1),
                    rowspan: c.row_span.max(1),
                    content,
                },
            );
        }
    }
    tree
}

fn rename_cost(a: &HtmlNode, b: &HtmlNode, structure_only: bool) -> f64 {
    match (a, b) {
        (
            HtmlNode::Td {
                colspan: c1,
                rowspan: r1,
                content: t1,
            },
            HtmlNode::Td {
                colspan: c2,
                rowspan: r2,
                content: t2,
            },
        ) => {
            if c1 != c2 || r1 != r2 {
                1.0
            } else if structure_only {
                0.0
            } else {
                normalized_distance(t1, t2)
            }
        }
        (x, y) if std::mem::discriminant(x) == std::mem::discriminant(y) => 0.0,
        _ => 1.0,
    }
}

/// TEDS between two tables (1 is identical).
pub fn teds(truth: &Table, pred: &Table, case_fold: bool, structure_only: bool) -> f64 {
    let (a, b) = (table_tree(truth, case_fold), table_tree(pred, case_fold));
    let ted = tree_edit_distance(&a, &b, |x, y| rename_cost(x, y, structure_only));
    let n = a.len().max(b.len()) as f64;
    if n == 0.0 {
        1.0
    } else {
        (1.0 - ted / n).max(0.0)
    }
}

/// Table counts for one page.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TableCounts {
    /// Tables in the TEDS mean: matched pairs plus unmatched tables on
    /// either side (which score 0).
    pub tables: u64,
    pub teds_sum: f64,
    pub teds_struct_sum: f64,
    pub truth_cells: u64,
    /// Truth cells with a predicted cell at the same row, column and spans
    /// with equal normalized text.
    pub correct_cells: u64,
}

impl TableCounts {
    pub fn add(&mut self, o: &TableCounts) {
        self.tables += o.tables;
        self.teds_sum += o.teds_sum;
        self.teds_struct_sum += o.teds_struct_sum;
        self.truth_cells += o.truth_cells;
        self.correct_cells += o.correct_cells;
    }
}

/// Matches tables by box overlap and scores each pair.
pub fn score_tables(truth: &[Table], pred: &[Table], case_fold: bool) -> TableCounts {
    let tb: Vec<BoxN> = truth.iter().map(|t| t.geometry.bbox).collect();
    let pb: Vec<BoxN> = pred.iter().map(|t| t.geometry.bbox).collect();
    let pairs = greedy_match(&tb, &pb, 0.0, |_, _| false);
    let mut c = TableCounts {
        tables: (truth.len() + pred.len() - pairs.len()) as u64,
        truth_cells: truth.iter().map(|t| t.cells.len() as u64).sum(),
        ..Default::default()
    };
    for p in pairs {
        let (t, w) = (&truth[p.truth], &pred[p.pred]);
        c.teds_sum += teds(t, w, case_fold, false);
        c.teds_struct_sum += teds(t, w, case_fold, true);
        c.correct_cells += t
            .cells
            .iter()
            .filter(|tc| {
                w.cells.iter().any(|pc| {
                    (pc.row, pc.col, pc.row_span.max(1), pc.col_span.max(1))
                        == (tc.row, tc.col, tc.row_span.max(1), tc.col_span.max(1))
                        && normalize(&pc.text, case_fold) == normalize(&tc.text, case_fold)
                })
            })
            .count() as u64;
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocr_core::{Cell, Geometry};

    fn tree(spec: &str) -> Tree<char> {
        // "f(d(a c(b)) e)" style: a letter, optionally followed by children in parentheses.
        let chars: Vec<char> = spec.chars().filter(|c| !c.is_whitespace()).collect();
        let mut t = Tree::new(chars[0]);
        let mut stack = vec![0usize];
        let mut last = 0usize;
        for &c in &chars[1..] {
            match c {
                '(' => stack.push(last),
                ')' => {
                    stack.pop();
                }
                _ => last = t.push(*stack.last().unwrap(), c),
            }
        }
        t
    }

    fn unit(a: &char, b: &char) -> f64 {
        if a == b { 0.0 } else { 1.0 }
    }

    #[test]
    fn tree_edit_distance_matches_the_zhang_shasha_example() {
        // The worked example from Zhang and Shasha's paper: distance 2.
        assert_eq!(
            tree_edit_distance(&tree("f(d(a c(b)) e)"), &tree("f(c(d(a b)) e)"), unit),
            2.0
        );
        assert_eq!(
            tree_edit_distance(&tree("a(b c)"), &tree("a(b c)"), unit),
            0.0
        );
        assert_eq!(
            tree_edit_distance(&tree("a(b c)"), &tree("a(b)"), unit),
            1.0
        );
        assert_eq!(tree_edit_distance(&tree("a"), &tree("b(c d)"), unit), 3.0);
        assert_eq!(
            tree_edit_distance(&tree("a(b(c(d)))"), &tree("a(d)"), unit),
            2.0
        );
    }

    fn table(cells: &[(u32, u32, u32, u32, bool, &str)]) -> Table {
        let g = Geometry::from_box(BoxN::new(0.1, 0.1, 0.9, 0.5));
        Table {
            geometry: g.clone(),
            rows: cells.iter().map(|c| c.0 + c.2).max().unwrap_or(0),
            cols: cells.iter().map(|c| c.1 + c.3).max().unwrap_or(0),
            cells: cells
                .iter()
                .map(|&(row, col, row_span, col_span, header, text)| Cell {
                    row,
                    col,
                    row_span,
                    col_span,
                    header,
                    text: text.into(),
                    word_refs: vec![],
                    geometry: g.clone(),
                    confidence: 1.0,
                })
                .collect(),
            has_ruling: true,
            confidence: 1.0,
        }
    }

    #[test]
    fn teds_is_one_for_identical_tables_and_drops_with_errors() {
        let t = table(&[
            (0, 0, 1, 1, true, "Item"),
            (0, 1, 1, 1, true, "Qty"),
            (1, 0, 1, 1, false, "Pen"),
            (1, 1, 1, 1, false, "2"),
        ]);
        assert_eq!(teds(&t, &t, false, false), 1.0);
        // One cell's text differs by one of three characters.
        let typo = table(&[
            (0, 0, 1, 1, true, "Item"),
            (0, 1, 1, 1, true, "Qty"),
            (1, 0, 1, 1, false, "Pan"),
            (1, 1, 1, 1, false, "2"),
        ]);
        // Tree: table, thead, tr, td, td, tbody, tr, td, td = 9 nodes; TED = 1/3.
        assert!((teds(&t, &typo, false, false) - (1.0 - (1.0 / 3.0) / 9.0)).abs() < 1e-9);
        assert_eq!(teds(&t, &typo, false, true), 1.0);
        // The header row is lost and a cell is missing: structure differs.
        let worse = table(&[
            (0, 0, 1, 1, false, "Item"),
            (0, 1, 1, 1, false, "Qty"),
            (1, 0, 1, 1, false, "Pen"),
        ]);
        assert!(teds(&t, &worse, false, true) < 1.0);
        // A merged cell renames at cost 1.
        let merged = table(&[
            (0, 0, 1, 2, true, "Item Qty"),
            (1, 0, 1, 1, false, "Pen"),
            (1, 1, 1, 1, false, "2"),
        ]);
        assert!(teds(&t, &merged, false, true) < 1.0);
        let c = score_tables(std::slice::from_ref(&t), std::slice::from_ref(&typo), false);
        assert_eq!((c.tables, c.truth_cells, c.correct_cells), (1, 4, 3));
        let missing = score_tables(std::slice::from_ref(&t), &[], false);
        assert_eq!(
            (missing.tables, missing.teds_sum, missing.correct_cells),
            (1, 0.0, 0)
        );
    }
}
