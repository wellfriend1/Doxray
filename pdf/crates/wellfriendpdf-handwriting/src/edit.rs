//! Editing a handwritten page: erase the old ink inside an edit box with a
//! texture-aware fill, then write the new text in the writer's hand on the
//! same baseline and at the same size. Only pixels inside the box are ever
//! written; every pixel outside is returned exactly as it came in.

use crate::analyze::*;
use crate::concat::*;
use crate::image::*;

/// The region to rewrite: rows `y0..y1`, and columns `x0..x1` measured on the
/// row `pivot_y` and sheared by `shear` (tan of the writing slant) elsewhere,
/// so a word of slanted writing can be cut out along its own slant without
/// touching the neighbouring words. `shear = 0` gives an ordinary rectangle.
#[derive(Clone, Copy, Debug)]
pub struct EditBox {
    pub x0: usize,
    pub y0: usize,
    pub x1: usize,
    pub y1: usize,
    pub shear: f32,
    pub pivot_y: f32,
}

impl EditBox {
    pub fn rect(x0: usize, y0: usize, x1: usize, y1: usize) -> EditBox {
        EditBox { x0, y0, x1, y1, shear: 0.0, pivot_y: 0.0 }
    }
    pub fn contains(&self, x: usize, y: usize) -> bool {
        if y < self.y0 || y >= self.y1 {
            return false;
        }
        let xs = x as f32 + (y as f32 - self.pivot_y) * self.shear;
        xs >= self.x0 as f32 && xs < self.x1 as f32
    }
    /// Axis-aligned bounds of the region, clipped to a page.
    pub fn bounds(&self, w: usize, h: usize) -> (usize, usize, usize, usize) {
        let ya = self.y0 as f32 - self.pivot_y;
        let yb = self.y1 as f32 - self.pivot_y;
        let (da, db) = (ya * self.shear, yb * self.shear);
        let lo = (self.x0 as f32 - da.max(db)).floor().max(0.0) as usize;
        let hi = ((self.x1 as f32 - da.min(db)).ceil().max(0.0) as usize).min(w);
        (lo.min(w), self.y0.min(h), hi, self.y1.min(h))
    }
}

#[derive(Clone, Debug)]
pub struct EditOptions {
    pub seed: u64,
    pub jitter: f32,
    pub spacing: f32,
    /// Pixels added around detected ink before erasing (covers blur and bleed).
    pub erase_margin: usize,
    /// x-height of the writing already on the page, when the host knows it.
    pub xheight: Option<f32>,
    /// See `SynthOptions::min_quality`.
    pub min_quality: f32,
}

impl Default for EditOptions {
    fn default() -> Self {
        EditOptions { seed: 1, jitter: 1.0, spacing: 1.0, erase_margin: 3, xheight: None, min_quality: 0.7 }
    }
}

pub struct EditResult {
    pub page: Gray,
    pub target_xh: f32,
    /// The new text was shrunk to fit the box width.
    pub shrunk: bool,
    /// New ink reached the box edge and was cut there (make the box taller or wider).
    pub clipped: bool,
    pub generated: Vec<char>,
    pub unsupported: Vec<char>,
    pub erased_px: usize,
}

/// Replaces the pixels of `g` under `ink` with background: a low-frequency
/// fill from the surrounding paper (normalised convolution) plus fine texture
/// transplanted from real background pixels nearby.
pub fn inpaint(g: &Gray, ink: &Mask, seed: u64) -> Gray {
    let (w, h) = (g.w, g.h);
    let mut known = Gray::new(w, h, 0.0);
    let mut gk = Gray::new(w, h, 0.0);
    for i in 0..w * h {
        if !ink.d[i] {
            known.d[i] = 1.0;
            gk.d[i] = g.d[i];
        }
    }
    let fill_at = |r: usize| -> (Gray, Gray) { (gk.blur_box(r), known.blur_box(r)) };
    let radii = [4usize, 12, 40];
    let fills: Vec<(Gray, Gray)> = radii.iter().map(|&r| fill_at(r)).collect();
    let mut known_vals: Vec<f32> = (0..w * h).filter(|&i| !ink.d[i]).map(|i| g.d[i]).collect();
    known_vals.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let paper = if known_vals.is_empty() { 1.0 } else { known_vals[known_vals.len() / 2] };
    let low_at = |i: usize| -> f32 {
        for (gb, wb) in &fills {
            if wb.d[i] > 0.04 {
                return gb.d[i] / wb.d[i];
            }
        }
        paper
    };
    // Residual texture of known pixels.
    let mut res = vec![0f32; w * h];
    let mut var = 0f64;
    let mut nv = 0f64;
    for i in 0..w * h {
        if !ink.d[i] {
            let l = if fills[0].1.d[i] > 0.04 { fills[0].0.d[i] / fills[0].1.d[i] } else { paper };
            res[i] = g.d[i] - l;
            var += (res[i] as f64).powi(2);
            nv += 1.0;
        }
    }
    let sigma = if nv > 0.0 { (var / nv).sqrt() as f32 } else { 0.0 };
    let mut rng = Rng::new(seed ^ 0xA5A5);
    let mut out = g.clone();
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            if !ink.d[i] {
                continue;
            }
            let low = low_at(i);
            let mut r = None;
            for _ in 0..12 {
                let dx = (rng.f() * 25.0) as isize - 12;
                let dy = (rng.f() * 25.0) as isize - 12;
                let (nx, ny) = (x as isize + dx, y as isize + dy);
                if nx >= 0 && ny >= 0 && (nx as usize) < w && (ny as usize) < h && !ink.d[ny as usize * w + nx as usize] {
                    r = Some(res[ny as usize * w + nx as usize]);
                    break;
                }
            }
            out.d[i] = (low + r.unwrap_or(sigma * rng.n())).clamp(0.0, 1.0);
        }
    }
    out
}

