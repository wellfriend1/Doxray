//! QF-9606: the text lines of a photographed page, found from its own pixels,
//! and the read text laid on them.
//!
//! A camera photo of a printed page (low light, a dark table around the
//! paper, an 11 degree tilt, a book spread whose two pages lean different
//! ways) defeats the measured layout: one region covers the whole photo, its
//! lines merge across the fold, the model's and the measured line counts
//! differ and the aligner spreads every line evenly over the region (word
//! boxes 2-50 times taller than the printed lines). This module measures the
//! lines again, deterministically, on the image the page was read from (the
//! canonical frame, so nothing is mapped back):
//!
//! 1. ink: thin strokes darker than the paper around them, on paper only
//!    (large dark areas are not paper), long straight runs (page edges, the
//!    fold) dropped;
//! 2. columns: a cut between 30 % and 70 % of a landscape image is kept when
//!    the two sides deskewed separately give clearly sharper line profiles
//!    than the whole (a book spread);
//! 3. per column: the skew that makes the row profile sharpest (within 20
//!    degrees), rows of ink become line bands, each band split at wide gaps;
//!    a band much taller than a line (a curled page) is measured again with
//!    its own skew;
//! 4. each line is a quad (top-left, top-right, bottom-right, bottom-left).
//!
//! [`reflow`] matches the page's read lines, in reading order, to the
//! measured lines (column by column, top to bottom) with the aligner's width
//! dynamic programming and lays each matched line's words along its quad.
//! It changes a page only when that is clearly better: the measured lines
//! are much thinner than the current word boxes and most read lines match.

use ocr_core::{BoxN, Direction, Geometry, Page, PointN, Polygon};
use ocr_vision::Gray;

use crate::script::text_advance;

/// The longest side the lines are measured at (larger pages are averaged down).
pub const MAX_SIDE: u32 = 1600;
/// The skew searched, either way, in degrees.
pub const MAX_SKEW: f64 = 20.0;
/// Points kept for the skew search.
const SKEW_POINTS: usize = 60_000;

/// One measured line: its quad in pixels of the measured image (top-left,
/// top-right, bottom-right, bottom-left) and its column.
#[derive(Clone, Debug, PartialEq)]
pub struct PhotoLine {
    pub column: usize,
    pub quad: [(f64, f64); 4],
    pub height: f64,
}

/// Every measured line of a page, in reading order.
#[derive(Clone, Debug, PartialEq)]
pub struct PhotoLines {
    pub width: u32,
    pub height: u32,
    pub columns: Vec<(u32, u32)>,
    pub skews: Vec<f64>,
    pub lines: Vec<PhotoLine>,
}

impl PhotoLines {
    pub fn median_height(&self) -> f64 {
        median(self.lines.iter().map(|l| l.height).collect())
    }
}

fn median(mut v: Vec<f64>) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[v.len() / 2]
}

fn percentile(mut v: Vec<f64>, p: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    let i = ((v.len() - 1) as f64 * p).round() as usize;
    v[i.min(v.len() - 1)]
}

/// The image averaged down so its longest side is at most [`MAX_SIDE`].
fn shrink(gray: &Gray) -> (Vec<f64>, usize, usize) {
    let (w, h) = (gray.width as usize, gray.height as usize);
    let f = w.max(h).div_ceil(MAX_SIDE as usize).max(1);
    let (sw, sh) = (w / f, h / f);
    let mut out = vec![0.0; sw * sh];
    for y in 0..sh {
        for x in 0..sw {
            let mut sum = 0u32;
            for dy in 0..f {
                let row = (y * f + dy) * w;
                for dx in 0..f {
                    sum += u32::from(gray.data[row + x * f + dx]);
                }
            }
            out[y * sw + x] = f64::from(sum) / (f * f) as f64;
        }
    }
    (out, sw, sh)
}

/// The mean over a `(2r+1)²` window clipped to the image.
fn box_mean(a: &[f64], w: usize, h: usize, r: usize) -> Vec<f64> {
    let mut ii = vec![0.0f64; (w + 1) * (h + 1)];
    for y in 0..h {
        let mut row = 0.0;
        for x in 0..w {
            row += a[y * w + x];
            ii[(y + 1) * (w + 1) + x + 1] = ii[y * (w + 1) + x + 1] + row;
        }
    }
    let mut out = vec![0.0; w * h];
    for y in 0..h {
        let (y0, y1) = (y.saturating_sub(r), (y + r + 1).min(h));
        for x in 0..w {
            let (x0, x1) = (x.saturating_sub(r), (x + r + 1).min(w));
            let s = ii[y1 * (w + 1) + x1] - ii[y0 * (w + 1) + x1] - ii[y1 * (w + 1) + x0]
                + ii[y0 * (w + 1) + x0];
            out[y * w + x] = s / ((y1 - y0) * (x1 - x0)) as f64;
        }
    }
    out
}

