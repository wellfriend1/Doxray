//! Generative writer: the single-stroke font bent into a measured hand
//! (slant, size, width, stroke, spacing, wobble, joins) with per-glyph
//! jitter, so no letter is ever drawn twice the same way. `fit_hand` closes the
//! loop: it renders a calibration line, measures it with the same analyser
//! used on the writer's samples, and corrects the parameters until the two
//! agree.

use crate::analyze::*;
use crate::image::*;
use crate::strokefont::*;

#[derive(Clone, Debug)]
pub struct Hand {
    pub xh: f32,
    pub slant: f32,
    pub width_scale: f32,
    pub stroke: f32,
    pub gap_adjust: f32,
    pub word_gap: f32,
    pub wobble: f32,
    pub size_jitter: f32,
    pub rot_jitter: f32,
    pub pressure: f32,
    pub ink_gray: f32,
    pub join: f32,
}

impl Default for Hand {
    fn default() -> Hand {
        Hand { xh: 24.0, slant: 0.0, width_scale: 1.0, stroke: 2.2, gap_adjust: 0.0, word_gap: 0.0, wobble: 0.6, size_jitter: 0.04, rot_jitter: 1.5, pressure: 0.10, ink_gray: 0.12, join: 0.0 }
    }
}

/// Ink coverage 0..1 on a canvas (not yet on paper).
#[derive(Clone, Debug)]
pub struct Canvas {
    pub w: usize,
    pub h: usize,
    pub a: Vec<f32>,
}

impl Canvas {
    pub fn new(w: usize, h: usize) -> Canvas {
        Canvas { w, h, a: vec![0.0; w * h] }
    }
    /// A round-capped segment with radius changing from `r0` to `r1`.
    pub fn stamp_segment(&mut self, p: (f32, f32), q: (f32, f32), r0: f32, r1: f32) {
        let rmax = r0.max(r1) + 1.0;
        let x0 = (p.0.min(q.0) - rmax).floor().max(0.0) as usize;
        let x1 = ((p.0.max(q.0) + rmax).ceil() as isize).clamp(0, self.w as isize) as usize;
        let y0 = (p.1.min(q.1) - rmax).floor().max(0.0) as usize;
        let y1 = ((p.1.max(q.1) + rmax).ceil() as isize).clamp(0, self.h as isize) as usize;
        let (dx, dy) = (q.0 - p.0, q.1 - p.1);
        let len2 = (dx * dx + dy * dy).max(1e-6);
        for y in y0..y1 {
            for x in x0..x1 {
                let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                let t = (((fx - p.0) * dx + (fy - p.1) * dy) / len2).clamp(0.0, 1.0);
                let (cx, cy) = (p.0 + t * dx, p.1 + t * dy);
                let d = ((fx - cx) * (fx - cx) + (fy - cy) * (fy - cy)).sqrt();
                let r = r0 + (r1 - r0) * t;
                let cov = (r + 0.5 - d).clamp(0.0, 1.0);
                let i = y * self.w + x;
                if cov > self.a[i] {
                    self.a[i] = cov;
                }
            }
        }
    }
    pub fn stamp_polyline(&mut self, pts: &[(f32, f32)], radius: &dyn Fn(f32) -> f32) {
        let n = pts.len();
        if n == 0 {
            return;
        }
        if n == 1 {
            self.stamp_segment(pts[0], pts[0], radius(0.0), radius(0.0));
            return;
        }
        let mut total = 0.0;
        for i in 1..n {
            total += ((pts[i].0 - pts[i - 1].0).powi(2) + (pts[i].1 - pts[i - 1].1).powi(2)).sqrt();
        }
        let mut acc = 0.0;
        for i in 1..n {
            let seg = ((pts[i].0 - pts[i - 1].0).powi(2) + (pts[i].1 - pts[i - 1].1).powi(2)).sqrt();
            let t0 = acc / total.max(1e-6);
            acc += seg;
            let t1 = acc / total.max(1e-6);
            self.stamp_segment(pts[i - 1], pts[i], radius(t0), radius(t1));
        }
    }
    /// Paper-white page with this ink on it (ink gray level `ink`).
    pub fn on_paper(&self, ink: f32, paper: f32) -> Gray {
        let mut g = Gray::new(self.w, self.h, paper);
        for i in 0..self.a.len() {
            g.d[i] = paper * (1.0 - self.a[i]) + ink * self.a[i];
        }
        g
    }
}

