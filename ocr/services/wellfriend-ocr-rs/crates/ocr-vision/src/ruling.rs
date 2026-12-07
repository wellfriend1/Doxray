//! Ruling lines (table borders, underlines, form lines): a morphological
//! opening with a long horizontal kernel keeps exactly the horizontal runs at
//! least as long as the kernel, and likewise for vertical runs with a tall
//! kernel. Runs are measured on the mask thickened by one pixel across the
//! line (and bridging gaps of up to two pixels along it), so lines that
//! wander by a pixel after rotation or resampling, or have dropouts from
//! noise, survive; the result is intersected with the ink again. A segment
//! is kept only when its flanks are mostly paper (text can form a long run
//! along a word's x-height or baseline, but has glyphs attached along it).
//! The kept pixels form the line mask; its components are the line segments.

use ocr_core::PixelBox;

use crate::components::{connected_components, remove_components};
use crate::image::Binary;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineAxis {
    Horizontal,
    Vertical,
}

/// One ruling line segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    pub axis: LineAxis,
    pub bbox: PixelBox,
}

impl Segment {
    /// Length along the axis.
    pub fn length(&self) -> u32 {
        match self.axis {
            LineAxis::Horizontal => self.bbox.width(),
            LineAxis::Vertical => self.bbox.height(),
        }
    }

    /// Thickness across the axis.
    pub fn thickness(&self) -> u32 {
        match self.axis {
            LineAxis::Horizontal => self.bbox.height(),
            LineAxis::Vertical => self.bbox.width(),
        }
    }
}

/// Ruling lines found on a page.
#[derive(Clone, Debug)]
pub struct RulingLines {
    pub horizontal: Vec<Segment>,
    pub vertical: Vec<Segment>,
    /// Every ruling-line pixel.
    pub mask: Binary,
}

impl RulingLines {
    /// The page without its ruling lines.
    pub fn remove_from(&self, binary: &Binary) -> Binary {
        binary.subtract(&self.mask)
    }
}

/// Kernel lengths for a text height: horizontal rules must be longer than
/// three text heights (longer than any glyph stroke), vertical ones longer
/// than 2.5 text heights (taller than any ascender-to-descender stem).
pub fn default_kernels(text_height: f64) -> (u32, u32) {
    (
        ((3.0 * text_height).round() as u32).max(20),
        ((2.5 * text_height).round() as u32).max(20),
    )
}

const BRIDGE: usize = 2;

/// Marks, in `out`, every run of `line` at least `min_len` long, after
/// bridging background gaps of up to [`BRIDGE`] pixels.
fn keep_long_runs(line: &[u8], min_len: usize, out: &mut [u8]) {
    let n = line.len();
    let mut x = 0;
    while x < n {
        if line[x] == 0 {
            x += 1;
            continue;
        }
        let start = x;
        let mut end = x;
        // Extend while ink continues or a short gap is followed by ink.
        while x < n {
            if line[x] != 0 {
                x += 1;
                end = x;
            } else {
                let gap_end = (x + BRIDGE + 1).min(n);
                match line[x..gap_end].iter().position(|&v| v != 0) {
                    Some(p) => x += p,
                    None => break,
                }
            }
        }
        if end - start >= min_len {
            // Bridged gaps join the line, so a dropout does not split it.
            out[start..end].fill(1);
        }
        x = end.max(x);
    }
}

/// Thickens a mask by one pixel vertically (each pixel ORs its upper and lower neighbours).
fn thicken_vertically(b: &Binary) -> Binary {
    let (w, h) = (b.width as usize, b.height as usize);
    let mut out = b.clone();
    for y in 0..h {
        for x in 0..w {
            let up = y > 0 && b.data[(y - 1) * w + x] != 0;
            let down = y + 1 < h && b.data[(y + 1) * w + x] != 0;
            out.data[y * w + x] |= (up || down) as u8;
        }
    }
    out
}

fn long_runs(mask: &Binary, kernel: u32) -> Binary {
    let w = mask.width as usize;
    let thick = thicken_vertically(mask);
    let mut kept = Binary::new(mask.width, mask.height);
    for y in 0..mask.height as usize {
        keep_long_runs(
            &thick.data[y * w..(y + 1) * w],
            kernel as usize,
            &mut kept.data[y * w..(y + 1) * w],
        );
    }
    // Back to the ink: a kept pixel stays if it is ink, or a bridged gap
    // with ink on both sides along its own row; the thickening halo goes.
    let mut out = Binary::new(mask.width, mask.height);
    for y in 0..mask.height as usize {
        let row = &mask.data[y * w..(y + 1) * w];
        for x in 0..w {
            let i = y * w + x;
            if kept.data[i] == 0 {
                continue;
            }
            let gap = || {
                row[x.saturating_sub(BRIDGE)..x].contains(&1)
                    && row[x + 1..(x + 1 + BRIDGE).min(w)].contains(&1)
            };
            out.data[i] = (row[x] != 0 || gap()) as u8;
        }
    }
    out
}

/// Share of a horizontal segment's columns with ink just above or just
/// below it.
fn attached_share(binary: &Binary, b: PixelBox) -> f64 {
    let n = b.width().max(1) as f64;
    let inked =
        |x: u32, y: Option<u32>| matches!(y, Some(y) if y < binary.height && binary.get(x, y));
    (b.x0..b.x1)
        .filter(|&x| inked(x, b.y0.checked_sub(1)) || inked(x, Some(b.y1)))
        .count() as f64
        / n
}

