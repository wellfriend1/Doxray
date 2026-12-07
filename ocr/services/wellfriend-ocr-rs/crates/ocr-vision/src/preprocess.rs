//! The preprocess stage (plan §6.2) as one call: low-resolution upscale,
//! perspective correction for photos, orientation, deskew. Every correction
//! is composed into one mapping from the corrected image back to the
//! original, so boxes found on the corrected image are reported on the
//! upload.
//!
//! **Low resolution.** Binarization, components and the orientation cues
//! need letters a dozen pixels tall; at 50–100 dpi body text is 4–10 px
//! and blurs into blobs. A page whose measured text height is under
//! [`PreprocessOptions::min_text_height`] is analysed on a bilinear upscale
//! (an integer factor, at most [`PreprocessOptions::max_upscale`]) that
//! brings the text to about [`PreprocessOptions::analysis_text_height`].
//! The scale is part of the recorded map, so every box still lands on the
//! upload, with sub-pixel precision.

use crate::binarize::binarize_auto;
use crate::components::{connected_components, estimate_text_height};
use crate::deskew::{rotate, rotate_quarter};
use crate::illumination::prepare_page;
use crate::image::Gray;
use crate::orientation::{Orientation, UpDownHint, detect_orientation_with, line_energies};
use crate::perspective::correct_perspective;
use crate::transform::Homography;

#[derive(Clone, Copy, Debug)]
pub struct PreprocessOptions {
    /// Look for a page quadrilateral (photos).
    pub perspective: bool,
    pub orientation: bool,
    pub deskew: bool,
    /// Quarter turns below this confidence are not applied (the page is
    /// read as-is; architecture §6.3).
    pub min_orientation_confidence: f64,
    /// Smaller skews are left alone.
    pub min_skew_degrees: f64,
    /// The page's script family, when known.
    pub updown_hint: UpDownHint,
    /// Apply this clockwise quarter turn instead of detecting one (a
    /// confirmed orientation).
    pub rotation: Option<u16>,
    /// Pages whose text is shorter than this (pixels) are upscaled for
    /// analysis; 0 turns upscaling off.
    pub min_text_height: f64,
    /// The text height an upscale aims for.
    pub analysis_text_height: f64,
    pub max_upscale: u32,
}

