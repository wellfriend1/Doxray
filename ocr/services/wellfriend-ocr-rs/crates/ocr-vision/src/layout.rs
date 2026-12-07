//! Layout geometry: regions by recursive XY-cut, text lines by projection
//! profile, and words by an Otsu split of the gaps inside each line.
//!
//! Everything works on component boxes, never on pixels, so the cost is
//! proportional to the number of glyphs rather than the page area.

use ocr_core::PixelBox;
use serde::{Deserialize, Serialize};

use crate::binarize::otsu_split;
use crate::components::{Component, Components};
use crate::ruling::Grid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegionKind {
    Text,
    /// Inside a grid of ruling lines.
    TableCandidate,
    /// A large component that is not text (photo, logo, signature, stamp).
    Figure,
    /// Entirely inside the outer 7 % of the page: running headers, footers,
    /// page numbers, margin notes.
    Margin,
}

/// A region in reading order.
#[derive(Clone, Debug, PartialEq)]
pub struct Region {
    pub id: u32,
    pub kind: RegionKind,
    pub bbox: PixelBox,
    /// Component indices inside the region.
    pub components: Vec<u32>,
}

/// Direction of text lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum LineDirection {
    #[default]
    Horizontal,
    /// Vertical CJK: lines are columns, read top to bottom.
    Vertical,
}

/// A text line: its box and its components (left to right, or top to
/// bottom for vertical lines).
#[derive(Clone, Debug, PartialEq)]
pub struct TextLine {
    pub bbox: PixelBox,
    pub components: Vec<u32>,
}

/// A word: its box and its components.
#[derive(Clone, Debug, PartialEq)]
pub struct WordBox {
    pub bbox: PixelBox,
    pub components: Vec<u32>,
}

/// Thresholds for the XY-cut, in text heights.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct XyCutParams {
    /// A horizontal whitespace band at least this tall splits a region.
    pub min_row_gap: f64,
    /// A vertical whitespace band at least this wide splits a region.
    pub min_column_gap: f64,
    /// Share of the page counted as margin on each side.
    pub margin: f64,
}

impl Default for XyCutParams {
    fn default() -> Self {
        XyCutParams {
            min_row_gap: 1.2,
            min_column_gap: 1.5,
            margin: 0.07,
        }
    }
}

#[derive(Clone, Copy)]
struct Element {
    bbox: PixelBox,
    /// `None` for a plain component, else the special region it stands for.
    special: Option<usize>,
    comp: u32,
}

/// Merged intervals of the elements' extents on one axis, and the gaps
/// between them as (start, end).
fn gaps(elements: &[Element], idx: &[usize], horizontal_cut: bool) -> Vec<(u32, u32)> {
    let mut iv: Vec<(u32, u32)> = idx
        .iter()
        .map(|&i| {
            let b = elements[i].bbox;
            if horizontal_cut {
                (b.y0, b.y1)
            } else {
                (b.x0, b.x1)
            }
        })
        .collect();
    iv.sort_unstable();
    let mut out = Vec::new();
    let mut end = iv.first().map(|v| v.1).unwrap_or(0);
    for &(a, b) in iv.iter().skip(1) {
        if a > end {
            out.push((end, a));
        }
        end = end.max(b);
    }
    out
}

fn bbox_of(elements: &[Element], idx: &[usize]) -> PixelBox {
    idx.iter()
        .map(|&i| elements[i].bbox)
        .reduce(|a, b| a.union(&b))
        .unwrap_or(PixelBox {
            x0: 0,
            y0: 0,
            x1: 0,
            y1: 0,
        })
}

