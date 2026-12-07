//! Word and symbol box matching, and reading order.

use ocr_core::{BoxN, Page, Word};
use serde::{Deserialize, Serialize};

use super::text::normalize;

/// One matched pair: indices into the truth and prediction lists.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pair {
    pub truth: usize,
    pub pred: usize,
    pub iou: f32,
}

/// Greedy one-to-one matching by box overlap.
///
/// Every pair with IoU above `min_iou` is a candidate. Candidates are taken
/// in order of IoU rounded to two decimals (highest first); within that, a
/// pair whose texts agree (`same_text`) goes first, then the exact IoU, then
/// the lower indices, so near-ties between neighbouring boxes are settled by
/// text and the result is deterministic.
pub fn greedy_match(
    truth: &[BoxN],
    pred: &[BoxN],
    min_iou: f32,
    same_text: impl Fn(usize, usize) -> bool,
) -> Vec<Pair> {
    let mut candidates = Vec::new();
    for (ti, tb) in truth.iter().enumerate() {
        for (pi, pb) in pred.iter().enumerate() {
            // Cheap rejection before the IoU.
            if pb.x0 >= tb.x1 || pb.x1 <= tb.x0 || pb.y0 >= tb.y1 || pb.y1 <= tb.y0 {
                continue;
            }
            let iou = tb.iou(pb);
            if iou > min_iou {
                candidates.push((
                    ((iou * 100.0).round()) as i32,
                    same_text(ti, pi),
                    iou,
                    ti,
                    pi,
                ));
            }
        }
    }
    candidates.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(b.1.cmp(&a.1))
            .then(b.2.total_cmp(&a.2))
            .then(a.3.cmp(&b.3))
            .then(a.4.cmp(&b.4))
    });
    let (mut used_t, mut used_p) = (vec![false; truth.len()], vec![false; pred.len()]);
    let mut pairs = Vec::new();
    for (_, _, iou, ti, pi) in candidates {
        if !used_t[ti] && !used_p[pi] {
            used_t[ti] = true;
            used_p[pi] = true;
            pairs.push(Pair {
                truth: ti,
                pred: pi,
                iou,
            });
        }
    }
    pairs.sort_by_key(|p| p.truth);
    pairs
}

/// Word-level counts for one page.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WordCounts {
    pub truth_words: u64,
    pub pred_words: u64,
    /// Truth words matched to a predicted word with IoU at or above the threshold.
    pub iou_hits: u64,
    /// Sum of matched IoU over truth words (unmatched words add 0).
    pub iou_sum: f64,
    /// Truth words hit by a box whose normalized text is also equal.
    pub text_correct: u64,
    /// Symbol counts over matched words where both sides carry symbols.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbols: Option<SymbolCounts>,
    pub order: OrderCounts,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SymbolCounts {
    pub truth_symbols: u64,
    pub iou_hits: u64,
    pub iou_sum: f64,
}

impl SymbolCounts {
    pub fn add(&mut self, o: &SymbolCounts) {
        self.truth_symbols += o.truth_symbols;
        self.iou_hits += o.iou_hits;
        self.iou_sum += o.iou_sum;
    }
}

/// Reading order among words matched with IoU at or above the threshold.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OrderCounts {
    /// Matched words compared.
    pub words: u64,
    /// Pairs of words (n(n-1)/2) for the Kendall tau.
    pub pairs: u64,
    /// Word pairs in the opposite order (Kendall tau distance, unnormalized).
    pub inversions: u64,
    /// Truth-consecutive words whose predicted order is reversed: the order
    /// errors someone copying the text would see.
    pub adjacent_errors: u64,
}

impl OrderCounts {
    pub fn add(&mut self, o: &OrderCounts) {
        self.words += o.words;
        self.pairs += o.pairs;
        self.inversions += o.inversions;
        self.adjacent_errors += o.adjacent_errors;
    }
}

/// Words of a page in reading order.
pub fn page_words(page: Option<&Page>) -> Vec<&Word> {
    page.map(|p| p.words().map(|(_, w)| w).collect())
        .unwrap_or_default()
}

