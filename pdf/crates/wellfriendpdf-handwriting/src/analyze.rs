//! Measuring a hand: line bands, baseline and x-height, slant, stroke width,
//! spacing, joining and a style feature vector. Everything here works on a
//! crop of one text line and needs no transcript.

use crate::image::*;

#[derive(Clone, Copy, Debug)]
pub struct LineMetrics {
    pub top: f32,
    pub bottom: f32,
    pub baseline: f32,
    pub xheight: f32,
}

pub fn row_profile(m: &Mask) -> Vec<f32> {
    (0..m.h).map(|y| (0..m.w).filter(|&x| m.get(x, y)).count() as f32).collect()
}

fn smooth(p: &[f32], r: usize) -> Vec<f32> {
    let n = p.len();
    (0..n)
        .map(|i| {
            let a = i.saturating_sub(r);
            let b = (i + r + 1).min(n);
            p[a..b].iter().sum::<f32>() / (b - a) as f32
        })
        .collect()
}

/// Text-line bands (y ranges) of a block, by row projection.
pub fn detect_lines(m: &Mask) -> Vec<(usize, usize)> {
    let p = smooth(&row_profile(m), 1);
    let mx = p.iter().cloned().fold(0.0, f32::max);
    if mx <= 0.0 {
        return vec![];
    }
    let thr = mx * 0.05;
    let mut bands: Vec<(usize, usize)> = Vec::new();
    let mut start: Option<usize> = None;
    for (y, &v) in p.iter().enumerate() {
        if v > thr {
            if start.is_none() {
                start = Some(y);
            }
        } else if let Some(s) = start.take() {
            bands.push((s, y));
        }
    }
    if let Some(s) = start {
        bands.push((s, p.len()));
    }
    // Merge bands split by a thin gap (dots, accents) and drop specks.
    let mut out: Vec<(usize, usize)> = Vec::new();
    for b in bands {
        if let Some(last) = out.last_mut() {
            let gap = b.0 - last.1;
            let hh = (last.1 - last.0).max(b.1 - b.0);
            if gap * 4 < hh {
                last.1 = b.1;
                continue;
            }
        }
        out.push(b);
    }
    out.retain(|b| b.1 - b.0 >= 8);
    out
}

pub fn line_metrics(m: &Mask) -> Option<LineMetrics> {
    let p = smooth(&row_profile(m), 1);
    let mx = p.iter().cloned().fold(0.0, f32::max);
    if mx <= 0.0 {
        return None;
    }
    let thr = mx * 0.03;
    let top = p.iter().position(|&v| v > thr)?;
    let bottom = p.iter().rposition(|&v| v > thr)? + 1;
    let hh = bottom - top;
    if hh < 6 {
        return None;
    }
    let k = (hh / 12).max(2);
    let mean = |a: isize, b: isize| -> f32 {
        let a = a.max(0) as usize;
        let b = (b.max(0) as usize).min(p.len());
        if b <= a {
            0.0
        } else {
            p[a..b].iter().sum::<f32>() / (b - a) as f32
        }
    };
    let ki = k as isize;
    // Baseline: the strongest dense-above, sparse-below edge in the lower part.
    let mut best = (f32::MIN, bottom);
    let lo = top + hh * 3 / 10;
    for y in lo..bottom {
        let yi = y as isize;
        let e = mean(yi - ki, yi) - mean(yi, yi + ki);
        if e > best.0 {
            best = (e, y);
        }
    }
    let baseline = best.1 as f32;
    // x-height top: the strongest sparse-above, dense-below edge above it.
    let mut bt = (f32::MIN, top);
    let hi = (baseline as usize).saturating_sub(k + 1);
    for y in top..hi.max(top + 1) {
        let yi = y as isize;
        let e = mean(yi, yi + ki) - mean(yi - ki, yi);
        if e > bt.0 {
            bt = (e, y);
        }
    }
    let xh = baseline - bt.1 as f32;
    if xh < 3.0 {
        return None;
    }
    Some(LineMetrics { top: top as f32, bottom: bottom as f32, baseline, xheight: xh })
}

