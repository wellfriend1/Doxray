//! Aligns the ink of one handwritten line to its transcript. Words come from
//! the widest gaps in the ink profile; letters inside a word come from a
//! dynamic program that places `n - 1` cuts at ink valleys close to where the
//! letters' prior widths say they should be. Everything happens in sheared
//! coordinates (`x' = x + (y - baseline) * tan(slant)`), so a slanted
//! hand is cut along its own slant.

use crate::image::Mask;
use crate::strokefont::prior_width;

#[derive(Clone, Debug)]
pub struct CharCut {
    pub ch: char,
    /// Left and right cut in sheared coordinates (equal to the plain x at the baseline).
    pub x0: f32,
    pub x1: f32,
    /// True for the first and last letter of a word (their outer side has no neighbour).
    pub word_start: bool,
    pub word_end: bool,
    /// Ink density (0..1 of the line's busiest column) at the left and right cut; 0 at a word edge.
    pub ld: f32,
    pub rd: f32,
}

#[derive(Clone, Debug)]
pub struct Aligned {
    pub shear: f32,
    pub baseline: f32,
    pub cuts: Vec<CharCut>,
    /// Ink gap between consecutive words, in pixels.
    pub word_gaps: Vec<f32>,
    /// 1 - mean ink density at the cuts (1 = every cut sat in an empty column).
    pub confidence: f32,
}

/// Column ink counts of the sheared mask; the index of column `x'` is `x' + off`.
pub fn sheared_profile(m: &Mask, shear: f32, baseline: f32) -> (Vec<f32>, isize) {
    let mut minx = isize::MAX;
    let mut maxx = isize::MIN;
    for y in 0..m.h {
        let dx = ((y as f32 - baseline) * shear).round() as isize;
        for x in 0..m.w {
            if m.get(x, y) {
                let nx = x as isize + dx;
                minx = minx.min(nx);
                maxx = maxx.max(nx);
            }
        }
    }
    if minx > maxx {
        return (vec![0.0; 1], 0);
    }
    let off = -minx;
    let mut p = vec![0f32; (maxx - minx + 1) as usize];
    for y in 0..m.h {
        let dx = ((y as f32 - baseline) * shear).round() as isize;
        for x in 0..m.w {
            if m.get(x, y) {
                p[(x as isize + dx + off) as usize] += 1.0;
            }
        }
    }
    (p, off)
}

fn cut_word(prof: &[f32], xa: usize, xb: usize, chars: &[char], priors: Option<&[f32]>) -> Vec<usize> {
    let n = chars.len();
    if n <= 1 || xb <= xa + 1 {
        return vec![xa, xb];
    }
    let pri: Vec<f32> = chars
        .iter()
        .map(|&c| match priors {
            Some(p) if (c as usize) < p.len() => p[c as usize].max(6.0),
            _ => prior_width(c).max(8.0),
        })
        .collect();
    let total: f32 = pri.iter().sum();
    let width = (xb - xa) as f32;
    let wavg = width / n as f32;
    let mut exp = Vec::with_capacity(n - 1);
    let mut cum = 0.0;
    for i in 0..n - 1 {
        cum += pri[i];
        exp.push(xa as f32 + width * cum / total);
    }
    let maxp = prof[xa..xb].iter().cloned().fold(1.0, f32::max);
    let minw = (0.25 * wavg).max(2.0);
    // Per cut: candidate positions and the best (cost, predecessor index) for each.
    let mut cand: Vec<Vec<usize>> = Vec::new();
    for e in &exp {
        let lo = ((e - 0.85 * wavg).floor().max(xa as f32 + 1.0)) as usize;
        let hi = ((e + 0.85 * wavg).ceil().min(xb as f32 - 1.0)) as usize;
        cand.push((lo..=hi.max(lo)).collect());
    }
    let mut best: Vec<Vec<(f32, usize)>> = Vec::new();
    for (i, cs) in cand.iter().enumerate() {
        let mut row = Vec::with_capacity(cs.len());
        for &p in cs {
            let unary = ((p as f32 - exp[i]) / (0.4 * wavg)).powi(2) + 4.0 * prof[p.min(prof.len() - 1)] / maxp;
            if i == 0 {
                row.push((unary, usize::MAX));
            } else {
                let mut b = (f32::MAX, usize::MAX);
                for (j, &q) in cand[i - 1].iter().enumerate() {
                    if p as f32 >= q as f32 + minw && best[i - 1][j].0 < b.0 {
                        b = (best[i - 1][j].0, j);
                    }
                }
                row.push((if b.0 == f32::MAX { f32::MAX } else { b.0 + unary }, b.1));
            }
        }
        best.push(row);
    }
    let last = best.len() - 1;
    let mut bj = usize::MAX;
    let mut bc = f32::MAX;
    for (j, &(c, _)) in best[last].iter().enumerate() {
        if c < bc {
            bc = c;
            bj = j;
        }
    }
    let mut cuts = vec![0usize; n - 1];
    if bj == usize::MAX {
        for i in 0..n - 1 {
            cuts[i] = exp[i].round() as usize;
        }
    } else {
        let mut j = bj;
        for i in (0..=last).rev() {
            cuts[i] = cand[i][j];
            if i > 0 {
                j = best[i][j].1;
            }
        }
    }
    let mut v = vec![xa];
    v.extend(cuts);
    v.push(xb);
    v
}

