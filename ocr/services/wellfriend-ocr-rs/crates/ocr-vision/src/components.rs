//! Connected components with 8-connectivity: a two-pass union-find over
//! horizontal runs (each run is one provisional label; runs touching a run
//! of the previous row, diagonals included, are united). Components are
//! numbered in raster order of their first pixel, so labels are deterministic.

use ocr_core::PixelBox;

use crate::image::Binary;

/// One horizontal run of ink: `[x0, x1)` on row `y`, owned by `label`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run {
    pub y: u32,
    pub x0: u32,
    pub x1: u32,
    pub label: u32,
}

/// Statistics of one component.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Component {
    pub bbox: PixelBox,
    /// Ink pixels.
    pub area: u32,
    /// Centroid of the ink pixels (pixel centres at `x + 0.5`).
    pub cx: f64,
    pub cy: f64,
}

impl Component {
    pub fn width(&self) -> u32 {
        self.bbox.width()
    }

    pub fn height(&self) -> u32 {
        self.bbox.height()
    }

    /// Ink share of the bounding box.
    pub fn density(&self) -> f64 {
        self.area as f64 / (self.width() as f64 * self.height() as f64).max(1.0)
    }
}

/// All components of a mask, plus the runs that make them up.
#[derive(Clone, Debug, Default)]
pub struct Components {
    pub width: u32,
    pub height: u32,
    pub components: Vec<Component>,
    /// Runs in raster order.
    pub runs: Vec<Run>,
    /// `runs` indices grouped by component: component `i` owns
    /// `run_index[run_offsets[i]..run_offsets[i + 1]]`.
    run_offsets: Vec<u32>,
    run_index: Vec<u32>,
}

impl Components {
    /// The runs of component `i`, top to bottom.
    pub fn runs_of(&self, i: usize) -> impl Iterator<Item = &Run> + '_ {
        let (a, b) = (
            self.run_offsets[i] as usize,
            self.run_offsets[i + 1] as usize,
        );
        self.run_index[a..b]
            .iter()
            .map(move |&r| &self.runs[r as usize])
    }

    pub fn len(&self) -> usize {
        self.components.len()
    }

    pub fn is_empty(&self) -> bool {
        self.components.is_empty()
    }
}

fn find(parent: &mut [u32], mut x: u32) -> u32 {
    let mut root = x;
    while parent[root as usize] != root {
        root = parent[root as usize];
    }
    while parent[x as usize] != root {
        let next = parent[x as usize];
        parent[x as usize] = root;
        x = next;
    }
    root
}

fn union(parent: &mut [u32], a: u32, b: u32) {
    let (ra, rb) = (find(parent, a), find(parent, b));
    if ra != rb {
        // The smaller index (earlier in raster order) stays the root.
        let (lo, hi) = if ra < rb { (ra, rb) } else { (rb, ra) };
        parent[hi as usize] = lo;
    }
}

/// Labels the 8-connected components of `mask`.
pub fn connected_components(mask: &Binary) -> Components {
    let (w, h) = (mask.width, mask.height);
    let mut runs: Vec<Run> = Vec::new();
    let mut parent: Vec<u32> = Vec::new();
    let mut prev = 0..0usize;
    for y in 0..h {
        let row = mask.row(y);
        let start = runs.len();
        let mut x = 0usize;
        while x < row.len() {
            if row[x] == 0 {
                // Skip background quickly.
                match row[x..].iter().position(|&v| v != 0) {
                    Some(p) => x += p,
                    None => break,
                }
            }
            let x0 = x;
            while x < row.len() && row[x] != 0 {
                x += 1;
            }
            let id = runs.len() as u32;
            runs.push(Run {
                y,
                x0: x0 as u32,
                x1: x as u32,
                label: id,
            });
            parent.push(id);
        }
        // Unite with touching runs of the previous row (8-connectivity:
        // [a, b) touches [x0, x1) when a <= x1 and b >= x0).
        let mut j = prev.start;
        for i in start..runs.len() {
            let (x0, x1) = (runs[i].x0, runs[i].x1);
            while j < prev.end && runs[j].x1 < x0 {
                j += 1;
            }
            let mut k = j;
            while k < prev.end && runs[k].x0 <= x1 {
                union(&mut parent, i as u32, k as u32);
                k += 1;
            }
        }
        prev = start..runs.len();
    }
    // Resolve roots to dense labels in raster order of first run.
    let mut label_of_root = vec![u32::MAX; runs.len()];
    let mut components: Vec<Component> = Vec::new();
    let mut sums: Vec<(f64, f64)> = Vec::new();
    for (i, run) in runs.iter_mut().enumerate() {
        let root = find(&mut parent, i as u32) as usize;
        if label_of_root[root] == u32::MAX {
            label_of_root[root] = components.len() as u32;
            let r = *run;
            components.push(Component {
                bbox: PixelBox {
                    x0: r.x0,
                    y0: r.y,
                    x1: r.x1,
                    y1: r.y + 1,
                },
                area: 0,
                cx: 0.0,
                cy: 0.0,
            });
            sums.push((0.0, 0.0));
        }
        let label = label_of_root[root];
        let r = run;
        r.label = label;
        let c = &mut components[label as usize];
        let len = r.x1 - r.x0;
        c.area += len;
        c.bbox.x0 = c.bbox.x0.min(r.x0);
        c.bbox.x1 = c.bbox.x1.max(r.x1);
        c.bbox.y1 = c.bbox.y1.max(r.y + 1);
        let s = &mut sums[label as usize];
        // Sum of pixel-centre x over the run, and y times the run length.
        s.0 += (r.x0 as f64 + r.x1 as f64) * len as f64 / 2.0;
        s.1 += (r.y as f64 + 0.5) * len as f64;
    }
    for (c, s) in components.iter_mut().zip(&sums) {
        c.cx = s.0 / c.area as f64;
        c.cy = s.1 / c.area as f64;
    }
    // Group run indices by label (counting sort keeps raster order).
    let mut run_offsets = vec![0u32; components.len() + 1];
    for r in &runs {
        run_offsets[r.label as usize + 1] += 1;
    }
    for i in 0..components.len() {
        run_offsets[i + 1] += run_offsets[i];
    }
    let mut fill = run_offsets.clone();
    let mut run_index = vec![0u32; runs.len()];
    for (i, r) in runs.iter().enumerate() {
        let slot = &mut fill[r.label as usize];
        run_index[*slot as usize] = i as u32;
        *slot += 1;
    }
    Components {
        width: w,
        height: h,
        components,
        runs,
        run_offsets,
        run_index,
    }
}