/// Ink: thin strokes darker than the paper around them, on paper only, with
/// long straight runs (page edges, the fold, paper borders) dropped.
pub fn ink_map(a: &[f64], w: usize, h: usize) -> Vec<bool> {
    let r = (w.min(h) / 48).max(5);
    let local = box_mean(a, w, h, r);
    let coarse = box_mean(a, w, h, 4 * r);
    let step = (a.len() / 50_000).max(1);
    let paper_level = percentile(coarse.iter().step_by(step).copied().collect(), 0.9);
    let diffs: Vec<f64> = (0..a.len())
        .step_by(step)
        .map(|i| local[i] - a[i])
        .collect();
    let mid = median(diffs.clone());
    let noise = median(diffs.iter().map(|d| (d - mid).abs()).collect()) * 1.4826 + 1e-6;
    let margin = (4.0 * noise).max(10.0);
    let mut ink: Vec<bool> = (0..a.len())
        .map(|i| coarse[i] > 0.55 * paper_level && local[i] - a[i] > margin)
        .collect();
    let text_px = (w.min(h) / 40).max(8);
    drop_long_runs(&mut ink, w, h, 3 * text_px, 12 * text_px);
    ink
}

/// Clears ink runs longer than `vertical` down a column or `horizontal` along a row.
fn drop_long_runs(ink: &mut [bool], w: usize, h: usize, vertical: usize, horizontal: usize) {
    let mut drop = vec![false; ink.len()];
    for x in 0..w {
        let mut y = 0;
        while y < h {
            if !ink[y * w + x] {
                y += 1;
                continue;
            }
            let start = y;
            while y < h && ink[y * w + x] {
                y += 1;
            }
            if y - start > vertical {
                for yy in start..y {
                    drop[yy * w + x] = true;
                }
            }
        }
    }
    for y in 0..h {
        let mut x = 0;
        while x < w {
            if !ink[y * w + x] {
                x += 1;
                continue;
            }
            let start = x;
            while x < w && ink[y * w + x] {
                x += 1;
            }
            if x - start > horizontal {
                for xx in start..x {
                    drop[y * w + xx] = true;
                }
            }
        }
    }
    for (i, d) in drop.into_iter().enumerate() {
        if d {
            ink[i] = false;
        }
    }
}

/// `(x, y)` turned by `deg` degrees about `(cx, cy)`.
fn turn(x: f64, y: f64, deg: f64, cx: f64, cy: f64) -> (f64, f64) {
    let (s, c) = deg.to_radians().sin_cos();
    (
        c * (x - cx) - s * (y - cy) + cx,
        s * (x - cx) + c * (y - cy) + cy,
    )
}

/// How peaked the row profile of `ys` is: the histogram's variance over its squared mean.
fn sharpness(ys: impl Iterator<Item = f64>, h: f64, bins: usize) -> f64 {
    let mut hist = vec![0.0f64; bins];
    for y in ys {
        if y >= 0.0 && y < h {
            hist[((y / h) * bins as f64) as usize % bins] += 1.0;
        }
    }
    let mean = hist.iter().sum::<f64>() / bins as f64;
    if mean <= 0.0 {
        return 0.0;
    }
    let var = hist.iter().map(|v| (v - mean) * (v - mean)).sum::<f64>() / bins as f64;
    var / (mean * mean).max(1.0)
}

/// The skew (degrees, within `max_deg`) whose deskew makes the row profile
/// sharpest, and that sharpness.
pub fn estimate_skew(points: &[(f64, f64)], w: f64, h: f64, max_deg: f64) -> (f64, f64) {
    let step = (points.len() / SKEW_POINTS).max(1);
    let pts: Vec<(f64, f64)> = points.iter().step_by(step).copied().collect();
    let (cx, cy) = (w / 2.0, h / 2.0);
    let bins = ((h / 2.0) as usize).max(64);
    let score = |deg: f64| {
        sharpness(
            pts.iter().map(|&(x, y)| turn(x, y, -deg, cx, cy).1),
            h,
            bins,
        )
    };
    let mut best = (0.0, score(0.0));
    for (stepd, span) in [(1.0, max_deg), (0.1, 1.0)] {
        let centre = best.0;
        let n = (span / stepd).round() as i64;
        for k in -n..=n {
            let deg = centre + k as f64 * stepd;
            let s = score(deg);
            if s > best.1 {
                best = (deg, s);
            }
        }
    }
    best
}

/// Runs of `true` at least `min_len` long, as `[start, end)`.
fn runs(mask: &[bool], min_len: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, &v) in mask.iter().chain(std::iter::once(&false)).enumerate() {
        match (v, start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                if i - s >= min_len {
                    out.push((s, i));
                }
                start = None;
            }
            _ => {}
        }
    }
    out
}

/// `true` wherever a `true` lies within `win / 2` places.
fn widen(mask: &[bool], win: usize) -> Vec<bool> {
    let half = win / 2;
    let mut out = vec![false; mask.len()];
    let mut last: Option<usize> = None;
    for (i, &v) in mask.iter().enumerate() {
        if v {
            last = Some(i);
        }
        if last.is_some_and(|l| i - l <= half) {
            out[i] = true;
        }
    }
    let mut next: Option<usize> = None;
    for i in (0..mask.len()).rev() {
        if mask[i] {
            next = Some(i);
        }
        if next.is_some_and(|n| n - i <= half) {
            out[i] = true;
        }
    }
    out
}

