//! Thresholding: global Otsu, and Sauvola's local threshold computed from
//! integral images of the sum and the squared sum (O(1) per pixel).
//!
//! Sauvola: `T = m * (1 + k * (s / R - 1))` over a square window around each
//! pixel, with mean `m`, standard deviation `s`, `k = 0.34` and `R = 128`
//! (plan §6.2). A pixel at or below `T` is ink. The integral images are built
//! per horizontal strip (the strip plus the window margin), so memory stays
//! bounded on large pages and strips run in parallel.

use rayon::prelude::*;

use crate::components::{connected_components, estimate_text_height};
use crate::image::{Binary, Gray};

/// Sauvola parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SauvolaParams {
    /// Odd window side in pixels.
    pub window: u32,
    pub k: f64,
    pub r: f64,
}

impl SauvolaParams {
    /// The plan's defaults (k = 0.34, R = 128) for a window side.
    pub fn with_window(window: u32) -> SauvolaParams {
        SauvolaParams {
            window: window.max(3) | 1,
            k: 0.34,
            r: 128.0,
        }
    }

    /// Window ≈ 1.5 × the median text height, at least 15 px.
    pub fn for_text_height(text_height: f64) -> SauvolaParams {
        SauvolaParams::with_window(((1.5 * text_height).round() as u32).max(15))
    }
}

/// Otsu's threshold on a 256-bin histogram: the value `t` maximizing the
/// between-class variance of `[0, t]` and `(t, 255]`.
pub fn otsu_threshold_histogram(hist: &[u64; 256]) -> u8 {
    let total: u64 = hist.iter().sum();
    if total == 0 {
        return 127;
    }
    let sum_all: f64 = hist
        .iter()
        .enumerate()
        .map(|(i, &c)| i as f64 * c as f64)
        .sum();
    let (mut w0, mut sum0) = (0.0f64, 0.0f64);
    let (mut best, mut best_t) = (-1.0f64, 0u8);
    for (t, &c) in hist.iter().enumerate() {
        w0 += c as f64;
        sum0 += t as f64 * c as f64;
        let w1 = total as f64 - w0;
        if w0 == 0.0 || w1 == 0.0 {
            continue;
        }
        let (m0, m1) = (sum0 / w0, (sum_all - sum0) / w1);
        let between = w0 * w1 * (m0 - m1) * (m0 - m1);
        if between > best {
            best = between;
            best_t = t as u8;
        }
    }
    best_t
}

/// Otsu's threshold of a greyscale image.
pub fn otsu_threshold(img: &Gray) -> u8 {
    let mut hist = [0u64; 256];
    for &v in &img.data {
        hist[v as usize] += 1;
    }
    otsu_threshold_histogram(&hist)
}

/// Otsu's two-class split of arbitrary non-negative values (for example
/// gaps between components). Returns the threshold `t`: values `<= t` fall in
/// the low class. `None` with fewer than two distinct values.
pub fn otsu_split(values: &[f64]) -> Option<f64> {
    let mut v: Vec<f64> = values.iter().copied().filter(|x| x.is_finite()).collect();
    v.sort_by(|a, b| a.total_cmp(b));
    v.dedup_by(|a, b| a == b);
    if v.len() < 2 {
        return None;
    }
    let mut sorted: Vec<f64> = values.iter().copied().filter(|x| x.is_finite()).collect();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let n = sorted.len() as f64;
    let total: f64 = sorted.iter().sum();
    let (mut s0, mut best, mut best_t) = (0.0f64, -1.0f64, sorted[0]);
    for i in 0..sorted.len() - 1 {
        s0 += sorted[i];
        if sorted[i] == sorted[i + 1] {
            continue;
        }
        let w0 = (i + 1) as f64;
        let w1 = n - w0;
        let (m0, m1) = (s0 / w0, (total - s0) / w1);
        let between = w0 * w1 * (m0 - m1) * (m0 - m1);
        if between > best {
            best = between;
            best_t = (sorted[i] + sorted[i + 1]) / 2.0;
        }
    }
    Some(best_t)
}

