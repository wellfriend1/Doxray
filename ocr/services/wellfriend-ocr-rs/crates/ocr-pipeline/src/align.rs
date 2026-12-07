//! The aligner (architecture §8.4 step 2, plan §6.8): the model decides every
//! character, the ink decides where it is. Inside each region the model's
//! lines are matched to the measured lines top to bottom, then words to word
//! boxes:
//!
//! - equal counts pair in order;
//! - otherwise dynamic programming fits each word's expected width
//!   (advance × the line's measured unit) to box widths, where a box can
//!   absorb two or three short words and adjacent boxes can merge into one
//!   long word; stray boxes and box-less words are skipped at a cost;
//! - right-to-left lines match right to left (words stay in logical order);
//! - unspaced scripts (Han, Hiragana, Katakana, Thai, Lao, Khmer, Myanmar)
//!   are split into grapheme clusters cut at ink-column gaps;
//! - symbols: each word box is cut per grapheme cluster at ink-column gaps,
//!   with an advance-width split as the fallback;
//! - when the model's and the measured line counts differ by more than one,
//!   or the region has no measured line, the region's words are spread
//!   evenly inside its box.
//!
//! Every box here is in corrected-frame pixels; assembly maps them to the
//! original image.

use ocr_core::{AlignmentQuality, PixelBox};
use ocr_vision::InkMap;
use serde::{Deserialize, Serialize};
use unicode_segmentation::UnicodeSegmentation;

use crate::normalize::MdLine;
use crate::prepare::GeoLine;
use crate::script::{self, advance, text_advance};

pub type Rect = [f64; 4];

pub fn rect(b: &PixelBox) -> Rect {
    [b.x0 as f64, b.y0 as f64, b.x1 as f64, b.y1 as f64]
}

pub fn to_px(r: &Rect) -> PixelBox {
    PixelBox {
        x0: r[0].floor().max(0.0) as u32,
        y0: r[1].floor().max(0.0) as u32,
        x1: r[2].ceil().max(0.0) as u32,
        y1: r[3].ceil().max(0.0) as u32,
    }
}

