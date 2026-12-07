//! Small pixel-box helpers and the mapping from corrected-image pixels back
//! to the canonical page (the original image, page-relative).

use ocr_core::{BoxN, Geometry, PixelBox, Projective};
use serde::{Deserialize, Serialize};

pub fn px(x0: u32, y0: u32, x1: u32, y1: u32) -> PixelBox {
    PixelBox {
        x0,
        y0,
        x1: x1.max(x0),
        y1: y1.max(y0),
    }
}

pub fn area(b: &PixelBox) -> u64 {
    b.width() as u64 * b.height() as u64
}

pub fn overlap(a: &PixelBox, b: &PixelBox) -> u64 {
    let w = a.x1.min(b.x1).saturating_sub(a.x0.max(b.x0)) as u64;
    let h = a.y1.min(b.y1).saturating_sub(a.y0.max(b.y0)) as u64;
    w * h
}

pub fn iou(a: &PixelBox, b: &PixelBox) -> f64 {
    let i = overlap(a, b) as f64;
    let u = area(a) as f64 + area(b) as f64 - i;
    if u <= 0.0 { 0.0 } else { i / u }
}

pub fn center(b: &PixelBox) -> (f64, f64) {
    ((b.x0 + b.x1) as f64 / 2.0, (b.y0 + b.y1) as f64 / 2.0)
}

pub fn contains_point(b: &PixelBox, x: f64, y: f64) -> bool {
    x >= b.x0 as f64 && x <= b.x1 as f64 && y >= b.y0 as f64 && y <= b.y1 as f64
}

/// Vertical overlap of two boxes in pixels.
pub fn y_overlap(a: &PixelBox, b: &PixelBox) -> u32 {
    a.y1.min(b.y1).saturating_sub(a.y0.max(b.y0))
}

/// Horizontal overlap of two boxes in pixels.
pub fn x_overlap(a: &PixelBox, b: &PixelBox) -> u32 {
    a.x1.min(b.x1).saturating_sub(a.x0.max(b.x0))
}

pub fn union_all<'a>(boxes: impl IntoIterator<Item = &'a PixelBox>) -> Option<PixelBox> {
    boxes.into_iter().fold(None, |acc: Option<PixelBox>, b| {
        Some(acc.map_or(*b, |a| a.union(b)))
    })
}

/// Grows a box by `pad` pixels on every side, clamped to the image.
pub fn pad(b: &PixelBox, pad: u32, width: u32, height: u32) -> PixelBox {
    PixelBox {
        x0: b.x0.saturating_sub(pad),
        y0: b.y0.saturating_sub(pad),
        x1: (b.x1 + pad).min(width),
        y1: (b.y1 + pad).min(height),
    }
}

/// The corrected-image frame: its size, the original image's size and the
/// recorded map back to the original (plan §6.2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Frame {
    pub corrected: (u32, u32),
    pub original: (u32, u32),
    pub to_original: Projective,
}

impl Frame {
    pub fn identity(width: u32, height: u32) -> Frame {
        Frame {
            corrected: (width, height),
            original: (width, height),
            to_original: Projective::IDENTITY,
        }
    }

    /// A corrected-frame pixel rectangle as a canonical geometry on the original image.
    pub fn geometry_f(&self, r: [f64; 4]) -> Geometry {
        self.to_original.map_rect(r, self.original)
    }

    pub fn geometry(&self, b: &PixelBox) -> Geometry {
        self.geometry_f([b.x0 as f64, b.y0 as f64, b.x1 as f64, b.y1 as f64])
    }

    /// A corrected-frame page-relative box as a corrected pixel box.
    pub fn to_px(&self, b: &BoxN) -> PixelBox {
        b.to_pixels(self.corrected.0, self.corrected.1)
    }

    /// A corrected pixel box as a corrected-frame page-relative box.
    pub fn to_n(&self, b: &PixelBox) -> BoxN {
        BoxN::from_pixels(*b, self.corrected.0, self.corrected.1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_frame_maps_pixels_to_page_units() {
        let f = Frame::identity(200, 100);
        let g = f.geometry(&px(20, 10, 120, 60));
        assert_eq!(g.bbox, BoxN::new(0.1, 0.1, 0.6, 0.6));
        let back = f.to_px(&BoxN::new(0.1, 0.1, 0.6, 0.6));
        assert!(
            back.x0 == 20
                && back.y0 == 10
                && back.x1.abs_diff(120) <= 1
                && back.y1.abs_diff(60) <= 1,
            "{back:?}"
        );
        assert!((iou(&px(0, 0, 10, 10), &px(5, 0, 15, 10)) - 1.0 / 3.0).abs() < 1e-9);
    }
}