/// Global threshold: pixels `<= t` are ink.
pub fn threshold(img: &Gray, t: u8) -> Binary {
    Binary {
        width: img.width,
        height: img.height,
        data: img.data.iter().map(|&v| (v <= t) as u8).collect(),
    }
}

const STRIP: usize = 64;

/// Sauvola binarization.
pub fn sauvola(img: &Gray, params: SauvolaParams) -> Binary {
    let [b] = sauvola_ks(img, params.window, params.r, [params.k]);
    b
}

/// Sauvola binarizations of one image with one window and several `k`
/// values, from one set of integral images (the first pass and the
/// permissive letter probe of [`binarize_auto`] share their window).
pub fn sauvola_ks<const N: usize>(img: &Gray, window: u32, rr: f64, ks: [f64; N]) -> [Binary; N] {
    let (w, h) = (img.width as usize, img.height as usize);
    let mut outs: Vec<Vec<u8>> = (0..N).map(|_| vec![0u8; w * h]).collect();
    if w > 0 && h > 0 {
        let r = (window / 2) as usize;
        let strips = h.div_ceil(STRIP);
        // Each strip writes its rows of every output.
        let mut rows: Vec<Vec<&mut [u8]>> = (0..strips).map(|_| Vec::with_capacity(N)).collect();
        for out in outs.iter_mut() {
            for (strip, chunk) in out.chunks_mut(STRIP * w).enumerate() {
                rows[strip].push(chunk);
            }
        }
        rows.into_par_iter()
            .enumerate()
            .for_each(|(strip, mut out_rows)| {
                let ys = strip * STRIP;
                let ye = (ys + STRIP).min(h);
                // Integral over rows [iy0, iy1) of the source.
                let iy0 = ys.saturating_sub(r);
                let iy1 = (ye + r).min(h);
                let rows = iy1 - iy0;
                let stride = w + 1;
                let mut sum = vec![0u32; (rows + 1) * stride];
                let mut sq = vec![0u64; (rows + 1) * stride];
                for yy in 0..rows {
                    let src = img.row((iy0 + yy) as u32);
                    let (mut rs, mut rq) = (0u32, 0u64);
                    let base = (yy + 1) * stride;
                    let prev = yy * stride;
                    for x in 0..w {
                        let v = src[x] as u32;
                        rs += v;
                        rq += (v * v) as u64;
                        sum[base + x + 1] = sum[prev + x + 1] + rs;
                        sq[base + x + 1] = sq[prev + x + 1] + rq;
                    }
                }
                for y in ys..ye {
                    let wy0 = y.saturating_sub(r) - iy0;
                    let wy1 = (y + r + 1).min(h) - iy0;
                    let src = img.row(y as u32);
                    let (t0, t1) = (wy0 * stride, wy1 * stride);
                    let row = (y - ys) * w;
                    for x in 0..w {
                        let x0 = x.saturating_sub(r);
                        let x1 = (x + r + 1).min(w);
                        let n = ((wy1 - wy0) * (x1 - x0)) as f64;
                        let s = (sum[t1 + x1] + sum[t0 + x0] - sum[t1 + x0] - sum[t0 + x1]) as f64;
                        let q = (sq[t1 + x1] + sq[t0 + x0] - sq[t1 + x0] - sq[t0 + x1]) as f64;
                        let mean = s / n;
                        let sd = (q / n - mean * mean).max(0.0).sqrt();
                        let v = src[x] as f64;
                        for (out, &k) in out_rows.iter_mut().zip(ks.iter()) {
                            out[row + x] = (v <= mean * (1.0 + k * (sd / rr - 1.0))) as u8;
                        }
                    }
                }
            });
    }
    let mut it = outs.into_iter().map(|data| Binary {
        width: img.width,
        height: img.height,
        data,
    });
    std::array::from_fn(|_| it.next().expect("one output per k"))
}

