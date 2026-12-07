//! The shipped writer: a per-writer library of the writer's own letters,
//! cut from aligned lines of their ink, and a synthesiser that writes new
//! text by choosing samples with a Viterbi pass (join compatibility, no
//! repeats, real over generated) and placing them with the writer's spacing,
//! size and baseline statistics. Letters the samples do not cover come from
//! the generative pen font fitted to the same writer, and are reported as
//! "low coverage".

use crate::align::*;
use crate::analyze::*;
use crate::image::*;
use crate::strokefont::glyph;
use crate::synth::*;

#[derive(Clone, Debug)]
pub struct Sample {
    pub ch: char,
    pub w: usize,
    pub h: usize,
    /// Ink coverage 0..255 of the patch.
    pub a: Vec<u8>,
    /// Patch top-left relative to the sample origin (left cut at the baseline), in source pixels.
    pub ox: f32,
    pub oy: f32,
    /// Cut-to-cut width in source pixels.
    pub cutw: f32,
    /// Height (relative to the baseline, downward positive) at which ink touches the left / right cut; NaN when it does not.
    pub left_y: f32,
    pub right_y: f32,
    /// x-height of the line the sample came from.
    pub xh: f32,
    /// False for samples drawn by the generative pen font.
    pub real: bool,
    /// 0..1: how cleanly the sample was cut (empty columns at the cuts, a width typical for the letter).
    pub quality: f32,
}

#[derive(Clone, Debug)]
pub struct Library {
    pub xh: f32,
    pub slant: f32,
    pub stroke: f32,
    pub ink: f32,
    pub paper: f32,
    pub paper_noise: f32,
    /// Extra space between words beyond the two letter bearings, in pixels.
    pub word_extra: f32,
    pub bearing: f32,
    pub wobble: f32,
    pub hand: Hand,
    pub samples: Vec<Sample>,
    pub style: Style,
    /// Mean alignment confidence over the training lines.
    pub align_confidence: f32,
}

fn alpha_of(g: f32, paper: f32, ink: f32) -> f32 {
    let a = ((paper - g) / (paper - ink).max(0.05)).clamp(0.0, 1.0);
    if a < 0.10 {
        0.0
    } else {
        (a - 0.10) / 0.90
    }
}

impl Library {
    /// Learns a writer from lines of ink and their transcripts. Two passes:
    /// the first aligns with the pen font's prior letter widths, the second
    /// with the writer's own average letter widths from the first.
    pub fn learn(lines: &[(Gray, String)]) -> Result<Library, String> {
        let mut pass = run_pass(lines, None);
        if pass.styles.is_empty() {
            return Err("no usable line in the writing sample".into());
        }
        // Expectation-maximisation: the writer's own median letter widths guide the next alignment.
        for _ in 0..2 {
            let pri = median_priors(&pass);
            let next = run_pass(lines, Some(&pri));
            if next.samples.len() + 4 >= pass.samples.len() {
                pass = next;
            } else {
                break;
            }
        }
        // Quality: a sample whose width is far from the writer's median width for that letter is probably cut wrong.
        {
            let mut widths: Vec<Vec<f32>> = vec![Vec::new(); 128];
            for s in &pass.samples {
                if (s.ch as usize) < 128 {
                    widths[s.ch as usize].push(s.cutw / s.xh);
                }
            }
            for w in widths.iter_mut() {
                w.sort_by(|a, b| a.partial_cmp(b).unwrap());
            }
            for s in pass.samples.iter_mut() {
                if (s.ch as usize) < 128 && widths[s.ch as usize].len() >= 3 {
                    let w = &widths[s.ch as usize];
                    let med = w[w.len() / 2].max(0.05);
                    let r = ((s.cutw / s.xh) / med).max(0.05).ln().abs();
                    s.quality *= (-1.5 * r).exp();
                }
            }
        }
        let st: Vec<Style> = pass.styles.iter().map(|s| s.0.clone()).collect();
        let style = average_styles(&st).ok_or("could not measure the writing style")?;
        let mut hand = fit_hand(&style, 4);
        let xh = style.xheight;
        let bearing = (0.5 * style.char_gap).clamp(0.0, 0.6 * xh);
        let mut gaps_xh: Vec<f32> = Vec::new();
        for (_, lxh, gs) in &pass.styles {
            for g in gs {
                gaps_xh.push(g / lxh);
            }
        }
        gaps_xh.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let gap_ink = if gaps_xh.is_empty() { 0.6 * xh } else { gaps_xh[gaps_xh.len() / 2] * xh };
        let word_extra = (gap_ink - 2.0 * bearing).max(0.12 * xh);
        // Generative fallback: width from the measured line widths, spacing from the measured gaps.
        if pass.pred > 0.0 && pass.span > 0.0 {
            hand.width_scale = (pass.span / pass.pred).clamp(0.55, 1.8);
            hand.gap_adjust = 0.0;
            hand.word_gap = (gap_ink - 40.0 * hand.width_scale * hand.xh / 100.0).max(0.0);
        }
        let paper_noise = if pass.nn > 10.0 {
            let m = pass.ns / pass.nn;
            ((pass.ns2 / pass.nn - m * m).max(0.0) as f32).sqrt()
        } else {
            0.0
        };
        let conf = pass.conf.clone();
        let mut lib = Library {
            xh,
            slant: style.slant_deg,
            stroke: style.stroke,
            ink: style.ink_gray,
            paper: style.paper_gray,
            paper_noise,
            word_extra,
            bearing,
            wobble: style.wobble,
            hand,
            samples: pass.samples,
            style,
            align_confidence: conf.iter().sum::<f32>() / conf.len().max(1) as f32,
        };
        lib.add_generated();
        lib.score_against_pen();
        Ok(lib)
    }

