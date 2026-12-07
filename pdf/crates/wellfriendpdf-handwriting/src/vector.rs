//! Vector output of the generative pen: the strokes themselves, as polylines
//! in page units, for sources that are vector (Type 3 fonts, stroke or ink
//! annotations) so the new writing stays crisp at any zoom. Also the online
//! trajectory a learned stroke model is trained on.

use crate::image::Rng;
use crate::strokefont::glyph;
use crate::synth::{catmull, Hand};

pub struct Ink {
    /// Pen strokes in pixels: x to the right, y down, baseline at `baseline`.
    pub strokes: Vec<Vec<(f32, f32)>>,
    pub width: f32,
    pub baseline: f32,
    /// Pen width the hand uses, in the same units.
    pub stroke_width: f32,
}

/// Writes one line of `text` with `hand` as strokes. Same placement, slant,
/// size and jitter model as the raster pen (`synth::render_text`).
pub fn text_strokes(hand: &Hand, text: &str, seed: u64) -> Ink {
    let xh = hand.xh;
    let mut rng = Rng::new(seed);
    let base0 = 2.0 * xh;
    let mut x = 0.0f32;
    let mut wob = 0.0f32;
    let mut strokes = Vec::new();
    for ch in text.chars() {
        wob = 0.8 * wob + 0.6 * hand.wobble * rng.n();
        let base = base0 + wob;
        if ch == ' ' {
            x += 40.0 * hand.width_scale * xh / 100.0 + hand.gap_adjust + hand.word_gap;
            continue;
        }
        let g = match glyph(ch) {
            Some(g) => g,
            None => {
                x += 40.0 * hand.width_scale * xh / 100.0;
                continue;
            }
        };
        let s = xh / 100.0 * (1.0 + hand.size_jitter * rng.n()).max(0.7);
        let th = (hand.rot_jitter * rng.n()).to_radians();
        let (sn, cs) = th.sin_cos();
        let shear = hand.slant.to_radians().tan();
        let ws = hand.width_scale;
        let pn = 0.012 * xh;
        for stroke in &g.strokes {
            let sm = catmull(stroke, 6);
            let pts: Vec<(f32, f32)> = sm
                .iter()
                .map(|&(px, py)| {
                    let ux = px * ws + py * shear;
                    let rx = ux * cs - py * sn;
                    let ry = ux * sn + py * cs;
                    (x + rx * s + pn * rng.n(), base - ry * s + pn * rng.n())
                })
                .collect();
            strokes.push(pts);
        }
        x += g.adv * ws * s + hand.gap_adjust + 0.02 * xh * rng.n();
    }
    Ink { strokes, width: x, baseline: base0, stroke_width: hand.stroke }
}

/// SVG path data (`M x y L x y ...`) for the strokes, translated by `(dx, dy)` and scaled by `scale`.
pub fn to_svg_path(ink: &Ink, dx: f32, dy: f32, scale: f32) -> String {
    let mut d = String::new();
    for s in &ink.strokes {
        for (i, p) in s.iter().enumerate() {
            d.push_str(&format!("{}{:.2} {:.2} ", if i == 0 { "M" } else { "L" }, dx + p.0 * scale, dy + p.1 * scale));
        }
    }
    d.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strokes_cover_the_text_and_stay_on_the_baseline() {
        let hand = Hand::default();
        let ink = text_strokes(&hand, "hello world", 3);
        assert!(ink.strokes.len() >= 10);
        assert!(ink.width > 5.0 * hand.xh);
        let low = ink.strokes.iter().flatten().map(|p| p.1).fold(f32::MIN, f32::max);
        assert!(low < ink.baseline + 2.0 * hand.xh);
        assert!(to_svg_path(&ink, 0.0, 0.0, 1.0).starts_with('M'));
    }
}