/// Aligns `text` to the ink in `m`. `bearing` is the half letter gap, added
/// to the outer side of the first and last letter of each word by the caller.
pub fn align_line(m: &Mask, text: &str, shear: f32, baseline: f32, xh: f32, priors: Option<&[f32]>) -> Option<Aligned> {
    let words: Vec<Vec<char>> = text.split_whitespace().map(|w| w.chars().collect()).collect();
    if words.is_empty() {
        return None;
    }
    let (prof, off) = sheared_profile(m, shear, baseline);
    let first = prof.iter().position(|&v| v > 1.0)?;
    let lastc = prof.iter().rposition(|&v| v > 1.0)? + 1;
    if lastc <= first + 4 {
        return None;
    }
    // Words: the (k - 1) widest empty runs split the ink.
    let k = words.len();
    let mut runs: Vec<(usize, usize)> = Vec::new(); // (start, len)
    let mut i = first;
    while i < lastc {
        if prof[i] <= 1.0 {
            let s = i;
            while i < lastc && prof[i] <= 1.0 {
                i += 1;
            }
            runs.push((s, i - s));
        } else {
            i += 1;
        }
    }
    let mut bounds: Vec<(usize, usize)> = Vec::new(); // word [start,end)
    let mut gaps: Vec<f32> = Vec::new();
    if k == 1 {
        bounds.push((first, lastc));
    } else if runs.len() >= k - 1 {
        // Choose the k - 1 empty runs that best match where the words should end (letter
        // width priors) while preferring wide gaps: a detached part of a capital or a pen
        // lift inside a word must not be taken for a space.
        let unit = |c: char| -> f32 {
            match priors {
                Some(p) if (c as usize) < p.len() => p[c as usize].max(6.0),
                _ => prior_width(c).max(8.0),
            }
        };
        let sp = if priors.is_some() { 20.0 } else { 40.0 };
        let wp: Vec<f32> = words.iter().map(|w| w.iter().map(|&c| unit(c)).sum::<f32>()).collect();
        let total: f32 = wp.iter().sum::<f32>() + sp * (k as f32 - 1.0);
        let span = (lastc - first) as f32;
        let mut exp = Vec::new();
        let mut cum = 0.0;
        for j in 0..k - 1 {
            cum += wp[j];
            exp.push(first as f32 + span * (cum + sp * (j as f32 + 0.5)) / total);
            let _ = j;
        }
        let sigma = (0.12 * span).max(2.0);
        let xhn = xh.max(4.0);
        let centre = |r: &(usize, usize)| r.0 as f32 + 0.5 * r.1 as f32;
        // best[j][r] = (cost, predecessor run)
        let mut best: Vec<Vec<(f32, usize)>> = Vec::new();
        for j in 0..k - 1 {
            let mut row = Vec::with_capacity(runs.len());
            for (ri, r) in runs.iter().enumerate() {
                let unary = ((centre(r) - exp[j]) / sigma).powi(2) - 2.0 * r.1 as f32 / xhn;
                if j == 0 {
                    row.push((unary, usize::MAX));
                } else {
                    let mut b = (f32::MAX, usize::MAX);
                    for (qi, q) in runs.iter().enumerate() {
                        if q.0 + q.1 <= r.0 && best[j - 1][qi].0 < b.0 {
                            b = (best[j - 1][qi].0, qi);
                        }
                    }
                    row.push((if b.0 == f32::MAX { f32::MAX } else { b.0 + unary }, b.1));
                }
            }
            best.push(row);
        }
        let mut bi = usize::MAX;
        let mut bc = f32::MAX;
        for (ri, &(c, _)) in best[k - 2].iter().enumerate() {
            if c < bc {
                bc = c;
                bi = ri;
            }
        }
        let mut sel: Vec<(usize, usize)> = Vec::new();
        if bi != usize::MAX {
            let mut ri = bi;
            for j in (0..k - 1).rev() {
                sel.push(runs[ri]);
                if j > 0 {
                    ri = best[j][ri].1;
                }
            }
            sel.reverse();
        } else {
            sel = runs.clone();
            sel.sort_by(|a, b| b.1.cmp(&a.1));
            sel.truncate(k - 1);
            sel.sort_by_key(|r| r.0);
        }
        let mut start = first;
        for r in &sel {
            bounds.push((start, r.0));
            gaps.push(r.1 as f32);
            start = r.0 + r.1;
        }
        bounds.push((start, lastc));
    } else {
        // Not enough gaps: split in proportion to the words' prior widths.
        let w: Vec<f32> = words.iter().map(|w| w.iter().map(|&c| prior_width(c)).sum::<f32>() + 40.0).collect();
        let tot: f32 = w.iter().sum();
        let mut x = first as f32;
        for wi in &w {
            let nx = x + (lastc - first) as f32 * wi / tot;
            bounds.push((x.round() as usize, nx.round() as usize));
            x = nx;
        }
    }
    let maxp = prof.iter().cloned().fold(1.0, f32::max);
    let mut cuts = Vec::new();
    let mut dens = 0.0;
    let mut ndens = 0.0;
    for (w, &(xa, xb)) in words.iter().zip(bounds.iter()) {
        let b = cut_word(&prof, xa, xb.max(xa + 1), w, priors);
        for (i, &c) in w.iter().enumerate() {
            let at = |x: usize| prof[x.min(prof.len() - 1)] / maxp;
            cuts.push(CharCut {
                ch: c,
                x0: b[i] as f32 - off as f32,
                x1: b[i + 1] as f32 - off as f32,
                word_start: i == 0,
                word_end: i + 1 == w.len(),
                ld: if i == 0 { 0.0 } else { at(b[i]) },
                rd: if i + 1 == w.len() { 0.0 } else { at(b[i + 1]) },
            });
            if i > 0 {
                dens += prof[b[i].min(prof.len() - 1)] / maxp;
                ndens += 1.0;
            }
        }
    }
    let confidence = if ndens > 0.0 { 1.0 - dens / ndens } else { 1.0 };
    Some(Aligned { shear, baseline, cuts, word_gaps: gaps, confidence })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuts_land_in_the_gaps_of_a_synthetic_line() {
        // Three vertical bars ("i i i") with clear gaps; the cuts for "iii" fall in the gaps.
        let mut m = Mask::new(60, 20);
        for &x0 in &[5usize, 25, 45] {
            for x in x0..x0 + 4 {
                for y in 2..18 {
                    m.d[y * 60 + x] = true;
                }
            }
        }
        let a = align_line(&m, "iii", 0.0, 17.0, 10.0, None).unwrap();
        assert_eq!(a.cuts.len(), 3);
        for c in &a.cuts[1..] {
            let x = c.x0 as usize;
            assert!(!m.get(x, 10), "cut at {x} is inside ink");
        }
        assert!(a.confidence > 0.9);
    }
}