/// Shears a mask so that strokes leaning right by `slant_deg` become vertical.
/// Returns the new mask and the x offset added to every column.
pub fn deshear(m: &Mask, slant_deg: f32, ref_y: f32) -> (Mask, isize) {
    let t = slant_deg.to_radians().tan();
    let mut minx = isize::MAX;
    let mut maxx = isize::MIN;
    let mut pts: Vec<(isize, usize)> = Vec::new();
    for y in 0..m.h {
        let dx = ((y as f32 - ref_y) * t).round() as isize;
        for x in 0..m.w {
            if m.get(x, y) {
                let nx = x as isize + dx;
                minx = minx.min(nx);
                maxx = maxx.max(nx);
                pts.push((nx, y));
            }
        }
    }
    if pts.is_empty() {
        return (Mask::new(1, m.h), 0);
    }
    let w = (maxx - minx + 1) as usize;
    let mut o = Mask::new(w, m.h);
    for (nx, y) in pts {
        o.d[y * w + (nx - minx) as usize] = true;
    }
    (o, -minx)
}

/// Writing slant in degrees (positive: leaning right) by sharpening of the
/// column projection under a shear.
pub fn estimate_slant(m: &Mask, ref_y: f32) -> f32 {
    let mut pts: Vec<(f32, f32)> = Vec::new();
    for y in 0..m.h {
        for x in 0..m.w {
            if m.get(x, y) {
                pts.push((x as f32, y as f32 - ref_y));
            }
        }
    }
    if pts.len() < 20 {
        return 0.0;
    }
    let score = |deg: f32| -> f32 {
        let t = deg.to_radians().tan();
        let mut hist = vec![0f32; m.w + m.h * 2 + 8];
        let off = (m.h + 4) as f32;
        for &(x, dy) in &pts {
            let nx = x + dy * t + off;
            let i = nx.round().max(0.0) as usize;
            if i < hist.len() {
                hist[i] += 1.0;
            }
        }
        hist.iter().map(|v| v * v).sum()
    };
    let mut best = (f32::MIN, 0.0f32);
    let mut a = -40.0f32;
    while a <= 40.0 {
        let s = score(a);
        if s > best.0 {
            best = (s, a);
        }
        a += 2.0;
    }
    let mut a = best.1 - 2.0;
    let end = best.1 + 2.0;
    let mut fine = best;
    while a <= end {
        let s = score(a);
        if s > fine.0 {
            fine = (s, a);
        }
        a += 0.5;
    }
    fine.1
}

#[derive(Clone, Debug, Default)]
pub struct Style {
    pub slant_deg: f32,
    pub xheight: f32,
    pub baseline: f32,
    pub top: f32,
    pub bottom: f32,
    pub stroke: f32,
    pub char_gap: f32,
    pub word_gap: f32,
    pub comp_w: f32,
    pub comp_h: f32,
    pub asc: f32,
    pub desc: f32,
    pub density: f32,
    pub dir: [f32; 8],
    pub comp_rate: f32,
    pub wobble: f32,
    /// Mean gray value of ink pixels (0 = black) and of the paper.
    pub ink_gray: f32,
    pub paper_gray: f32,
    pub ink_extent: f32,
}

fn median(v: &mut Vec<f32>) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

/// Style of one line crop; `None` when there is not enough ink.
pub fn analyze_line(g: &Gray) -> Option<Style> {
    let radius = ((g.h as f32 * 0.5) as usize).clamp(6, 40);
    let m = adaptive_threshold(g, radius, 0.08);
    analyze_line_mask(g, &m)
}

