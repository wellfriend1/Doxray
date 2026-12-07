//! Handwriting likelihood from stroke-width variance (plan §6.3 triage
//! signals). Type is drawn with a few fixed stroke widths: a sans face has
//! one, a serif face a thin and a thick one that repeat letter after letter.
//! A pen's line swells and thins with pressure, speed and direction, so the
//! widths along a handwritten word spread out.
//!
//! The stroke width at an ink pixel is the shorter of the horizontal and the
//! vertical ink run through it (inside the word box). Over a word, the
//! spread is the share of ink whose width is more than one pixel away from
//! both of the two most common widths: type concentrates on one or two
//! widths (junctions and curves add a few others), a pressure-varying pen
//! line spreads over many. The likelihood rises linearly from 0 at
//! [`PRINT_SPREAD`] to 1 at [`HAND_SPREAD`]. Words with too little ink to
//! measure get no likelihood. An even ballpoint line looks like type here;
//! the model's `[handwritten: …]` marks cover it.

use ocr_core::PixelBox;

use crate::image::Binary;

/// Stroke-width spread at or below which a word reads as type.
pub const PRINT_SPREAD: f64 = 0.20;
/// Stroke-width spread at or above which a word reads as handwriting.
pub const HAND_SPREAD: f64 = 0.45;
/// Fewest ink pixels a word needs for a measurement.
pub const MIN_INK: usize = 40;

/// Stroke widths of the ink inside a box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StrokeStats {
    /// Mean stroke width (pixels).
    pub mean: f64,
    /// Share of ink more than a pixel away from both dominant widths.
    pub spread: f64,
    /// Ink pixels measured.
    pub pixels: usize,
}

/// Measures the stroke widths of the ink of `ink` inside `b`.
pub fn stroke_stats(ink: &Binary, b: PixelBox) -> Option<StrokeStats> {
    let x1 = b.x1.min(ink.width);
    let y1 = b.y1.min(ink.height);
    if b.x0 >= x1 || b.y0 >= y1 {
        return None;
    }
    let (w, h) = ((x1 - b.x0) as usize, (y1 - b.y0) as usize);
    let at = |x: usize, y: usize| ink.get(b.x0 + x as u32, b.y0 + y as u32);
    // Horizontal run length through each pixel.
    let mut hrun = vec![0u32; w * h];
    for y in 0..h {
        let mut x = 0;
        while x < w {
            if !at(x, y) {
                x += 1;
                continue;
            }
            let s = x;
            while x < w && at(x, y) {
                x += 1;
            }
            for k in s..x {
                hrun[y * w + k] = (x - s) as u32;
            }
        }
    }
    let mut widths: Vec<u32> = Vec::new();
    for x in 0..w {
        let mut y = 0;
        while y < h {
            if !at(x, y) {
                y += 1;
                continue;
            }
            let s = y;
            while y < h && at(x, y) {
                y += 1;
            }
            for k in s..y {
                widths.push(hrun[k * w + x].min((y - s) as u32));
            }
        }
    }
    if widths.len() < MIN_INK {
        return None;
    }
    let n = widths.len();
    let mean = widths.iter().map(|&v| v as f64).sum::<f64>() / n as f64;
    let top = *widths.iter().max().unwrap_or(&0) as usize;
    let mut hist = vec![0usize; top + 2];
    for &v in &widths {
        hist[v as usize] += 1;
    }
    let first = (1..hist.len())
        .max_by_key(|&v| (hist[v], usize::MAX - v))
        .unwrap_or(1);
    let second = (1..hist.len())
        .filter(|&v| v.abs_diff(first) > 1)
        .max_by_key(|&v| (hist[v], usize::MAX - v));
    let near = |v: usize| v.abs_diff(first) <= 1 || second.is_some_and(|s| v.abs_diff(s) <= 1);
    let outside: usize = (0..hist.len()).filter(|&v| !near(v)).map(|v| hist[v]).sum();
    Some(StrokeStats {
        mean,
        spread: outside as f64 / n as f64,
        pixels: n,
    })
}

/// How likely the ink inside `b` is handwriting, 0..=1; `None` when there is
/// too little ink to tell.
pub fn handwriting_likelihood(ink: &Binary, b: PixelBox) -> Option<f64> {
    let s = stroke_stats(ink, b)?;
    Some(((s.spread - PRINT_SPREAD) / (HAND_SPREAD - PRINT_SPREAD)).clamp(0.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Draws a disc of radius `r` centred at (`cx`, `cy`).
    fn dot(b: &mut Binary, cx: f64, cy: f64, r: f64) {
        let (x0, x1) = ((cx - r).floor().max(0.0) as u32, (cx + r).ceil() as u32);
        let (y0, y1) = ((cy - r).floor().max(0.0) as u32, (cy + r).ceil() as u32);
        for y in y0..y1.min(b.height) {
            for x in x0..x1.min(b.width) {
                let (dx, dy) = (x as f64 + 0.5 - cx, y as f64 + 0.5 - cy);
                if dx * dx + dy * dy <= r * r {
                    b.set(x, y, true);
                }
            }
        }
    }

    /// A wavy pen stroke along a word box whose radius follows `radius(t)`.
    fn stroke(b: &mut Binary, x0: f64, x1: f64, mid: f64, radius: impl Fn(f64) -> f64) {
        let steps = ((x1 - x0) * 4.0) as usize;
        for i in 0..steps {
            let t = i as f64 / steps as f64;
            let x = x0 + t * (x1 - x0);
            let y = mid + 14.0 * (t * 40.0).sin();
            dot(b, x, y, radius(t));
        }
    }

    /// Printed-like letters: vertical stems and horizontal bars of fixed
    /// widths (a sans face: one width; a serif face: a thick and a thin one).
    fn type_word(b: &mut Binary, x0: u32, stem: u32, bar: u32) {
        for k in 0..8u32 {
            let x = x0 + k * 22;
            for y in 20..60 {
                for dx in 0..stem {
                    b.set(x + dx, y, true);
                }
            }
            for xx in x..x + 16 {
                for dy in 0..bar {
                    b.set(xx, 20 + dy, true);
                    b.set(xx, 58 - dy, true);
                }
            }
        }
    }

    #[test]
    fn varying_pen_widths_read_as_handwriting_and_fixed_widths_as_type() {
        let word = |f: &dyn Fn(&mut Binary)| {
            let mut b = Binary::new(220, 80);
            f(&mut b);
            handwriting_likelihood(
                &b,
                PixelBox {
                    x0: 0,
                    y0: 0,
                    x1: 220,
                    y1: 80,
                },
            )
            .unwrap()
        };
        let sans = word(&|b| type_word(b, 10, 4, 4));
        let serif = word(&|b| type_word(b, 10, 5, 2));
        let even_pen = word(&|b| stroke(b, 10.0, 210.0, 40.0, |_| 2.5));
        let pressure = word(&|b| {
            stroke(b, 10.0, 210.0, 40.0, |t| {
                1.0 + 4.5 * (0.5 + 0.5 * (t * 23.0).sin())
            })
        });
        assert!(sans < 0.2, "sans {sans}");
        assert!(serif < 0.5, "serif {serif}");
        assert!(even_pen < 0.5, "an even pen line {even_pen}");
        assert!(pressure > 0.8, "pressure strokes {pressure}");
        assert!(pressure > serif && pressure > sans);
        let empty = Binary::new(10, 10);
        assert_eq!(
            handwriting_likelihood(
                &empty,
                PixelBox {
                    x0: 0,
                    y0: 0,
                    x1: 10,
                    y1: 10
                }
            ),
            None
        );
    }
}