pub(crate) fn catmull(p: &[(f32, f32)], per: usize) -> Vec<(f32, f32)> {
    if p.len() < 3 {
        return p.to_vec();
    }
    let mut o = Vec::new();
    for i in 0..p.len() - 1 {
        let p0 = p[i.saturating_sub(1)];
        let p1 = p[i];
        let p2 = p[i + 1];
        let p3 = p[(i + 2).min(p.len() - 1)];
        let seg = ((p2.0 - p1.0).powi(2) + (p2.1 - p1.1).powi(2)).sqrt();
        let n = if seg < 5.0 { 1 } else { per };
        for k in 0..n {
            let t = k as f32 / n as f32;
            let t2 = t * t;
            let t3 = t2 * t;
            let f = |a: f32, b: f32, c: f32, d: f32| 0.5 * ((2.0 * b) + (-a + c) * t + (2.0 * a - 5.0 * b + 4.0 * c - d) * t2 + (-a + 3.0 * b - 3.0 * c + d) * t3);
            o.push((f(p0.0, p1.0, p2.0, p3.0), f(p0.1, p1.1, p2.1, p3.1)));
        }
    }
    o.push(*p.last().unwrap());
    o
}

pub struct Rendered {
    pub canvas: Canvas,
    /// Baseline of the first line, in canvas pixels from the top.
    pub baseline: f32,
    pub line_pitch: f32,
    pub lines: usize,
    /// Characters the pen font has no shape for (drawn as nothing).
    pub missing: Vec<char>,
}

struct GlyphDraw {
    adv: f32,
    first: Option<(f32, f32)>,
    last: Option<(f32, f32)>,
}

fn draw_glyph(cv: &mut Canvas, hand: &Hand, ch: char, ox: f32, base: f32, rng: &mut Rng) -> Option<GlyphDraw> {
    let g = glyph(ch)?;
    let s = hand.xh / 100.0 * (1.0 + hand.size_jitter * rng.n()).max(0.7);
    let th = (hand.rot_jitter * rng.n()).to_radians();
    let (sn, cs) = th.sin_cos();
    let shear = hand.slant.to_radians().tan();
    let press = (1.0 + hand.pressure * rng.n()).clamp(0.6, 1.5);
    let ws = hand.width_scale;
    let pn = 0.012 * hand.xh;
    let mut first = None;
    let mut last = None;
    for (si, stroke) in g.strokes.iter().enumerate() {
        let sm = catmull(stroke, 6);
        let pts: Vec<(f32, f32)> = sm
            .iter()
            .map(|&(x, y)| {
                let ux = x * ws + y * shear;
                let uy = y;
                let rx = ux * cs - uy * sn;
                let ry = ux * sn + uy * cs;
                (ox + rx * s + pn * rng.n(), base - ry * s + pn * rng.n())
            })
            .collect();
        if si == 0 {
            first = pts.first().copied();
        }
        last = pts.last().copied();
        let rad = 0.5 * hand.stroke * press;
        let is_dot = sm.len() == 2 && ((sm[0].0 - sm[1].0).powi(2) + (sm[0].1 - sm[1].1).powi(2)) < 30.0;
        if is_dot {
            cv.stamp_segment(pts[0], pts[1], rad * 1.1, rad * 1.1);
        } else {
            cv.stamp_polyline(&pts, &|t: f32| rad * (0.78 + 0.34 * (std::f32::consts::PI * t).sin().max(0.0).sqrt()));
        }
    }
    Some(GlyphDraw { adv: g.adv * ws * s + hand.gap_adjust + 0.02 * hand.xh * rng.n(), first, last })
}