    /// Re-scores every real sample by how much it looks like the letter it is labelled as, judged
    /// against the pen font's drawing of that letter (blurred maps, so style differences do not
    /// matter but a half letter, two merged letters or a wrong cut do).
    fn score_against_pen(&mut self) {
        let gsigs: Vec<(char, Vec<f32>)> = self.samples.iter().filter(|s| !s.real).map(|s| (s.ch, signature(s))).collect();
        for s in self.samples.iter_mut().filter(|s| s.real) {
            let sg = signature(s);
            let best = gsigs.iter().filter(|(c, _)| *c == s.ch).map(|(_, g)| similarity(&sg, g)).fold(None, |m: Option<f32>, v| Some(m.map_or(v, |x| x.max(v))));
            if let Some(sim) = best {
                s.quality = (sim * (0.5 + 0.5 * s.quality)).clamp(0.0, 1.0);
            }
        }
    }

    /// Adds three variants of every printable ASCII character drawn by the fitted
    /// generative hand: the fallback for letters without a good real sample, and the
    /// reference each real sample is scored against.
    fn add_generated(&mut self) {
        for code in 0x21u32..0x7f {
            let c = char::from_u32(code).unwrap();
            let g = match glyph(c) {
                Some(g) => g,
                None => continue,
            };
            for v in 0..3u64 {
                let r = render_text(&self.hand, &c.to_string(), 900 + code as u64 * 7 + v, None);
                let cv = &r.canvas;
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
                    continue;
                }
                let (w, h) = (x1 - x0, y1 - y0);
                let mut a = vec![0u8; w * h];
                for y in y0..y1 {
                    for x in x0..x1 {
                        a[(y - y0) * w + (x - x0)] = (cv.a[y * cv.w + x].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                    }
                }
                let margin = (self.hand.xh * 0.9).ceil();
                let adv = g.adv * self.hand.width_scale * self.hand.xh / 100.0 + self.hand.gap_adjust;
                self.samples.push(Sample {
                    ch: c,
                    w,
                    h,
                    a,
                    ox: x0 as f32 - margin,
                    oy: y0 as f32 - r.baseline,
                    cutw: adv.max(2.0),
                    left_y: f32::NAN,
                    right_y: f32::NAN,
                    xh: self.hand.xh,
                    real: false,
                    quality: 0.5,
                });
            }
        }
    }

    /// Distinct non-space characters of `text` with no real sample from the writer.
    pub fn low_coverage(&self, text: &str) -> Vec<char> {
        let mut v: Vec<char> = Vec::new();
        for c in text.chars() {
            if c.is_whitespace() || v.contains(&c) {
                continue;
            }
            if !self.samples.iter().any(|s| s.ch == c && s.real) {
                v.push(c);
            }
        }
        v
    }

    /// Characters with real samples, and how many variants each has.
    pub fn coverage(&self) -> Vec<(char, usize)> {
        let mut m: Vec<(char, usize)> = Vec::new();
        for s in self.samples.iter().filter(|s| s.real) {
            match m.iter_mut().find(|e| e.0 == s.ch) {
                Some(e) => e.1 += 1,
                None => m.push((s.ch, 1)),
            }
        }
        m.sort();
        m
    }