/// Keeps the components of a horizontal line mask that look like rules: a
/// rule has paper on both flanks along most of its length (glyphs touch it
/// only where they cross it). A long run formed by text instead (the flat
/// x-height tops or baseline serifs of a word, bridged across 1-2 px letter
/// gaps at low resolution) has stems and bowls attached along over a third
/// of it, and is dropped.
fn keep_rules(binary: &Binary, mask: Binary) -> Binary {
    let comps = connected_components(&mask);
    remove_components(&mask, &comps, |c| attached_share(binary, c.bbox) > 0.35)
}

/// Finds horizontal and vertical ruling lines.
pub fn find_ruling_lines(
    binary: &Binary,
    horizontal_kernel: u32,
    vertical_kernel: u32,
) -> RulingLines {
    let hmask = keep_rules(binary, long_runs(binary, horizontal_kernel));
    // Vertical runs on the transposed mask.
    let turned = binary.rotate90s(90);
    let vmask = keep_rules(&turned, long_runs(&turned, vertical_kernel)).rotate90s(270);
    let segments = |mask: &Binary, axis: LineAxis| -> Vec<Segment> {
        connected_components(mask)
            .components
            .iter()
            .map(|c| Segment { axis, bbox: c.bbox })
            .collect()
    };
    let horizontal = segments(&hmask, LineAxis::Horizontal);
    let vertical = segments(&vmask, LineAxis::Vertical);
    let mut mask = hmask;
    for (m, v) in mask.data.iter_mut().zip(&vmask.data) {
        *m |= *v;
    }
    RulingLines {
        horizontal,
        vertical,
        mask,
    }
}

/// A grid of crossing ruling lines: a table candidate.
#[derive(Clone, Debug, PartialEq)]
pub struct Grid {
    pub bbox: PixelBox,
    pub horizontal: usize,
    pub vertical: usize,
}

fn touches(a: &PixelBox, b: &PixelBox, slack: u32) -> bool {
    a.x0 <= b.x1 + slack && b.x0 <= a.x1 + slack && a.y0 <= b.y1 + slack && b.y0 <= a.y1 + slack
}

/// Groups crossing segments; a group with at least two horizontal and two
/// vertical lines is a grid.
pub fn find_grids(lines: &RulingLines, slack: u32) -> Vec<Grid> {
    let segs: Vec<&Segment> = lines.horizontal.iter().chain(&lines.vertical).collect();
    let n = segs.len();
    let mut parent: Vec<usize> = (0..n).collect();
    fn root(p: &mut [usize], mut x: usize) -> usize {
        while p[x] != x {
            p[x] = p[p[x]];
            x = p[x];
        }
        x
    }
    for i in 0..n {
        for j in i + 1..n {
            if segs[i].axis != segs[j].axis && touches(&segs[i].bbox, &segs[j].bbox, slack) {
                let (a, b) = (root(&mut parent, i), root(&mut parent, j));
                if a != b {
                    parent[b.max(a)] = a.min(b);
                }
            }
        }
    }
    let mut groups: std::collections::BTreeMap<usize, Grid> = std::collections::BTreeMap::new();
    for (i, s) in segs.iter().enumerate() {
        let r = root(&mut parent, i);
        let g = groups.entry(r).or_insert(Grid {
            bbox: s.bbox,
            horizontal: 0,
            vertical: 0,
        });
        g.bbox = g.bbox.union(&s.bbox);
        match s.axis {
            LineAxis::Horizontal => g.horizontal += 1,
            LineAxis::Vertical => g.vertical += 1,
        }
    }
    groups
        .into_values()
        .filter(|g| g.horizontal >= 2 && g.vertical >= 2)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_lines_are_found_and_text_is_not() {
        let (w, h) = (300u32, 200u32);
        let mut b = Binary::new(w, h);
        // A 3x2 grid with 2-px lines, one dropout pixel in the top line.
        for &y in &[20u32, 80, 140] {
            for x in 20..280 {
                b.set(x, y, true);
                b.set(x, y + 1, true);
            }
        }
        b.set(100, 20, false);
        b.set(100, 21, false);
        for &x in &[20u32, 150, 279] {
            for y in 20..142 {
                b.set(x, y, true);
            }
        }
        // "Text": short strokes inside a cell.
        for k in 0..8 {
            for y in 40..55 {
                b.set(40 + k * 10, y, true);
            }
            for x in 40 + k * 10..46 + k * 10 {
                b.set(x, 47, true);
            }
        }
        let lines = find_ruling_lines(&b, 40, 40);
        assert_eq!(lines.horizontal.len(), 3, "{:?}", lines.horizontal);
        assert_eq!(lines.vertical.len(), 3, "{:?}", lines.vertical);
        let rest = lines.remove_from(&b);
        assert!(rest.get(40, 45) && !rest.get(60, 80) && !rest.get(150, 100));
        let grids = find_grids(&lines, 3);
        assert_eq!(grids.len(), 1);
        assert_eq!(
            grids[0].bbox,
            PixelBox {
                x0: 20,
                y0: 20,
                x1: 280,
                y1: 142
            }
        );
    }
}