/// Matches truth and predicted words by box (greedy max IoU, text
/// tie-breaks). Returns all pairs with any overlap.
pub fn match_words(truth: &[&Word], pred: &[&Word], case_fold: bool) -> Vec<Pair> {
    let tn: Vec<String> = truth
        .iter()
        .map(|w| normalize(&w.text, case_fold))
        .collect();
    let pn: Vec<String> = pred.iter().map(|w| normalize(&w.text, case_fold)).collect();
    let tb: Vec<BoxN> = truth.iter().map(|w| w.geometry.bbox).collect();
    let pb: Vec<BoxN> = pred.iter().map(|w| w.geometry.bbox).collect();
    greedy_match(&tb, &pb, 0.0, |t, p| tn[t] == pn[p])
}

/// Scores the words of one page.
pub fn score_words(truth: &[&Word], pred: &[&Word], case_fold: bool, threshold: f32) -> WordCounts {
    let pairs = match_words(truth, pred, case_fold);
    let mut c = WordCounts {
        truth_words: truth.len() as u64,
        pred_words: pred.len() as u64,
        ..Default::default()
    };
    let mut symbols: Option<SymbolCounts> = None;
    let mut hits = Vec::new();
    for p in &pairs {
        c.iou_sum += f64::from(p.iou);
        if p.iou >= threshold {
            c.iou_hits += 1;
            hits.push(*p);
            let (t, w) = (truth[p.truth], pred[p.pred]);
            if normalize(&t.text, case_fold) == normalize(&w.text, case_fold) {
                c.text_correct += 1;
            }
            if !t.symbols.is_empty() && !w.symbols.is_empty() {
                let tb: Vec<BoxN> = t.symbols.iter().map(|s| s.geometry.bbox).collect();
                let pb: Vec<BoxN> = w.symbols.iter().map(|s| s.geometry.bbox).collect();
                let sp = greedy_match(&tb, &pb, 0.0, |a, b| t.symbols[a].text == w.symbols[b].text);
                let s = symbols.get_or_insert_with(SymbolCounts::default);
                s.truth_symbols += tb.len() as u64;
                s.iou_hits += sp.iter().filter(|p| p.iou >= threshold).count() as u64;
                s.iou_sum += sp.iter().map(|p| f64::from(p.iou)).sum::<f64>();
            }
        }
    }
    c.symbols = symbols;
    c.order = reading_order(&hits);
    c
}

/// Reading-order counts from matched pairs (sorted by truth index).
pub fn reading_order(pairs: &[Pair]) -> OrderCounts {
    let mut sorted = pairs.to_vec();
    sorted.sort_by_key(|p| p.truth);
    let seq: Vec<usize> = sorted.iter().map(|p| p.pred).collect();
    let n = seq.len() as u64;
    OrderCounts {
        words: n,
        pairs: n * n.saturating_sub(1) / 2,
        inversions: count_inversions(&seq),
        adjacent_errors: seq.windows(2).filter(|w| w[0] > w[1]).count() as u64,
    }
}

/// Number of pairs `i < j` with `v[i] > v[j]` (merge sort, O(n log n)).
pub fn count_inversions(v: &[usize]) -> u64 {
    fn sort(v: &mut [usize], buf: &mut Vec<usize>) -> u64 {
        if v.len() < 2 {
            return 0;
        }
        let mid = v.len() / 2;
        let mut n = sort(&mut v[..mid], buf) + sort(&mut v[mid..], buf);
        buf.clear();
        let (mut i, mut j) = (0, mid);
        while i < mid && j < v.len() {
            if v[i] <= v[j] {
                buf.push(v[i]);
                i += 1;
            } else {
                buf.push(v[j]);
                n += (mid - i) as u64;
                j += 1;
            }
        }
        buf.extend_from_slice(&v[i..mid]);
        buf.extend_from_slice(&v[j..]);
        v.copy_from_slice(buf);
        n
    }
    let mut copy = v.to_vec();
    sort(&mut copy, &mut Vec::with_capacity(v.len()))
}