/// Writes `text` (newlines break lines; `max_width` wraps at spaces).
pub fn render_text(hand: &Hand, text: &str, seed: u64, max_width: Option<f32>) -> Rendered {
    let xh = hand.xh;
    let margin = (xh * 0.9).ceil();
    let asc = 2.0 * xh;
    let pitch = 3.1 * xh;
    // Split into lines (wrapping by an estimate of the advance).
    let est = |s: &str| -> f32 { s.chars().map(|c| glyph(c).map(|g| g.adv).unwrap_or(50.0) * hand.width_scale * xh / 100.0 + hand.gap_adjust + if c == ' ' { hand.word_gap } else { 0.0 }).sum() };
    let mut lines: Vec<String> = Vec::new();
    for para in text.split('\n') {
        match max_width {
            None => lines.push(para.to_string()),
            Some(mw) => {
                let mut cur = String::new();
                for word in para.split(' ') {
                    let trial = if cur.is_empty() { word.to_string() } else { format!("{cur} {word}") };
                    if est(&trial) > mw && !cur.is_empty() {
                        lines.push(std::mem::take(&mut cur));
                        cur = word.to_string();
                    } else {
                        cur = trial;
                    }
                }
                lines.push(cur);
            }
        }
    }
    let widest = lines.iter().map(|l| est(l)).fold(0.0, f32::max);
    let w = (widest * 1.35 + 2.0 * margin + 4.0 * xh) as usize;
    let h = (margin * 2.0 + asc + pitch * (lines.len().max(1) as f32 - 1.0) + 1.3 * xh) as usize;
    let mut cv = Canvas::new(w.max(8), h.max(8));
    let mut missing: Vec<char> = Vec::new();
    let mut wob_state = 0.0f32;
    let mut rng = Rng::new(seed);
    for (li, line) in lines.iter().enumerate() {
        let base0 = margin + asc + li as f32 * pitch;
        let mut x = margin;
        let mut prev: Option<(char, Option<(f32, f32)>)> = None;
        for ch in line.chars() {
            wob_state = 0.8 * wob_state + 0.6 * hand.wobble * rng.n();
            let base = base0 + wob_state;
            if ch == ' ' {
                x += 40.0 * hand.width_scale * xh / 100.0 + hand.gap_adjust + hand.word_gap;
                prev = None;
                continue;
            }
            match draw_glyph(&mut cv, hand, ch, x, base, &mut rng) {
                Some(gd) => {
                    if hand.join > 0.0 && ch.is_ascii_alphabetic() {
                        if let (Some((pc, Some(pl))), Some(nf)) = (&prev, gd.first) {
                            if pc.is_ascii_alphabetic() && rng.f() < hand.join {
                                let dist = ((pl.0 - nf.0).powi(2) + (pl.1 - nf.1).powi(2)).sqrt();
                                if dist < 1.1 * xh {
                                    let mid = ((pl.0 + nf.0) * 0.5, (pl.1 + nf.1) * 0.5 - 0.12 * xh);
                                    let r = 0.5 * hand.stroke * 0.85;
                                    cv.stamp_polyline(&[*pl, mid, nf], &|_| r);
                                }
                            }
                        }
                    }
                    prev = Some((ch, gd.last));
                    x += gd.adv;
                }
                None => {
                    if !missing.contains(&ch) {
                        missing.push(ch);
                    }
                    x += 40.0 * hand.width_scale * xh / 100.0;
                    prev = None;
                }
            }
        }
    }
    Rendered { canvas: cv, baseline: margin + asc, line_pitch: pitch, lines: lines.len(), missing }
}

