//! The geometry pass over one page: binarize, find and remove ruling lines,
//! label components, drop specks and border slivers, find checkboxes, cut regions, then lines
//! and words per region (plan §6.4 and architecture §8.4 step 1).

use ocr_core::PixelBox;
use rayon::prelude::*;

use crate::binarize::{SauvolaParams, binarize_auto, sauvola};
use crate::checkbox::{
    Checkbox, find_blob_checkboxes, find_checkboxes, marks_inside, refine_blob_checkboxes,
};
use crate::components::{
    Components, connected_components, default_speck_area, estimate_text_height,
};
use crate::illumination::prepare_page;
use crate::image::{Binary, Gray};
use crate::layout::{
    LineDirection, Region, RegionKind, TextLine, XyCutParams, find_lines, find_words,
    segment_regions,
};
use crate::ruling::{RulingLines, default_kernels, find_grids, find_ruling_lines};

#[derive(Clone, Copy, Debug, Default)]
pub struct AnalyzeOptions {
    pub direction: LineDirection,
    pub xy_cut: XyCutParams,
    /// Overrides the measured text height (pixels).
    pub text_height: Option<f64>,
    /// Skip [`prepare_page`] (illumination and contrast); for clean renders.
    pub skip_prepare: bool,
    /// Words are solid blobs (a faint page binarized by mid-range): a
    /// horizontal rule must be longer than eight text heights, not three.
    pub blob_words: bool,
}

/// A line with the region it belongs to.
#[derive(Clone, Debug, PartialEq)]
pub struct PageLine {
    pub region: u32,
    pub line: TextLine,
}

/// A word with the line it belongs to.
#[derive(Clone, Debug, PartialEq)]
pub struct PageWord {
    pub line: u32,
    pub bbox: PixelBox,
    pub components: Vec<u32>,
}

/// Everything the geometry pass found on a page, in reading order.
#[derive(Clone, Debug)]
pub struct PageAnalysis {
    pub width: u32,
    pub height: u32,
    pub text_height: f64,
    /// The binarized page, ruling lines included.
    pub binary: Binary,
    pub ruling: RulingLines,
    /// Components of the page without ruling lines.
    pub components: Components,
    pub regions: Vec<Region>,
    pub lines: Vec<PageLine>,
    pub words: Vec<PageWord>,
    pub checkboxes: Vec<Checkbox>,
}

/// Runs the full geometry pass on a greyscale page.
pub fn analyze_page(gray: &Gray, opts: &AnalyzeOptions) -> PageAnalysis {
    let prepared;
    let gray = if opts.skip_prepare {
        gray
    } else {
        prepared = prepare_page(gray, opts.text_height);
        &prepared
    };
    match opts.text_height {
        Some(h) => analyze_binary(sauvola(gray, SauvolaParams::for_text_height(h)), h, opts),
        None => {
            let auto = binarize_auto(gray);
            let opts = AnalyzeOptions {
                blob_words: opts.blob_words || auto.faint,
                ..*opts
            };
            let mut a = analyze_binary(auto.binary, auto.text_height, &opts);
            if opts.blob_words {
                refine_blob_checkboxes(gray, &mut a.checkboxes);
            }
            a
        }
    }
}

/// Runs the geometry pass on an already binarized page.
pub fn analyze_binary(binary: Binary, text_height: f64, opts: &AnalyzeOptions) -> PageAnalysis {
    let (hk, vk) = default_kernels(text_height);
    let hk = if opts.blob_words {
        hk.max((8.0 * text_height).round() as u32)
    } else {
        hk
    };
    let ruling = find_ruling_lines(&binary, hk, vk);
    let clean = ruling.remove_from(&binary);
    let components = connected_components(&clean);
    // Re-measure on the clean page: rules no longer distort the estimate.
    let text_height = opts
        .text_height
        .or_else(|| estimate_text_height(&components))
        .unwrap_or(text_height);
    let speck = default_speck_area(text_height);
    // Slivers along the image border (scanner edges, the surface left after
    // perspective correction) are not text.
    let (w, h) = (binary.width, binary.height);
    let sliver = |c: &crate::components::Component| {
        let b = c.bbox;
        let touches = b.x0 == 0 || b.y0 == 0 || b.x1 >= w || b.y1 >= h;
        touches && (c.width().min(c.height()) as f64) <= (0.25 * text_height).max(2.0)
    };
    let members: Vec<u32> = (0..components.len() as u32)
        .filter(|&i| {
            let c = &components.components[i as usize];
            c.area >= speck && !sliver(c)
        })
        .collect();
    let checkboxes = if opts.blob_words {
        find_blob_checkboxes(&clean, &components, &members, text_height)
    } else {
        find_checkboxes(&clean, &components, &members, text_height)
    };
    let mut excluded = vec![false; components.len()];
    for c in &checkboxes {
        excluded[c.component as usize] = true;
    }
    for m in marks_inside(&components, &members, &checkboxes) {
        excluded[m as usize] = true;
    }
    let members: Vec<u32> = members
        .into_iter()
        .filter(|&m| !excluded[m as usize])
        .collect();
    let grids = find_grids(&ruling, (text_height / 2.0).round() as u32 + 2);
    let regions = segment_regions(&components, &members, text_height, &grids, opts.xy_cut);
    let per_region: Vec<Vec<(TextLine, Vec<crate::layout::WordBox>)>> = regions
        .par_iter()
        .map(|r| {
            if r.kind == RegionKind::Figure {
                return Vec::new();
            }
            find_lines(&components, &r.components, text_height, opts.direction)
                .into_iter()
                .map(|l| {
                    let words = find_words(&components, &l, text_height, opts.direction);
                    (l, words)
                })
                .collect()
        })
        .collect();
    let mut lines = Vec::new();
    let mut words = Vec::new();
    for (r, region_lines) in regions.iter().zip(per_region) {
        for (line, line_words) in region_lines {
            let li = lines.len() as u32;
            words.extend(line_words.into_iter().map(|w| PageWord {
                line: li,
                bbox: w.bbox,
                components: w.components,
            }));
            lines.push(PageLine { region: r.id, line });
        }
    }
    PageAnalysis {
        width: binary.width,
        height: binary.height,
        text_height,
        binary,
        ruling,
        components,
        regions,
        lines,
        words,
        checkboxes,
    }
}

/// Labels a binary page and measures its text height (for callers that only
/// need components).
pub fn components_and_height(binary: &Binary) -> (Components, Option<f64>) {
    let comps = connected_components(binary);
    let h = estimate_text_height(&comps);
    (comps, h)
}