pub fn analyze_line_mask(g: &Gray, m: &Mask) -> Option<Style> {
    if m.count() < 40 {
        return None;
    }
    let lm = line_metrics(m)?;
    let slant = estimate_slant(m, lm.baseline);
    let (ds, _off) = deshear(m, slant, lm.baseline);
    // Stroke width from the distance transform along the skeleton.
    let sk = thin(m);
    let dist = distance(m);
    let mut sd: Vec<f32> = Vec::new();
    let mut dirs = [0f32; 8];
    for y in 1..m.h.saturating_sub(1) {
        for x in 1..m.w.saturating_sub(1) {
            if sk.get(x, y) {
                sd.push(dist[y * m.w + x]);
                // Local orientation from the skeleton neighbourhood (PCA).
                let (mut sx, mut sy, mut sxx, mut syy, mut sxy, mut n) = (0f32, 0f32, 0f32, 0f32, 0f32, 0f32);
                for dy in -2i32..=2 {
                    for dx in -2i32..=2 {
                        if sk.at(x as isize + dx as isize, y as isize + dy as isize) {
                            let (fx, fy) = (dx as f32, dy as f32);
                            sx += fx;
                            sy += fy;
                            sxx += fx * fx;
                            syy += fy * fy;
                            sxy += fx * fy;
                            n += 1.0;
                        }
                    }
                }
                if n >= 3.0 {
                    let cxx = sxx / n - (sx / n) * (sx / n);
                    let cyy = syy / n - (sy / n) * (sy / n);
                    let cxy = sxy / n - (sx / n) * (sy / n);
                    let ang = 0.5 * (2.0 * cxy).atan2(cxx - cyy); // -pi/2..pi/2
                    let a = if ang < 0.0 { ang + std::f32::consts::PI } else { ang };
                    let bin = ((a / std::f32::consts::PI) * 8.0) as usize % 8;
                    dirs[bin] += 1.0;
                }
            }
        }
    }
    let stroke = (2.0 * median(&mut sd) - 1.0).max(1.0);
    let dsum: f32 = dirs.iter().sum::<f32>().max(1.0);
    for d in dirs.iter_mut() {
        *d /= dsum;
    }
    // Gaps on the deshorn column profile.
    let cols: Vec<bool> = (0..ds.w).map(|x| (0..ds.h).any(|y| ds.get(x, y))).collect();
    let first = cols.iter().position(|&c| c);
    let last = cols.iter().rposition(|&c| c);
    let (mut cg, mut wg): (Vec<f32>, Vec<f32>) = (vec![], vec![]);
    let xh = lm.xheight;
    if let (Some(f), Some(l)) = (first, last) {
        let mut run = 0usize;
        for x in f..=l {
            if cols[x] {
                if run > 0 {
                    let gap = run as f32;
                    if gap > 0.45 * xh {
                        wg.push(gap);
                    } else {
                        cg.push(gap);
                    }
                }
                run = 0;
            } else {
                run += 1;
            }
        }
    }
    let char_gap = if cg.is_empty() { 0.0 } else { cg.iter().sum::<f32>() / cg.len() as f32 };
    let word_gap = if wg.is_empty() { 0.0 } else { wg.iter().sum::<f32>() / wg.len() as f32 };
    let extent = match (first, last) {
        (Some(f), Some(l)) => (l - f + 1) as f32,
        _ => 1.0,
    };
    // Components.
    let (_lab, comps) = components(m);
    let big: Vec<&Comp> = comps.iter().filter(|c| c.area >= 6).collect();
    if big.is_empty() {
        return None;
    }
    let mut cw: Vec<f32> = big.iter().map(|c| (c.x1 - c.x0) as f32).collect();
    let mut ch: Vec<f32> = big.iter().map(|c| (c.y1 - c.y0) as f32).collect();
    let comp_w = median(&mut cw);
    let comp_h = median(&mut ch);
    let mut bots: Vec<f32> = big
        .iter()
        .filter(|c| (c.y1 - c.y0) as f32 >= 0.6 * xh && ((c.y1 as f32) - lm.baseline).abs() <= 0.45 * xh)
        .map(|c| c.y1 as f32 - lm.baseline)
        .collect();
    let wobble = if bots.len() >= 3 {
        let mean = bots.iter().sum::<f32>() / bots.len() as f32;
        let var = bots.iter().map(|b| (b - mean) * (b - mean)).sum::<f32>() / bots.len() as f32;
        bots.clear();
        var.sqrt() / xh
    } else {
        0.0
    };
    // Ink and paper level.
    let mut ink_vals: Vec<f32> = Vec::new();
    let mut paper_vals: Vec<f32> = Vec::new();
    for i in 0..g.d.len() {
        if m.d[i] {
            ink_vals.push(g.d[i]);
        } else {
            paper_vals.push(g.d[i]);
        }
    }
    let ink_gray = if ink_vals.is_empty() { 0.0 } else { ink_vals.iter().sum::<f32>() / ink_vals.len() as f32 };
    let paper_gray = median(&mut paper_vals).max(0.5);
    Some(Style {
        slant_deg: slant,
        xheight: xh,
        baseline: lm.baseline,
        top: lm.top,
        bottom: lm.bottom,
        stroke,
        char_gap,
        word_gap,
        comp_w,
        comp_h,
        asc: (lm.baseline - lm.top) / xh,
        desc: (lm.bottom - lm.baseline) / xh,
        density: m.count() as f32 / (extent * (lm.bottom - lm.top)).max(1.0),
        dir: dirs,
        comp_rate: big.len() as f32 / (extent / xh).max(0.5),
        wobble,
        ink_gray,
        paper_gray,
        ink_extent: extent,
    })
}