    // ---- serialisation -------------------------------------------------

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut o: Vec<u8> = b"WHWL2".to_vec();
        let f = |o: &mut Vec<u8>, v: f32| o.extend_from_slice(&v.to_le_bytes());
        let u = |o: &mut Vec<u8>, v: u32| o.extend_from_slice(&v.to_le_bytes());
        for v in [self.xh, self.slant, self.stroke, self.ink, self.paper, self.paper_noise, self.word_extra, self.bearing, self.wobble, self.align_confidence] {
            f(&mut o, v);
        }
        let h = &self.hand;
        for v in [h.xh, h.slant, h.width_scale, h.stroke, h.gap_adjust, h.word_gap, h.wobble, h.size_jitter, h.rot_jitter, h.pressure, h.ink_gray, h.join] {
            f(&mut o, v);
        }
        let s = &self.style;
        for v in [s.slant_deg, s.xheight, s.baseline, s.top, s.bottom, s.stroke, s.char_gap, s.word_gap, s.comp_w, s.comp_h, s.asc, s.desc, s.density, s.comp_rate, s.wobble, s.ink_gray, s.paper_gray, s.ink_extent] {
            f(&mut o, v);
        }
        for v in s.dir {
            f(&mut o, v);
        }
        u(&mut o, self.samples.len() as u32);
        for s in self.samples.iter().filter(|s| s.real) {
            // Generated samples are rebuilt on load.
            u(&mut o, s.ch as u32);
            u(&mut o, s.w as u32);
            u(&mut o, s.h as u32);
            for v in [s.ox, s.oy, s.cutw, s.left_y, s.right_y, s.xh, s.quality] {
                f(&mut o, v);
            }
            o.extend_from_slice(&s.a);
        }
        // Patch the count to the number of real samples written.
        let real = self.samples.iter().filter(|s| s.real).count() as u32;
        let pos = 5 + 4 * (10 + 12 + 18 + 8);
        o[pos..pos + 4].copy_from_slice(&real.to_le_bytes());
        o
    }

    pub fn from_bytes(b: &[u8]) -> Option<Library> {
        if b.len() < 5 || &b[..5] != b"WHWL2" {
            return None;
        }
        let mut p = 5usize;
        let mut f = || -> Option<f32> {
            let v = f32::from_le_bytes(b.get(p..p + 4)?.try_into().ok()?);
            p += 4;
            Some(v)
        };
        let mut head = [0f32; 10];
        for v in head.iter_mut() {
            *v = f()?;
        }
        let mut hv = [0f32; 12];
        for v in hv.iter_mut() {
            *v = f()?;
        }
        let mut sv = [0f32; 18];
        for v in sv.iter_mut() {
            *v = f()?;
        }
        let mut dir = [0f32; 8];
        for v in dir.iter_mut() {
            *v = f()?;
        }
        let nsamp = f32::from_le_bytes(b.get(p..p + 4)?.try_into().ok()?).to_bits() as usize;
        let mut p2 = p + 4;
        let rd_u = |p: &mut usize| -> Option<u32> {
            let v = u32::from_le_bytes(b.get(*p..*p + 4)?.try_into().ok()?);
            *p += 4;
            Some(v)
        };
        let rd_f = |p: &mut usize| -> Option<f32> {
            let v = f32::from_le_bytes(b.get(*p..*p + 4)?.try_into().ok()?);
            *p += 4;
            Some(v)
        };
        let mut samples = Vec::new();
        for _ in 0..nsamp {
            let ch = char::from_u32(rd_u(&mut p2)?)?;
            let w = rd_u(&mut p2)? as usize;
            let h = rd_u(&mut p2)? as usize;
            let ox = rd_f(&mut p2)?;
            let oy = rd_f(&mut p2)?;
            let cutw = rd_f(&mut p2)?;
            let left_y = rd_f(&mut p2)?;
            let right_y = rd_f(&mut p2)?;
            let xh = rd_f(&mut p2)?;
            let quality = rd_f(&mut p2)?;
            let a = b.get(p2..p2 + w * h)?.to_vec();
            p2 += w * h;
            samples.push(Sample { ch, w, h, a, ox, oy, cutw, left_y, right_y, xh, real: true, quality });
        }
        let hand = Hand { xh: hv[0], slant: hv[1], width_scale: hv[2], stroke: hv[3], gap_adjust: hv[4], word_gap: hv[5], wobble: hv[6], size_jitter: hv[7], rot_jitter: hv[8], pressure: hv[9], ink_gray: hv[10], join: hv[11] };
        let style = Style {
            slant_deg: sv[0],
            xheight: sv[1],
            baseline: sv[2],
            top: sv[3],
            bottom: sv[4],
            stroke: sv[5],
            char_gap: sv[6],
            word_gap: sv[7],
            comp_w: sv[8],
            comp_h: sv[9],
            asc: sv[10],
            desc: sv[11],
            density: sv[12],
            dir,
            comp_rate: sv[13],
            wobble: sv[14],
            ink_gray: sv[15],
            paper_gray: sv[16],
            ink_extent: sv[17],
        };
        let mut lib = Library { xh: head[0], slant: head[1], stroke: head[2], ink: head[3], paper: head[4], paper_noise: head[5], word_extra: head[6], bearing: head[7], wobble: head[8], align_confidence: head[9], hand, samples, style };
        lib.add_generated();
        Some(lib)
    }
}

