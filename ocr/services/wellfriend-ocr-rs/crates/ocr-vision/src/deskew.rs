//! Skew estimation and correction.
//!
//! Each text-like component contributes one point: the centre of its bottom
//! edge, which for most glyphs is the baseline. For a candidate angle the
//! points are projected onto the axis perpendicular to that angle and
//! counted in bins; the variance of that projection profile (the sum of
//! squared bin counts) peaks when the bins line up with the text lines. The
//! search is coarse-to-fine over ±15°: 0.5° steps with bins of a third of the
//! text height, then 0.1°, then 0.05° steps with 1-px bins.

use ocr_core::Affine;
use rayon::prelude::*;

use crate::components::{Components, is_text_like};
use crate::image::Gray;
use crate::transform::Correction;

/// The skew of the text lines: they run along `(cos a, sin a)` in image
/// coordinates (y down), so a positive angle descends to the right.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SkewEstimate {
    pub degrees: f64,
    /// 0..=1: how much the best profile stands out from a typical angle.
    pub confidence: f64,
    /// Number of components measured.
    pub points: usize,
}

pub const MAX_SKEW_DEGREES: f64 = 15.0;

fn score(points: &[(f64, f64)], degrees: f64, bin: f64, bins: &mut Vec<u32>) -> f64 {
    let (s, c) = degrees.to_radians().sin_cos();
    let mut lo = f64::MAX;
    let mut hi = f64::MIN;
    for &(x, y) in points {
        let p = -x * s + y * c;
        lo = lo.min(p);
        hi = hi.max(p);
    }
    let n = ((hi - lo) / bin) as usize + 2;
    bins.clear();
    bins.resize(n, 0);
    for &(x, y) in points {
        let p = -x * s + y * c;
        bins[((p - lo) / bin) as usize] += 1;
    }
    // Light [1 2 1] smoothing so a band split across two bins still scores.
    let mut total = 0.0;
    let mut prev = 0u32;
    for i in 0..n {
        let next = if i + 1 < n { bins[i + 1] } else { 0 };
        let v = (prev + 2 * bins[i] + next) as f64;
        total += v * v;
        prev = bins[i];
    }
    total
}

fn search(
    points: &[(f64, f64)],
    center: f64,
    half_range: f64,
    step: f64,
    bin: f64,
) -> (f64, Vec<f64>) {
    let steps = (half_range / step).round() as i64;
    let scored: Vec<(f64, f64)> = (-steps..=steps)
        .into_par_iter()
        .map_init(Vec::new, |bins, i| {
            let a = center + i as f64 * step;
            (a, score(points, a, bin, bins))
        })
        .collect();
    let best = scored
        .iter()
        .copied()
        .max_by(|a, b| a.1.total_cmp(&b.1).then(b.0.abs().total_cmp(&a.0.abs())))
        .map(|(a, _)| a)
        .unwrap_or(center);
    (best, scored.into_iter().map(|(_, s)| s).collect())
}

