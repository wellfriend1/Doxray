//! Consensus (plan §6.7): several independent reads of a region are merged
//! by progressive token alignment against a pivot (the most trusted read,
//! Needleman–Wunsch) and weighted voting per aligned column (ROVER style).
//! Line breaks are tokens too, so lines survive the merge.
//!
//! - The agreement ratio of every output word becomes a confidence feature.
//! - A column with no strict majority keeps the most trusted read's token
//!   and the merge reports a disagreement (the page is flagged).

use crate::normalize::{MdBlock, MdKind, MdLine, Normalized, Zone};
use crate::options::ConsensusOptions;
use crate::read::{PageRead, ReadSource, RegionRead};
use crate::seqalign::needleman_wunsch;

const NL: &str = "\u{2028}";

/// One read of a region with its vote weight.
pub struct WeightedRead<'a> {
    pub norm: &'a Normalized,
    pub weight: f32,
}

/// The merged text with per-word agreement.
#[derive(Clone, Debug, PartialEq)]
pub struct Merged {
    pub norm: Normalized,
    /// Per line, per word.
    pub agreement: Vec<Vec<f32>>,
    pub disagreement: bool,
}

fn tokens(n: &Normalized) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    for (li, l) in n.lines().enumerate() {
        for w in &l.words {
            out.push((w.clone(), li));
        }
        out.push((NL.to_owned(), li));
    }
    out
}