const SG_W: usize = 22;
const SG_H: usize = 27;

/// A blurred, x-height-normalised ink map of a sample around its origin and baseline.
fn signature(s: &Sample) -> Vec<f32> {
    let u = 0.1 * s.xh;
    let mut g = vec![0f32; SG_W * SG_H];
    for j in 0..s.h {
        for i in 0..s.w {
            let a = s.a[j * s.w + i] as f32 / 255.0;
            if a <= 0.0 {
                continue;
            }
            let x = (s.ox + i as f32 + 0.5) / u + 4.0;
            let y = (s.oy + j as f32 + 0.5) / u + 18.0;
            let (cx, cy) = (x.floor() as isize, y.floor() as isize);
            if cx >= 0 && cy >= 0 && (cx as usize) < SG_W && (cy as usize) < SG_H {
                g[cy as usize * SG_W + cx as usize] += a;
            }
        }
    }
    // Separable [1 2 1] blur, twice.
    for _ in 0..1 {
        let mut t = g.clone();
        for y in 0..SG_H {
            for x in 0..SG_W {
                let l = if x > 0 { g[y * SG_W + x - 1] } else { 0.0 };
                let r = if x + 1 < SG_W { g[y * SG_W + x + 1] } else { 0.0 };
                t[y * SG_W + x] = 0.25 * l + 0.5 * g[y * SG_W + x] + 0.25 * r;
            }
        }
        let mut o = t.clone();
        for y in 0..SG_H {
            for x in 0..SG_W {
                let u2 = if y > 0 { t[(y - 1) * SG_W + x] } else { 0.0 };
                let d = if y + 1 < SG_H { t[(y + 1) * SG_W + x] } else { 0.0 };
                o[y * SG_W + x] = 0.25 * u2 + 0.5 * t[y * SG_W + x] + 0.25 * d;
            }
        }
        g = o;
    }
    let n = g.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-6);
    for v in g.iter_mut() {
        *v /= n;
    }
    g
}

/// Cosine similarity of two signatures, best over small horizontal shifts (a letter's left bearing differs between hands).
fn similarity(a: &[f32], b: &[f32]) -> f32 {
    let mut best = 0f32;
    for dx in -3isize..=3 {
        let mut s = 0f32;
        for y in 0..SG_H {
            for x in 0..SG_W {
                let bx = x as isize + dx;
                if bx >= 0 && (bx as usize) < SG_W {
                    s += a[y * SG_W + x] * b[y * SG_W + bx as usize];
                }
            }
        }
        best = best.max(s);
    }
    best
}

fn median_priors(pass: &Pass) -> [f32; 128] {
    let mut w: Vec<Vec<f32>> = vec![Vec::new(); 128];
    for &(c, x) in &pass.cw {
        if (c as usize) < 128 {
            w[c as usize].push(x);
        }
    }
    let mut pri = [0f32; 128];
    for c in 0..128usize {
        let prior = crate::strokefont::prior_width(c as u8 as char);
        w[c].sort_by(|a, b| a.partial_cmp(b).unwrap());
        pri[c] = match w[c].len() {
            0 => prior * 0.5,
            1 => 0.5 * w[c][0] + 0.25 * prior,
            n => w[c][n / 2],
        };
    }
    pri
}

struct Pass {
    samples: Vec<Sample>,
    styles: Vec<(Style, f32, Vec<f32>)>,
    conf: Vec<f32>,
    ns: f64,
    ns2: f64,
    nn: f64,
    /// Total ink span of the lines and what the pen font would need for the same text at width scale 1.
    span: f32,
    pred: f32,
    /// (character, cut width in 1/50 x-height)
    cw: Vec<(char, f32)>,
}