struct Finder {
    w: f64,
    h: f64,
    text_px: f64,
}

impl Finder {
    /// The lines of `points` deskewed by `skew`; a band much taller than a
    /// text line is measured again on its own, with its own skew.
    fn bands(
        &self,
        points: &[(f64, f64)],
        skew: f64,
        depth: u8,
        out: &mut Vec<(f64, [(f64, f64); 4])>,
    ) {
        if points.is_empty() {
            return;
        }
        let (cx, cy) = (self.w / 2.0, self.h / 2.0);
        let (wi, hi) = (self.w as usize, self.h as usize);
        let turned: Vec<(f64, f64)> = points
            .iter()
            .map(|&(x, y)| turn(x, y, -skew, cx, cy))
            .collect();
        let mut rows = vec![0.0f64; hi];
        for &(x, y) in &turned {
            if x >= 0.0 && y >= 0.0 && (x as usize) < wi && (y as usize) < hi {
                rows[y as usize] += 1.0;
            }
        }
        let smooth: Vec<f64> = (0..hi)
            .map(|i| (rows[i.saturating_sub(1)] + rows[i] + rows[(i + 1).min(hi - 1)]) / 3.0)
            .collect();
        let p90 = percentile(smooth.iter().copied().filter(|v| *v > 0.0).collect(), 0.9);
        let threshold = (0.08 * p90).max(2.0);
        let on: Vec<bool> = smooth.iter().map(|v| *v > threshold).collect();
        for (a, b) in runs(&on, 4) {
            let band_h = (b - a) as f64;
            let mut cols = vec![0.0f64; wi];
            let mut members: Vec<usize> = Vec::new();
            for (i, &(x, y)) in turned.iter().enumerate() {
                if y >= a as f64 && y < b as f64 && x >= 0.0 && (x as usize) < wi {
                    cols[x as usize] += 1.0;
                    members.push(i);
                }
            }
            let gap = (2.5 * band_h.min(2.0 * self.text_px)).max(3.0) as usize;
            let present: Vec<bool> = cols.iter().map(|c| *c > 0.0).collect();
            for (s0, s1) in runs(&widen(&present, gap), 2) {
                let mass: f64 = cols[s0..s1].iter().sum();
                if mass < band_h * 2.0 {
                    continue;
                }
                if depth < 2 && band_h > 2.2 * self.text_px {
                    let own: Vec<(f64, f64)> = members
                        .iter()
                        .filter(|&&i| turned[i].0 >= s0 as f64 && turned[i].0 < s1 as f64)
                        .map(|&i| points[i])
                        .collect();
                    let skew2 = estimate_skew(&own, self.w, self.h, 25.0).0;
                    let mut again = Vec::new();
                    self.bands(&own, skew2, depth + 1, &mut again);
                    if again.len() > 1 {
                        out.extend(again);
                        continue;
                    }
                }
                let corners = [
                    (s0 as f64, a as f64),
                    (s1 as f64, a as f64),
                    (s1 as f64, b as f64),
                    (s0 as f64, b as f64),
                ];
                out.push((band_h, corners.map(|(x, y)| turn(x, y, skew, cx, cy))));
            }
        }
    }
}