/// Sliding-window minimum (`take_max` false) or maximum along rows, then
/// along columns: a square window of side `2 * radius + 1`, clipped at the
/// border. Monotone deques keep it O(1) per pixel.
fn window_extreme(img: &Gray, radius: usize, take_max: bool) -> Vec<u8> {
    let (w, h) = (img.width as usize, img.height as usize);
    let better = |a: u8, b: u8| if take_max { a >= b } else { a <= b };
    let line = |src: &[u8], out: &mut [u8], n: usize, stride: usize| {
        let mut dq: std::collections::VecDeque<usize> = std::collections::VecDeque::new();
        let mut next = 0usize;
        for i in 0..n {
            let hi = (i + radius).min(n - 1);
            while next <= hi {
                let v = src[next * stride];
                while dq.back().is_some_and(|&j| better(v, src[j * stride])) {
                    dq.pop_back();
                }
                dq.push_back(next);
                next += 1;
            }
            while dq.front().is_some_and(|&j| j + radius < i) {
                dq.pop_front();
            }
            out[i * stride] = src[dq[0] * stride];
        }
    };
    let mut rows = vec![0u8; w * h];
    rows.par_chunks_mut(w)
        .zip(img.data.par_chunks(w))
        .for_each(|(o, s)| line(s, o, w, 1));
    let mut out = vec![0u8; w * h];
    // Columns: transpose-free, one column at a time per thread.
    let cols: Vec<Vec<u8>> = (0..w)
        .into_par_iter()
        .map(|x| {
            let src: Vec<u8> = (0..h).map(|y| rows[y * w + x]).collect();
            let mut o = vec![0u8; h];
            line(&src, &mut o, h, 1);
            o
        })
        .collect();
    for (x, col) in cols.iter().enumerate() {
        for (y, &v) in col.iter().enumerate() {
            out[y * w + x] = v;
        }
    }
    out
}

/// Mid-range thresholding (Bernsen): a pixel is ink when it is at or below
/// the midpoint of the darkest and lightest pixel in its window and the
/// window spans at least `min_contrast` grey levels. A blurred edge crosses
/// the midpoint where the sharp edge was, so blurred letters keep their
/// size instead of shrinking to their cores (Sauvola) or swelling (a low
/// global threshold).
pub fn midrange(img: &Gray, window: u32, min_contrast: u8) -> Binary {
    let radius = (window / 2).max(1) as usize;
    let lo = window_extreme(img, radius, false);
    let hi = window_extreme(img, radius, true);
    let data = img
        .data
        .par_iter()
        .zip(lo.par_iter().zip(hi.par_iter()))
        .map(|(&v, (&a, &b))| {
            (b.saturating_sub(a) >= min_contrast && (v as u16) * 2 <= a as u16 + b as u16) as u8
        })
        .collect();
    Binary {
        width: img.width,
        height: img.height,
        data,
    }
}

/// The result of [`binarize_auto`].
#[derive(Clone, Debug)]
pub struct AutoBinarization {
    pub binary: Binary,
    /// Median height of text-like components, in pixels.
    pub text_height: f64,
    pub params: SauvolaParams,
    /// The letters were faint (blurred, or thin type at low resolution) and
    /// the page was binarized by [`midrange`]: words come out as solid
    /// blobs, so long horizontal runs are not necessarily rules.
    pub faint: bool,
}

/// Default window before the text height is known: about 1/40 of the short
/// side (≈ 1.5 × the body text height of a 300-dpi page), at least 15 px.
pub fn default_window(img: &Gray) -> u32 {
    (img.width.min(img.height) / 40).max(15)
}