/// Erases the ink in `bx` and writes `text` there in the writer's hand.
pub fn edit_region(page: &Gray, bx: &EditBox, text: &str, lib: &Library, opt: &EditOptions) -> Result<EditResult, String> {
    let (x0, y0, x1, y1) = bx.bounds(page.w, page.h);
    if x1 <= x0 + 4 || y1 <= y0 + 4 {
        return Err("the edit box is empty or outside the page".into());
    }
    let (bw, bh) = (x1 - x0, y1 - y0);
    let crop = page.crop(x0, y0, x1, y1);
    let radius = ((bh as f32 * 0.5) as usize).clamp(6, 40);
    let m_all = adaptive_threshold(&crop, radius, 0.06);
    // Pixels of the region; ink outside it (neighbouring words) is kept out of the fill sources.
    let mut inside = Mask::new(bw, bh);
    for y in 0..bh {
        for x in 0..bw {
            inside.d[y * bw + x] = bx.contains(x0 + x, y0 + y);
        }
    }
    let mut m = Mask::new(bw, bh);
    for i in 0..bw * bh {
        m.d[i] = m_all.d[i] && inside.d[i];
    }
    let old = line_metrics(&m);
    let own = m.dilate(opt.erase_margin);
    // Unknown for the fill: own ink plus the ink of neighbours outside the region.
    let mut unknown = own.clone();
    for i in 0..bw * bh {
        if m_all.d[i] && !inside.d[i] {
            unknown.d[i] = true;
        }
    }
    let mut foreign_halo = Mask::new(bw, bh);
    for i in 0..bw * bh {
        foreign_halo.d[i] = m_all.d[i] && !inside.d[i];
    }
    let foreign_halo = foreign_halo.dilate(opt.erase_margin);
    let mut unknown = unknown;
    for i in 0..bw * bh {
        if foreign_halo.d[i] {
            unknown.d[i] = true;
        }
    }
    let erased_px = own.count();
    let mut bg = inpaint(&crop, &unknown, opt.seed);
    // Only the region's own ink is replaced; everything else in the region keeps its pixels.
    for i in 0..bw * bh {
        if !own.d[i] {
            bg.d[i] = crop.d[i];
        }
    }
    // Geometry of the writing being replaced.
    let (mut baseline, mut xh, mut left) = (bh as f32 * 0.72, (bh as f32 * 0.28).max(6.0), 2.0f32);
    if let Some(lm) = old {
        if lm.xheight >= 0.12 * bh as f32 && lm.xheight <= 0.65 * bh as f32 {
            baseline = lm.baseline;
            xh = lm.xheight;
        }
        // Left edge of the old ink.
        'o: for x in 0..bw {
            for y in 0..bh {
                if m.get(x, y) {
                    left = (x as f32 - 1.0).max(1.0);
                    break 'o;
                }
            }
        }
    }
    if let Some(v) = opt.xheight {
        xh = v;
    }
    let sopt = |xh: f32| SynthOptions { size: 1.0, spacing: opt.spacing, jitter: opt.jitter, seed: opt.seed, target_xh: Some(xh), min_quality: opt.min_quality };
    let mut line = synthesize(lib, text, &sopt(xh));
    let avail = bw as f32 - left - 2.0;
    let need = line.cov.w as f32 - line.origin_x;
    let mut shrunk = false;
    if need > avail && avail > 8.0 {
        let k = (avail / need).clamp(0.45, 1.0);
        xh *= k;
        line = synthesize(lib, text, &sopt(xh));
        shrunk = true;
    }
    // Ink colour relative to the paper of this page.
    let mut pv: Vec<f32> = bg.d.clone();
    pv.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let paper = pv[pv.len() / 2].max(0.05);
    let ink_level = if m.count() > 30 {
        let (mut s, mut n) = (0f32, 0f32);
        for i in 0..m.d.len() {
            if m.d[i] {
                s += crop.d[i];
                n += 1.0;
            }
        }
        (s / n).min(paper * 0.9)
    } else {
        lib.ink * paper / lib.paper.max(0.05)
    };
    let dark = (1.0 - ink_level / paper).clamp(0.0, 1.0);
    let sx = left.round() as isize - line.origin_x.round() as isize;
    let sy = baseline.round() as isize - line.baseline.round() as isize;
    let mut out = bg;
    let mut clipped = false;
    for cy in 0..line.cov.h {
        for cx in 0..line.cov.w {
            let a = line.cov.a[cy * line.cov.w + cx];
            if a <= 0.0 {
                continue;
            }
            let (px, py) = (cx as isize + sx, cy as isize + sy);
            if px < 0 || py < 0 || px >= bw as isize || py >= bh as isize || !inside.d[py as usize * bw + px as usize] {
                if a > 0.15 {
                    clipped = true;
                }
                continue;
            }
            let i = py as usize * bw + px as usize;
            out.d[i] = (out.d[i] * (1.0 - a * dark)).clamp(0.0, 1.0);
        }
    }
    let mut res = page.clone();
    for y in 0..bh {
        for x in 0..bw {
            if inside.d[y * bw + x] {
                res.d[(y0 + y) * page.w + x0 + x] = out.d[y * bw + x];
            }
        }
    }
    Ok(EditResult { page: res, target_xh: xh, shrunk, clipped, generated: line.generated, unsupported: line.unsupported, erased_px })
}