/// Measures the lines of a page image (see the module documentation).
pub fn find(gray: &Gray) -> PhotoLines {
    let (a, w, h) = shrink(gray);
    if w < 16 || h < 16 {
        return PhotoLines {
            width: w as u32,
            height: h as u32,
            columns: vec![],
            skews: vec![],
            lines: vec![],
        };
    }
    let ink = ink_map(&a, w, h);
    let points: Vec<(f64, f64)> = ink
        .iter()
        .enumerate()
        .filter(|(_, v)| **v)
        .map(|(i, _)| ((i % w) as f64 + 0.5, (i / w) as f64 + 0.5))
        .collect();
    let (wf, hf) = (w as f64, h as f64);
    let mut columns = vec![(0u32, w as u32)];
    if wf > 0.9 * hf && !points.is_empty() {
        let whole = estimate_skew(&points, wf, hf, MAX_SKEW).1;
        let mut best = (whole, None);
        let step = (w / 40).max(1);
        let mut c = (0.3 * wf) as usize;
        while c <= (0.7 * wf) as usize {
            let (left, right): (Vec<(f64, f64)>, Vec<(f64, f64)>) =
                points.iter().copied().partition(|p| p.0 < c as f64);
            let n = points.len() as f64;
            if left.len() as f64 >= 0.15 * n && right.len() as f64 >= 0.15 * n {
                let score = (estimate_skew(&left, wf, hf, MAX_SKEW).1 * left.len() as f64
                    + estimate_skew(&right, wf, hf, MAX_SKEW).1 * right.len() as f64)
                    / n;
                if score > best.0 {
                    best = (score, Some(c));
                }
            }
            c += step;
        }
        if let (score, Some(c)) = best
            && score > 1.5 * whole
        {
            // The cut moves to the emptiest column near it (the fold), so line ends stay on their page.
            let mut prof = vec![0.0f64; w];
            for p in &points {
                prof[(p.0 as usize).min(w - 1)] += 1.0;
            }
            let k = (w / 80).max(3);
            let window = |x: usize| -> f64 {
                prof[x.saturating_sub(k / 2)..(x + k / 2 + 1).min(w)]
                    .iter()
                    .sum()
            };
            let (lo, hi) = (c.saturating_sub(w / 10), (c + w / 10).min(w - 1));
            let c = (lo..=hi)
                .min_by(|&a, &b| window(a).total_cmp(&window(b)))
                .unwrap_or(c);
            columns = vec![(0, c as u32), (c as u32, w as u32)];
        }
    }
    let finder = Finder {
        w: wf,
        h: hf,
        text_px: (w.min(h) / 40).max(8) as f64,
    };
    let mut skews = Vec::new();
    let mut lines = Vec::new();
    for (column, &(c0, c1)) in columns.iter().enumerate() {
        let own: Vec<(f64, f64)> = points
            .iter()
            .copied()
            .filter(|p| p.0 >= c0 as f64 && p.0 < c1 as f64)
            .collect();
        let skew = estimate_skew(&own, wf, hf, MAX_SKEW).0;
        skews.push(skew);
        let mut found = Vec::new();
        finder.bands(&own, skew, 0, &mut found);
        lines.extend(found.into_iter().map(|(height, quad)| PhotoLine {
            column,
            quad,
            height,
        }));
    }
    // Slivers far thinner than a text line are paper edges and photo borders, not lines.
    let typical = median(lines.iter().map(|l: &PhotoLine| l.height).collect());
    lines.retain(|l| l.height >= 0.45 * typical);
    PhotoLines {
        width: w as u32,
        height: h as u32,
        columns,
        skews,
        lines,
    }
}

/// QF-9607: where a book spread's fold is on `gray`, in its own pixels, when
/// the image is a spread (landscape, two columns that lean differently).
pub fn fold_cut(gray: &Gray) -> Option<u32> {
    if f64::from(gray.width) <= 0.9 * f64::from(gray.height) {
        return None;
    }
    let found = find(gray);
    match found.columns.as_slice() {
        [_, (cut, _)] if found.width > 0 => {
            Some((u64::from(*cut) * u64::from(gray.width) / u64::from(found.width)) as u32)
        }
        _ => None,
    }
}

fn ln_ratio(expected: f64, actual: f64) -> f64 {
    (expected.max(1.0) / actual.max(1.0)).ln().abs()
}

fn dist(a: (f64, f64), b: (f64, f64)) -> f64 {
    ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
}

fn lerp(a: (f64, f64), b: (f64, f64), t: f64) -> (f64, f64) {
    (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t)
}

/// Pairs `adv` (read lines' advances) with `len` (measured lines' lengths) in
/// order, minimising width misfit with a cost for every skipped line (the
/// aligner's line dynamic programming). Returns `(read, measured)` pairs.
pub fn match_lines(adv: &[f64], len: &[f64]) -> Vec<(usize, usize)> {
    let (n, k) = (adv.len(), len.len());
    if n == 0 || k == 0 {
        return Vec::new();
    }
    let unit = len.iter().sum::<f64>() / adv.iter().sum::<f64>().max(0.1);
    let gap = 1.2;
    let at = |i: usize, j: usize| i * (k + 1) + j;
    let mut dp = vec![f64::INFINITY; (n + 1) * (k + 1)];
    let mut from = vec![0u8; (n + 1) * (k + 1)];
    dp[at(0, 0)] = 0.0;
    for i in 0..=n {
        for j in 0..=k {
            let here = dp[at(i, j)];
            if !here.is_finite() {
                continue;
            }
            if i < n && j < k {
                let c = here + ln_ratio(adv[i] * unit, len[j]);
                if c < dp[at(i + 1, j + 1)] {
                    dp[at(i + 1, j + 1)] = c;
                    from[at(i + 1, j + 1)] = 1;
                }
            }
            if i < n && here + gap < dp[at(i + 1, j)] {
                dp[at(i + 1, j)] = here + gap;
                from[at(i + 1, j)] = 2;
            }
            if j < k && here + gap < dp[at(i, j + 1)] {
                dp[at(i, j + 1)] = here + gap;
                from[at(i, j + 1)] = 3;
            }
        }
    }
    let (mut i, mut j) = (n, k);
    let mut pairs = Vec::new();
    while i > 0 || j > 0 {
        match from[at(i, j)] {
            1 => {
                pairs.push((i - 1, j - 1));
                i -= 1;
                j -= 1;
            }
            2 => i -= 1,
            _ => j -= 1,
        }
    }
    pairs.reverse();
    pairs
}

