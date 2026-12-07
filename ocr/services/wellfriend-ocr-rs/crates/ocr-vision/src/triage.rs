//! Born-digital triage (architecture §6.1). A PDF page's text layer explains
//! the page when all three hold:
//!
//! 1. it has at least 50 characters;
//! 2. under 5 % of its glyphs are unreadable (no Unicode mapping, U+FFFD or
//!    private use);
//! 3. the text-only render covers at least 85 % of the full render's ink.
//!
//! Check 3 compares two renders of the same page at the same size: the full
//! page and only its visible glyphs (`ocr_raster::PdfDocument::render_text_only`
//! draws every glyph outline that is not invisible text, and nothing else).
//! Text-only ink is dilated by one pixel so anti-aliasing differences
//! between the two rasterizers do not count as missing ink.
//!
//! When no text-only render is available, [`coverage_from_word_boxes`]
//! approximates check 3 by the share of the full render's ink inside the
//! text layer's word boxes.

use ocr_core::BoxN;

use crate::image::{Binary, Gray};
use crate::ink::InkMap;

pub const MIN_CHARS: usize = 50;
pub const MAX_UNREADABLE: f64 = 0.05;
pub const MIN_INK_COVERAGE: f64 = 0.85;
/// Grey level at or below which a pixel of a clean render is ink.
pub const RENDER_INK_LEVEL: u8 = 160;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TriageDecision {
    pub born_digital: bool,
    pub chars: usize,
    pub unreadable_share: f64,
    /// Share of the full render's ink the text explains (0 when the page has no ink).
    pub ink_coverage: f64,
    /// Which check failed first, if any.
    pub failed: Option<TriageCheck>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TriageCheck {
    TooFewChars,
    UnreadableGlyphs,
    InkCoverage,
}

/// Whether a character counts as an unreadable glyph.
pub fn is_unreadable_char(c: char) -> bool {
    let u = c as u32;
    c == '\u{FFFD}' || (0xE000..=0xF8FF).contains(&u) || (0xF0000..=0x10FFFF).contains(&u)
}

fn render_ink(img: &Gray) -> Binary {
    Binary {
        width: img.width,
        height: img.height,
        data: img
            .data
            .iter()
            .map(|&v| (v <= RENDER_INK_LEVEL) as u8)
            .collect(),
    }
}

/// Check 3 from two renders of equal size.
pub fn coverage_from_renders(full: &Gray, text_only: &Gray) -> f64 {
    assert_eq!(
        (full.width, full.height),
        (text_only.width, text_only.height),
        "renders differ in size"
    );
    let full_ink = render_ink(full);
    let text_ink = render_ink(text_only).dilate(1);
    let total = full_ink.ink_count();
    if total == 0 {
        return 0.0;
    }
    let covered = full_ink
        .data
        .iter()
        .zip(&text_ink.data)
        .filter(|(a, b)| **a != 0 && **b != 0)
        .count() as u64;
    covered as f64 / total as f64
}

/// Check 3 approximated from word boxes on the full render.
pub fn coverage_from_word_boxes(full: &Gray, words: &[BoxN]) -> f64 {
    let full_ink = render_ink(full);
    let total = full_ink.ink_count();
    if total == 0 {
        return 0.0;
    }
    // Paint the word boxes, then count full-render ink inside them.
    let mut inside = Binary::new(full.width, full.height);
    for b in words {
        let p = b.expand(0.02).to_pixels(full.width, full.height);
        for y in p.y0..p.y1 {
            let w = full.width as usize;
            inside.data[y as usize * w + p.x0 as usize..y as usize * w + p.x1 as usize].fill(1);
        }
    }
    let covered = full_ink
        .data
        .iter()
        .zip(&inside.data)
        .filter(|(a, b)| **a != 0 && **b != 0)
        .count() as u64;
    covered as f64 / total as f64
}

/// Applies the three checks.
pub fn decide(text: &str, unreadable_glyphs: usize, ink_coverage: f64) -> TriageDecision {
    let chars = text.chars().filter(|c| !c.is_whitespace()).count();
    let unreadable = unreadable_glyphs + text.chars().filter(|&c| is_unreadable_char(c)).count();
    let glyphs = chars.max(1) + unreadable_glyphs;
    let unreadable_share = unreadable as f64 / glyphs as f64;
    let failed = if chars < MIN_CHARS {
        Some(TriageCheck::TooFewChars)
    } else if unreadable_share >= MAX_UNREADABLE {
        Some(TriageCheck::UnreadableGlyphs)
    } else if ink_coverage < MIN_INK_COVERAGE {
        Some(TriageCheck::InkCoverage)
    } else {
        None
    };
    TriageDecision {
        born_digital: failed.is_none(),
        chars,
        unreadable_share,
        ink_coverage,
        failed,
    }
}

/// Ink coverage helper for callers holding an [`InkMap`] of the full render.
pub fn ink_share_inside(ink: &InkMap, boxes: &[BoxN]) -> f64 {
    let total = ink.total() as f64;
    if total == 0.0 {
        return 0.0;
    }
    (boxes
        .iter()
        .map(|b| ink.ink_in(ink.pixels(b)) as f64)
        .sum::<f64>()
        / total)
        .min(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_apply_in_order() {
        let text = "The quick brown fox jumps over the lazy dog, again and again and again.";
        assert!(decide(text, 0, 0.95).born_digital);
        assert_eq!(
            decide("short", 0, 1.0).failed,
            Some(TriageCheck::TooFewChars)
        );
        assert_eq!(
            decide(text, 10, 1.0).failed,
            Some(TriageCheck::UnreadableGlyphs)
        );
        let garbled: String = text
            .chars()
            .map(|c| if c == 'e' { '\u{E001}' } else { c })
            .collect();
        assert_eq!(
            decide(&garbled, 0, 1.0).failed,
            Some(TriageCheck::UnreadableGlyphs)
        );
        assert_eq!(decide(text, 0, 0.2).failed, Some(TriageCheck::InkCoverage));
    }

    #[test]
    fn coverage_counts_full_ink_under_text() {
        let mut full = Gray::new(100, 40);
        let mut text = Gray::new(100, 40);
        for y in 10..20 {
            for x in 10..60 {
                full.set(x, y, 0);
                if x < 50 {
                    text.set(x, y, 0);
                }
            }
        }
        // 40 of 50 columns are text, plus one dilation column.
        let c = coverage_from_renders(&full, &text);
        assert!((c - 41.0 / 50.0).abs() < 1e-9, "{c}");
        let boxes = [BoxN::new(0.1, 0.25, 0.5, 0.5)];
        let approx = coverage_from_word_boxes(&full, &boxes);
        assert!(approx > 0.75 && approx < 0.9, "{approx}");
        assert_eq!(
            coverage_from_renders(&Gray::new(10, 10), &Gray::new(10, 10)),
            0.0
        );
    }
}