/// Estimates the skew from the components of a binarized page.
pub fn estimate_skew(comps: &Components, text_height: f64) -> SkewEstimate {
    let points: Vec<(f64, f64)> = comps
        .components
        .iter()
        .filter(|c| {
            is_text_like(c, comps.width, comps.height) && c.height() as f64 >= 0.5 * text_height
        })
        .map(|c| (c.cx, c.bbox.y1 as f64))
        .collect();
    if points.len() < 8 {
        return SkewEstimate {
            degrees: 0.0,
            confidence: 0.0,
            points: points.len(),
        };
    }
    let coarse_bin = (text_height / 3.0).max(2.0);
    let (a0, coarse) = search(&points, 0.0, MAX_SKEW_DEGREES, 0.5, coarse_bin);
    let (a1, _) = search(&points, a0, 0.6, 0.1, (text_height / 6.0).max(1.0));
    let (a2, _) = search(&points, a1, 0.15, 0.05, 1.0);
    let mut sorted = coarse.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let peak = sorted.last().copied().unwrap_or(0.0);
    let median = sorted[sorted.len() / 2];
    let confidence = if peak > 0.0 {
        (1.0 - median / peak).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let degrees = (a2 / 0.05).round() * 0.05;
    SkewEstimate {
        degrees: if degrees.abs() < 1e-9 { 0.0 } else { degrees },
        confidence,
        points: points.len(),
    }
}

/// Rotates by `degrees` (positive turns the content clockwise in y-down
/// image coordinates) about the centre, on a canvas expanded to hold the
/// whole result, with bilinear sampling and `fill` outside the source.
/// To deskew, pass `-skew.degrees`.
pub fn rotate(img: &Gray, degrees: f64, fill: u8) -> (Gray, Correction) {
    let (w, h) = (img.width as f64, img.height as f64);
    if degrees.abs() < 1e-9 {
        return (img.clone(), Correction::identity(img.width, img.height));
    }
    // The original is the corrected image turned by -degrees.
    let a = (-degrees).to_radians();
    let (s, c) = a.sin_cos();
    let nw = (w * c.abs() + h * s.abs()).round().max(1.0) as u32;
    let nh = (w * s.abs() + h * c.abs()).round().max(1.0) as u32;
    let (cx, cy) = (w / 2.0, h / 2.0);
    let (ncx, ncy) = (nw as f64 / 2.0, nh as f64 / 2.0);
    // original = Rot(a) * (p - nc) + c
    let m = [c, -s, cx - c * ncx + s * ncy, s, c, cy - s * ncx - c * ncy];
    let mut data = vec![fill; nw as usize * nh as usize];
    data.par_chunks_mut(nw as usize)
        .enumerate()
        .for_each(|(v, row)| {
            let py = v as f64 + 0.5;
            for (u, out) in row.iter_mut().enumerate() {
                let px = u as f64 + 0.5;
                let ox = m[0] * px + m[1] * py + m[2];
                let oy = m[3] * px + m[4] * py + m[5];
                *out = img.sample_bilinear(ox - 0.5, oy - 0.5, fill);
            }
        });
    (
        Gray {
            width: nw,
            height: nh,
            data,
        },
        Correction {
            to_original: Affine { m },
            corrected_size: (nw, nh),
            original_size: (img.width, img.height),
        },
    )
}

/// A quarter-turn rotation (0, 90, 180 or 270 degrees clockwise) with its correction.
pub fn rotate_quarter(img: &Gray, clockwise_degrees: u16) -> (Gray, Correction) {
    let (w, h) = (img.width as f64, img.height as f64);
    let m = match clockwise_degrees % 360 {
        90 => [0.0, 1.0, 0.0, -1.0, 0.0, h],
        180 => [-1.0, 0.0, w, 0.0, -1.0, h],
        270 => [0.0, -1.0, w, 1.0, 0.0, 0.0],
        _ => return (img.clone(), Correction::identity(img.width, img.height)),
    };
    let out = img.rotate90s(clockwise_degrees);
    let size = (out.width, out.height);
    (
        out,
        Correction {
            to_original: Affine { m },
            corrected_size: size,
            original_size: (img.width, img.height),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binarize::threshold;
    use crate::components::connected_components;

    /// Rows of small blocks ("words") on a white page, drawn along a line at
    /// `degrees`.
    fn lines_at(degrees: f64) -> Gray {
        let (w, h) = (900u32, 700u32);
        let mut g = Gray::new(w, h);
        let (s, c) = degrees.to_radians().sin_cos();
        for line in 0..12 {
            let base = 80.0 + line as f64 * 45.0;
            for k in 0..60 {
                let x0 = 60.0 + k as f64 * 13.0;
                // A glyph 9 wide and 16 tall standing on the baseline.
                for dy in 0..16 {
                    for dx in 0..9 {
                        let (lx, ly) = (x0 + dx as f64 - 450.0, base - dy as f64 - 350.0);
                        let (x, y) = (lx * c - ly * s + 450.0, lx * s + ly * c + 350.0);
                        if x >= 0.0 && y >= 0.0 && (x as u32) < w && (y as u32) < h {
                            g.set(x as u32, y as u32, 0);
                        }
                    }
                }
            }
        }
        g
    }

    #[test]
    fn skew_is_found_within_a_tenth_of_a_degree() {
        for &truth in &[0.0, 1.3, -4.7, 9.0, -14.0] {
            let g = lines_at(truth);
            let b = threshold(&g, 128);
            let est = estimate_skew(&connected_components(&b), 16.0);
            assert!(
                (est.degrees - truth).abs() <= 0.1,
                "truth {truth}, got {est:?}"
            );
        }
    }

    #[test]
    fn rotation_correction_maps_back_to_the_original() {
        let mut g = Gray::new(200, 100);
        g.set(150, 20, 0);
        let (r, corr) = rotate(&g, 10.0, 255);
        let (mut best, mut at) = (255u8, (0u32, 0u32));
        for y in 0..r.height {
            for x in 0..r.width {
                if r.get(x, y) < best {
                    best = r.get(x, y);
                    at = (x, y);
                }
            }
        }
        let (ox, oy) = corr.map_point(at.0 as f64 + 0.5, at.1 as f64 + 0.5);
        assert!(
            (ox - 150.5).abs() < 1.0 && (oy - 20.5).abs() < 1.0,
            "{ox},{oy}"
        );
        // Content turned clockwise: a point right of centre moves down.
        assert!(at.1 as f64 > 20.0 + (r.height as f64 - 100.0) / 2.0);
    }

    #[test]
    fn quarter_turn_corrections_match_pixels() {
        let mut g = Gray::new(5, 3);
        g.set(4, 0, 0);
        for deg in [90u16, 180, 270] {
            let (r, corr) = rotate_quarter(&g, deg);
            let idx = r.data.iter().position(|&v| v == 0).unwrap() as u32;
            let (x, y) = (idx % r.width, idx / r.width);
            let (ox, oy) = corr.map_point(x as f64 + 0.5, y as f64 + 0.5);
            assert_eq!((ox.floor(), oy.floor()), (4.0, 0.0), "{deg}");
        }
    }
}