fn run_pass(lines: &[(Gray, String)], priors: Option<&[f32; 128]>) -> Pass {
    let mut p = Pass { samples: vec![], styles: vec![], conf: vec![], ns: 0.0, ns2: 0.0, nn: 0.0, span: 0.0, pred: 0.0, cw: vec![] };
    for (g, text) in lines {
        let radius = ((g.h as f32 * 0.5) as usize).clamp(6, 40);
        let m = adaptive_threshold(g, radius, 0.08);
        let style = match analyze_line_mask(g, &m) {
            Some(s) => s,
            None => continue,
        };
        let lm = match line_metrics(&m) {
            Some(l) => l,
            None => continue,
        };
        let shear = style.slant_deg.to_radians().tan();
        let al = match align_line(&m, text, shear, lm.baseline, lm.xheight, priors.map(|a| &a[..])) {
            Some(a) => a,
            None => continue,
        };
        p.conf.push(al.confidence);
        let md = m.dilate(2);
        let far = m.dilate(5);
        for i in 0..g.d.len() {
            if !far.d[i] {
                p.ns += g.d[i] as f64;
                p.ns2 += (g.d[i] as f64) * (g.d[i] as f64);
                p.nn += 1.0;
            }
        }
        if let (Some(f), Some(l)) = (al.cuts.first(), al.cuts.last()) {
            p.span += l.x1 - f.x0;
            let mut pred = 0.0;
            for c in text.chars() {
                pred += if c.is_whitespace() { 40.0 } else { glyph(c).map(|g| g.adv).unwrap_or(50.0) } * lm.xheight / 100.0;
            }
            p.pred += pred;
        }
        for c in &al.cuts {
            p.cw.push((c.ch, (c.x1 - c.x0) / lm.xheight * 50.0));
            let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0usize, 0usize);
            let (mut ly, mut lc, mut ry, mut rc) = (0f32, 0f32, 0f32, 0f32);
            for y in 0..g.h {
                let dxs = (y as f32 - lm.baseline) * shear;
                for x in 0..g.w {
                    let xs = x as f32 + dxs;
                    if xs >= c.x0 && xs < c.x1 && md.get(x, y) {
                        x0 = x0.min(x);
                        x1 = x1.max(x + 1);
                        y0 = y0.min(y);
                        y1 = y1.max(y + 1);
                        if m.get(x, y) {
                            if xs < c.x0 + 1.5 {
                                ly += y as f32 - lm.baseline;
                                lc += 1.0;
                            }
                            if xs >= c.x1 - 1.5 {
                                ry += y as f32 - lm.baseline;
                                rc += 1.0;
                            }
                        }
                    }
                }
            }
            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            let (w, h) = (x1 - x0, y1 - y0);
            let cutw = c.x1 - c.x0;
            if cutw < 0.15 * lm.xheight || cutw > 3.2 * lm.xheight || (w as f32) > 4.0 * lm.xheight {
                continue;
            }
            let mut a = vec![0u8; w * h];
            for y in y0..y1 {
                let dxs = (y as f32 - lm.baseline) * shear;
                for x in x0..x1 {
                    let xs = x as f32 + dxs;
                    if xs >= c.x0 && xs < c.x1 && md.get(x, y) {
                        a[(y - y0) * w + (x - x0)] = (alpha_of(g.get(x, y), style.paper_gray, style.ink_gray) * 255.0 + 0.5) as u8;
                    }
                }
            }
            p.samples.push(Sample {
                ch: c.ch,
                w,
                h,
                a,
                ox: x0 as f32 - c.x0,
                oy: y0 as f32 - lm.baseline,
                cutw,
                left_y: if lc > 0.0 { ly / lc } else { f32::NAN },
                right_y: if rc > 0.0 { ry / rc } else { f32::NAN },
                xh: lm.xheight,
                real: true,
                quality: (1.0 - 0.5 * (c.ld + c.rd)).clamp(0.0, 1.0),
            });
        }
        p.styles.push((style, lm.xheight, al.word_gaps.clone()));
    }
    p
}

// ---- synthesis ---------------------------------------------------------

#[derive(Clone, Debug)]
pub struct SynthOptions {
    /// Size multiplier on the writer's own x-height.
    pub size: f32,
    /// Letter spacing multiplier (1.0 = the writer's own).
    pub spacing: f32,
    /// Strength of per-letter jitter (0 = none, 1 = the writer's level).
    pub jitter: f32,
    pub seed: u64,
    /// Absolute x-height in pixels; overrides `size` when set (editing a page at its own scale).
    pub target_xh: Option<f32>,
    /// Samples cut less cleanly than this (0..1) are left out; the letter is then drawn by the generative pen.
    pub min_quality: f32,
}