/// A copy of `mask` without the components `remove` returns true for.
pub fn remove_components(
    mask: &Binary,
    comps: &Components,
    remove: impl Fn(&Component) -> bool,
) -> Binary {
    let mut out = mask.clone();
    let w = mask.width as usize;
    for r in &comps.runs {
        if remove(&comps.components[r.label as usize]) {
            let base = r.y as usize * w;
            out.data[base + r.x0 as usize..base + r.x1 as usize].fill(0);
        }
    }
    out
}

/// The default speck size for a median text height: specks smaller than
/// 3 px are always noise (architecture §6.2); the bound grows with the text
/// (0.5 % of the squared text height) so 300-dpi noise goes while i-dots and
/// full stops (about 6 % of it) stay.
pub fn default_speck_area(text_height: f64) -> u32 {
    (0.005 * text_height * text_height).ceil().max(3.0) as u32
}

/// Removes components with fewer than `min_area` ink pixels.
pub fn despeckle(mask: &Binary, comps: &Components, min_area: u32) -> Binary {
    remove_components(mask, comps, |c| c.area < min_area)
}

/// Whether a component looks like a glyph (or a glyph part) on a page of
/// the given size: not a long rule, not a speck, not a page-sized blob.
pub fn is_text_like(c: &Component, page_width: u32, page_height: u32) -> bool {
    let (w, h) = (c.width() as f64, c.height() as f64);
    h >= 3.0
        && c.area >= 6
        && h <= page_height as f64 / 8.0
        && w <= page_width as f64 / 4.0
        && w / h <= 4.0
        && h / w <= 12.0
        && c.density() >= 0.08
}

/// Median height of text-like components. Punctuation and i-dots are
/// dropped in a second pass (anything under 40 % of the first median), so
/// the result tracks the letters. `None` when there are no letters.
pub fn estimate_text_height(comps: &Components) -> Option<f64> {
    let mut heights: Vec<u32> = comps
        .components
        .iter()
        .filter(|c| is_text_like(c, comps.width, comps.height))
        .map(|c| c.height())
        .collect();
    if heights.len() < 3 {
        return None;
    }
    heights.sort_unstable();
    let m0 = heights[heights.len() / 2] as f64;
    let kept: Vec<u32> = heights
        .into_iter()
        .filter(|&h| h as f64 >= 0.4 * m0)
        .collect();
    Some(kept[kept.len() / 2] as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mask(rows: &[&str]) -> Binary {
        let h = rows.len() as u32;
        let w = rows[0].len() as u32;
        let data = rows
            .iter()
            .flat_map(|r| r.bytes().map(|b| (b == b'#') as u8))
            .collect();
        Binary {
            width: w,
            height: h,
            data,
        }
    }

    #[test]
    fn eight_connectivity_joins_diagonals() {
        let m = mask(&["#...#", ".#.#.", "..#..", ".....", "##..#"]);
        let c = connected_components(&m);
        assert_eq!(c.len(), 3);
        assert_eq!(c.components[0].area, 5);
        assert_eq!(
            c.components[0].bbox,
            PixelBox {
                x0: 0,
                y0: 0,
                x1: 5,
                y1: 3
            }
        );
        assert_eq!(
            c.components[1].bbox,
            PixelBox {
                x0: 0,
                y0: 4,
                x1: 2,
                y1: 5
            }
        );
        assert_eq!(c.components[2].area, 1);
        assert!((c.components[0].cx - 2.5).abs() < 1e-9);
        assert_eq!(c.runs_of(0).count(), 5);
    }

    #[test]
    fn u_shapes_merge_late() {
        // Two arms that only meet on the last row must be one component.
        let m = mask(&["#...#", "#...#", "#...#", "#####"]);
        let c = connected_components(&m);
        assert_eq!(c.len(), 1);
        assert_eq!(c.components[0].area, 11);
    }

    #[test]
    fn despeckle_drops_small_components() {
        let m = mask(&["#.....", "...###", "...###", "#....."]);
        let c = connected_components(&m);
        let d = despeckle(&m, &c, 3);
        assert_eq!(d.ink_count(), 6);
        assert!(!d.get(0, 0) && d.get(4, 1));
    }
}