impl Default for PreprocessOptions {
    fn default() -> Self {
        PreprocessOptions {
            perspective: true,
            orientation: true,
            deskew: true,
            min_orientation_confidence: 0.3,
            min_skew_degrees: 0.05,
            updown_hint: UpDownHint::Auto,
            rotation: None,
            min_text_height: 12.0,
            analysis_text_height: 20.0,
            max_upscale: 4,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Preprocessed {
    pub image: Gray,
    /// Corrected pixel coordinates to original pixel coordinates.
    pub to_original: Homography,
    /// Clockwise quarter turn applied (0, 90, 180 or 270).
    pub rotation: u16,
    /// Skew corrected, in degrees (the lines' angle before correction).
    pub skew_degrees: f64,
    /// The page quadrilateral on the original, when perspective was corrected.
    pub perspective_quad: Option<[(f64, f64); 4]>,
    pub orientation: Option<Orientation>,
    /// The upscale applied for analysis (1 = none).
    pub scale: u32,
}

/// The most an orientation measured on a page upscaled three times or more
/// can be trusted (still above the default application threshold, below
/// the pipeline's default confirmation threshold), unless two independent
/// cues agree ([`crate::orientation::Orientation::corroborated`]).
pub const LOW_RESOLUTION_ORIENTATION_TRUST: f64 = 0.45;

/// The integer upscale that brings a page's text to the analysis height:
/// 1 when its text is tall enough (or none is found).
pub fn analysis_scale(gray: &Gray, opts: &PreprocessOptions) -> u32 {
    if opts.min_text_height <= 0.0 || opts.max_upscale <= 1 {
        return 1;
    }
    // Large pages are measured at half size (a quarter of the work), very
    // large ones (a 300 dpi A4 page) first at a third: their text is rarely
    // small. Only when that coarse look finds no text, or text near the
    // threshold, is the page measured again at half size.
    let long = gray.width.max(gray.height);
    if long > 3000 {
        match measured_text_height(gray, 3) {
            Some(th) if th >= 1.5 * opts.min_text_height => return 1,
            _ => {}
        }
    }
    let factor = if long > 1800 { 2 } else { 1 };
    let Some(th) = measured_text_height(gray, factor) else {
        return 1;
    };
    if th >= opts.min_text_height {
        return 1;
    }
    ((opts.analysis_text_height / th.max(1.0)).round() as u32).clamp(2, opts.max_upscale)
}

/// The text height of `gray` measured on a copy shrunk `factor` times, in
/// the page's own pixels; `None` without text.
fn measured_text_height(gray: &Gray, factor: u32) -> Option<f64> {
    let small = gray.downscale(factor);
    let auto = binarize_auto(&prepare_page(&small, None));
    let comps = connected_components(&auto.binary);
    // Across the lines: component heights when the lines run horizontally,
    // widths when the page lies on its side.
    let (rows, columns) = line_energies(&comps);
    let th = if columns > rows {
        let turned = connected_components(&auto.binary.rotate90s(90));
        estimate_text_height(&turned)
    } else {
        estimate_text_height(&comps)
    };
    th.map(|h| h * factor as f64)
}

/// Upscale (low resolution), perspective, then orientation, then deskew.
pub fn preprocess(gray: &Gray, opts: &PreprocessOptions) -> Preprocessed {
    let scale = analysis_scale(gray, opts);
    let mut image = gray.upscale(scale);
    let s = 1.0 / scale as f64;
    let mut to_original = Homography {
        m: [s, 0.0, 0.0, 0.0, s, 0.0, 0.0, 0.0, 1.0],
    };
    let mut perspective_quad = None;
    if opts.perspective
        && let Some(p) = correct_perspective(&image)
    {
        image = p.image;
        to_original = to_original.compose(&p.to_original);
        perspective_quad = Some(p.quad.map(|(x, y)| (x * s, y * s)));
    }
    let mut rotation = 0u16;
    let mut skew = 0.0f64;
    let mut orientation = None;
    if opts.orientation || opts.deskew {
        let auto = binarize_auto(&prepare_page(&image, None));
        let comps = connected_components(&auto.binary);
        let mut o = detect_orientation_with(&auto.binary, &comps, opts.updown_hint);
        if scale >= 3 && !o.corroborated {
            // Text under about 7 px on the upload: the up/down cues were
            // measured on blurred blobs, so one cue alone is never sure.
            o.confidence = o.confidence.min(LOW_RESOLUTION_ORIENTATION_TRUST);
        }
        if let Some(r) = opts.rotation {
            rotation = r % 360;
        } else if opts.orientation && o.confidence >= opts.min_orientation_confidence {
            rotation = o.rotation;
        }
        // The skew was measured along the detected line axis; it applies
        // when that axis ends up horizontal, else it is measured again.
        skew = if rotation % 180 == o.rotation % 180 {
            o.skew_degrees
        } else if opts.deskew {
            let turned = connected_components(&auto.binary.rotate90s(rotation));
            let h = estimate_text_height(&turned).unwrap_or(10.0);
            crate::deskew::estimate_skew(&turned, h).degrees
        } else {
            0.0
        };
        orientation = Some(o);
    }
    if rotation != 0 {
        let (r, c) = rotate_quarter(&image, rotation);
        image = r;
        to_original = to_original.compose(&Homography::from_affine(&c.to_original));
    }
    if opts.deskew && skew.abs() >= opts.min_skew_degrees {
        let (r, c) = rotate(&image, -skew, 255);
        image = r;
        to_original = to_original.compose(&Homography::from_affine(&c.to_original));
    } else {
        skew = 0.0;
    }
    Preprocessed {
        image,
        to_original,
        rotation,
        skew_degrees: skew,
        perspective_quad,
        orientation,
        scale,
    }
}