impl Default for SynthOptions {
    fn default() -> Self {
        SynthOptions { size: 1.0, spacing: 1.0, jitter: 1.0, seed: 1, target_xh: None, min_quality: 0.7 }
    }
}

pub struct Line {
    pub cov: Canvas,
    /// Row of the baseline in the canvas, and the column where the first letter's origin sits.
    pub baseline: f32,
    pub origin_x: f32,
    pub xh: f32,
    /// Characters that came from the generative pen font (no real sample).
    pub generated: Vec<char>,
    /// Characters nothing could draw.
    pub unsupported: Vec<char>,
    pub chosen: usize,
    /// How many of the placed letters came from the generative pen.
    pub generated_count: usize,
}

fn join_cost(prev: &Sample, cur: &Sample) -> f32 {
    match (prev.right_y.is_nan(), cur.left_y.is_nan()) {
        (false, false) => 2.0 * (prev.right_y / prev.xh - cur.left_y / cur.xh).abs(),
        (true, true) => 0.0,
        _ => 0.35,
    }
}

fn select(lib: &Library, chars: &[(char, bool)], rng: &mut Rng, min_q: f32) -> Vec<Option<usize>> {
    // chars: (ch, joinable_with_previous)
    let cands: Vec<Vec<usize>> = chars
        .iter()
        .map(|&(c, _)| {
            let good: Vec<usize> = lib.samples.iter().enumerate().filter(|(_, s)| s.ch == c && s.real && s.quality >= min_q).map(|(i, _)| i).collect();
            if !good.is_empty() {
                return good;
            }
            let gen: Vec<usize> = lib.samples.iter().enumerate().filter(|(_, s)| s.ch == c && !s.real).map(|(i, _)| i).collect();
            if !gen.is_empty() {
                return gen;
            }
            lib.samples.iter().enumerate().filter(|(_, s)| s.ch == c).map(|(i, _)| i).collect()
        })
        .collect();
    let n = chars.len();
    let mut out: Vec<Option<usize>> = vec![None; n];
    // Viterbi over runs of consecutive letters that have candidates.
    let mut i = 0;
    while i < n {
        if cands[i].is_empty() {
            i += 1;
            continue;
        }
        let mut j = i;
        while j + 1 < n && !cands[j + 1].is_empty() {
            j += 1;
        }
        // best[k][c] = (cost, back)
        let mut best: Vec<Vec<(f32, usize)>> = Vec::new();
        for k in i..=j {
            let mut row = Vec::new();
            for &ci in &cands[k] {
                let s = &lib.samples[ci];
                let unary = rng.f() * 0.6 + if s.real { (1.0 - s.quality) * 3.5 } else { 6.0 };
                if k == i {
                    row.push((unary, 0));
                } else {
                    let mut b = (f32::MAX, 0usize);
                    for (pi, &pc) in cands[k - 1].iter().enumerate() {
                        let ps = &lib.samples[pc];
                        let mut c = best[k - 1 - i][pi].0;
                        if chars[k].1 {
                            c += join_cost(ps, s);
                        }
                        if pc == ci {
                            c += 3.0;
                        }
                        if c < b.0 {
                            b = (c, pi);
                        }
                    }
                    row.push((b.0 + unary, b.1));
                }
            }
            best.push(row);
        }
        let mut bi = 0;
        let mut bc = f32::MAX;
        for (ci, &(c, _)) in best[j - i].iter().enumerate() {
            if c < bc {
                bc = c;
                bi = ci;
            }
        }
        let mut idx = bi;
        for k in (i..=j).rev() {
            out[k] = Some(cands[k][idx]);
            idx = best[k - i][idx].1;
        }
        i = j + 1;
    }
    out
}