/// Merges reads of one region. The pivot is the heaviest read (the first
/// on ties).
pub fn merge(reads: &[WeightedRead<'_>]) -> Merged {
    let pivot_i = reads.iter().enumerate().fold(0usize, |best, (i, r)| {
        if r.weight > reads[best].weight {
            i
        } else {
            best
        }
    });
    let pivot = &reads[pivot_i];
    let pt = tokens(pivot.norm);
    let total: f32 = reads
        .iter()
        .map(|r| r.weight)
        .sum::<f32>()
        .max(f32::EPSILON);
    // votes[p]: token -> weight (None = deletion); inserts[p]: insertions before pivot token p.
    let n = pt.len();
    let mut votes: Vec<Vec<(Option<String>, f32)>> = vec![Vec::new(); n];
    let mut inserts: Vec<Vec<(Vec<String>, f32)>> = vec![Vec::new(); n + 1];
    let add = |list: &mut Vec<(Option<String>, f32)>, tok: Option<String>, w: f32| match list
        .iter_mut()
        .find(|(t, _)| *t == tok)
    {
        Some((_, x)) => *x += w,
        None => list.push((tok, w)),
    };
    let add_ins = |list: &mut Vec<(Vec<String>, f32)>, toks: Vec<String>, w: f32| match list
        .iter_mut()
        .find(|(t, _)| *t == toks)
    {
        Some((_, x)) => *x += w,
        None => list.push((toks, w)),
    };
    let pivot_words: Vec<String> = pt.iter().map(|t| t.0.clone()).collect();
    for (ri, r) in reads.iter().enumerate() {
        if ri == pivot_i {
            for (p, t) in pt.iter().enumerate() {
                add(&mut votes[p], Some(t.0.clone()), r.weight);
            }
            continue;
        }
        let other: Vec<String> = tokens(r.norm).into_iter().map(|t| t.0).collect();
        let pairs = needleman_wunsch(&pivot_words, &other);
        let mut pending: Vec<String> = Vec::new();
        let mut next_p = 0usize;
        let mut slot_ins: Vec<Option<Vec<String>>> = vec![None; n + 1];
        for (a, b) in pairs {
            match (a, b) {
                (Some(p), Some(j)) => {
                    if !pending.is_empty() {
                        slot_ins[p] = Some(std::mem::take(&mut pending));
                    }
                    add(&mut votes[p], Some(other[j].clone()), r.weight);
                    next_p = p + 1;
                }
                (Some(p), None) => {
                    if !pending.is_empty() {
                        slot_ins[p] = Some(std::mem::take(&mut pending));
                    }
                    add(&mut votes[p], None, r.weight);
                    next_p = p + 1;
                }
                (None, Some(j)) => pending.push(other[j].clone()),
                (None, None) => {}
            }
        }
        if !pending.is_empty() {
            slot_ins[next_p.min(n)] = Some(pending);
        }
        for (slot, ins) in slot_ins.into_iter().enumerate() {
            if let Some(ins) = ins {
                add_ins(&mut inserts[slot], ins, r.weight);
            }
        }
    }
    let mut out: Vec<(String, usize, f32)> = Vec::new();
    let mut disagreement = false;
    let line_of = |p: usize| {
        pt.get(p)
            .map(|t| t.1)
            .unwrap_or_else(|| pt.last().map(|t| t.1).unwrap_or(0))
    };
    for p in 0..=n {
        // Insertions win only with a strict majority of the total weight.
        if let Some((toks, w)) = inserts[p]
            .iter()
            .fold(None::<&(Vec<String>, f32)>, |b, x| match b {
                Some(b) if b.1 >= x.1 => Some(b),
                _ => Some(x),
            })
            && *w > total / 2.0
        {
            for t in toks {
                out.push((t.clone(), line_of(p), *w / total));
            }
        }
        if p == n {
            break;
        }
        let best = votes[p]
            .iter()
            .fold(None::<&(Option<String>, f32)>, |b, x| match b {
                Some(b) if b.1 >= x.1 => Some(b),
                _ => Some(x),
            });
        let (tok, w) = match best {
            Some((t, w)) if *w > total / 2.0 => (t.clone(), *w),
            _ => {
                disagreement = true;
                let w = votes[p]
                    .iter()
                    .find(|(t, _)| t.as_deref() == Some(pt[p].0.as_str()))
                    .map(|x| x.1)
                    .unwrap_or(pivot.weight);
                (Some(pt[p].0.clone()), w)
            }
        };
        if let Some(t) = tok {
            out.push((t, pt[p].1, w / total));
        }
    }
    // Rebuild lines; a line keeps the pivot line's marks and cells when its
    // word count is unchanged.
    let pivot_lines: Vec<&MdLine> = pivot.norm.lines().collect();
    let mut lines: Vec<MdLine> = Vec::new();
    let mut agreement: Vec<Vec<f32>> = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut agree: Vec<f32> = Vec::new();
    let mut src_line = 0usize;
    let flush = |words: &mut Vec<String>,
                 agree: &mut Vec<f32>,
                 src: usize,
                 lines: &mut Vec<MdLine>,
                 agreement: &mut Vec<Vec<f32>>| {
        if words.is_empty() {
            return;
        }
        let line = match pivot_lines.get(src) {
            Some(pl) if pl.words.len() == words.len() => MdLine {
                words: std::mem::take(words),
                ..(*pl).clone()
            },
            _ => MdLine::from_text(&std::mem::take(words).join(" ")),
        };
        lines.push(line);
        agreement.push(std::mem::take(agree));
    };
    for (t, li, a) in out {
        if t == NL {
            flush(&mut words, &mut agree, src_line, &mut lines, &mut agreement);
            continue;
        }
        if words.is_empty() {
            src_line = li;
        }
        words.push(t);
        agree.push(a);
    }
    flush(&mut words, &mut agree, src_line, &mut lines, &mut agreement);
    // Keep the pivot's block structure when the line count is unchanged.
    let blocks = if lines.len() == pivot_lines.len() {
        let mut it = lines.into_iter();
        pivot
            .norm
            .blocks
            .iter()
            .map(|b| MdBlock {
                lines: it.by_ref().take(b.lines.len()).collect(),
                ..b.clone()
            })
            .collect()
    } else {
        vec![MdBlock {
            kind: MdKind::Paragraph,
            zone: Zone::Body,
            lines,
            label: None,
            box_hint: None,
            table: None,
        }]
    };
    Merged {
        norm: Normalized {
            blocks,
            ..pivot.norm.clone()
        },
        agreement,
        disagreement,
    }
}

/// Merges whole-page reads from ensemble members region by region. The
/// first read is the pivot's structure (new regions, key-value pairs,
/// languages); weights come from each member's model key.
pub fn merge_page_reads(reads: Vec<(PageRead, String)>, opts: &ConsensusOptions) -> PageRead {
    let weights: Vec<f32> = reads.iter().map(|(_, k)| opts.weight(k)).collect();
    let pivot_i = weights
        .iter()
        .enumerate()
        .fold(0usize, |b, (i, w)| if *w > weights[b] { i } else { b });
    let mut out = reads[pivot_i].0.clone();
    out.consensus = reads.len() > 1;
    for region in &mut out.regions {
        let mut members: Vec<(Normalized, f32)> = Vec::new();
        for (i, (r, _)) in reads.iter().enumerate() {
            if let Some(m) = r.regions.iter().find(|x| x.id == region.id) {
                members.push((m.norm.clone(), weights[i]));
            }
        }
        if members.len() < 2 {
            continue;
        }
        // The pivot read first, so ties keep it.
        let pivot_pos = members
            .iter()
            .position(|(n, _)| *n == region.norm)
            .unwrap_or(0);
        members.swap(0, pivot_pos);
        let wr: Vec<WeightedRead<'_>> = members
            .iter()
            .map(|(n, w)| WeightedRead {
                norm: n,
                weight: *w,
            })
            .collect();
        let merged = merge(&wr);
        apply(
            region,
            merged,
            members.len(),
            &mut out.consensus_disagreement,
        );
    }
    out
}

/// Replaces a region's text with a merge result.
pub fn apply(region: &mut RegionRead, merged: Merged, reads: usize, disagreement: &mut bool) {
    *disagreement |= merged.disagreement;
    region.norm = merged.norm;
    region.agreement = merged.agreement;
    region.reads = reads.min(255) as u8;
    region.source = ReadSource::Consensus;
    region.reread_agreement.clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::normalize::normalize;

    fn text(m: &Merged) -> String {
        m.norm.plain_text()
    }

    #[test]
    fn majority_wins_and_agreement_is_recorded() {
        let (a, b, c) = (
            normalize("Total 100.00\nPaid"),
            normalize("Total 108.00\nPaid"),
            normalize("Total 100.00\nPaid"),
        );
        let m = merge(&[
            WeightedRead {
                norm: &b,
                weight: 1.0,
            },
            WeightedRead {
                norm: &a,
                weight: 1.0,
            },
            WeightedRead {
                norm: &c,
                weight: 1.0,
            },
        ]);
        assert_eq!(text(&m), "Total 100.00\nPaid");
        assert!(!m.disagreement);
        assert!((m.agreement[0][1] - 2.0 / 3.0).abs() < 1e-6);
        assert_eq!(m.agreement[0][0], 1.0);
    }

    #[test]
    fn no_majority_keeps_the_most_trusted_read_and_reports_it() {
        let (a, b) = (normalize("Total 100.00"), normalize("Total 108.00"));
        let m = merge(&[
            WeightedRead {
                norm: &a,
                weight: 1.0,
            },
            WeightedRead {
                norm: &b,
                weight: 1.0,
            },
        ]);
        assert_eq!(text(&m), "Total 100.00");
        assert!(m.disagreement);
        // A heavier second read wins.
        let m = merge(&[
            WeightedRead {
                norm: &a,
                weight: 1.0,
            },
            WeightedRead {
                norm: &b,
                weight: 2.0,
            },
        ]);
        assert_eq!(text(&m), "Total 108.00");
    }

    #[test]
    fn insertions_and_deletions_follow_the_majority() {
        let (a, b, c) = (
            normalize("one two three"),
            normalize("one two two three"),
            normalize("one three"),
        );
        let m = merge(&[
            WeightedRead {
                norm: &a,
                weight: 1.0,
            },
            WeightedRead {
                norm: &b,
                weight: 1.0,
            },
            WeightedRead {
                norm: &c,
                weight: 1.0,
            },
        ]);
        assert_eq!(text(&m), "one two three");
        let (d, e) = (normalize("alpha gamma"), normalize("alpha beta gamma"));
        let m = merge(&[
            WeightedRead {
                norm: &d,
                weight: 1.0,
            },
            WeightedRead {
                norm: &e,
                weight: 1.0,
            },
            WeightedRead {
                norm: &e,
                weight: 1.0,
            },
        ]);
        assert_eq!(text(&m), "alpha beta gamma");
    }
}