/// How dark a page's letters get against its paper, 0..=1: for each letter
/// a permissive probe finds (Sauvola with `k = 0.1`; text-like components
/// only, so ruling lines and specks do not count) its darkest pixel, and
/// the median of those as a share of the paper level (the median pixel).
/// Crisp print reaches black (1.0); thin type at 50–100 dpi or a defocused
/// photo bottoms out in mid grey (0.5–0.6), and bold labels or filled boxes
/// on such a page do not move the median.
pub fn letter_contrast(img: &Gray) -> Option<f64> {
    letter_probe(img).map(|p| p.0)
}

/// `k` of the permissive letter probe.
const PROBE_K: f64 = 0.1;

/// [`letter_contrast`] and the text height the probe measured.
fn letter_probe(img: &Gray) -> Option<(f64, Option<f64>)> {
    let probe = sauvola(
        img,
        SauvolaParams {
            k: PROBE_K,
            ..SauvolaParams::with_window(default_window(img))
        },
    );
    letter_probe_of(img, &probe)
}

/// [`letter_probe`] on an already computed probe binarization.
fn letter_probe_of(img: &Gray, probe: &Binary) -> Option<(f64, Option<f64>)> {
    let comps = connected_components(probe);
    let mut darkest = vec![255u8; comps.len()];
    for r in &comps.runs {
        let d = &mut darkest[r.label as usize];
        for &v in &img.row(r.y)[r.x0 as usize..r.x1 as usize] {
            *d = (*d).min(v);
        }
    }
    let mut cores: Vec<u8> = (0..comps.len())
        .filter(|&i| {
            crate::components::is_text_like(&comps.components[i], comps.width, comps.height)
        })
        .map(|i| darkest[i])
        .collect();
    if cores.is_empty() {
        return None;
    }
    let mid = cores.len() / 2;
    let core = *cores.select_nth_unstable(mid).1 as f64;
    // The median pixel, from a histogram (no copy of the page).
    let mut hist = [0u64; 256];
    for &v in &img.data {
        hist[v as usize] += 1;
    }
    let half = img.data.len() as u64 / 2;
    let mut seen = 0u64;
    let median = hist
        .iter()
        .position(|&n| {
            seen += n;
            seen > half
        })
        .unwrap_or(255);
    let paper = (median as f64).max(1.0);
    Some((
        ((paper - core) / paper).clamp(0.0, 1.0),
        estimate_text_height(&comps),
    ))
}

/// Sauvola parameters for a page with this text height, adapted to its
/// [`letter_contrast`]. Crisp print keeps the plan's `k = 0.34` and a
/// window of 1.5 text heights. Faint or blurred letters only pass with a
/// lower `k` (with `k = 0.34` only their cores do, so letters break into
/// fragments or vanish) and a wider window (a blurred letter is a grey blob
/// as wide as the window, whose own mean would hide it): from a contrast
/// of 0.9 down to 0.5, `k` falls linearly to 0.05 and the window grows to
/// 2.2 text heights (measured on the probe).
pub fn adaptive_params(img: &Gray, text_height: f64) -> SauvolaParams {
    adaptive_params_from(letter_probe(img), text_height)
}

fn adaptive_params_from(probe: Option<(f64, Option<f64>)>, text_height: f64) -> SauvolaParams {
    let base = SauvolaParams::for_text_height(text_height);
    let Some((c, probe_height)) = probe else {
        return base;
    };
    let t = ((0.9 - c) / 0.4).clamp(0.0, 1.0);
    if t == 0.0 {
        return base;
    }
    // Faint letters fragment under the first pass, so their height comes
    // from the permissive probe.
    let h = probe_height.map_or(text_height, |p| p.max(text_height));
    SauvolaParams {
        k: 0.34 - t * (0.34 - 0.05),
        ..SauvolaParams::with_window((((1.5 + 0.7 * t) * h).round() as u32).max(15))
    }
}

/// Letter contrast under which a page is faint (blurred or thin type at low
/// resolution) and binarized by [`midrange`] instead of Sauvola.
pub const FAINT_CONTRAST: f64 = 0.65;
/// The smallest window range [`midrange`] treats as ink on faint pages.
pub const FAINT_MIN_CONTRAST: u8 = 40;