/// Adds `s` scaled by `sc` to the coverage canvas with its patch top-left at
/// `(px, py)` (sub-pixel, bilinear), keeping the larger coverage.
fn blit(cv: &mut Canvas, s: &Sample, px: f32, py: f32, sc: f32) {
    let x0 = px.floor().max(0.0) as isize;
    let y0 = py.floor().max(0.0) as isize;
    let x1 = ((px + s.w as f32 * sc).ceil() as isize + 1).min(cv.w as isize);
    let y1 = ((py + s.h as f32 * sc).ceil() as isize + 1).min(cv.h as isize);
    for y in y0..y1 {
        let sy = (y as f32 + 0.5 - py) / sc - 0.5;
        for x in x0..x1 {
            let sx = (x as f32 + 0.5 - px) / sc - 0.5;
            if sx < -1.0 || sy < -1.0 || sx > s.w as f32 || sy > s.h as f32 {
                continue;
            }
            let (fx, fy) = (sx.floor(), sy.floor());
            let (tx, ty) = (sx - fx, sy - fy);
            let get = |xx: isize, yy: isize| -> f32 {
                if xx < 0 || yy < 0 || xx >= s.w as isize || yy >= s.h as isize {
                    0.0
                } else {
                    s.a[yy as usize * s.w + xx as usize] as f32 / 255.0
                }
            };
            let (ix, iy) = (fx as isize, fy as isize);
            let v = get(ix, iy) * (1.0 - tx) * (1.0 - ty) + get(ix + 1, iy) * tx * (1.0 - ty) + get(ix, iy + 1) * (1.0 - tx) * ty + get(ix + 1, iy + 1) * tx * ty;
            let i = y as usize * cv.w + x as usize;
            if v > cv.a[i] {
                cv.a[i] = v;
            }
        }
    }
}

/// Writes one line of `text` in the writer's hand.
pub fn synthesize(lib: &Library, text: &str, opt: &SynthOptions) -> Line {
    let mut rng = Rng::new(opt.seed);
    let xh = opt.target_xh.unwrap_or(lib.xh * opt.size);
    // Flatten to (char, joinable) over non-space characters.
    let mut chars: Vec<(char, bool)> = Vec::new();
    let mut prev_space = true;
    for c in text.chars() {
        if c.is_whitespace() {
            prev_space = true;
            continue;
        }
        chars.push((c, !prev_space));
        prev_space = false;
    }
    let pick = select(lib, &chars, &mut rng, opt.min_quality);
    struct Placed {
        si: usize,
        x: f32,
        dy: f32,
        sc: f32,
        joined: bool,
    }
    let mut placed: Vec<Placed> = Vec::new();
    let mut unsupported: Vec<char> = Vec::new();
    let mut generated: Vec<char> = Vec::new();
    let mut x = 0.0f32;
    let mut wob = 0.0f32;
    let ratio = xh / lib.xh;
    let bearing = lib.bearing * ratio;
    let mut ci = 0usize;
    let mut at_word_start = true;
    let mut prev_i: Option<usize> = None;
    let chars_all: Vec<char> = text.chars().collect();
    let mut k = 0usize;
    while k < chars_all.len() {
        let c = chars_all[k];
        if c.is_whitespace() {
            if !at_word_start {
                x += bearing;
            }
            x += lib.word_extra * ratio * opt.spacing;
            at_word_start = true;
            prev_i = None;
            k += 1;
            continue;
        }
        if at_word_start {
            x += bearing;
        }
        match pick[ci] {
            Some(si) => {
                let s = &lib.samples[si];
                if !s.real && !generated.contains(&c) {
                    generated.push(c);
                }
                let sc = xh / s.xh * (1.0 + 0.015 * opt.jitter * rng.n());
                wob = 0.7 * wob + 0.4 * lib.wobble * opt.jitter * rng.n() * 0.35;
                let dx = 0.012 * xh * opt.jitter * rng.n();
                let joined = prev_i.is_some() && !at_word_start && chars[ci].1;
                placed.push(Placed { si, x: x + dx, dy: wob, sc, joined });
                x += s.cutw * sc * opt.spacing;
                prev_i = Some(si);
            }
            None => {
                if !unsupported.contains(&c) {
                    unsupported.push(c);
                }
                x += 0.45 * xh;
                prev_i = None;
            }
        }
        at_word_start = false;
        ci += 1;
        // Word end: next char is whitespace or end.
        if k + 1 >= chars_all.len() || chars_all[k + 1].is_whitespace() {
            x += bearing;
        }
        k += 1;
    }
    // Canvas extents.
    let (mut top, mut bot) = (0.0f32, 0.0f32);
    let (mut left, mut right) = (0.0f32, x);
    for p in &placed {
        let s = &lib.samples[p.si];
        top = top.min(s.oy * p.sc + p.dy);
        bot = bot.max((s.oy + s.h as f32) * p.sc + p.dy);
        left = left.min(p.x + s.ox * p.sc);
        right = right.max(p.x + (s.ox + s.w as f32) * p.sc);
    }
    let pad = 4.0f32;
    let w = (right - left + 2.0 * pad).ceil() as usize + 1;
    let h = (bot - top + 2.0 * pad).ceil() as usize + 1;
    let mut cv = Canvas::new(w.max(2), h.max(2));
    let base = pad - top;
    let org = pad - left;
    let mut prev_end: Option<(f32, f32)> = None;
    for p in &placed {
        let s = &lib.samples[p.si];
        blit(&mut cv, s, org + p.x + s.ox * p.sc, base + p.dy + s.oy * p.sc, p.sc);
        // Bezier join between stubs that do not quite meet.
        if p.joined && !s.left_y.is_nan() {
            if let Some((ex, ey)) = prev_end {
                let (lx, ly) = (org + p.x, base + p.dy + s.left_y * p.sc);
                let d = ((ex - lx).powi(2) + (ey - ly).powi(2)).sqrt();
                if d > 1.2 && d < 1.2 * xh {
                    let r = 0.5 * lib.stroke * ratio * 0.9;
                    let mid = ((ex + lx) * 0.5, (ey + ly) * 0.5 + 0.05 * xh);
                    cv.stamp_polyline(&[(ex, ey), mid, (lx, ly)], &|_| r);
                }
            }
        }
        prev_end = if s.right_y.is_nan() { None } else { Some((org + p.x + s.cutw * p.sc, base + p.dy + s.right_y * p.sc)) };
    }
    let chosen = placed.len();
    let generated_count = placed.iter().filter(|p| !lib.samples[p.si].real).count();
    Line { cov: cv, baseline: base, origin_x: org, xh, generated, unsupported, chosen, generated_count }
}