/// Number of pixels that differ between two pages outside the box.
pub fn diff_outside(a: &Gray, b: &Gray, bx: &EditBox) -> usize {
    if a.w != b.w || a.h != b.h {
        return usize::MAX;
    }
    let mut n = 0;
    for y in 0..a.h {
        for x in 0..a.w {
            if !bx.contains(x, y) && a.d[y * a.w + x] != b.d[y * b.w + x] {
                n += 1;
            }
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth::*;

    fn page_and_lib() -> (Gray, Library) {
        let hand = Hand { xh: 26.0, slant: 6.0, ..Default::default() };
        let train: Vec<(Gray, String)> = ["pack my box with five dozen liquor jugs", "the quick brown fox jumps over a lazy dog"]
            .iter()
            .enumerate()
            .map(|(i, t)| (crop_to_ink(&render_text(&hand, t, 10 + i as u64, None).canvas, 14).on_paper(0.1, 0.95), t.to_string()))
            .collect();
        let lib = Library::learn(&train).unwrap();
        let mut page = crop_to_ink(&render_text(&hand, "the quick brown fox", 77, None).canvas, 20).on_paper(0.1, 0.95);
        let mut r = Rng::new(3);
        for v in page.d.iter_mut() {
            *v = (*v + 0.01 * r.n()).clamp(0.0, 1.0);
        }
        (page, lib)
    }

    #[test]
    fn only_pixels_inside_the_region_change_and_the_old_ink_goes() {
        let (page, lib) = page_and_lib();
        let bx = EditBox::rect(page.w / 3, 0, page.w * 2 / 3, page.h);
        let res = edit_region(&page, &bx, "slow", &lib, &EditOptions::default()).unwrap();
        assert_eq!(diff_outside(&page, &res.page, &bx), 0, "pixels outside the region must be identical");
        let inside_changed = (0..page.h).flat_map(|y| (0..page.w).map(move |x| (x, y))).filter(|&(x, y)| bx.contains(x, y) && res.page.get(x, y) != page.get(x, y)).count();
        assert!(inside_changed > 100);
        // Erase only: no old ink is left in the region.
        let erased = edit_region(&page, &bx, "", &lib, &EditOptions::default()).unwrap();
        let left = (0..page.h).flat_map(|y| (0..page.w).map(move |x| (x, y))).filter(|&(x, y)| bx.contains(x, y) && page.get(x, y) < 0.6 && erased.page.get(x, y) < 0.8).count();
        let had = (0..page.h).flat_map(|y| (0..page.w).map(move |x| (x, y))).filter(|&(x, y)| bx.contains(x, y) && page.get(x, y) < 0.6).count();
        assert!(had > 200 && (left as f32) < 0.02 * had as f32, "left {left} of {had}");
    }

    #[test]
    fn a_slanted_region_leaves_the_neighbouring_pixels_alone() {
        let (page, lib) = page_and_lib();
        let bx = EditBox { x0: page.w / 3, y0: 0, x1: page.w * 2 / 3, y1: page.h, shear: 0.1, pivot_y: page.h as f32 * 0.7 };
        let res = edit_region(&page, &bx, "cat", &lib, &EditOptions::default()).unwrap();
        assert_eq!(diff_outside(&page, &res.page, &bx), 0);
    }

    #[test]
    fn an_empty_box_is_an_error() {
        let (page, lib) = page_and_lib();
        assert!(edit_region(&page, &EditBox::rect(10, 10, 12, 12), "x", &lib, &EditOptions::default()).is_err());
    }
}
