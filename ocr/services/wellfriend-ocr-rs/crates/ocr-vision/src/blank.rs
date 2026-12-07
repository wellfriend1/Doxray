//! Blank-page detection (architecture §6.2): Sauvola thresholding (so a
//! photo of blank paper under uneven light still reads as white), speck
//! removal, then the share of ink. Under 0.5 % ink is blank, unless a real
//! mark is present: a short line of text ("this page intentionally left
//! blank") or a lone signature stays well under 0.5 % of a page, so any
//! component at least 0.8 % of the short side tall or wide also makes the
//! page non-blank. Solid round blobs in the outer 8 % of the page
//! (hole-punch shadows, under 4 % of the short side) and edge-to-edge scanner shadows are ignored.

use crate::binarize::{SauvolaParams, default_window, sauvola};
use crate::components::{Component, connected_components, despeckle};
use crate::illumination::{normalize_illumination, stretch_contrast};
use crate::image::Gray;

/// Ink share under which a page is blank.
pub const BLANK_INK: f64 = 0.005;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlankCheck {
    pub blank: bool,
    /// Ink share after speck removal and ignoring punch holes.
    pub ink_fraction: f64,
    /// Components large enough to be a mark.
    pub marks: usize,
}

fn is_punch_or_shadow(c: &Component, w: u32, h: u32) -> bool {
    let edge = 0.08;
    let b = c.bbox;
    let in_strip = (b.x1 as f64) <= edge * w as f64
        || (b.x0 as f64) >= (1.0 - edge) * w as f64
        || (b.y1 as f64) <= edge * h as f64
        || (b.y0 as f64) >= (1.0 - edge) * h as f64;
    // Punch holes are about 6 mm across (under 4 % of the short side).
    let roundish = (0.6..=1.6).contains(&(c.width() as f64 / c.height().max(1) as f64))
        && (c.width().max(c.height()) as f64) <= 0.04 * w.min(h) as f64;
    // Shadows along a scanner edge: thin and touching the border.
    let edge_shadow = (b.x0 == 0 || b.y0 == 0 || b.x1 == w || b.y1 == h)
        && (c.width() <= w / 50 || c.height() <= h / 50);
    (in_strip && roundish) || edge_shadow
}

/// Checks whether a greyscale page is blank.
///
/// Faint print (grey text on grey paper) can stay above Sauvola's local
/// threshold everywhere and read as blank. When the first check finds a
/// blank page but the illumination-flattened page still has a real dark
/// tail (its darkest 0.2 % at least [`FAINT_PRINT_DEPTH`] levels below the
/// paper, which sensor noise never reaches once the shading is divided
/// out), the check runs again on the contrast-stretched page.
pub fn check_blank(img: &Gray) -> BlankCheck {
    let first = check_blank_once(img);
    if !first.blank {
        return first;
    }
    let flat = normalize_illumination(img, None);
    let mut hist = [0u64; 256];
    for &v in &flat.data {
        hist[v as usize] += 1;
    }
    let n = flat.data.len() as u64;
    let quantile = |q: f64| -> i32 {
        let target = ((q * n as f64).ceil() as u64).max(1);
        let mut acc = 0u64;
        hist.iter()
            .position(|&c| {
                acc += c;
                acc >= target
            })
            .unwrap_or(255) as i32
    };
    if quantile(0.5) - quantile(0.002) < FAINT_PRINT_DEPTH {
        return first;
    }
    check_blank_once(&stretch_contrast(&flat, 0.002, 0.90))
}

/// Grey levels between the paper and the darkest 0.2 % of a flattened page
/// from which a page that reads blank is checked again for faint print.
pub const FAINT_PRINT_DEPTH: i32 = 48;

fn check_blank_once(img: &Gray) -> BlankCheck {
    let binary = sauvola(img, SauvolaParams::with_window(default_window(img)));
    let comps = connected_components(&binary);
    let clean = despeckle(&binary, &comps, 3);
    let comps = connected_components(&clean);
    let (w, h) = (img.width, img.height);
    let mark_size = ((w.min(h) as f64) * 0.008).max(6.0);
    let mut ink = 0u64;
    let mut marks = 0usize;
    for c in &comps.components {
        if is_punch_or_shadow(c, w, h) {
            continue;
        }
        ink += c.area as u64;
        if c.width().max(c.height()) as f64 >= mark_size {
            marks += 1;
        }
    }
    let ink_fraction = ink as f64 / (w as f64 * h as f64).max(1.0);
    BlankCheck {
        blank: ink_fraction < BLANK_INK && marks == 0,
        ink_fraction,
        marks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noisy_paper(w: u32, h: u32, seed: u64) -> Gray {
        let mut s = seed;
        let mut g = Gray::new(w, h);
        for y in 0..h {
            for x in 0..w {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                // Uneven light from 250 to 170 plus ±12 noise.
                let base = 250.0 - 80.0 * (x as f64 / w as f64) * (y as f64 / h as f64);
                let n = (s % 25) as f64 - 12.0;
                g.set(x, y, (base + n).clamp(0.0, 255.0) as u8);
            }
        }
        g
    }

    #[test]
    fn noisy_shaded_paper_with_punch_holes_is_blank() {
        let mut g = noisy_paper(850, 1100, 7);
        for &cy in &[300i32, 800] {
            for y in cy - 12..=cy + 12 {
                for x in 20..=44i32 {
                    if (x - 32).pow(2) + (y - cy).pow(2) <= 144 {
                        g.set(x as u32, y as u32, 40);
                    }
                }
            }
        }
        let r = check_blank(&g);
        assert!(r.blank, "{r:?}");
    }

    #[test]
    fn faint_grey_print_is_not_blank() {
        // Text at 143 on paper at 205 (a low-contrast scan): Sauvola alone
        // calls it paper.
        let mut g = Gray::filled(850, 1100, 205);
        for line in 0..12u32 {
            for k in 0..40u32 {
                for y in 150 + line * 60..170 + line * 60 {
                    for x in 100 + k * 16..110 + k * 16 {
                        g.set(x, y, 143);
                    }
                }
            }
        }
        assert!(check_blank_once(&g).blank, "Sauvola alone misses it");
        let r = check_blank(&g);
        assert!(!r.blank, "{r:?}");
        assert!(check_blank(&noisy_paper(850, 1100, 3)).blank);
    }

    #[test]
    fn one_short_line_of_text_is_not_blank() {
        let mut g = noisy_paper(850, 1100, 9);
        for k in 0..20u32 {
            for y in 540..556 {
                for x in 300 + k * 12..308 + k * 12 {
                    g.set(x, y, 30);
                }
            }
        }
        let r = check_blank(&g);
        assert!(r.ink_fraction < BLANK_INK && !r.blank, "{r:?}");
    }
}