impl Line {
    /// The line on a paper-coloured page, with the paper noise of the source.
    pub fn on_paper(&self, lib: &Library, noise_seed: u64) -> Gray {
        let mut g = self.cov.on_paper(lib.ink, lib.paper);
        if lib.paper_noise > 0.0 {
            let mut r = Rng::new(noise_seed);
            for v in g.d.iter_mut() {
                *v = (*v + lib.paper_noise * r.n()).clamp(0.0, 1.0);
            }
        }
        g
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines() -> Vec<(Gray, String)> {
        let hand = Hand { xh: 26.0, slant: 8.0, ..Default::default() };
        ["pack my box with five dozen liquor jugs", "the quick brown fox jumps over a lazy dog"]
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let r = render_text(&hand, t, 10 + i as u64, None);
                (crop_to_ink(&r.canvas, 14).on_paper(0.1, 0.95), t.to_string())
            })
            .collect()
    }

    #[test]
    fn saved_writer_loads_back_with_every_field() {
        let lib = Library::learn(&lines()).unwrap();
        let back = Library::from_bytes(&lib.to_bytes()).unwrap();
        let real = |l: &Library| -> Vec<Sample> { l.samples.iter().filter(|s| s.real).cloned().collect() };
        let (a, b) = (real(&lib), real(&back));
        assert_eq!(a.len(), b.len());
        for (x, y) in a.iter().zip(b.iter()) {
            assert_eq!((x.ch, x.w, x.h), (y.ch, y.w, y.h));
            assert_eq!(x.a, y.a);
            for (p, q) in [(x.ox, y.ox), (x.oy, y.oy), (x.cutw, y.cutw), (x.xh, y.xh), (x.quality, y.quality)] {
                assert_eq!(p, q);
            }
            assert_eq!(x.left_y.is_nan(), y.left_y.is_nan());
        }
        assert_eq!(lib.xh, back.xh);
        assert_eq!(lib.word_extra, back.word_extra);
        assert!(Library::from_bytes(b"nope").is_none());
    }

    #[test]
    fn writing_is_deterministic_per_seed_and_reports_what_is_missing() {
        let lib = Library::learn(&lines()).unwrap();
        let opt = SynthOptions { seed: 5, ..Default::default() };
        let one = synthesize(&lib, "the lazy fox", &opt);
        let two = synthesize(&lib, "the lazy fox", &opt);
        assert_eq!(one.cov.a, two.cov.a);
        assert!(one.cov.a.iter().filter(|&&v| v > 0.5).count() > 200);
        assert!(lib.low_coverage("the lazy fox").is_empty());
        assert_eq!(lib.low_coverage("quiz 7"), vec!['7']);
        let other = synthesize(&lib, "the lazy fox", &SynthOptions { seed: 6, ..Default::default() });
        assert_ne!(one.cov.a, other.cov.a, "a different seed writes a different line");
    }
}