/// Crops a canvas to the ink bounding box plus `pad` pixels.
pub fn crop_to_ink(cv: &Canvas, pad: usize) -> Canvas {
    let (mut x0, mut y0, mut x1, mut y1) = (cv.w, cv.h, 0usize, 0usize);
    for y in 0..cv.h {
        for x in 0..cv.w {
            if cv.a[y * cv.w + x] > 0.02 {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
            }
        }
    }
    if x1 <= x0 {
        return cv.clone();
    }
    let (x0, y0) = (x0.saturating_sub(pad), y0.saturating_sub(pad));
    let (x1, y1) = ((x1 + pad).min(cv.w), (y1 + pad).min(cv.h));
    let mut o = Canvas::new(x1 - x0, y1 - y0);
    for y in y0..y1 {
        for x in x0..x1 {
            o.a[(y - y0) * o.w + (x - x0)] = cv.a[y * cv.w + x];
        }
    }
    o
}

/// The calibration line: ascenders, descenders, round and straight letters.
pub const CALIBRATION: &str = "the quick brown fox jumps over a lazy dog and pigs fly";

/// Style of a hand as the analyser sees it (render, threshold, measure).
pub fn measure_hand(hand: &Hand, seed: u64) -> Option<Style> {
    let r = render_text(hand, CALIBRATION, seed, None);
    let cv = crop_to_ink(&r.canvas, (hand.xh * 0.5) as usize + 2);
    let g = cv.on_paper(hand.ink_gray, 0.95);
    analyze_line(&g)
}

/// Analysis by synthesis: adjusts the hand until a rendered calibration line
/// measures like the target style.
pub fn fit_hand(target: &Style, iterations: usize) -> Hand {
    let mut hand = Hand {
        xh: target.xheight,
        slant: target.slant_deg,
        stroke: target.stroke.max(1.2),
        ink_gray: target.ink_gray.clamp(0.0, 0.5),
        wobble: (target.wobble * target.xheight).clamp(0.0, 3.0),
        word_gap: (target.word_gap - 0.5 * target.xheight).max(0.0),
        ..Default::default()
    };
    for it in 0..iterations {
        // Average a few seeds to damp the jitter in the measurement.
        let mut got: Vec<Style> = Vec::new();
        for k in 0..3u64 {
            if let Some(s) = measure_hand(&hand, 1000 + it as u64 * 7 + k) {
                got.push(s);
            }
        }
        let Some(g) = average_styles(&got) else { break };
        let damp = if it == 0 { 1.0 } else { 0.8 };
        hand.xh *= ((target.xheight / g.xheight).clamp(0.7, 1.4) - 1.0) * damp + 1.0;
        hand.slant += (target.slant_deg - g.slant_deg) * damp;
        hand.stroke *= ((target.stroke / g.stroke).clamp(0.6, 1.7) - 1.0) * damp + 1.0;
        let wt = target.comp_w / target.xheight;
        let wg = g.comp_w / g.xheight;
        hand.width_scale *= ((wt / wg.max(0.01)).clamp(0.75, 1.3) - 1.0) * damp + 1.0;
        hand.width_scale = hand.width_scale.clamp(0.6, 1.8);
        hand.gap_adjust += (target.char_gap - g.char_gap) * 0.7 * damp;
        hand.gap_adjust = hand.gap_adjust.clamp(-0.25 * target.xheight, 0.8 * target.xheight);
        hand.word_gap += (target.word_gap - g.word_gap) * 0.7 * damp;
        hand.word_gap = hand.word_gap.clamp(0.0, 3.0 * target.xheight);
        if target.comp_rate < g.comp_rate * 0.9 {
            hand.join = (hand.join + 0.2).min(1.0);
        } else if target.comp_rate > g.comp_rate * 1.1 {
            hand.join = (hand.join - 0.2).max(0.0);
        }
    }
    hand.ink_gray = target.ink_gray.clamp(0.0, 0.6);
    hand
}