/// Style averaged over several lines (weighted by ink extent).
pub fn average_styles(v: &[Style]) -> Option<Style> {
    if v.is_empty() {
        return None;
    }
    let wsum: f32 = v.iter().map(|s| s.ink_extent).sum();
    let mut o = Style::default();
    for s in v {
        let w = s.ink_extent / wsum;
        o.slant_deg += s.slant_deg * w;
        o.xheight += s.xheight * w;
        o.stroke += s.stroke * w;
        o.char_gap += s.char_gap * w;
        o.word_gap += s.word_gap * w;
        o.comp_w += s.comp_w * w;
        o.comp_h += s.comp_h * w;
        o.asc += s.asc * w;
        o.desc += s.desc * w;
        o.density += s.density * w;
        o.comp_rate += s.comp_rate * w;
        o.wobble += s.wobble * w;
        o.ink_gray += s.ink_gray * w;
        o.paper_gray += s.paper_gray * w;
        o.baseline += s.baseline * w;
        o.top += s.top * w;
        o.bottom += s.bottom * w;
        for i in 0..8 {
            o.dir[i] += s.dir[i] * w;
        }
    }
    o.ink_extent = wsum;
    Some(o)
}

/// Scale-free feature vector used to compare hands.
pub fn features(s: &Style) -> Vec<f32> {
    let xh = s.xheight.max(1.0);
    let mut f = vec![
        s.slant_deg / 10.0,
        s.stroke / xh * 10.0,
        s.char_gap / xh * 5.0,
        s.word_gap / xh * 2.0,
        s.comp_w / xh,
        s.comp_h / xh,
        s.asc,
        s.desc,
        s.density * 10.0,
        s.comp_rate,
        s.wobble * 10.0,
    ];
    f.extend(s.dir.iter().map(|d| d * 10.0));
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar_image(slant_deg: f32) -> Gray {
        // Vertical bars drawn with the given rightward lean, on a 200x60 page.
        let mut g = Gray::new(200, 60, 1.0);
        let t = slant_deg.to_radians().tan();
        for i in 0..6 {
            let x0 = 20.0 + i as f32 * 28.0;
            for y in 10..50 {
                let x = x0 + (50.0 - y as f32) * t;
                for dx in 0..3 {
                    let xi = (x + dx as f32) as usize;
                    if xi < 200 {
                        g.set(xi, y, 0.0);
                    }
                }
            }
        }
        g
    }

    #[test]
    fn slant_is_measured_within_two_degrees() {
        for want in [-15.0f32, 0.0, 12.0, 25.0] {
            let g = bar_image(want);
            let m = adaptive_threshold(&g, 20, 0.08);
            let lm = line_metrics(&m).unwrap();
            let got = estimate_slant(&m, lm.baseline);
            assert!((got - want).abs() <= 2.0, "want {want} got {got}");
        }
    }
}