fn xy_cut(
    elements: &[Element],
    idx: Vec<usize>,
    th_row: f64,
    th_col: f64,
    out: &mut Vec<Vec<usize>>,
) {
    if idx.len() <= 1 {
        if !idx.is_empty() {
            out.push(idx);
        }
        return;
    }
    let rows = gaps(elements, &idx, true);
    let cols = gaps(elements, &idx, false);
    let best_row = rows
        .iter()
        .map(|g| (g.1 - g.0) as f64 / th_row)
        .fold(0.0, f64::max);
    let best_col = cols
        .iter()
        .map(|g| (g.1 - g.0) as f64 / th_col)
        .fold(0.0, f64::max);
    if best_row < 1.0 && best_col < 1.0 {
        out.push(idx);
        return;
    }
    // Columns win ties: a gutter splits before aligned paragraph gaps.
    let (horizontal_cut, cuts, th) = if best_col >= best_row {
        (false, cols, th_col)
    } else {
        (true, rows, th_row)
    };
    let cuts: Vec<u32> = cuts
        .iter()
        .filter(|g| (g.1 - g.0) as f64 >= th)
        .map(|g| (g.0 + g.1) / 2)
        .collect();
    let mut parts: Vec<Vec<usize>> = vec![Vec::new(); cuts.len() + 1];
    for i in idx {
        let b = elements[i].bbox;
        let c = if horizontal_cut {
            (b.y0 + b.y1) / 2
        } else {
            (b.x0 + b.x1) / 2
        };
        let slot = cuts.partition_point(|&cut| cut <= c);
        parts[slot].push(i);
    }
    for p in parts {
        xy_cut(elements, p, th_row, th_col, out);
    }
}

/// Splits a page into regions in reading order (top-down; columns left to
/// right). `members` are the components to lay out (normally every
/// component of the page without ruling lines and specks); `grids` become
/// table candidates and components larger than four text heights in both
/// directions become figures.
pub fn segment_regions(
    comps: &Components,
    members: &[u32],
    text_height: f64,
    grids: &[Grid],
    params: XyCutParams,
) -> Vec<Region> {
    let h = text_height.max(1.0);
    let inside = |c: &Component, b: &PixelBox| {
        c.cx >= b.x0 as f64 && c.cx <= b.x1 as f64 && c.cy >= b.y0 as f64 && c.cy <= b.y1 as f64
    };
    // Specials: grids first, then figures not inside a grid.
    let mut specials: Vec<(RegionKind, PixelBox, Vec<u32>)> = grids
        .iter()
        .map(|g| (RegionKind::TableCandidate, g.bbox, Vec::new()))
        .collect();
    let mut owner: Vec<Option<usize>> = vec![None; comps.len()];
    for &m in members {
        let c = &comps.components[m as usize];
        if let Some(s) = specials
            .iter()
            .position(|s| s.0 == RegionKind::TableCandidate && inside(c, &s.1))
        {
            owner[m as usize] = Some(s);
        }
    }
    for &m in members {
        let c = &comps.components[m as usize];
        if owner[m as usize].is_none() && c.width() as f64 > 4.0 * h && c.height() as f64 > 4.0 * h
        {
            owner[m as usize] = Some(specials.len());
            specials.push((RegionKind::Figure, c.bbox, Vec::new()));
        }
    }
    // Small components inside a figure belong to it.
    for &m in members {
        let c = &comps.components[m as usize];
        if owner[m as usize].is_none()
            && let Some(s) = specials.iter().position(|s| {
                s.0 == RegionKind::Figure
                    && s.1.x0 <= c.bbox.x0
                    && s.1.y0 <= c.bbox.y0
                    && s.1.x1 >= c.bbox.x1
                    && s.1.y1 >= c.bbox.y1
            })
        {
            owner[m as usize] = Some(s);
        }
    }
    let mut elements: Vec<Element> = Vec::with_capacity(members.len() + specials.len());
    for (s, sp) in specials.iter().enumerate() {
        elements.push(Element {
            bbox: sp.1,
            special: Some(s),
            comp: u32::MAX,
        });
    }
    for &m in members {
        match owner[m as usize] {
            Some(s) => specials[s].2.push(m),
            None => elements.push(Element {
                bbox: comps.components[m as usize].bbox,
                special: None,
                comp: m,
            }),
        }
    }
    let mut leaves = Vec::new();
    xy_cut(
        &elements,
        (0..elements.len()).collect(),
        params.min_row_gap * h,
        params.min_column_gap * h,
        &mut leaves,
    );
    let (pw, ph) = (comps.width as f64, comps.height as f64);
    let in_margin = |b: &PixelBox| {
        let m = params.margin;
        (b.y1 as f64) <= m * ph
            || (b.y0 as f64) >= (1.0 - m) * ph
            || (b.x1 as f64) <= m * pw
            || (b.x0 as f64) >= (1.0 - m) * pw
    };
    let mut regions = Vec::new();
    for leaf in leaves {
        let plain: Vec<usize> = leaf
            .iter()
            .copied()
            .filter(|&i| elements[i].special.is_none())
            .collect();
        for &i in leaf.iter().filter(|&&i| elements[i].special.is_some()) {
            let s = elements[i].special.unwrap_or(0);
            let (kind, bbox, ref comps_in) = specials[s];
            let mut components = comps_in.clone();
            components.sort_unstable();
            regions.push(Region {
                id: 0,
                kind,
                bbox,
                components,
            });
        }
        if !plain.is_empty() {
            let bbox = bbox_of(&elements, &plain);
            let mut components: Vec<u32> = plain.iter().map(|&i| elements[i].comp).collect();
            components.sort_unstable();
            let kind = if in_margin(&bbox) {
                RegionKind::Margin
            } else {
                RegionKind::Text
            };
            regions.push(Region {
                id: 0,
                kind,
                bbox,
                components,
            });
        }
    }
    for (i, r) in regions.iter_mut().enumerate() {
        r.id = i as u32;
    }
    regions
}