/// For calibration: each predicted word's raw confidence and whether it is
/// correct (matched to a truth word with IoU at or above the threshold and
/// equal normalized text). Unmatched predicted words are incorrect.
pub fn word_outcomes(
    truth: &[&Word],
    pred: &[&Word],
    case_fold: bool,
    threshold: f32,
) -> Vec<(f32, bool)> {
    let pairs = match_words(truth, pred, case_fold);
    let mut correct = vec![false; pred.len()];
    for p in pairs.iter().filter(|p| p.iou >= threshold) {
        correct[p.pred] =
            normalize(&truth[p.truth].text, case_fold) == normalize(&pred[p.pred].text, case_fold);
    }
    pred.iter()
        .zip(correct)
        .map(|(w, ok)| (w.confidence, ok))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocr_core::{Geometry, Provenance, Symbol, TextSource, TextType};

    fn word(text: &str, b: [f32; 4]) -> Word {
        Word {
            text: text.into(),
            geometry: Geometry::from_box(b.into()),
            confidence: 0.9,
            text_type: TextType::Printed,
            symbols: vec![],
            provenance: Provenance {
                source: TextSource::ModelRead,
                reads: 1,
                agreement: 1.0,
            },
        }
    }

    #[test]
    fn inversions_are_counted_like_kendall_tau() {
        assert_eq!(count_inversions(&[0, 1, 2, 3]), 0);
        assert_eq!(count_inversions(&[3, 2, 1, 0]), 6);
        assert_eq!(count_inversions(&[1, 0, 3, 2]), 2);
        assert_eq!(count_inversions(&[2, 0, 1]), 2);
    }

    #[test]
    fn word_matching_prefers_overlap_then_text() {
        let truth = [
            word("alpha", [0.1, 0.1, 0.2, 0.12]),
            word("beta", [0.21, 0.1, 0.3, 0.12]),
        ];
        // The prediction reads the two words in the opposite order.
        let pred = [
            word("beta", [0.21, 0.1, 0.3, 0.12]),
            word("alpha", [0.1, 0.1, 0.2, 0.12]),
        ];
        let (t, p): (Vec<&Word>, Vec<&Word>) = (truth.iter().collect(), pred.iter().collect());
        let c = score_words(&t, &p, false, 0.5);
        assert_eq!((c.iou_hits, c.text_correct), (2, 2));
        assert_eq!(
            (c.order.adjacent_errors, c.order.inversions, c.order.pairs),
            (1, 1, 1)
        );
        // Two predicted boxes overlap one truth box equally; the one with the
        // same text wins.
        let truth = [word("cat", [0.1, 0.1, 0.2, 0.2])];
        let pred = [
            word("cot", [0.1, 0.1, 0.2, 0.2]),
            word("cat", [0.1, 0.1, 0.2, 0.2]),
        ];
        let pairs = match_words(
            &truth.iter().collect::<Vec<_>>(),
            &pred.iter().collect::<Vec<_>>(),
            false,
        );
        assert_eq!(
            pairs,
            vec![Pair {
                truth: 0,
                pred: 1,
                iou: 1.0
            }]
        );
    }

    #[test]
    fn symbols_are_scored_inside_matched_words() {
        let mut t = word("ab", [0.1, 0.1, 0.2, 0.2]);
        let mut p = t.clone();
        let sym = |s: &str, b: [f32; 4]| Symbol {
            text: s.into(),
            geometry: Geometry::from_box(b.into()),
            confidence: 1.0,
        };
        t.symbols = vec![
            sym("a", [0.1, 0.1, 0.15, 0.2]),
            sym("b", [0.15, 0.1, 0.2, 0.2]),
        ];
        p.symbols = vec![
            sym("a", [0.1, 0.1, 0.15, 0.2]),
            sym("b", [0.19, 0.1, 0.2, 0.2]),
        ];
        let c = score_words(&[&t], &[&p], false, 0.5);
        let s = c.symbols.unwrap();
        assert_eq!((s.truth_symbols, s.iou_hits), (2, 1));
        assert!((s.iou_sum - 1.2).abs() < 1e-4, "{}", s.iou_sum);
    }

    #[test]
    fn word_outcomes_mark_spurious_and_misread_words_wrong() {
        let truth = [
            word("one", [0.1, 0.1, 0.2, 0.2]),
            word("two", [0.3, 0.1, 0.4, 0.2]),
        ];
        let pred = [
            word("one", [0.1, 0.1, 0.2, 0.2]),
            word("tw0", [0.3, 0.1, 0.4, 0.2]),
            word("x", [0.6, 0.6, 0.7, 0.7]),
        ];
        let out = word_outcomes(
            &truth.iter().collect::<Vec<_>>(),
            &pred.iter().collect::<Vec<_>>(),
            false,
            0.5,
        );
        assert_eq!(
            out.iter().map(|o| o.1).collect::<Vec<_>>(),
            vec![true, false, false]
        );
    }
}