/// The [`midrange`] window for a faint page (one text height, from the
/// permissive probe), or `None` when its letters are crisp.
pub fn faint_window(img: &Gray, text_height: f64) -> Option<u32> {
    faint_window_from(letter_probe(img), text_height)
}

fn faint_window_from(probe: Option<(f64, Option<f64>)>, text_height: f64) -> Option<u32> {
    let (c, probe_height) = probe?;
    if c >= FAINT_CONTRAST {
        return None;
    }
    let h = probe_height.map_or(text_height, |p| p.max(text_height));
    Some(((h.round() as u32) | 1).max(15))
}

/// The level at or below which a pixel is ink whatever its neighbourhood:
/// half of the global Otsu threshold, at most 80.
pub fn dark_floor(img: &Gray) -> u8 {
    (otsu_threshold(img) / 2).min(80)
}

/// Two-pass Sauvola: a first pass with [`default_window`] to measure the
/// median text height, then the final pass with a window of 1.5 × that height.
///
/// A window sized for body text cannot see the inside of strokes much wider
/// than half of it (bold titles): the window is all ink, so Sauvola calls the
/// stroke's core background and the letter breaks into outlines. Pixels at or
/// below [`dark_floor`] are therefore ink regardless of the local threshold.
pub fn binarize_auto(img: &Gray) -> AutoBinarization {
    // The first pass and the permissive letter probe share their window:
    // one set of integral images, and the probe is measured once.
    let first_params = SauvolaParams::with_window(default_window(img));
    let [first, probe] = sauvola_ks(
        img,
        first_params.window,
        first_params.r,
        [first_params.k, PROBE_K],
    );
    let comps = connected_components(&first);
    let text_height = estimate_text_height(&comps).unwrap_or(default_window(img) as f64 / 1.5);
    let letters = letter_probe_of(img, &probe);
    drop(probe);
    let params = adaptive_params_from(letters, text_height);
    let faint = faint_window_from(letters, text_height);
    let mut binary = if let Some(window) = faint {
        midrange(img, window, FAINT_MIN_CONTRAST)
    } else if params == SauvolaParams::with_window(default_window(img)) {
        first
    } else {
        sauvola(img, params)
    };
    // The first pass broke faint letters apart: measure them again.
    let text_height = match faint {
        Some(_) => estimate_text_height(&connected_components(&binary)).unwrap_or(text_height),
        None => text_height,
    };
    let floor = dark_floor(img);
    binary
        .data
        .par_iter_mut()
        .zip(img.data.par_iter())
        .for_each(|(b, &v)| *b |= (v <= floor) as u8);
    AutoBinarization {
        binary,
        text_height,
        params,
        faint: faint.is_some(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_set_of_integral_images_gives_every_k_its_own_sauvola() {
        // A ramp with marks of varying contrast, over more than one strip.
        let (w, h) = (300u32, 150u32);
        let mut g = Gray::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let paper = 140 + (100 * x / w) as u8;
                let ink = (x % 17 < 3) && (y % 23 < 12);
                let depth = 0.35 + 0.5 * (y as f64 / h as f64);
                g.set(
                    x,
                    y,
                    if ink {
                        (paper as f64 * depth) as u8
                    } else {
                        paper
                    },
                );
            }
        }
        let [a, b] = sauvola_ks(&g, 21, 128.0, [0.34, PROBE_K]);
        assert_eq!(a, sauvola(&g, SauvolaParams::with_window(21)));
        let probe = SauvolaParams {
            k: PROBE_K,
            ..SauvolaParams::with_window(21)
        };
        assert_eq!(b, sauvola(&g, probe));
        assert_ne!(a, b);
    }

    #[test]
    fn otsu_separates_two_modes() {
        let mut hist = [0u64; 256];
        hist[30] = 100;
        hist[200] = 300;
        let t = otsu_threshold_histogram(&hist);
        assert!((30..200).contains(&t), "{t}");
        let split = otsu_split(&[1.0, 2.0, 1.5, 2.5, 10.0, 11.0, 12.0]).unwrap();
        assert!(split > 2.5 && split < 10.0, "{split}");
        assert_eq!(otsu_split(&[3.0, 3.0]), None);
    }

    #[test]
    fn sauvola_finds_dark_text_on_shaded_paper() {
        // A left-to-right lighting ramp from 120 to 250 with marks at 45 %
        // of the local paper level.
        let (w, h) = (200u32, 60u32);
        let mut g = Gray::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let paper = 120 + (130 * x / w) as u8;
                let ink = (x % 20 < 3) && (20..40).contains(&y);
                g.set(
                    x,
                    y,
                    if ink {
                        (paper as f64 * 0.45) as u8
                    } else {
                        paper
                    },
                );
            }
        }
        let b = sauvola(&g, SauvolaParams::with_window(21));
        for y in 0..h {
            for x in 0..w {
                let ink = (x % 20 < 3) && (20..40).contains(&y);
                assert_eq!(b.get(x, y), ink, "pixel {x},{y}");
            }
        }
        // A global threshold cannot: Otsu's value cuts the ramp itself.
        let global = threshold(&g, otsu_threshold(&g));
        let wrong = (0..h)
            .flat_map(|y| (0..w).map(move |x| (x, y)))
            .filter(|&(x, y)| global.get(x, y) != ((x % 20 < 3) && (20..40).contains(&y)))
            .count();
        assert!(wrong > 100, "{wrong}");
    }

    #[test]
    fn thick_strokes_keep_their_core() {
        // A 40-px-wide black bar with a 15-px window: Sauvola alone hollows
        // it; the dark floor keeps it solid.
        let mut g = Gray::new(200, 200);
        for y in 50..150 {
            for x in 80..120 {
                g.set(x, y, 10);
            }
        }
        for k in 0..20 {
            for y in 10..20 {
                g.set(5 + k * 9, y, 20);
            }
        }
        let plain = sauvola(&g, SauvolaParams::with_window(15));
        assert!(!plain.get(100, 100));
        let auto = binarize_auto(&g);
        let filled = analyze_core(&auto.binary);
        assert!(filled, "core of the bar is ink");
    }

    fn analyze_core(b: &Binary) -> bool {
        (60..140).all(|y| (85..115).all(|x| b.get(x, y)))
    }

    #[test]
    fn sauvola_strips_match_a_single_pass() {
        // A tall image crossing several strips gives the same result as the
        // definition evaluated directly at a few pixels.
        let (w, h) = (37u32, 211u32);
        let data: Vec<u8> = (0..w * h)
            .map(|i| ((i * 7919 + i / 13) % 251) as u8)
            .collect();
        let g = Gray::from_raw(w, h, data).unwrap();
        let p = SauvolaParams::with_window(9);
        let b = sauvola(&g, p);
        for &(x, y) in &[(0u32, 0u32), (18, 63), (18, 64), (36, 210), (5, 128)] {
            let r = 4i64;
            let mut vals = vec![];
            for yy in (y as i64 - r).max(0)..=(y as i64 + r).min(h as i64 - 1) {
                for xx in (x as i64 - r).max(0)..=(x as i64 + r).min(w as i64 - 1) {
                    vals.push(g.get(xx as u32, yy as u32) as f64);
                }
            }
            let m = vals.iter().sum::<f64>() / vals.len() as f64;
            let s = (vals.iter().map(|v| v * v).sum::<f64>() / vals.len() as f64 - m * m)
                .max(0.0)
                .sqrt();
            let t = m * (1.0 + 0.34 * (s / 128.0 - 1.0));
            assert_eq!(b.get(x, y), g.get(x, y) as f64 <= t, "pixel {x},{y}");
        }
    }
}
