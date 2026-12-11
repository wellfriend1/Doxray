//! Recover two-column OCR order when the page has a persistent text gutter.

use wellfriendpdf_engine::docmodel::{OrderNode, RegionKind, reading_order};
use wellfriendpdf_engine::analysis::layout::BBox;

use super::Line;
use super::ppocr::Region;

pub(super) fn learned(
    lines: &mut Vec<Line>, regions: &[Region], [width, height]: [u32; 2], [raster_width, raster_height]: [u32; 2],
    region_geometry: bool, hybrid: bool,
) -> bool {
    let sx = f64::from(width) / f64::from(raster_width);
    let sy = f64::from(height) / f64::from(raster_height);
    let regions: Vec<_> = regions.iter().filter_map(|region| {
        let [left, top, right, bottom] = region.bbox;
        if !region.bbox.iter().all(|value| value.is_finite()) || !(0.5..=1.0).contains(&region.score) {
            return None;
        }
        let bounds = [
            (left * sx).clamp(0.0, f64::from(width)), (top * sy).clamp(0.0, f64::from(height)),
            (right * sx).clamp(0.0, f64::from(width)), (bottom * sy).clamp(0.0, f64::from(height)),
        ];
        (bounds[0] < bounds[2] && bounds[1] < bounds[3]).then_some((bounds, region.score, region.category))
    }).collect();
    let matched: Vec<_> = lines.iter().map(|line| {
        let [left, top, right, bottom] = line.bounds.map(f64::from);
        let area = (right - left) * (bottom - top);
        regions.iter().enumerate().filter_map(|(index, (bounds, score, _))| {
            let [x0, y0, x1, y1] = *bounds;
            let overlap = (right.min(x1) - left.max(x0)).max(0.0) * (bottom.min(y1) - top.max(y0)).max(0.0);
            (area > 0.0 && 2.0 * overlap >= area).then_some((overlap, *score, index, overlap / area))
        }).max_by(|left, right| left.0.total_cmp(&right.0)
            .then_with(|| left.1.total_cmp(&right.1)).then_with(|| right.2.cmp(&left.2)))
            .map(|(_, _, index, coverage)| (index, coverage))
    }).collect();
    let unmatched = matched.iter().filter(|region| region.is_none()).count();
    let Some(&(first, _)) = matched.iter().flatten().next() else {
        return false;
    };
    if unmatched * 4 > lines.len() || matched.iter().flatten().all(|&(region, _)| region == first) {
        return false;
    }
    // Attach unmatched lines to a neighbor in the original stream; no text
    // is dropped, duplicated, or rewritten by the layout model.
    let mut previous = first;
    let mut order: Vec<_> = matched.iter().enumerate().map(|(index, region)| {
        previous = region.map(|(region, _)| region).unwrap_or(previous);
        (previous, index)
    }).collect();
    order.sort_unstable();
    if region_geometry {
        let mut positions = vec![Vec::new(); regions.len()];
        for (position, &(_, index)) in order.iter().enumerate() {
            let Some((region, coverage)) = matched[index] else {
                continue;
            };
            let (_, score, category) = regions[region];
            if coverage >= 0.85 && score >= 0.70
                && matches!(category, Some(0 | 2 | 4 | 6 | 7 | 8 | 10 | 12 | 17 | 18 | 19 | 22))
            {
                positions[region].push(position);
            }
        }
        for positions in positions.iter().filter(|positions| positions.len() >= 2) {
            let mut indices: Vec<_> = positions.iter().map(|&position| order[position].1).collect();
            if hybrid {
                xy_cut(lines, &mut indices, 0);
            } else {
                visual_rows(lines, &mut indices);
            }
            for (&position, index) in positions.iter().zip(indices) {
                order[position].1 = index;
            }
        }
    }
    apply_order(lines, order.into_iter().map(|(_, index)| index));
    true
}

fn median_height(lines: &[Line], indices: &[usize]) -> f64 {
    let mut heights: Vec<_> = indices.iter().map(|&index| {
        let [_, top, _, bottom] = lines[index].bounds;
        bottom - top
    }).collect();
    heights.sort_unstable();
    let middle = heights.len() / 2;
    (f64::from(heights[(heights.len() - 1) / 2]) + f64::from(heights[middle])) / 2.0
}

fn xy_cut(lines: &[Line], indices: &mut [usize], depth: u8) {
    let height = median_height(lines, indices).max(1.0);
    if depth < 8 && indices.len() >= 8 {
        // A horizontal gap can isolate a full-width heading from its body.
        // A vertical cut requires sustained text on both sides at the same
        // height; otherwise an indented paragraph can look like two columns.
        if let Some(split) = whitespace_cut(lines, indices, 1, height * 1.5, 2, 0.0)
            .or_else(|| whitespace_cut(lines, indices, 0, height * 1.8, 4, height * 3.0))
        {
            let (first, second) = indices.split_at_mut(split);
            xy_cut(lines, first, depth + 1);
            xy_cut(lines, second, depth + 1);
            return;
        }
    }
    visual_rows(lines, indices);
}