/// The longest run of measured lines one read line may cover.
pub const MAX_SPAN: usize = 4;

/// [`match_lines`] where one read line may also cover up to [`MAX_SPAN`]
/// consecutive measured lines (QF-9607: a model row that joins several
/// printed lines, such as a table row of prose, a question with its
/// options): `(read line, first measured line, how many)`.
pub fn match_spans(adv: &[f64], len: &[f64]) -> Vec<(usize, usize, usize)> {
    let (n, k) = (adv.len(), len.len());
    if n == 0 || k == 0 {
        return Vec::new();
    }
    let unit = len.iter().sum::<f64>() / adv.iter().sum::<f64>().max(0.1);
    let gap = 1.2;
    let at = |i: usize, j: usize| i * (k + 1) + j;
    let mut dp = vec![f64::INFINITY; (n + 1) * (k + 1)];
    // 0: start, 1..=MAX_SPAN: a match covering that many lines, 100: skip read, 101: skip measured.
    let mut from = vec![0usize; (n + 1) * (k + 1)];
    dp[at(0, 0)] = 0.0;
    for i in 0..=n {
        for j in 0..=k {
            let here = dp[at(i, j)];
            if !here.is_finite() {
                continue;
            }
            if i < n {
                let mut covered = 0.0;
                for span in 1..=MAX_SPAN.min(k - j.min(k)) {
                    covered += len[j + span - 1];
                    let c = here + ln_ratio(adv[i] * unit, covered) + 0.35 * (span - 1) as f64;
                    if c < dp[at(i + 1, j + span)] {
                        dp[at(i + 1, j + span)] = c;
                        from[at(i + 1, j + span)] = span;
                    }
                }
                if here + gap < dp[at(i + 1, j)] {
                    dp[at(i + 1, j)] = here + gap;
                    from[at(i + 1, j)] = 100;
                }
            }
            if j < k && here + gap < dp[at(i, j + 1)] {
                dp[at(i, j + 1)] = here + gap;
                from[at(i, j + 1)] = 101;
            }
        }
    }
    let (mut i, mut j) = (n, k);
    let mut out = Vec::new();
    while i > 0 || j > 0 {
        match from[at(i, j)] {
            100 => i -= 1,
            101 => j -= 1,
            span if span >= 1 && span <= MAX_SPAN && i > 0 && j >= span => {
                out.push((i - 1, j - span, span));
                i -= 1;
                j -= span;
            }
            _ => break,
        }
    }
    out.reverse();
    out
}

fn geometry_of(points: [(f64, f64); 4], w: f64, h: f64) -> Geometry {
    let n: Vec<PointN> = points
        .iter()
        .map(|&(x, y)| PointN {
            x: (x / w).clamp(0.0, 1.0) as f32,
            y: (y / h).clamp(0.0, 1.0) as f32,
        })
        .collect();
    let (mut x0, mut y0, mut x1, mut y1) = (1.0f32, 1.0f32, 0.0f32, 0.0f32);
    for p in &n {
        x0 = x0.min(p.x);
        y0 = y0.min(p.y);
        x1 = x1.max(p.x);
        y1 = y1.max(p.y);
    }
    Geometry {
        bbox: BoxN::new(x0, y0, x1.max(x0), y1.max(y0)),
        polygon: Polygon::from(n),
    }
}

/// The page's word boxes' median height, in pixels of the measured image.
fn median_word_height(page: &Page, h: f64) -> f64 {
    median(
        page.words()
            .map(|(_, w)| f64::from(w.geometry.bbox.height()) * h)
            .collect(),
    )
}