fn union(a: &Rect, b: &Rect) -> Rect {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AlignedSymbol {
    pub text: String,
    pub rect: Rect,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AlignedWord {
    pub text: String,
    pub rect: Rect,
    /// The box was measured (one word to one or more ink boxes), not estimated.
    pub exact: bool,
    /// Width-fit cost of the word's match (0 = perfect).
    pub cost: f32,
    pub symbols: Vec<AlignedSymbol>,
    /// Index of the model word (within its line) this word comes from: the
    /// same index for every dictionary word of an unspaced run.
    #[serde(default)]
    pub source: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AlignedLine {
    /// Index of the model line in the region (flattened over blocks).
    pub model_line: usize,
    /// The measured line it matched.
    pub vision: Option<usize>,
    pub rect: Rect,
    pub rtl: bool,
    pub words: Vec<AlignedWord>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AlignedRegion {
    pub lines: Vec<AlignedLine>,
    pub quality: AlignmentQuality,
    /// Measured lines no model line matched.
    pub unmatched_vision: Vec<usize>,
    /// Model lines without a measured line.
    pub unmatched_model: Vec<usize>,
}

/// What the aligner needs from the page.
pub struct AlignCtx<'a> {
    pub ink: &'a InkMap,
    pub text_height: f64,
}

fn ln_ratio(expected: f64, actual: f64) -> f64 {
    (expected.max(1.0) / actual.max(1.0)).ln().abs()
}

/// Aligns one region. `strict` applies the "more than one line apart →
/// block" rule (the final pass); the first pass keeps the line DP so
/// verification can see which lines are missing or unsupported.
pub fn align_region(
    ctx: &AlignCtx<'_>,
    lines: &[&MdLine],
    vision: &[GeoLine],
    region: &PixelBox,
    strict: bool,
) -> AlignedRegion {
    let m: Vec<usize> = (0..lines.len())
        .filter(|&i| !lines[i].words.is_empty())
        .collect();
    let v = vision.len();
    if m.is_empty() {
        return AlignedRegion {
            lines: Vec::new(),
            quality: AlignmentQuality::Exact,
            unmatched_vision: (0..v).collect(),
            unmatched_model: Vec::new(),
        };
    }
    if v == 0 || (strict && m.len().abs_diff(v) > 1) {
        return block_fallback(lines, &m, region, (0..v).collect());
    }
    // Line DP: minimize width misfit with gaps.
    let adv: Vec<f64> = m
        .iter()
        .map(|&i| {
            lines[i].words.iter().map(|w| text_advance(w)).sum::<f64>()
                + 0.28 * (lines[i].words.len() as f64 - 1.0)
        })
        .collect();
    let widths: Vec<f64> = vision.iter().map(|l| l.bbox.width() as f64).collect();
    // Average measured width per line over average advance per line.
    let unit = (widths.iter().sum::<f64>() / v as f64)
        / (adv.iter().sum::<f64>() / m.len() as f64).max(0.1);
    let unit = if unit.is_finite() && unit > 0.0 {
        unit
    } else {
        ctx.text_height * 0.55
    };
    let (n, k) = (m.len(), v);
    let gap = 1.2;
    let mut dp = vec![f64::INFINITY; (n + 1) * (k + 1)];
    let at = |i: usize, j: usize| i * (k + 1) + j;
    dp[at(0, 0)] = 0.0;
    for i in 0..=n {
        for j in 0..=k {
            let here = dp[at(i, j)];
            if !here.is_finite() {
                continue;
            }
            if i < n && j < k {
                let c = here + ln_ratio(adv[i] * unit, widths[j]);
                if c < dp[at(i + 1, j + 1)] {
                    dp[at(i + 1, j + 1)] = c;
                }
            }
            if i < n && here + gap < dp[at(i + 1, j)] {
                dp[at(i + 1, j)] = here + gap;
            }
            if j < k && here + gap < dp[at(i, j + 1)] {
                dp[at(i, j + 1)] = here + gap;
            }
        }
    }
    let (mut i, mut j) = (n, k);
    let mut pairs: Vec<(Option<usize>, Option<usize>)> = Vec::new();
    while i > 0 || j > 0 {
        let here = dp[at(i, j)];
        if i > 0
            && j > 0
            && (here - (dp[at(i - 1, j - 1)] + ln_ratio(adv[i - 1] * unit, widths[j - 1]))).abs()
                < 1e-9
        {
            pairs.push((Some(i - 1), Some(j - 1)));
            i -= 1;
            j -= 1;
        } else if i > 0 && (here - (dp[at(i - 1, j)] + gap)).abs() < 1e-9 {
            pairs.push((Some(i - 1), None));
            i -= 1;
        } else {
            pairs.push((None, Some(j - 1)));
            j -= 1;
        }
    }
    pairs.reverse();
    let mut out = AlignedRegion {
        lines: Vec::new(),
        quality: AlignmentQuality::Exact,
        unmatched_vision: Vec::new(),
        unmatched_model: Vec::new(),
    };
    let mut last_bottom = region.y0 as f64;
    let mut pending: Vec<usize> = Vec::new();
    for (pi, &(a, b)) in pairs.iter().enumerate() {
        match (a, b) {
            (Some(a), Some(b)) => {
                // Model lines waiting for a place sit between the previous and this line.
                place_between(
                    lines,
                    &m,
                    &mut pending,
                    last_bottom,
                    vision[b].bbox.y0 as f64,
                    region,
                    ctx,
                    &mut out,
                );
                let line = align_line(ctx, lines[m[a]], &vision[b]);
                last_bottom = vision[b].bbox.y1 as f64;
                out.lines.push(AlignedLine {
                    model_line: m[a],
                    vision: Some(b),
                    ..line
                });
            }
            (Some(a), None) => {
                pending.push(a);
                out.unmatched_model.push(m[a]);
            }
            (None, Some(b)) => out.unmatched_vision.push(b),
            (None, None) => {}
        }
        if pi + 1 == pairs.len() {
            place_between(
                lines,
                &m,
                &mut pending,
                last_bottom,
                region.y1 as f64,
                region,
                ctx,
                &mut out,
            );
        }
    }
    out.lines.sort_by_key(|l| l.model_line);
    let exact =
        out.unmatched_model.is_empty() && out.lines.iter().all(|l| l.words.iter().all(|w| w.exact));
    out.quality = if exact {
        AlignmentQuality::Exact
    } else {
        AlignmentQuality::Partial
    };
    out
}

/// Estimated boxes for model lines with no measured line, stacked in the
/// whitespace between `top` and `bottom`.
#[allow(clippy::too_many_arguments)]
fn place_between(
    lines: &[&MdLine],
    m: &[usize],
    pending: &mut Vec<usize>,
    top: f64,
    bottom: f64,
    region: &PixelBox,
    ctx: &AlignCtx<'_>,
    out: &mut AlignedRegion,
) {
    if pending.is_empty() {
        return;
    }
    let h = ctx.text_height.max(4.0) * 1.2;
    let span = (bottom - top).max(h * pending.len() as f64);
    let step = span / pending.len() as f64;
    for (k, &a) in pending.iter().enumerate() {
        let y0 = top + k as f64 * step + (step - h).max(0.0) / 2.0;
        let r = [region.x0 as f64, y0, region.x1 as f64, y0 + h];
        let words = spread(&lines[m[a]].words, &r, ctx.text_height * 0.55);
        out.lines.push(AlignedLine {
            model_line: m[a],
            vision: None,
            rect: r,
            rtl: line_rtl(lines[m[a]]),
            words,
        });
    }
    pending.clear();
}

fn line_rtl(line: &MdLine) -> bool {
    script::dominant_script(&line.text()).is_some_and(script::is_rtl)
}

/// Words spread by advance inside `r` (estimated boxes).
fn spread(words: &[String], r: &Rect, unit_hint: f64) -> Vec<AlignedWord> {
    let adv: Vec<f64> = words.iter().map(|w| text_advance(w)).collect();
    let total = adv.iter().sum::<f64>() + 0.28 * (words.len().max(1) - 1) as f64;
    let width = r[2] - r[0];
    let unit = (width / total.max(0.1)).min(unit_hint.max(1.0) * 1.6);
    let rtl = words
        .iter()
        .any(|w| script::dominant_script(w).is_some_and(script::is_rtl));
    let mut x = if rtl { r[2] } else { r[0] };
    words
        .iter()
        .zip(&adv)
        .enumerate()
        .map(|(i, (w, a))| {
            let wpx = a * unit;
            let wr = if rtl {
                [x - wpx, r[1], x, r[3]]
            } else {
                [x, r[1], x + wpx, r[3]]
            };
            x = if rtl {
                x - wpx - 0.28 * unit
            } else {
                x + wpx + 0.28 * unit
            };
            AlignedWord {
                text: w.clone(),
                rect: wr,
                exact: false,
                cost: 1.0,
                symbols: even_symbols(w, &wr, rtl),
                source: i,
            }
        })
        .collect()
}

/// Every model line of the region spread evenly over the region box.
fn block_fallback(
    lines: &[&MdLine],
    m: &[usize],
    region: &PixelBox,
    unmatched_vision: Vec<usize>,
) -> AlignedRegion {
    let r = rect(region);
    let h = (r[3] - r[1]) / m.len().max(1) as f64;
    let out_lines = m
        .iter()
        .enumerate()
        .map(|(k, &i)| {
            let lr = [r[0], r[1] + k as f64 * h, r[2], r[1] + (k + 1) as f64 * h];
            let words = spread(&lines[i].words, &lr, f64::INFINITY);
            AlignedLine {
                model_line: i,
                vision: None,
                rect: lr,
                rtl: line_rtl(lines[i]),
                words,
            }
        })
        .collect();
    AlignedRegion {
        lines: out_lines,
        quality: AlignmentQuality::Block,
        unmatched_vision,
        unmatched_model: Vec::new(),
    }
}

/// Ink-column runs inside `b`: `(x0, x1)` pixel ranges with ink, joined
/// across gaps narrower than `min_gap` columns.
pub fn ink_runs(ink: &InkMap, b: &PixelBox, min_gap: u32) -> Vec<(f64, f64)> {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for x in b.x0..b.x1.min(ink.width) {
        let has = ink.ink_in(PixelBox {
            x0: x,
            y0: b.y0,
            x1: x + 1,
            y1: b.y1,
        }) > 0;
        if has {
            match runs.last_mut() {
                Some(r) if x <= r.1 + min_gap => r.1 = x + 1,
                _ => runs.push((x, x + 1)),
            }
        }
    }
    runs.into_iter()
        .map(|(a, b)| (a as f64, b as f64))
        .collect()
}

/// Fits clusters to ink runs (in visual order) by width DP with merges and
/// splits; `None` when nothing fits.
fn fit_clusters(adv: &[f64], runs: &[(f64, f64)]) -> Option<Vec<(f64, f64)>> {
    let (n, k) = (adv.len(), runs.len());
    if n == 0 || k == 0 {
        return None;
    }
    if n == k {
        return Some(runs.to_vec());
    }
    let total_w: f64 = runs.last()?.1 - runs.first()?.0;
    let unit = total_w / adv.iter().sum::<f64>().max(0.1);
    let at = |i: usize, j: usize| i * (k + 1) + j;
    let mut dp = vec![f64::INFINITY; (n + 1) * (k + 1)];
    let mut from = vec![(0usize, 0usize); (n + 1) * (k + 1)];
    dp[at(0, 0)] = 0.0;
    for i in 0..n {
        for j in 0..k {
            let here = dp[at(i, j)];
            if !here.is_finite() {
                continue;
            }
            // c clusters onto r runs.
            for (c, r, pen) in [
                (1usize, 1usize, 0.0),
                (1, 2, 0.15),
                (1, 3, 0.3),
                (1, 4, 0.45),
                (2, 1, 0.3),
                (3, 1, 0.6),
            ] {
                if i + c > n || j + r > k {
                    continue;
                }
                let e: f64 = adv[i..i + c].iter().sum::<f64>() * unit;
                let w = runs[j + r - 1].1 - runs[j].0;
                let cost = here + ln_ratio(e, w) + pen;
                if cost < dp[at(i + c, j + r)] {
                    dp[at(i + c, j + r)] = cost;
                    from[at(i + c, j + r)] = (i, j);
                }
            }
        }
    }
    if !dp[at(n, k)].is_finite() || dp[at(n, k)] / n as f64 > 0.9 {
        return None;
    }
    let mut out = vec![(0.0, 0.0); n];
    let (mut i, mut j) = (n, k);
    while i > 0 {
        let (pi, pj) = from[at(i, j)];
        let (x0, x1) = (runs[pj].0, runs[j - 1].1);
        let c = i - pi;
        let a: f64 = adv[pi..i].iter().sum();
        let mut x = x0;
        for (q, slot) in out[pi..i].iter_mut().enumerate() {
            let share = if c == 1 {
                1.0
            } else {
                adv[pi + q] / a.max(0.01)
            };
            let w = (x1 - x0) * share;
            *slot = (x, x + w);
            x += w;
        }
        i = pi;
        j = pj;
    }
    Some(out)
}

/// Symbols split by advance width (the fallback).
fn even_symbols(word: &str, r: &Rect, rtl: bool) -> Vec<AlignedSymbol> {
    let g: Vec<&str> = word.graphemes(true).collect();
    let adv: Vec<f64> = g
        .iter()
        .map(|c| c.chars().map(advance).sum::<f64>().max(0.1))
        .collect();
    let total: f64 = adv.iter().sum::<f64>().max(0.1);
    let w = r[2] - r[0];
    let mut x = if rtl { r[2] } else { r[0] };
    g.iter()
        .zip(&adv)
        .map(|(c, a)| {
            let cw = w * a / total;
            let sr = if rtl {
                [x - cw, r[1], x, r[3]]
            } else {
                [x, r[1], x + cw, r[3]]
            };
            x = if rtl { x - cw } else { x + cw };
            AlignedSymbol {
                text: (*c).to_owned(),
                rect: sr,
            }
        })
        .collect()
}

/// Symbols cut at ink-column gaps inside the word box.
fn symbols(ink: &InkMap, word: &str, r: &Rect, rtl: bool) -> Vec<AlignedSymbol> {
    let g: Vec<&str> = word.graphemes(true).collect();
    let b = to_px(r);
    let runs = ink_runs(ink, &b, 0);
    let mut adv: Vec<f64> = g
        .iter()
        .map(|c| c.chars().map(advance).sum::<f64>().max(0.1))
        .collect();
    if rtl {
        adv.reverse();
    }
    match fit_clusters(&adv, &runs) {
        Some(mut xs) => {
            if rtl {
                xs.reverse();
            }
            g.iter()
                .zip(xs)
                .map(|(c, (x0, x1))| AlignedSymbol {
                    text: (*c).to_owned(),
                    rect: [x0, r[1], x1, r[3]],
                })
                .collect()
        }
        None => even_symbols(word, r, rtl),
    }
}

/// Matches one model line to one measured line.
pub fn align_line(ctx: &AlignCtx<'_>, line: &MdLine, vision: &GeoLine) -> AlignedLine {
    let text = line.text();
    let dom = script::dominant_script(&text);
    let rtl = dom.is_some_and(script::is_rtl);
    let lr = rect(&vision.bbox);
    if dom.is_some_and(script::is_unspaced) {
        return align_unspaced(ctx, line, vision, rtl);
    }
    let mut boxes: Vec<Rect> = vision.words.iter().map(rect).collect();
    boxes.sort_by(|a, b| a[0].total_cmp(&b[0]));
    if rtl {
        boxes.reverse();
    }
    let words = &line.words;
    let adv: Vec<f64> = words.iter().map(|w| text_advance(w)).collect();
    let box_w: Vec<f64> = boxes.iter().map(|b| b[2] - b[0]).collect();
    let unit = box_w.iter().sum::<f64>() / adv.iter().sum::<f64>().max(0.1);
    let unit = if unit.is_finite() && unit > 0.0 {
        unit
    } else {
        ctx.text_height * 0.55
    };
    let (n, k) = (words.len(), boxes.len());
    let mut out: Vec<AlignedWord> = Vec::with_capacity(n);
    if n == k {
        for (i, w) in words.iter().enumerate() {
            let r = boxes[i];
            out.push(AlignedWord {
                text: w.clone(),
                rect: r,
                exact: true,
                cost: ln_ratio(adv[i] * unit, box_w[i]) as f32,
                symbols: symbols(ctx.ink, w, &r, rtl),
                source: i,
            });
        }
        return AlignedLine {
            model_line: 0,
            vision: None,
            rect: lr,
            rtl,
            words: out,
        };
    }
    // Moves: (words, boxes, penalty).
    let small_box = |j: usize| box_w[j] < 0.45 * ctx.text_height;
    let moves: [(usize, usize, f64); 6] = [
        (1, 1, 0.0),
        (2, 1, 0.25),
        (3, 1, 0.5),
        (1, 2, 0.25),
        (1, 3, 0.5),
        (1, 4, 0.75),
    ];
    let at = |i: usize, j: usize| i * (k + 1) + j;
    let mut dp = vec![f64::INFINITY; (n + 1) * (k + 1)];
    let mut from = vec![(usize::MAX, usize::MAX); (n + 1) * (k + 1)];
    dp[at(0, 0)] = 0.0;
    for i in 0..=n {
        for j in 0..=k {
            let here = dp[at(i, j)];
            if !here.is_finite() {
                continue;
            }
            for &(c, r, pen) in &moves {
                if i + c > n || j + r > k {
                    continue;
                }
                let e = (adv[i..i + c].iter().sum::<f64>() + 0.28 * (c - 1) as f64) * unit;
                let w = boxes[j + r - 1][2].max(boxes[j][2]) - boxes[j][0].min(boxes[j + r - 1][0]);
                let cost = here + ln_ratio(e, w) + pen;
                if cost < dp[at(i + c, j + r)] {
                    dp[at(i + c, j + r)] = cost;
                    from[at(i + c, j + r)] = (i, j);
                }
            }
            if j < k {
                let cost = here + if small_box(j) { 0.4 } else { 1.5 };
                if cost < dp[at(i, j + 1)] {
                    dp[at(i, j + 1)] = cost;
                    from[at(i, j + 1)] = (i, j);
                }
            }
            if i < n {
                let cost = here + 2.0;
                if cost < dp[at(i + 1, j)] {
                    dp[at(i + 1, j)] = cost;
                    from[at(i + 1, j)] = (i, j);
                }
            }
        }
    }
    // Backtrack into groups.
    let mut groups: Vec<(usize, usize, usize, usize)> = Vec::new();
    let (mut i, mut j) = (n, k);
    while i > 0 || j > 0 {
        let (pi, pj) = from[at(i, j)];
        if pi == usize::MAX {
            break;
        }
        groups.push((pi, i, pj, j));
        i = pi;
        j = pj;
    }
    groups.reverse();
    let mut prev_end: Option<f64> = None;
    for (gi, &(w0, w1, b0, b1)) in groups.iter().enumerate() {
        if w1 == w0 {
            continue; // a stray box
        }
        if b1 == b0 {
            // A word with no box: estimated after the previous word.
            let next_start = groups[gi + 1..]
                .iter()
                .find(|g| g.3 > g.2)
                .map(|g| boxes[g.2][0]);
            for wi in w0..w1 {
                let wpx = adv[wi] * unit;
                let x0 = if rtl {
                    next_start
                        .map(|s| s + 0.28 * unit)
                        .unwrap_or(lr[0])
                        .max(lr[0])
                } else {
                    prev_end.map(|e| e + 0.28 * unit).unwrap_or(lr[0])
                };
                let r = [x0, lr[1], x0 + wpx, lr[3]];
                prev_end = Some(r[2]);
                out.push(AlignedWord {
                    text: words[wi].clone(),
                    rect: r,
                    exact: false,
                    cost: 2.0,
                    symbols: even_symbols(&words[wi], &r, rtl),
                    source: wi,
                });
            }
            continue;
        }
        let span = boxes[b0..b1].iter().fold(boxes[b0], |a, b| union(&a, b));
        let e = (adv[w0..w1].iter().sum::<f64>() + 0.28 * (w1 - w0 - 1) as f64) * unit;
        let cost = ln_ratio(e, span[2] - span[0]) as f32;
        if w1 - w0 == 1 {
            out.push(AlignedWord {
                text: words[w0].clone(),
                rect: span,
                exact: true,
                cost,
                symbols: symbols(ctx.ink, &words[w0], &span, rtl),
                source: w0,
            });
        } else {
            // Several words in one box: split by advance (estimated).
            let total = adv[w0..w1].iter().sum::<f64>() + 0.28 * (w1 - w0 - 1) as f64;
            let width = span[2] - span[0];
            let mut x = if rtl { span[2] } else { span[0] };
            for wi in w0..w1 {
                let wpx = width * adv[wi] / total;
                let r = if rtl {
                    [x - wpx, span[1], x, span[3]]
                } else {
                    [x, span[1], x + wpx, span[3]]
                };
                x = if rtl {
                    x - wpx - width * 0.28 / total
                } else {
                    x + wpx + width * 0.28 / total
                };
                out.push(AlignedWord {
                    text: words[wi].clone(),
                    rect: r,
                    exact: false,
                    cost: cost + 0.25,
                    symbols: symbols(ctx.ink, &words[wi], &r, rtl),
                    source: wi,
                });
            }
        }
        prev_end = Some(span[2]);
    }
    AlignedLine {
        model_line: 0,
        vision: None,
        rect: lr,
        rtl,
        words: out,
    }
}

/// Splits a run's grapheme-cluster symbols at its dictionary word breaks
/// (break offsets inside a cluster move to the cluster's end).
fn dictionary_groups(word: &str, syms: Vec<AlignedSymbol>) -> Vec<Vec<AlignedSymbol>> {
    let breaks = script::dictionary_breaks(word);
    if breaks.len() <= 2 || syms.is_empty() {
        return vec![syms];
    }
    let mut groups: Vec<Vec<AlignedSymbol>> = vec![Vec::new()];
    let mut offset = 0usize;
    let mut next = breaks.iter().copied().filter(|&b| b > 0).peekable();
    for s in syms {
        offset += s.text.len();
        groups.last_mut().expect("a group").push(s);
        let mut cut = false;
        while next.peek().is_some_and(|&b| b <= offset) {
            next.next();
            cut = true;
        }
        if cut && offset < word.len() {
            groups.push(Vec::new());
        }
    }
    groups.retain(|g| !g.is_empty());
    groups
}

/// Unspaced scripts: clusters cut at ink-column gaps along the line.
fn align_unspaced(ctx: &AlignCtx<'_>, line: &MdLine, vision: &GeoLine, rtl: bool) -> AlignedLine {
    let lr = rect(&vision.bbox);
    let mut clusters: Vec<(usize, String)> = Vec::new();
    for (wi, w) in line.words.iter().enumerate() {
        for g in w.graphemes(true) {
            clusters.push((wi, g.to_owned()));
        }
    }
    let runs = ink_runs(ctx.ink, &vision.bbox, 0);
    let mut adv: Vec<f64> = clusters
        .iter()
        .map(|(_, c)| c.chars().map(advance).sum::<f64>().max(0.1))
        .collect();
    if rtl {
        adv.reverse();
    }
    let fitted = fit_clusters(&adv, &runs);
    let exact = fitted.is_some();
    let mut xs = fitted.unwrap_or_else(|| {
        let total: f64 = adv.iter().sum::<f64>().max(0.1);
        let mut x = lr[0];
        adv.iter()
            .map(|a| {
                let w = (lr[2] - lr[0]) * a / total;
                x += w;
                (x - w, x)
            })
            .collect()
    });
    if rtl {
        xs.reverse();
    }
    let mut words: Vec<AlignedWord> = Vec::new();
    let dictionary = line.cells.is_empty();
    for (wi, w) in line.words.iter().enumerate() {
        let syms: Vec<AlignedSymbol> = clusters
            .iter()
            .zip(&xs)
            .filter(|((cw, _), _)| *cw == wi)
            .map(|((_, c), &(x0, x1))| AlignedSymbol {
                text: c.clone(),
                rect: [x0, lr[1], x1, lr[3]],
            })
            .collect();
        // Thai, Lao, Khmer and Myanmar runs: one word per dictionary word,
        // each cluster keeping its own box (not in table cells, whose
        // ranges count the model's words).
        let groups: Vec<Vec<AlignedSymbol>> = if dictionary
            && script::dominant_script(w).is_some_and(script::needs_dictionary_words)
        {
            dictionary_groups(w, syms)
        } else {
            vec![syms]
        };
        for syms in groups {
            let text: String = syms.iter().map(|s| s.text.as_str()).collect();
            let r = syms
                .iter()
                .fold(None::<Rect>, |a, s| {
                    Some(a.map_or(s.rect, |a| union(&a, &s.rect)))
                })
                .unwrap_or(lr);
            words.push(AlignedWord {
                text: if text.is_empty() { w.clone() } else { text },
                rect: r,
                exact,
                cost: if exact { 0.1 } else { 1.0 },
                symbols: syms,
                source: wi,
            });
        }
    }
    AlignedLine {
        model_line: 0,
        vision: None,
        rect: lr,
        rtl,
        words,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::px;
    use ocr_vision::Binary;

    fn ink_with(boxes: &[PixelBox], w: u32, h: u32) -> InkMap {
        let mut b = Binary::new(w, h);
        for bx in boxes {
            for y in bx.y0..bx.y1 {
                for x in bx.x0..bx.x1 {
                    // Leave a one-pixel gap every 12 columns to mimic letters.
                    if (x - bx.x0) % 12 != 11 {
                        b.set(x, y, true);
                    }
                }
            }
        }
        InkMap::new(&b)
    }

    fn ml(t: &str) -> MdLine {
        MdLine::from_text(t)
    }

    #[test]
    fn equal_counts_pair_in_order_and_merged_boxes_split_by_width() {
        let words = vec![
            px(10, 10, 70, 30),
            px(80, 10, 200, 30),
            px(210, 10, 250, 30),
        ];
        let ink = ink_with(&words, 400, 100);
        let ctx = AlignCtx {
            ink: &ink,
            text_height: 20.0,
        };
        let gl = GeoLine {
            bbox: px(10, 10, 250, 30),
            words: words.clone(),
        };
        let a = align_line(&ctx, &ml("alpha conversation me"), &gl);
        assert!(a.words.iter().all(|w| w.exact));
        assert_eq!(a.words[1].rect, rect(&words[1]));
        // "to be" printed tight enough to measure as one box.
        let gl2 = GeoLine {
            bbox: px(10, 10, 250, 30),
            words: vec![
                px(10, 10, 130, 30),
                px(140, 10, 190, 30),
                px(200, 10, 245, 30),
            ],
        };
        let b = align_line(&ctx, &ml("international to be seen"), &gl2);
        assert_eq!(b.words.len(), 4);
        assert!(b.words[0].exact && b.words[3].exact, "{:?}", b.words);
        assert!(!b.words[1].exact && !b.words[2].exact);
        assert!(
            b.words[1].rect[2] <= b.words[2].rect[0],
            "split in reading order"
        );
    }

    #[test]
    fn rtl_lines_match_right_to_left() {
        let words = vec![px(10, 10, 60, 30), px(100, 10, 200, 30)];
        let ink = ink_with(&words, 300, 50);
        let ctx = AlignCtx {
            ink: &ink,
            text_height: 20.0,
        };
        let gl = GeoLine {
            bbox: px(10, 10, 200, 30),
            words,
        };
        let a = align_line(&ctx, &ml("مرحبابالعالم سلام"), &gl);
        // The first (logical) word is the rightmost box.
        assert_eq!(a.words[0].rect[0], 100.0);
        assert!(a.rtl);
    }

    #[test]
    fn line_counts_apart_by_more_than_one_fall_back_to_block() {
        let ink = ink_with(&[], 100, 100);
        let ctx = AlignCtx {
            ink: &ink,
            text_height: 10.0,
        };
        let lines = [ml("a b"), ml("c d"), ml("e f"), ml("g h")];
        let refs: Vec<&MdLine> = lines.iter().collect();
        let vision = vec![GeoLine {
            bbox: px(0, 0, 50, 10),
            words: vec![px(0, 0, 50, 10)],
        }];
        let r = align_region(&ctx, &refs, &vision, &px(0, 0, 100, 100), true);
        assert_eq!(r.quality, AlignmentQuality::Block);
        assert_eq!(r.lines.len(), 4);
        let loose = align_region(&ctx, &refs, &vision, &px(0, 0, 100, 100), false);
        assert_eq!(loose.unmatched_model.len(), 3);
    }

    #[test]
    fn devanagari_words_fit_their_boxes_when_a_danda_stands_apart() {
        // A 200 dpi Hindi line (synthetic page 30) as measured: one box per
        // word, except that the dandas of के। and प्रमाण। stand 8 px from
        // their words, so 21 boxes for 19 words. Counted as letters, the
        // vowel signs, viramas and anusvaras made में look as wide as
        // प्रमाण and the width fit gave में the next word's box.
        let text = "पता है आवेदन प्रमाण का महीना विवरण सरकार से दिनांक भारत के। समाचार का सरकार कुल में प्रमाण। स्वीकृत";
        let words: [(u32, u32); 19] = [
            (389, 423),
            (430, 445),
            (452, 514),
            (521, 572),
            (577, 602),
            (607, 663),
            (668, 728),
            (733, 791),
            (796, 814),
            (819, 875),
            (880, 926),
            (931, 958),
            (964, 1032),
            (1037, 1062),
            (1067, 1123),
            (1130, 1163),
            (1168, 1186),
            (1191, 1249),
            (1257, 1317),
        ];
        let mut boxes: Vec<PixelBox> = Vec::new();
        for (i, &(a, b)) in words.iter().enumerate() {
            if i == 11 || i == 17 {
                boxes.push(px(a, 10, b - 12, 50));
                boxes.push(px(b - 4, 10, b, 50));
            } else {
                boxes.push(px(a, 10, b, 50));
            }
        }
        let ink = ink_with(&boxes, 1400, 60);
        let ctx = AlignCtx {
            ink: &ink,
            text_height: 24.0,
        };
        let gl = GeoLine {
            bbox: px(words[0].0, 10, words[18].1, 50),
            words: boxes.clone(),
        };
        let a = align_line(&ctx, &ml(text), &gl);
        assert_eq!(a.words.len(), 19);
        for (w, &(x0, x1)) in a.words.iter().zip(&words) {
            assert_eq!((w.rect[0], w.rect[2]), (x0 as f64, x1 as f64), "{}", w.text);
        }
    }

    #[test]
    fn thai_runs_split_into_dictionary_words_with_cluster_boxes() {
        // "ทุกสองสัปดาห์" (every two weeks): 10 grapheme clusters, 3 words.
        let text = "ทุกสองสัปดาห์";
        let n = text.graphemes(true).count();
        assert_eq!(n, 10);
        let cells: Vec<PixelBox> = (0..n as u32)
            .map(|i| px(10 + i * 22, 10, 28 + i * 22, 30))
            .collect();
        let mut b = Binary::new(300, 50);
        for c in &cells {
            for y in c.y0..c.y1 {
                for x in c.x0..c.x1 {
                    b.set(x, y, true);
                }
            }
        }
        let ink = InkMap::new(&b);
        let ctx = AlignCtx {
            ink: &ink,
            text_height: 20.0,
        };
        let gl = GeoLine {
            bbox: px(10, 10, cells[n - 1].x1, 30),
            words: vec![px(10, 10, cells[n - 1].x1, 30)],
        };
        let a = align_line(&ctx, &ml(text), &gl);
        let words: Vec<&str> = a.words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(words, ["ทุก", "สอง", "สัปดาห์"]);
        assert!(a.words.iter().all(|w| w.source == 0 && w.exact));
        // Each word's box is its clusters' boxes; each cluster keeps its own.
        let symbols: usize = a.words.iter().map(|w| w.symbols.len()).sum();
        assert_eq!(symbols, n);
        assert_eq!(a.words[1].rect[0], cells[2].x0 as f64);
        assert_eq!(a.words[1].rect[2], cells[4].x1 as f64);
        assert_eq!(a.words[2].symbols[0].rect[0], cells[5].x0 as f64);
        // Han is not dictionary-grouped here: one word per model word.
        let han = align_line(&ctx, &ml("東京都庁"), &gl);
        assert_eq!(han.words.len(), 1);
    }

    #[test]
    fn unspaced_lines_get_one_box_per_cluster_at_ink_gaps() {
        let cells = vec![
            px(10, 10, 30, 30),
            px(34, 10, 54, 30),
            px(58, 10, 78, 30),
            px(82, 10, 102, 30),
        ];
        let mut b = Binary::new(200, 50);
        for c in &cells {
            for y in c.y0..c.y1 {
                for x in c.x0..c.x1 {
                    b.set(x, y, true);
                }
            }
        }
        let ink = InkMap::new(&b);
        let ctx = AlignCtx {
            ink: &ink,
            text_height: 20.0,
        };
        let gl = GeoLine {
            bbox: px(10, 10, 102, 30),
            words: vec![px(10, 10, 102, 30)],
        };
        let a = align_line(&ctx, &ml("東京都庁"), &gl);
        assert_eq!(a.words.len(), 1);
        let s = &a.words[0].symbols;
        assert_eq!(s.len(), 4);
        assert_eq!(s[2].rect[0], 58.0);
        assert!(a.words[0].exact);
    }
}
