//! Illumination normalization for phone photos and uneven scans: estimate
//! the paper background with a greyscale morphological closing (a max filter
//! then a min filter, which erases dark strokes narrower than the kernel) on
//! a downscaled copy, upsample it bilinearly, and divide the image by it.

use rayon::prelude::*;

use crate::image::Gray;

/// Long edge of the downscaled copy the background is estimated on.
const WORK_LONG_EDGE: u32 = 512;

fn filter_1d(
    src: &[u8],
    w: usize,
    h: usize,
    radius: usize,
    horizontal: bool,
    take_max: bool,
) -> Vec<u8> {
    let mut out = vec![0u8; w * h];
    let pick = |a: u8, b: u8| if take_max { a.max(b) } else { a.min(b) };
    for y in 0..h {
        for x in 0..w {
            let mut v = src[y * w + x];
            if horizontal {
                for xx in x.saturating_sub(radius)..(x + radius + 1).min(w) {
                    v = pick(v, src[y * w + xx]);
                }
            } else {
                for yy in y.saturating_sub(radius)..(y + radius + 1).min(h) {
                    v = pick(v, src[yy * w + x]);
                }
            }
            out[y * w + x] = v;
        }
    }
    out
}

/// The estimated background (paper) brightness, at the image's resolution.
///
/// `text_height` (pixels, if known) sizes the closing so strokes up to about
/// twice the text height vanish; dark areas larger than that (photos, solid
/// fills) are kept as background and therefore flattened by
/// [`normalize_illumination`].
pub fn estimate_background(img: &Gray, text_height: Option<f64>) -> Gray {
    let (w, h) = (img.width, img.height);
    if w == 0 || h == 0 {
        return img.clone();
    }
    let factor = w.max(h).div_ceil(WORK_LONG_EDGE).max(1);
    let small = img.downscale(factor);
    let (sw, sh) = (small.width as usize, small.height as usize);
    let text = text_height.unwrap_or(w.min(h) as f64 / 60.0);
    let radius = ((2.0 * text / factor as f64).ceil() as usize).clamp(2, 24);
    let a = filter_1d(&small.data, sw, sh, radius, true, true);
    let a = filter_1d(&a, sw, sh, radius, false, true);
    let a = filter_1d(&a, sw, sh, radius, true, false);
    let a = filter_1d(&a, sw, sh, radius, false, false);
    let bg_small = Gray {
        width: small.width,
        height: small.height,
        data: a,
    };
    let mut out = vec![0u8; w as usize * h as usize];
    let f = factor as f64;
    out.par_chunks_mut(w as usize)
        .enumerate()
        .for_each(|(y, row)| {
            let sy = ((y as f64 + 0.5) / f - 0.5).clamp(0.0, (sh - 1) as f64);
            for (x, v) in row.iter_mut().enumerate() {
                let sx = ((x as f64 + 0.5) / f - 0.5).clamp(0.0, (sw - 1) as f64);
                *v = bg_small.sample_bilinear(sx, sy, 255);
            }
        });
    Gray {
        width: w,
        height: h,
        data: out,
    }
}

/// Divides the image by its estimated background and rescales, so the paper
/// reads as white everywhere and ink keeps its contrast to the local paper.
pub fn normalize_illumination(img: &Gray, text_height: Option<f64>) -> Gray {
    let bg = estimate_background(img, text_height);
    let data = img
        .data
        .par_iter()
        .zip(bg.data.par_iter())
        .map(|(&p, &b)| ((p as u32 * 255 + b as u32 / 2) / (b as u32).max(1)).min(255) as u8)
        .collect();
    Gray {
        width: img.width,
        height: img.height,
        data,
    }
}

/// Linear contrast stretch: the `low` quantile of the pixels maps to 0 and
/// the `high` quantile to 255. Low-contrast pages (faded print, grey ink on
/// grey paper) then reach the contrast Sauvola's `k = 0.34` expects; a page
/// that already spans black to white is unchanged.
pub fn stretch_contrast(img: &Gray, low: f64, high: f64) -> Gray {
    let mut hist = [0u64; 256];
    for &v in &img.data {
        hist[v as usize] += 1;
    }
    let n = img.data.len() as f64;
    let quantile = |q: f64| -> u8 {
        let target = (q * n).ceil() as u64;
        let mut acc = 0u64;
        for (i, &c) in hist.iter().enumerate() {
            acc += c;
            if acc >= target.max(1) {
                return i as u8;
            }
        }
        255
    };
    let (lo, hi) = (quantile(low), quantile(high));
    if hi <= lo.saturating_add(16) {
        // Nearly uniform (a blank page): stretching would amplify noise.
        return img.clone();
    }
    let scale = 255.0 / (hi - lo) as f64;
    let lut: Vec<u8> = (0..256)
        .map(|v| ((v as f64 - lo as f64) * scale).round().clamp(0.0, 255.0) as u8)
        .collect();
    Gray {
        width: img.width,
        height: img.height,
        data: img.data.par_iter().map(|&v| lut[v as usize]).collect(),
    }
}

/// The preprocessing every scanned page gets before binarization:
/// [`normalize_illumination`], then [`stretch_contrast`] from the 0.2 %
/// darkest pixel to the paper level (the 90 % quantile; text never covers
/// 10 % of a page).
pub fn prepare_page(img: &Gray, text_height: Option<f64>) -> Gray {
    stretch_contrast(&normalize_illumination(img, text_height), 0.002, 0.90)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shading_is_removed_and_ink_kept() {
        let (w, h) = (600u32, 400u32);
        let mut g = Gray::new(w, h);
        for y in 0..h {
            for x in 0..w {
                // Paper falls from 240 to 110 across the page.
                let paper = 240.0 - 130.0 * (x as f64 / w as f64);
                let ink = (y % 40 < 6) && (x % 30 < 4);
                g.set(
                    x,
                    y,
                    if ink {
                        (paper * 0.3) as u8
                    } else {
                        paper as u8
                    },
                );
            }
        }
        let n = normalize_illumination(&g, Some(8.0));
        // Paper is near white on both sides; ink stays dark.
        assert!(n.get(20, 20) > 240, "{}", n.get(20, 20));
        assert!(n.get(580, 20) > 240, "{}", n.get(580, 20));
        assert!(n.get(571, 1) < 100, "{}", n.get(571, 1));
        assert!(n.get(1, 1) < 100);
    }

    #[test]
    fn faded_print_is_stretched_to_full_contrast() {
        let mut g = Gray::filled(100, 100, 200);
        for y in 40..50 {
            for x in 10..90 {
                g.set(x, y, 150);
            }
        }
        let s = stretch_contrast(&g, 0.002, 0.9);
        assert_eq!((s.get(50, 45), s.get(5, 5)), (0, 255));
        let blank = Gray::filled(50, 50, 230);
        assert_eq!(stretch_contrast(&blank, 0.002, 0.9), blank);
    }
}