fn whitespace_cut(
    lines: &[Line], indices: &mut [usize], axis: usize, min_gap: f64,
    min_group: usize, min_overlap: f64,
) -> Option<usize> {
    indices.sort_by_key(|&index| (lines[index].bounds[axis], index));
    let mut end = lines[indices[0]].bounds[axis + 2];
    let mut best = None;
    let mut best_gap = min_gap;
    for split in 1..indices.len() {
        let bounds = lines[indices[split]].bounds;
        let gap = f64::from(bounds[axis].saturating_sub(end));
        end = end.max(bounds[axis + 2]);
        if split.min(indices.len() - split) < min_group || gap <= best_gap {
            continue;
        }
        if axis == 0 {
            let y_span = |group: &[usize]| {
                group.iter().fold((u32::MAX, 0), |(top, bottom), &i| {
                    (top.min(lines[i].bounds[1]), bottom.max(lines[i].bounds[3]))
                })
            };
            let (top, bottom) = y_span(&indices[..split]);
            let (other_top, other_bottom) = y_span(&indices[split..]);
            if f64::from(bottom.min(other_bottom).saturating_sub(top.max(other_top))) < min_overlap {
                continue;
            }
        }
        best = Some(split);
        best_gap = gap;
    }
    best
}

fn visual_rows(lines: &[Line], indices: &mut [usize]) {
    let tolerance = 0.35 * median_height(lines, indices);
    let center = |index: usize| {
        let [_, top, _, bottom] = lines[index].bounds;
        (f64::from(top) + f64::from(bottom)) / 2.0
    };
    indices.sort_by(|&left, &right| center(left).total_cmp(&center(right)));
    let mut remainder = indices;
    while let Some(&first) = remainder.first() {
        let limit = center(first) + tolerance;
        let count = remainder.partition_point(|&index| center(index) <= limit);
        let (row, rest) = remainder.split_at_mut(count);
        row.sort_by_key(|&index| lines[index].bounds[0]);
        remainder = rest;
    }
}

pub(super) fn recover(lines: &mut Vec<Line>, [width, height]: [u32; 2]) {
    // Restrict the graph to ordinary page layouts; retain the engine's order
    // for sparse pages and large, unusually segmented forms.
    if !(16..=512).contains(&lines.len()) {
        return;
    }
    let mut heights: Vec<_> = lines.iter().map(|line| line.bounds[3] - line.bounds[1]).collect();
    heights.sort_unstable();
    let line_height = heights[heights.len() / 2].max(1);
    let Some(gutter) = gutter(lines, width, height, line_height) else {
        return;
    };
    let nodes: Vec<_> = lines.iter().enumerate().map(|(index, line)| {
        let [x0, top, x1, bottom] = line.bounds.map(f64::from);
        let bbox = BBox { x0, x1, y0: f64::from(height) - bottom, y1: f64::from(height) - top };
        OrderNode::pre_columned(bbox, RegionKind::Text, index, false, column(line, gutter))
    }).collect();
    let indices = reading_order(&nodes, false, f64::from(line_height));
    apply_order(lines, indices);
}

fn apply_order(lines: &mut Vec<Line>, indices: impl IntoIterator<Item = usize>) {
    let mut original: Vec<_> = std::mem::take(lines).into_iter().map(Some).collect();
    lines.extend(indices.into_iter().filter_map(|index| original[index].take()));
}

fn column(line: &Line, gutter: u32) -> Option<usize> {
    if line.bounds[2] <= gutter {
        Some(0)
    } else if line.bounds[0] >= gutter {
        Some(1)
    } else {
        None
    }
}

fn gutter(lines: &[Line], width: u32, height: u32, line_height: u32) -> Option<u32> {
    // Ignore short table cells, but count any line crossing the gutter.
    let min_text_width = (width / 10).max(6 * line_height);
    (28..=72).step_by(2).filter_map(|percent| {
        let x = (u64::from(width) * percent / 100) as u32;
        let mut bands = [Band::default(), Band::default()];
        let mut obstructed = 0;
        for line in lines {
            let [left, top, right, bottom] = line.bounds;
            let side = column(line, x);
            if left < x.saturating_add(line_height) && x.saturating_sub(line_height) < right {
                obstructed += 1;
            }
            if let Some(side) = side && right - left >= min_text_width {
                bands[side].include(top, bottom);
            }
        }
        let [left, right] = bands;
        let overlap = left.bottom.min(right.bottom).saturating_sub(left.top.max(right.top));
        let support = left.lines.min(right.lines);
        let balanced = support * 3 >= left.lines.max(right.lines);
        (support >= 8 && balanced && obstructed * 5 <= lines.len() && overlap >= height / 4)
            .then_some((support, overlap, usize::MAX - obstructed, x))
    }).max().map(|(_, _, _, x)| x)
}

struct Band {
    top: u32,
    bottom: u32,
    lines: usize,
}

impl Default for Band {
    fn default() -> Self {
        Self { top: u32::MAX, bottom: 0, lines: 0 }
    }
}

impl Band {
    fn include(&mut self, top: u32, bottom: u32) {
        self.top = self.top.min(top);
        self.bottom = self.bottom.max(bottom);
        self.lines += 1;
    }
}
