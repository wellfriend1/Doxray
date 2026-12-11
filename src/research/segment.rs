//! Serial Viterbi and exact, tie-stable max-plus packet transfers.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::RunError;
use crate::store::{Result, read_json, write_json_new};

const MAX_STATES: usize = 24;
pub(crate) const MAX_CUE_PAGES: usize = crate::checkpoints::MAX_PDF_PAGES;
const MAX_GRAPH_PAGES: usize = 8192;
// Preserve the dense-graph budget when extending the two-state PDF path.
const MAX_GRAPH_CELLS: usize = 1023 * MAX_STATES * MAX_STATES;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PageCues {
    pub document_key: Option<String>,
    pub page_number: Option<u32>,
    pub static_labels: Vec<String>,
    pub readable: bool,
}

/// A fixed, uncalibrated native baseline. It preserves every physical slot and
/// never authorizes a split. Missing or blank pages supply no identity cue.
pub fn cue_packet(pages: &[PageCues]) -> Result<Packet> {
    cue_packet_with_boundary_cues(pages, &[])
}

pub(crate) fn cue_packet_with_boundary_cues(
    pages: &[PageCues],
    boundary_cues: &[bool],
) -> Result<Packet> {
    if pages.is_empty()
        || pages.len() > MAX_CUE_PAGES
        || pages.iter().any(|page| page.static_labels.len() > 96)
        || (!boundary_cues.is_empty() && boundary_cues.len() != pages.len() - 1)
    {
        return Err(RunError::Invalid("invalid packet cue inventory".into()));
    }
    let transitions = pages
        .windows(2)
        .enumerate()
        .map(|(index, pair)| {
            let (left, right) = (&pair[0], &pair[1]);
            let mut cut = -4;
            let mut follow = 0;
            if left.readable && right.readable {
                let mut continued = false;
                if let Some((previous, next)) =
                    left.document_key.as_ref().zip(right.document_key.as_ref())
                {
                    if previous == next {
                        follow += 14;
                        continued = true;
                    } else {
                        cut += 20;
                    }
                }
                if let Some((previous, next)) = left.page_number.zip(right.page_number) {
                    if previous.checked_add(1) == Some(next) {
                        follow += 5;
                        continued = true;
                    } else if next == 1 {
                        cut += 6;
                    }
                }
                let previous: std::collections::BTreeSet<_> = left.static_labels.iter().collect();
                let next: std::collections::BTreeSet<_> = right.static_labels.iter().collect();
                let union = previous.union(&next).count();
                if union > 0 {
                    follow += (4 * previous.intersection(&next).count() / union) as i64;
                }
                if !continued && boundary_cues.get(index) == Some(&true) {
                    cut += 10;
                }
            }
            vec![Some(cut), Some(follow), Some(cut), Some(follow)]
        })
        .collect();
    Ok(Packet {
        initial: vec![Some(0), None],
        terminal: vec![Some(0), Some(0)],
        transitions,
        start_states: vec![true, false],
    })
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Column {
    pub label: String,
    pub unit: String,
    pub center: u16,
}

/// Adjacent table fragments must be in an accepted continuation and have
/// monotone, semantically compatible columns, before a row can be reviewed
/// as a possible stitch. A candidate is not a de-duplication instruction.
pub fn table_continuation(
    previous: &[Column],
    next: &[Column],
    continuation: bool,
    row_break_supported: bool,
    tolerance: u16,
) -> Result<Option<u16>> {
    if previous.len() > 128
        || next.len() > 128
        || tolerance == 0
        || tolerance > 2000
        || previous
            .iter()
            .chain(next)
            .any(|column| column.center > 10_000)
    {
        return Err(RunError::Invalid(
            "invalid table continuation geometry".into(),
        ));
    }
    if !continuation
        || !row_break_supported
        || previous.is_empty()
        || previous.len() != next.len()
        || [previous, next]
            .into_iter()
            .any(|columns| columns.windows(2).any(|p| p[0].center >= p[1].center))
    {
        return Ok(None);
    }
    let mut distances = Vec::with_capacity(previous.len());
    for (a, b) in previous.iter().zip(next) {
        let residual = a.center.abs_diff(b.center);
        if a.label.trim().is_empty()
            || a.unit.trim() != b.unit.trim()
            || !a.label.trim().eq_ignore_ascii_case(b.label.trim())
            || residual > tolerance
        {
            return Ok(None);
        }
        distances.push(residual);
    }
    distances.sort_unstable();
    Ok(Some(distances[distances.len() / 2]))
}

#[derive(Deserialize, Serialize)]
pub struct Packet {
    pub initial: Vec<Option<i64>>,
    /// Each transition is a row-major K-by-K matrix. None is unreachable.
    pub transitions: Vec<Vec<Option<i64>>>,
    pub terminal: Vec<Option<i64>>,
    pub start_states: Vec<bool>,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct Partition {
    #[serde(serialize_with = "serialize_score")]
    pub score: i128,
    pub states: Vec<usize>,
    pub start_pages: Vec<usize>,
}

fn serialize_score<S: serde::Serializer>(
    score: &i128,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.collect_str(score)
}

#[derive(Clone, Copy, Deserialize, Serialize)]
struct Cell {
    score: i128,
    rank: usize,
    previous: usize,
}

#[derive(Deserialize, Serialize)]
struct Table {
    left: usize,
    right: usize,
    cells: Vec<Option<Cell>>,
}

enum Trace {
    Leaf {
        left: usize,
        right: usize,
        stored: Option<std::path::PathBuf>,
    },
    Branch {
        left: Box<Trace>,
        right: Box<Trace>,
        table: Table,
    },
}

impl Packet {
    fn validate(&self) -> Result<usize> {
        let k = self.initial.len();
        if k == 0
            || k > MAX_STATES
            || self.transitions.len() >= MAX_GRAPH_PAGES
            || self.transitions.len() > MAX_GRAPH_CELLS / (k * k)
            || self.terminal.len() != k
            || self.start_states.len() != k
            || self.transitions.iter().any(|matrix| matrix.len() != k * k)
            || self
                .initial
                .iter()
                .zip(&self.start_states)
                .any(|(score, start)| score.is_some() && !start)
        {
            return Err(RunError::Invalid(
                "invalid bounded packet state graph".into(),
            ));
        }
        Ok(k)
    }

    pub fn serial(&self) -> Result<Option<Partition>> {
        let k = self.validate()?;
        let initial = self
            .initial
            .iter()
            .enumerate()
            .map(|(i, score)| {
                score.map(|score| Cell {
                    score: i128::from(score),
                    rank: i,
                    previous: i,
                })
            })
            .collect();
        let (final_states, history) = traverse(initial, &self.transitions, k, true);
        let end = final_states
            .iter()
            .enumerate()
            .filter_map(|(i, cell)| {
                let cell = (*cell)?;
                Some((cell.score + i128::from(self.terminal[i]?), cell.rank, i))
            })
            .max_by_key(|&(score, rank, _)| (score, std::cmp::Reverse(rank)));
        Ok(end.map(|(score, _, end)| self.partition(score, walk(&history, end))))
    }

    /// Chunk endpoint transfers can be spooled to a private scratch directory.
    /// Traceback recomputes only the chosen entry row in each pinned leaf.
    pub fn chunked(&self, chunk: usize, scratch: Option<&Path>) -> Result<Option<Partition>> {
        let k = self.validate()?;
        if chunk == 0 || chunk > MAX_GRAPH_PAGES {
            return Err(RunError::Invalid("invalid transition chunk size".into()));
        }
        if self.transitions.is_empty() {
            return self.serial();
        }
        let temporary = scratch.map(|root| tempfile::tempdir_in(root)).transpose()?;
        let mut layer = Vec::new();
        for (index, transitions) in self.transitions.chunks(chunk).enumerate() {
            let left = index * chunk;
            let right = left + transitions.len();
            let mut cells = Vec::with_capacity(k * k);
            for entry in 0..k {
                cells.extend(traverse(seed(k, entry), transitions, k, false).0);
            }
            let table = Table { left, right, cells };
            let stored = temporary
                .as_ref()
                .map(|dir| dir.path().join(format!("{left:04}.json")));
            if let Some(path) = &stored {
                write_json_new(path, &table)?;
            }
            layer.push((
                table,
                Trace::Leaf {
                    left,
                    right,
                    stored,
                },
            ));
        }
        while layer.len() > 1 {
            let mut previous = layer.into_iter();
            let mut next = Vec::new();
            while let Some((left, l_trace)) = previous.next() {
                if let Some((right, r_trace)) = previous.next() {
                    let table = compose(&left, &right, k);
                    let trace = Trace::Branch {
                        left: Box::new(l_trace),
                        right: Box::new(r_trace),
                        table: Table {
                            left: table.left,
                            right: table.right,
                            cells: table.cells.clone(),
                        },
                    };
                    next.push((table, trace));
                } else {
                    next.push((left, l_trace));
                }
            }
            layer = next;
        }
        let Some((table, trace)) = layer.pop() else {
            return Ok(None);
        };
        let best = table
            .cells
            .iter()
            .enumerate()
            .filter_map(|(i, cell)| {
                let (u, v) = (i / k, i % k);
                let cell = (*cell)?;
                let score =
                    i128::from(self.initial[u]?) + cell.score + i128::from(self.terminal[v]?);
                Some((score, u, cell.rank, v))
            })
            .max_by_key(|&(score, u, rank, _)| (score, std::cmp::Reverse((u, rank))));
        let Some((score, u, _, v)) = best else {
            return Ok(None);
        };
        let mut states = vec![u];
        trace.emit(self, k, u, v, &mut states)?;
        Ok(Some(self.partition(score, states)))
    }

    fn partition(&self, score: i128, states: Vec<usize>) -> Partition {
        let start_pages = states
            .iter()
            .enumerate()
            .filter_map(|(i, &state)| self.start_states[state].then_some(i + 1))
            .collect();
        Partition {
            score,
            states,
            start_pages,
        }
    }
}

fn seed(k: usize, entry: usize) -> Vec<Option<Cell>> {
    let mut row = vec![None; k];
    row[entry] = Some(Cell {
        score: 0,
        rank: 0,
        previous: entry,
    });
    row
}

fn traverse(
    mut old: Vec<Option<Cell>>,
    transitions: &[Vec<Option<i64>>],
    k: usize,
    trace: bool,
) -> (Vec<Option<Cell>>, Vec<Vec<Option<Cell>>>) {
    let mut history = Vec::new();
    for matrix in transitions {
        let mut row = vec![None; k];
        let mut ranks = vec![(0, 0); k];
        for v in 0..k {
            let best = (0..k)
                .filter_map(|u| {
                    let prefix = old[u]?;
                    Some((
                        prefix.score + i128::from(matrix[u * k + v]?),
                        prefix.rank,
                        u,
                    ))
                })
                .max_by_key(|&(score, rank, _)| (score, std::cmp::Reverse(rank)));
            if let Some((score, prefix, previous)) = best {
                row[v] = Some(Cell {
                    score,
                    rank: 0,
                    previous,
                });
                ranks[v] = (prefix, v);
            }
        }
        assign_ranks(&mut row, &ranks);
        if trace {
            history.push(row.clone());
        }
        old = row;
    }
    (old, history)
}

fn assign_ranks(row: &mut [Option<Cell>], keys: &[(usize, usize)]) {
    let mut order: Vec<_> = (0..row.len()).filter(|&i| row[i].is_some()).collect();
    order.sort_unstable_by_key(|&i| keys[i]);
    for (rank, index) in order.into_iter().enumerate() {
        if let Some(cell) = &mut row[index] {
            cell.rank = rank;
        }
    }
}

fn compose(left: &Table, right: &Table, k: usize) -> Table {
    let mut cells = vec![None; k * k];
    for u in 0..k {
        let row = &mut cells[u * k..(u + 1) * k];
        let mut ranks = vec![(0, 0); k];
        for v in 0..k {
            let best = (0..k)
                .filter_map(|seam| {
                    let a = left.cells[u * k + seam]?;
                    let b = right.cells[seam * k + v]?;
                    Some((a.score + b.score, a.rank, b.rank, seam))
                })
                .max_by_key(|&(score, prefix, suffix, _)| {
                    (score, std::cmp::Reverse((prefix, suffix)))
                });
            if let Some((score, prefix, suffix, previous)) = best {
                row[v] = Some(Cell {
                    score,
                    rank: 0,
                    previous,
                });
                ranks[v] = (prefix, suffix);
            }
        }
        assign_ranks(row, &ranks);
    }
    Table {
        left: left.left,
        right: right.right,
        cells,
    }
}

fn walk(history: &[Vec<Option<Cell>>], mut state: usize) -> Vec<usize> {
    let mut path = vec![state];
    for row in history.iter().rev() {
        state = row[state]
            .expect("traceback begins on a reachable state")
            .previous;
        path.push(state);
    }
    path.reverse();
    path
}

impl Trace {
    fn emit(
        &self,
        packet: &Packet,
        k: usize,
        u: usize,
        v: usize,
        out: &mut Vec<usize>,
    ) -> Result<()> {
        match self {
            Self::Leaf {
                left,
                right,
                stored,
            } => {
                let (row, history) =
                    traverse(seed(k, u), &packet.transitions[*left..*right], k, true);
                let selected = row[v].ok_or_else(invalid_trace)?;
                if let Some(path) = stored {
                    let table: Table = read_json(path)?;
                    if (table.left, table.right) != (*left, *right)
                        || table
                            .cells
                            .get(u * k + v)
                            .and_then(|cell| *cell)
                            .is_none_or(|cell| {
                                cell.score != selected.score || cell.rank != selected.rank
                            })
                    {
                        return Err(invalid_trace());
                    }
                }
                out.extend(walk(&history, v).into_iter().skip(1));
            }
            Self::Branch { left, right, table } => {
                let seam = table.cells[u * k + v].ok_or_else(invalid_trace)?.previous;
                left.emit(packet, k, u, seam, out)?;
                right.emit(packet, k, seam, v, out)?;
            }
        }
        Ok(())
    }
}

fn invalid_trace() -> RunError {
    RunError::Invalid("packet traceback could not resolve a pinned transition".into())
}