/// Lays the page's read lines on the measured lines (see the module
/// documentation). Returns how many read lines were placed; 0 when the page
/// is left as it was (the measured lines are not clearly thinner than the
/// current word boxes, or fewer than 60 % of the read lines match).
pub fn reflow(page: &mut Page, found: &PhotoLines) -> usize {
    let (w, h) = (f64::from(found.width), f64::from(found.height));
    if found.lines.is_empty() || w <= 0.0 || h <= 0.0 {
        return 0;
    }
    let measured = found.median_height();
    if measured <= 0.0 || median_word_height(page, h) <= 1.8 * measured {
        return 0;
    }
    // Read lines in reading order.
    let mut refs: Vec<(usize, usize, usize)> = Vec::new();
    let mut adv: Vec<f64> = Vec::new();
    for (bi, block) in page.blocks.iter().enumerate() {
        for (pi, para) in block.paragraphs.iter().enumerate() {
            for (li, line) in para.lines.iter().enumerate() {
                if line.words.is_empty() {
                    continue;
                }
                refs.push((bi, pi, li));
                adv.push(
                    line.words
                        .iter()
                        .map(|w| text_advance(&w.text))
                        .sum::<f64>()
                        + 0.28 * (line.words.len() as f64 - 1.0),
                );
            }
        }
    }
    let len: Vec<f64> = found
        .lines
        .iter()
        .map(|l| dist(l.quad[3], l.quad[2]))
        .collect();
    let spans = match_spans(&adv, &len);
    if (spans.len() as f64) < 0.6 * refs.len() as f64 {
        return 0;
    }
    for &(r, first, count) in &spans {
        let (bi, pi, li) = refs[r];
        let quads: Vec<[(f64, f64); 4]> = found.lines[first..first + count]
            .iter()
            .map(|l| l.quad)
            .collect();
        let lengths: Vec<f64> = len[first..first + count].to_vec();
        let chain: f64 = lengths.iter().sum::<f64>().max(1e-6);
        let line = &mut page.blocks[bi].paragraphs[pi].lines[li];
        let rtl = line.direction == Direction::Rtl;
        let advances: Vec<f64> = line
            .words
            .iter()
            .map(|w| text_advance(&w.text).max(0.3))
            .collect();
        let total = advances.iter().sum::<f64>() + 0.28 * (advances.len() as f64 - 1.0);
        let mut at = 0.0;
        for (word, a) in line.words.iter_mut().zip(&advances) {
            // The word's place along the chain of covered lines; it sits on the line holding its middle.
            let (s0, s1) = (at / total * chain, (at + a) / total * chain);
            at += a + 0.28;
            let middle = (s0 + s1) / 2.0;
            let mut q = 0;
            let mut before = 0.0;
            while q + 1 < quads.len() && before + lengths[q] <= middle {
                before += lengths[q];
                q += 1;
            }
            let lq = lengths[q].max(1e-6);
            let (mut t0, mut t1) = (
                ((s0 - before) / lq).clamp(0.0, 1.0),
                ((s1 - before) / lq).clamp(0.0, 1.0),
            );
            if rtl {
                (t0, t1) = (1.0 - t1, 1.0 - t0);
            }
            let [tl, tr, br, bl] = quads[q];
            word.geometry = geometry_of(
                [
                    lerp(tl, tr, t0),
                    lerp(tl, tr, t1),
                    lerp(bl, br, t1),
                    lerp(bl, br, t0),
                ],
                w,
                h,
            );
            let count = word.symbols.len().max(1) as f64;
            for (k, symbol) in word.symbols.iter_mut().enumerate() {
                let (u0, u1) = (
                    t0 + (t1 - t0) * k as f64 / count,
                    t0 + (t1 - t0) * (k + 1) as f64 / count,
                );
                symbol.geometry = geometry_of(
                    [
                        lerp(tl, tr, u0),
                        lerp(tl, tr, u1),
                        lerp(bl, br, u1),
                        lerp(bl, br, u0),
                    ],
                    w,
                    h,
                );
            }
        }
        line.geometry = if count == 1 {
            geometry_of(quads[0], w, h)
        } else {
            let b = quads
                .iter()
                .map(|q| geometry_of(*q, w, h).bbox)
                .reduce(|a, b| a.union(&b))
                .expect("a span covers a line");
            Geometry::from_box(b)
        };
    }
    // Paragraph and block boxes follow their lines.
    for block in &mut page.blocks {
        for para in &mut block.paragraphs {
            if let Some(b) = para
                .lines
                .iter()
                .map(|l| l.geometry.bbox)
                .reduce(|a, b| a.union(&b))
            {
                para.geometry = Geometry::from_box(b);
            }
        }
        if let Some(b) = block
            .paragraphs
            .iter()
            .map(|p| p.geometry.bbox)
            .reduce(|a, b| a.union(&b))
        {
            block.geometry = Geometry::from_box(b);
        }
    }
    spans.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A light page with dark text-like bars: `lines` of (x0, y0, length, angle in degrees) on a `w × h` image.
    fn page(w: u32, h: u32, lines: &[(f64, f64, f64, f64)], thickness: f64) -> Gray {
        let mut data = vec![200u8; (w * h) as usize];
        for &(x0, y0, len, deg) in lines {
            let (s, c) = deg.to_radians().sin_cos();
            let mut t = 0.0;
            while t < len {
                // Letter-like strokes: 6 px on, 3 px off.
                if (t as i64) % 9 < 6 {
                    let mut d = 0.0;
                    while d < thickness {
                        let x = x0 + c * t - s * d;
                        let y = y0 + s * t + c * d;
                        if x >= 0.0 && y >= 0.0 && (x as u32) < w && (y as u32) < h {
                            data[(y as u32 * w + x as u32) as usize] = 40;
                        }
                        d += 0.5;
                    }
                }
                t += 0.5;
            }
        }
        Gray {
            width: w,
            height: h,
            data,
        }
    }

    #[test]
    fn a_tilted_page_gives_one_quad_per_printed_line_along_the_tilt() {
        let lines: Vec<(f64, f64, f64, f64)> = (0..12)
            .map(|i| (80.0, 120.0 + 60.0 * i as f64, 520.0, 8.0))
            .collect();
        let found = find(&page(720, 1280, &lines, 14.0));
        assert_eq!(found.columns.len(), 1);
        assert!((found.skews[0] - 8.0).abs() < 0.5, "skew {:?}", found.skews);
        assert_eq!(
            found.lines.len(),
            12,
            "{:?}",
            found.lines.iter().map(|l| l.quad[0]).collect::<Vec<_>>()
        );
        for l in &found.lines {
            let [_, _, br, bl] = l.quad;
            let angle = (br.1 - bl.1).atan2(br.0 - bl.0).to_degrees();
            assert!((angle - 8.0).abs() < 1.0, "baseline at {angle}");
            assert!(l.height < 30.0, "a line, not a block: {}", l.height);
        }
    }

    #[test]
    fn a_book_spread_is_two_columns_with_their_own_skew() {
        let mut lines: Vec<(f64, f64, f64, f64)> = (0..10)
            .map(|i| (60.0, 100.0 + 70.0 * i as f64, 480.0, 3.0))
            .collect();
        lines.extend((0..10).map(|i| (700.0, 160.0 + 70.0 * i as f64, 480.0, -7.0)));
        let found = find(&page(1280, 941, &lines, 14.0));
        assert_eq!(found.columns.len(), 2, "split at {:?}", found.columns);
        assert!(
            (found.skews[0] - 3.0).abs() < 1.0 && (found.skews[1] + 7.0).abs() < 1.0,
            "{:?}",
            found.skews
        );
        assert_eq!(found.lines.iter().filter(|l| l.column == 0).count(), 10);
        assert_eq!(found.lines.iter().filter(|l| l.column == 1).count(), 10);
        // Reading order: the left page top to bottom, then the right page.
        let first_right = found.lines.iter().position(|l| l.column == 1).unwrap();
        assert!(found.lines[..first_right].iter().all(|l| l.column == 0));
    }

    #[test]
    fn one_read_line_can_cover_several_printed_lines() {
        // QF-9607: a table row of prose (the model joined a question and its options) spans three printed lines.
        let spans = match_spans(&[10.0, 30.0, 10.0], &[100.0, 100.0, 100.0, 100.0, 100.0]);
        assert_eq!(spans, vec![(0, 0, 1), (1, 1, 3), (2, 4, 1)]);
        assert_eq!(match_spans(&[10.0], &[100.0]), vec![(0, 0, 1)]);
        assert!(match_spans(&[], &[1.0]).is_empty());
    }

    #[test]
    fn read_lines_match_measured_lines_in_order_with_skips() {
        // Four read lines; five measured lines, the third an extra (a stray mark).
        let pairs = match_lines(&[10.0, 20.0, 15.0, 5.0], &[100.0, 200.0, 20.0, 150.0, 50.0]);
        assert_eq!(pairs, vec![(0, 0), (1, 1), (2, 3), (3, 4)]);
        assert!(match_lines(&[], &[1.0]).is_empty());
    }

    /// The owner's 2024 exam photos (evidence only, never committed): set
    /// `OCR_PHOTO_EVIDENCE` to the folder holding `photo-p1.png` .. `photo-p4.png`
    /// (the photos inside Electronics_Major_2024_Question_Paper.pdf). Without it
    /// the test has nothing to read and passes.
    #[test]
    fn the_owners_exam_photos_give_line_height_quads_when_present() {
        let Ok(dir) = std::env::var("OCR_PHOTO_EVIDENCE") else {
            return;
        };
        // (page, at least this many lines, columns): page 2 is a two-page spread.
        for (n, min_lines, columns) in [(1, 18, 1), (2, 35, 2), (3, 22, 1), (4, 16, 1)] {
            // The photo alone, and the whole PDF page as OCR reads it (white margins, the live header).
            for name in [format!("photo-p{n}.png"), format!("page-p{n}-150.png")] {
                let bytes = std::fs::read(format!("{dir}/{name}")).expect("the evidence photo");
                let gray = crate::prepare::decode_gray(&bytes).expect("a readable photo");
                let found = find(&gray);
                let median = found.median_height();
                eprintln!(
                    "{name}: {} lines, columns {:?}, skews {:?}, median height {median:.1} of {}",
                    found.lines.len(),
                    found.columns,
                    found.skews,
                    found.height
                );
                assert_eq!(found.columns.len(), columns, "{name}");
                assert!(
                    found.lines.len() >= min_lines,
                    "{name}: {} lines",
                    found.lines.len()
                );
                assert!(
                    median < 0.04 * f64::from(found.height),
                    "{name}: lines {median:.1} px tall"
                );
            }
        }
    }

    /// QF-9605 and QF-9607 on the owner's pages as OCR prepares them (evidence
    /// only, `OCR_PHOTO_EVIDENCE` as above): page 4 is upright and a 270 or 90
    /// answer is refused; page 2 is a spread read as two images cut near the fold.
    #[test]
    fn the_owners_upright_page_and_spread_when_present() {
        let Ok(dir) = std::env::var("OCR_PHOTO_EVIDENCE") else {
            return;
        };
        let settings = crate::options::PreprocessSettings::default();
        let gray = |name: &str| {
            crate::prepare::decode_gray(
                &std::fs::read(format!("{dir}/{name}")).expect("the evidence page"),
            )
            .expect("a readable page")
        };
        let page4 = crate::prepare::prepare(&gray("page-p4-150.png"), &settings);
        eprintln!(
            "page 4: rotation {}, measured {:?}, unsure {}",
            page4.rotation,
            page4.orientation.map(|o| (
                o.rotation,
                o.horizontal_peak,
                o.vertical_peak,
                o.confidence
            )),
            crate::prepare::orientation_unsure(&page4, &settings)
        );
        assert_eq!(page4.rotation, 0, "read upright");
        assert!(
            crate::prepare::turn_against_clear_axis(&page4, &settings, 270),
            "a 270 answer is refused"
        );
        assert!(crate::prepare::turn_against_clear_axis(
            &page4, &settings, 90
        ));
        assert!(!crate::prepare::turn_against_clear_axis(
            &page4, &settings, 180
        ));
        assert_eq!(page4.spread_cut, None);
        let page2 = crate::prepare::prepare(&gray("page-p2-150.png"), &settings);
        let w = page2.frame.corrected.0;
        let cut = page2.spread_cut.expect("a spread");
        eprintln!("page 2: cut {cut} of {w}");
        assert!(
            (f64::from(cut) / f64::from(w) - 0.5).abs() < 0.12,
            "cut {cut} of {w}"
        );
        let tiles =
            crate::read::plan_tiles(&page2, 1568, &crate::options::TilingOptions::default());
        assert_eq!(tiles.len(), 2, "{tiles:?}");
        assert_eq!((tiles[0].x1, tiles[1].x0), (cut, cut));
    }

    fn two_line_page() -> Page {
        use ocr_core::{NativeWord, PageUnit, SourceRef, TextSource};
        let unit = PageUnit {
            page_no: 1,
            source: SourceRef {
                file_name: "photo.pdf".into(),
                path_in_archive: None,
                file_index: 0,
                page_in_file: 1,
            },
            image: None,
            native_words: None,
            cells: None,
            image_sha256: None,
            text_sha256: None,
        };
        let word = |text: &str, x0: f32, y0: f32| NativeWord {
            text: text.into(),
            bbox: BoxN::new(x0, y0, x0 + 0.08, y0 + 0.02),
        };
        let words = vec![
            word("Circuit", 0.10, 0.10),
            word("Theory", 0.20, 0.10),
            word("Full", 0.10, 0.30),
            word("Marks", 0.20, 0.30),
            word("53", 0.30, 0.30),
        ];
        crate::assemble::text_layer_page(1, &unit, &words, TextSource::ModelRead, 1000, 1000)
    }

    fn set_every_word(page: &mut Page, f: impl Fn(usize) -> BoxN) {
        let mut line_no = 0;
        for block in &mut page.blocks {
            for para in &mut block.paragraphs {
                for line in &mut para.lines {
                    for w in &mut line.words {
                        w.geometry = Geometry::from_box(f(line_no));
                    }
                    line_no += 1;
                }
            }
        }
    }

    #[test]
    fn reflow_lays_words_on_the_measured_quads_and_leaves_good_pages_alone() {
        let mut page = two_line_page();
        assert_eq!(page.words().count(), 5);
        // Every word spread over half the page height, as the block fallback leaves them.
        set_every_word(&mut page, |i| {
            BoxN::new(0.1, 0.5 * i as f32, 0.9, 0.5 * (i + 1) as f32)
        });
        let found = PhotoLines {
            width: 1000,
            height: 1000,
            columns: vec![(0, 1000)],
            skews: vec![5.0],
            lines: vec![
                PhotoLine {
                    column: 0,
                    quad: [
                        (100.0, 100.0),
                        (500.0, 135.0),
                        (498.0, 155.0),
                        (98.0, 120.0),
                    ],
                    height: 20.0,
                },
                PhotoLine {
                    column: 0,
                    quad: [
                        (100.0, 300.0),
                        (520.0, 337.0),
                        (518.0, 357.0),
                        (98.0, 320.0),
                    ],
                    height: 20.0,
                },
            ],
        };
        let mut good = page.clone();
        assert_eq!(reflow(&mut page, &found), 2);
        let (_, first) = page.words().next().unwrap();
        assert!(
            first.geometry.bbox.height() < 0.06,
            "line-height boxes: {:?}",
            first.geometry.bbox
        );
        let corner = first.geometry.polygon[0];
        assert!(
            (f64::from(corner.x) - 0.1).abs() < 0.01 && (f64::from(corner.y) - 0.1).abs() < 0.01,
            "{corner:?}"
        );
        // A page whose words are already line-height is not touched.
        set_every_word(&mut good, |i| {
            BoxN::new(0.1, 0.1 + 0.2 * i as f32, 0.2, 0.12 + 0.2 * i as f32)
        });
        let before = good.clone();
        assert_eq!(reflow(&mut good, &found), 0);
        assert_eq!(good, before);
    }
}