/// A box in line-local coordinates: `u` runs along the line, `v` across it.
#[derive(Clone, Copy)]
struct UvBox {
    u0: u32,
    v0: u32,
    u1: u32,
    v1: u32,
}

fn to_uv(b: PixelBox, dir: LineDirection) -> UvBox {
    match dir {
        LineDirection::Horizontal => UvBox {
            u0: b.x0,
            v0: b.y0,
            u1: b.x1,
            v1: b.y1,
        },
        LineDirection::Vertical => UvBox {
            u0: b.y0,
            v0: b.x0,
            u1: b.y1,
            v1: b.x1,
        },
    }
}

fn union_box(comps: &Components, members: &[u32]) -> PixelBox {
    members
        .iter()
        .map(|&m| comps.components[m as usize].bbox)
        .reduce(|a, b| a.union(&b))
        .unwrap_or(PixelBox {
            x0: 0,
            y0: 0,
            x1: 0,
            y1: 0,
        })
}

/// Text lines among `members` by projection profile across the line
/// direction. Components at least 45 % of the text height define the line
/// bands (a band taller than 1.6 typical lines is split at its thinnest
/// point when that point is a real waist, which separates touching lines
/// but keeps a large-font title whole); smaller marks (dots, accents,
/// punctuation) join the nearest band.
pub fn find_lines(
    comps: &Components,
    members: &[u32],
    text_height: f64,
    dir: LineDirection,
) -> Vec<TextLine> {
    if members.is_empty() {
        return Vec::new();
    }
    let h = text_height.max(1.0);
    let uv: Vec<UvBox> = members
        .iter()
        .map(|&m| to_uv(comps.components[m as usize].bbox, dir))
        .collect();
    let big: Vec<usize> = (0..members.len())
        .filter(|&i| (uv[i].v1 - uv[i].v0) as f64 >= 0.45 * h)
        .collect();
    let anchors: Vec<usize> = if big.is_empty() {
        (0..members.len()).collect()
    } else {
        big
    };
    let v_min = anchors.iter().map(|&i| uv[i].v0).min().unwrap_or(0);
    let v_max = anchors.iter().map(|&i| uv[i].v1).max().unwrap_or(0);
    let mut cover = vec![0i32; (v_max - v_min) as usize + 1];
    for &i in &anchors {
        cover[(uv[i].v0 - v_min) as usize] += 1;
        cover[(uv[i].v1 - v_min) as usize] -= 1;
    }
    let mut acc = 0i32;
    for c in cover.iter_mut() {
        acc += *c;
        *c = acc;
    }
    // Bands of covered rows.
    let mut bands: Vec<(u32, u32)> = Vec::new();
    let mut start: Option<usize> = None;
    for (i, &c) in cover.iter().enumerate() {
        match (c > 0, start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                bands.push((v_min + s as u32, v_min + i as u32));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        bands.push((v_min + s as u32, v_max));
    }
    // Split bands much taller than a typical line at their thinnest point.
    let mut heights: Vec<u32> = bands.iter().map(|b| b.1 - b.0).collect();
    heights.sort_unstable();
    // A typical line spans 1.2 to 1.8 text heights (ascender to descender).
    let typical = (heights[heights.len() / 2] as f64).clamp(1.2 * h, 1.8 * h);
    let mut split = Vec::new();
    let mut stack: Vec<(u32, u32)> = bands.into_iter().rev().collect();
    while let Some((a, b)) = stack.pop() {
        if ((b - a) as f64) <= 1.6 * typical {
            split.push((a, b));
            continue;
        }
        let lo = a + ((b - a) as f64 * 0.25) as u32;
        let hi = a + ((b - a) as f64 * 0.75) as u32;
        let cut = (lo..hi)
            .min_by_key(|&v| {
                (
                    cover[(v - v_min) as usize],
                    (v as i64 - ((a + b) / 2) as i64).abs(),
                )
            })
            .unwrap_or((a + b) / 2);
        // Only a real waist splits: touching lines meet through a few
        // glyphs, while a tall line (a title) is thick all the way through.
        let mut covers: Vec<i32> = (a..b).map(|v| cover[(v - v_min) as usize]).collect();
        covers.sort_unstable();
        if cover[(cut - v_min) as usize] * 3 > covers[covers.len() / 2] {
            split.push((a, b));
            continue;
        }
        stack.push((cut, b));
        stack.push((a, cut));
    }
    let bands = split;
    // Assign components: anchors by centre, small marks to the nearest band.
    let mut lines: Vec<Vec<usize>> = vec![Vec::new(); bands.len()];
    for (i, b) in uv.iter().enumerate() {
        let center = (b.v0 + b.v1) as f64 / 2.0;
        let mut best = 0usize;
        let mut best_d = f64::MAX;
        for (k, &(a, b)) in bands.iter().enumerate() {
            let d = if center < a as f64 {
                a as f64 - center
            } else if center > b as f64 {
                center - b as f64
            } else {
                0.0
            };
            if d < best_d {
                best_d = d;
                best = k;
            }
        }
        lines[best].push(i);
    }
    lines
        .into_iter()
        .filter(|l| !l.is_empty())
        .map(|mut l| {
            l.sort_by_key(|&i| (uv[i].u0, uv[i].v0));
            let components: Vec<u32> = l.iter().map(|&i| members[i]).collect();
            TextLine {
                bbox: union_box(comps, &components),
                components,
            }
        })
        .collect()
}

/// Headline scripts (Devanagari, Bengali, Gurmukhi) hang a word's letters
/// from one horizontal stroke (the shirorekha), so a word is one or a few
/// components whose box also holds the vowel signs above the headline and
/// below the baseline. Measured that way the "glyph height" is the word's
/// full height (about 1.5 times its letters), and a word space, about a
/// third of that, reads as a letter gap. When the line is written like that,
/// this returns the letters' core height instead: the median distance from
/// the top of a component's headline to its letters' foot (the last row
/// still inked over 15 % of the headline's length).
///
/// A component has a headline when one row in its upper half is inked over
/// at least 75 % of its width and at most a fifth of its ink lies above that
/// stroke (a crossbar has a bowl or an apex above it). The line is a headline line when at least
/// three such components cover at least half the width of its letters and
/// they are wide (median width at least 1.2 core heights: whole words, not
/// a T or an E). Arabic has its long stroke on the baseline, in the lower
/// half, and Hebrew or Han letters with a top bar are about as wide as they
/// are tall, so neither qualifies. Vertical lines never do.
pub fn headline_core_height(
    comps: &Components,
    members: &[u32],
    text_height: f64,
    dir: LineDirection,
) -> Option<f64> {
    if dir != LineDirection::Horizontal {
        return None;
    }
    let page_h = text_height.max(1.0);
    let mut letters_width = 0u64;
    let mut headline_width = 0u64;
    let mut cores: Vec<f64> = Vec::new();
    let mut widths: Vec<f64> = Vec::new();
    let mut cover: Vec<u32> = Vec::new();
    for &m in members {
        let c = &comps.components[m as usize];
        let (w, ht) = (c.width(), c.height());
        if (ht as f64) < 0.45 * page_h || w < 2 {
            continue;
        }
        letters_width += w as u64;
        // A bar (a danda, an l) is inked across its whole width on every row.
        if (w as f64) < 0.5 * ht as f64 {
            continue;
        }
        cover.clear();
        cover.resize(ht as usize, 0);
        for r in comps.runs_of(m as usize) {
            cover[(r.y - c.bbox.y0) as usize] += r.x1 - r.x0;
        }
        let upper = &cover[..(ht as usize).div_ceil(2)];
        let Some((peak_row, &peak)) = upper
            .iter()
            .enumerate()
            .max_by_key(|&(row, &v)| (v, std::cmp::Reverse(row)))
        else {
            continue;
        };
        if (peak as f64) < 0.75 * w as f64 {
            continue;
        }
        // The headline's top: the first row of the thick band around the peak.
        let mut top = peak_row;
        while top > 0 && cover[top - 1] as f64 >= 0.6 * peak as f64 {
            top -= 1;
        }
        // Letters hang below a headline; above it there are only thin vowel
        // signs. A crossbar (an e, an A) has a bowl or apex above it.
        let above: u32 = cover[..top].iter().sum();
        if above as f64 > 0.2 * c.area as f64 {
            continue;
        }
        // The letters' foot: the last row still inked over 15 % of the
        // headline (vowel signs and tails below it are thin).
        let foot = cover
            .iter()
            .rposition(|&v| v as f64 >= 0.15 * peak as f64)
            .unwrap_or(ht as usize - 1);
        headline_width += w as u64;
        cores.push((foot + 1 - top) as f64);
        widths.push(w as f64);
    }
    if cores.len() < 3 || (headline_width * 2) < letters_width {
        return None;
    }
    let median = |v: &mut Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    let core = median(&mut cores);
    if median(&mut widths) < 1.2 * core {
        return None;
    }
    Some(core.max(1.0))
}

/// Splits a line into words: components whose extents overlap along the
/// line are merged into clusters (an i and its dot, a letter and its
/// accent). Thresholds scale with the line's own glyph height (the median
/// height of its letters, at least the page text height; on a headline
/// line, the letters' core height under the headline, see
/// [`headline_core_height`]), so titles in a large font split like body
/// text and a Devanagari word space is not taken for a letter gap. A gap
/// wider than one glyph height always
/// separates words (a column or cell gap, not a space); the remaining gaps
/// are split into letter gaps and word gaps by Otsu's method (refined once
/// on the upper class when it is not compact), kept between
/// 0.3 and 0.6 glyph heights (letter gaps stay under 0.3 even in bold
/// titles, spaces are about 0.5). When those are
/// not clearly two classes (the upper class must average at least 0.35
/// glyph heights: one word, or all gaps letter gaps), or every gap is a word
/// gap, a fixed threshold of 0.33 glyph heights is used instead. On a
/// headline line most gaps are word gaps (the headline joins a word's
/// letters): two classes need a lower class under 0.25 core heights (broken
/// headlines) and an upper one at least 1.8 times as wide, and otherwise
/// every gap over three quarters of the median gap (kept between 0.15 and
/// 0.33 core heights) splits.
pub fn find_words(
    comps: &Components,
    line: &TextLine,
    text_height: f64,
    dir: LineDirection,
) -> Vec<WordBox> {
    let page_h = text_height.max(1.0);
    let mut across: Vec<u32> = line
        .components
        .iter()
        .map(|&m| {
            let b = to_uv(comps.components[m as usize].bbox, dir);
            b.v1 - b.v0
        })
        .filter(|&v| v as f64 >= 0.45 * page_h)
        .collect();
    across.sort_unstable();
    let core = headline_core_height(comps, &line.components, text_height, dir);
    let h = match core {
        Some(core) => core,
        None => across
            .get(across.len() / 2)
            .map(|&v| v as f64)
            .unwrap_or(page_h)
            .max(page_h),
    };
    let mut order: Vec<u32> = line.components.clone();
    order.sort_by_key(|&m| {
        let b = to_uv(comps.components[m as usize].bbox, dir);
        (b.u0, b.u1)
    });
    // Clusters along the line.
    let mut clusters: Vec<(u32, u32, Vec<u32>)> = Vec::new();
    for m in order {
        let b = to_uv(comps.components[m as usize].bbox, dir);
        match clusters.last_mut() {
            Some(c) if b.u0 < c.1 => {
                c.1 = c.1.max(b.u1);
                c.2.push(m);
            }
            _ => clusters.push((b.u0, b.u1, vec![m])),
        }
    }
    if clusters.is_empty() {
        return Vec::new();
    }
    let gaps: Vec<f64> = clusters
        .windows(2)
        .map(|w| w[1].0.saturating_sub(w[0].1) as f64)
        .collect();
    let small: Vec<f64> = gaps.iter().copied().filter(|&g| g <= h).collect();
    // On a headline line the letters of a word are joined, so most gaps are
    // word gaps: Otsu's lower class must be small breaks (a headline broken
    // between two letters, about a fifth of the core height, against word
    // spaces of a third to a half), and without two classes a gap under
    // three quarters of the median gap is a break (between 0.15 and 0.33
    // core heights: touching letters at low resolution stay one word).
    let headline = core.is_some();
    let fallback = if headline {
        let mut sorted = small.clone();
        sorted.sort_by(f64::total_cmp);
        sorted
            .get(sorted.len() / 2)
            .map_or(0.33 * h, |&m| (0.75 * m).clamp(0.15 * h, 0.33 * h))
    } else {
        0.33 * h
    };
    // Otsu, refined once: when the upper class still spans more than a
    // factor of 2.5 (a few wide letter gaps in a bold title plus the real
    // spaces), its own Otsu split is the letter/word boundary.
    let refined = otsu_split(&small).map(|t| {
        let high: Vec<f64> = small.iter().copied().filter(|&g| g > t).collect();
        let (lo, hi) = high
            .iter()
            .fold((f64::MAX, 0.0f64), |a, &g| (a.0.min(g), a.1.max(g)));
        if high.len() >= 3 && hi > 2.5 * lo.max(1.0) {
            otsu_split(&high).unwrap_or(t)
        } else {
            t
        }
    });
    let threshold = match refined {
        Some(t) if small.len() >= 3 => {
            let low: Vec<f64> = small.iter().copied().filter(|&g| g <= t).collect();
            let high: Vec<f64> = small.iter().copied().filter(|&g| g > t).collect();
            let mean = |v: &[f64]| {
                if v.is_empty() {
                    0.0
                } else {
                    v.iter().sum::<f64>() / v.len() as f64
                }
            };
            let (m0, m1) = (mean(&low), mean(&high));
            if headline && m1 >= 1.8 * m0 && m0 <= 0.25 * h {
                t.clamp(0.15 * h, 0.6 * h)
            } else if !headline && m1 >= (2.0 * m0).max(0.35 * h) && m0 <= 0.3 * h {
                t.clamp(0.3 * h, 0.6 * h)
            } else {
                fallback
            }
        }
        _ => fallback,
    };
    let mut words: Vec<Vec<u32>> = vec![clusters[0].2.clone()];
    for (k, g) in gaps.iter().enumerate() {
        if *g > threshold {
            words.push(Vec::new());
        }
        if let Some(w) = words.last_mut() {
            w.extend_from_slice(&clusters[k + 1].2);
        }
    }
    words
        .into_iter()
        .map(|components| WordBox {
            bbox: union_box(comps, &components),
            components,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::connected_components;
    use crate::image::Binary;

    fn fill(b: &mut Binary, x0: u32, y0: u32, x1: u32, y1: u32) {
        for y in y0..y1 {
            for x in x0..x1 {
                b.set(x, y, true);
            }
        }
    }

    /// Words of 10x20 "letters" with 3-px letter gaps and 14-px word gaps.
    fn text_block(b: &mut Binary, x: u32, y: u32, lines: u32, words_per_line: &[u32]) {
        for l in 0..lines {
            let mut cx = x;
            for (k, &letters) in words_per_line.iter().enumerate() {
                for _ in 0..letters {
                    fill(b, cx, y + l * 34, cx + 10, y + l * 34 + 20);
                    cx += 13;
                }
                if k + 1 < words_per_line.len() {
                    cx += 11;
                }
            }
        }
    }

    #[test]
    fn two_columns_read_column_by_column_and_lines_and_words_are_found() {
        let mut b = Binary::new(1000, 600);
        text_block(&mut b, 100, 100, 6, &[3, 5, 2, 4]);
        text_block(&mut b, 560, 100, 6, &[4, 4, 3]);
        let comps = connected_components(&b);
        let members: Vec<u32> = (0..comps.len() as u32).collect();
        let regions = segment_regions(&comps, &members, 20.0, &[], XyCutParams::default());
        assert_eq!(regions.len(), 2, "{regions:?}");
        assert!(regions[0].bbox.x0 < regions[1].bbox.x0);
        let lines = find_lines(
            &comps,
            &regions[0].components,
            20.0,
            LineDirection::Horizontal,
        );
        assert_eq!(lines.len(), 6);
        let words = find_words(&comps, &lines[0], 20.0, LineDirection::Horizontal);
        assert_eq!(words.len(), 4);
        assert_eq!(words[1].components.len(), 5);
        let one = TextLine {
            bbox: lines[0].bbox,
            components: words[1].components.clone(),
        };
        assert_eq!(
            find_words(&comps, &one, 20.0, LineDirection::Horizontal).len(),
            1
        );
    }

    #[test]
    fn touching_lines_are_split_and_dots_join_their_line() {
        let mut b = Binary::new(400, 200);
        // Two lines whose letters touch through one tall glyph.
        for k in 0..10 {
            fill(&mut b, 20 + k * 14, 40, 30 + k * 14, 60);
            fill(&mut b, 20 + k * 14, 64, 30 + k * 14, 84);
        }
        fill(&mut b, 300, 40, 306, 84);
        fill(&mut b, 21, 34, 24, 37); // a dot above the first line
        let comps = connected_components(&b);
        let members: Vec<u32> = (0..comps.len() as u32).collect();
        // Letters without ascenders: the text height is their x-height.
        let lines = find_lines(&comps, &members, 14.0, LineDirection::Horizontal);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].bbox.y0 <= 34);
    }

    #[test]
    fn vertical_lines_run_top_to_bottom() {
        let mut b = Binary::new(300, 400);
        for col in 0..3 {
            for k in 0..8 {
                fill(
                    &mut b,
                    40 + col * 60,
                    30 + k * 30,
                    64 + col * 60,
                    54 + k * 30,
                );
            }
        }
        let comps = connected_components(&b);
        let members: Vec<u32> = (0..comps.len() as u32).collect();
        let lines = find_lines(&comps, &members, 24.0, LineDirection::Vertical);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].components.len(), 8);
    }

    /// One headline-script word (a Devanagari, Bengali or Gurmukhi shape):
    /// `letters` cells of `lw` pixels hanging from a 2-px headline at
    /// `top`, each with a stem and a bowl `core` pixels tall, the cells
    /// joined only through the headline. `above` adds a vowel sign rising 9
    /// px over the headline, `below` one hanging 8 px under the letters, and
    /// `broken` leaves a gap of that many pixels in the headline after the
    /// first `broken.0` letters. Returns the word's right edge.
    #[allow(clippy::too_many_arguments)]
    fn headline_word(
        b: &mut Binary,
        x: u32,
        top: u32,
        letters: u32,
        lw: u32,
        core: u32,
        above: bool,
        below: bool,
        broken: Option<(u32, u32)>,
    ) -> u32 {
        let mut cx = x;
        for i in 0..letters {
            let (l, r) = (cx, cx + lw);
            // Headline over the cell (up to the next cell).
            fill(b, l, top, r, top + 2);
            // Stem on the right, bowl on the left.
            fill(b, r - 3, top, r - 1, top + core);
            fill(b, l + 1, top + core / 2, l + 3, top + core - 2);
            fill(b, l + 1, top + core - 3, r - 3, top + core - 1);
            cx = r;
            if broken.is_some_and(|(after, gap)| after == i + 1 && gap > 0) {
                cx += broken.map_or(0, |(_, g)| g);
            }
        }
        if above {
            fill(b, x + 2, top - 9, x + 4, top);
            fill(b, x + 2, top - 9, x + 9, top - 7);
        }
        if below {
            fill(b, cx - 6, top + core - 2, cx - 4, top + core + 8);
        }
        cx
    }

    #[test]
    fn headline_script_lines_split_at_word_gaps_measured_on_the_core_height() {
        // Ten words of 1 to 5 letters, core 20 px, vowel signs above and
        // below on most words (so a word blob is up to 37 px tall), word
        // gaps of 8 px (0.4 core) and one headline broken by 4 px inside a
        // word (0.2 core).
        let core = 20;
        // (letters, vowel sign above, vowel sign below, broken headline)
        type Word = (u32, bool, bool, Option<(u32, u32)>);
        let spec: [Word; 10] = [
            (1, true, false, None),
            (4, true, true, None),
            (3, false, true, None),
            (2, true, false, None),
            (5, true, true, Some((2, 4))),
            (1, false, false, None),
            (3, true, true, None),
            (4, false, true, None),
            (2, true, true, None),
            (3, true, false, None),
        ];
        let mut b = Binary::new(900, 400);
        let mut x = 20;
        let mut starts = Vec::new();
        for &(letters, above, below, broken) in &spec {
            starts.push(x);
            x = headline_word(&mut b, x, 40, letters, 13, core, above, below, broken) + 8;
        }
        let comps = connected_components(&b);
        let members: Vec<u32> = (0..comps.len() as u32).collect();
        let th = crate::components::estimate_text_height(&comps).unwrap();
        let lines = find_lines(&comps, &members, th, LineDirection::Horizontal);
        assert_eq!(lines.len(), 1);
        // The word blobs are much taller than the letters: measured on them,
        // an 8-px word space is under a third of a "glyph height".
        let mut heights: Vec<u32> = lines[0]
            .components
            .iter()
            .map(|&m| comps.components[m as usize].height())
            .collect();
        heights.sort_unstable();
        assert!(
            heights[heights.len() / 2] as f64 > 1.3 * core as f64,
            "{heights:?}"
        );
        let measured =
            headline_core_height(&comps, &lines[0].components, th, LineDirection::Horizontal)
                .expect("a headline line");
        assert!((measured - core as f64).abs() <= 2.0, "core {measured}");
        let words = find_words(&comps, &lines[0], th, LineDirection::Horizontal);
        let lefts: Vec<u32> = words.iter().map(|w| w.bbox.x0).collect();
        assert_eq!(
            lefts, starts,
            "one box per word, the broken headline kept inside its word"
        );
    }

    #[test]
    fn crisp_headline_lines_with_one_class_of_gaps_split_every_word() {
        // No broken headlines: every gap is a word gap, 6 to 7 px (0.3 core).
        let mut b = Binary::new(900, 400);
        let mut x = 20;
        let mut starts = Vec::new();
        for (k, letters) in [3u32, 2, 4, 1, 3, 5, 2, 3].into_iter().enumerate() {
            starts.push(x);
            x = headline_word(&mut b, x, 40, letters, 13, 20, k % 2 == 0, k % 3 == 0, None)
                + 6
                + (k as u32 % 2);
        }
        let comps = connected_components(&b);
        let members: Vec<u32> = (0..comps.len() as u32).collect();
        let th = crate::components::estimate_text_height(&comps).unwrap();
        let lines = find_lines(&comps, &members, th, LineDirection::Horizontal);
        let words = find_words(&comps, &lines[0], th, LineDirection::Horizontal);
        let lefts: Vec<u32> = words.iter().map(|w| w.bbox.x0).collect();
        assert_eq!(lefts, starts);
    }

    #[test]
    fn latin_arabic_and_capital_bars_are_not_headlines() {
        let line_of = |b: &Binary| {
            let comps = connected_components(b);
            let members: Vec<u32> = (0..comps.len() as u32).collect();
            let th = crate::components::estimate_text_height(&comps).unwrap_or(20.0);
            let lines = find_lines(&comps, &members, th, LineDirection::Horizontal);
            let core =
                headline_core_height(&comps, &lines[0].components, th, LineDirection::Horizontal);
            (
                core,
                find_words(&comps, &lines[0], th, LineDirection::Horizontal).len(),
            )
        };
        // Latin: separate letters, arches and T bars about as wide as tall.
        let mut latin = Binary::new(600, 100);
        let mut x = 20;
        for word in [3u32, 5, 2, 4] {
            for k in 0..word {
                if k % 2 == 0 {
                    // n: an arch.
                    fill(&mut latin, x, 40, x + 10, 42);
                    fill(&mut latin, x, 40, x + 2, 54);
                    fill(&mut latin, x + 8, 40, x + 10, 54);
                } else {
                    // T: a bar over a stem, ascender height.
                    fill(&mut latin, x, 32, x + 10, 34);
                    fill(&mut latin, x + 4, 32, x + 6, 54);
                }
                x += 12;
            }
            x += 8;
        }
        assert_eq!(line_of(&latin), (None, 4));
        // Arabic: words joined along the baseline, in the lower half.
        let mut arabic = Binary::new(600, 100);
        let mut x = 20;
        for letters in [3u32, 4, 2, 5] {
            let w = letters * 12;
            fill(&mut arabic, x, 52, x + w, 54);
            for k in 0..letters {
                fill(&mut arabic, x + k * 12 + 4, 34, x + k * 12 + 6, 54);
            }
            x += w + 9;
        }
        assert_eq!(line_of(&arabic).0, None);
    }
}
