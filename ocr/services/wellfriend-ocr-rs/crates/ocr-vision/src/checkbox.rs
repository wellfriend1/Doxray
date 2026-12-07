//! Checkboxes (selection elements): square-ish components about the size of
//! the text whose four sides are each an almost fully inked straight line and whose bounding
//! box is not filled the way a solid glyph is, with ink in all four corners
//! (round glyphs such as a bold "o" leave them empty), and a thin frame:
//! the band just inside each side is mostly paper. The share of ink in the
//! interior (inset past the frame) decides `selected`: a tick, a cross or a
//! fill all add interior ink; an empty box has almost none.

use ocr_core::PixelBox;

use crate::components::Components;
use crate::image::Binary;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Checkbox {
    pub bbox: PixelBox,
    pub component: u32,
    pub selected: bool,
    /// Ink share of the interior, 0..=1.
    pub fill_ratio: f64,
    /// 0..=1: distance of the fill ratio from the decision threshold.
    pub confidence: f64,
}

/// Interior ink share at or above which a box counts as selected.
pub const SELECTED_FILL: f64 = 0.06;

fn side_coverage(binary: &Binary, b: PixelBox, t: u32) -> [f64; 4] {
    let covered =
        |along: std::ops::Range<u32>, across: std::ops::Range<u32>, horizontal: bool| -> f64 {
            let n = along.len().max(1) as f64;
            let hits = along
                .filter(|&a| {
                    across.clone().any(|c| {
                        if horizontal {
                            binary.get(a, c)
                        } else {
                            binary.get(c, a)
                        }
                    })
                })
                .count();
            hits as f64 / n
        };
    [
        covered(b.x0..b.x1, b.y0..b.y0 + t, true),
        covered(b.x0..b.x1, b.y1 - t..b.y1, true),
        covered(b.y0..b.y1, b.x0..b.x0 + t, false),
        covered(b.y0..b.y1, b.x1 - t..b.x1, false),
    ]
}

/// Per side, the best single row (or column) within the side band: a
/// frame's side is one straight inked line; serifs or bowls cover only part
/// of any one row.
fn straight_side_coverage(binary: &Binary, b: PixelBox, t: u32) -> [f64; 4] {
    let row = |y: u32| {
        (b.x0..b.x1).filter(|&x| binary.get(x, y)).count() as f64 / b.width().max(1) as f64
    };
    let col = |x: u32| {
        (b.y0..b.y1).filter(|&y| binary.get(x, y)).count() as f64 / b.height().max(1) as f64
    };
    let best = |it: &mut dyn Iterator<Item = f64>| it.fold(0.0, f64::max);
    [
        best(&mut (b.y0..b.y0 + t).map(row)),
        best(&mut (b.y1 - t..b.y1).map(row)),
        best(&mut (b.x0..b.x0 + t).map(col)),
        best(&mut (b.x1 - t..b.x1).map(col)),
    ]
}

/// Finds checkboxes among `members` (components of `binary`).
pub fn find_checkboxes(
    binary: &Binary,
    comps: &Components,
    members: &[u32],
    text_height: f64,
) -> Vec<Checkbox> {
    let h = text_height.max(1.0);
    let mut out = Vec::new();
    for &m in members {
        let c = &comps.components[m as usize];
        let (w, ht) = (c.width() as f64, c.height() as f64);
        let side = w.max(ht);
        if side < 0.6 * h || side > 2.5 * h || side < 8.0 || w / ht < 0.75 || w / ht > 1.33 {
            continue;
        }
        let b = c.bbox;
        let t = ((side / 10.0).round() as u32).max(2);
        let sides = straight_side_coverage(binary, b, t);
        if sides.iter().any(|&s| s < 0.85) {
            continue;
        }
        // Square corners: a frame inks all four corner cells, a round glyph
        // (a bold "o") leaves them empty.
        let corner =
            |x0: u32, y0: u32| (y0..y0 + t).any(|y| (x0..x0 + t).any(|x| binary.get(x, y)));
        if !(corner(b.x0, b.y0)
            && corner(b.x1 - t, b.y0)
            && corner(b.x0, b.y1 - t)
            && corner(b.x1 - t, b.y1 - t))
        {
            continue;
        }
        // Thin frame: the band just inside each side is mostly paper. A
        // glyph whose stems are as thick as the band (a bold serif "n") fails.
        if b.width() > 2 * (2 * t + 1) && b.height() > 2 * (2 * t + 1) {
            let inner = PixelBox {
                x0: b.x0 + t + 1,
                y0: b.y0 + t + 1,
                x1: b.x1 - t - 1,
                y1: b.y1 - t - 1,
            };
            if side_coverage(binary, inner, t)
                .iter()
                .filter(|&&c| c > 0.5)
                .count()
                > 0
            {
                continue;
            }
        }
        // Interior: inset past the frame (twice the side band).
        let inset = 2 * t;
        if b.width() <= 2 * inset + 2 || b.height() <= 2 * inset + 2 {
            continue;
        }
        let inner = PixelBox {
            x0: b.x0 + inset,
            y0: b.y0 + inset,
            x1: b.x1 - inset,
            y1: b.y1 - inset,
        };
        let area = (inner.width() * inner.height()) as f64;
        let fill_ratio = binary.ink_in(inner) as f64 / area;
        // The interior must be hollow: a component that itself fills most of
        // its box is a solid glyph (a bullet), not a frame.
        if c.area as f64 / (w * ht) > 0.75 {
            continue;
        }
        let selected = fill_ratio >= SELECTED_FILL;
        let confidence = if selected {
            ((fill_ratio - SELECTED_FILL) / 0.1).min(1.0)
        } else {
            ((SELECTED_FILL - fill_ratio) / SELECTED_FILL).min(1.0)
        };
        out.push(Checkbox {
            bbox: b,
            component: m,
            selected,
            fill_ratio,
            confidence: confidence.clamp(0.0, 1.0),
        });
    }
    out
}

/// Checkboxes on a faint page binarized by mid-range (`blob_words`), where
/// blur has closed a box's frame into a solid or ring-shaped blob: a
/// square-ish component of about a capital's size (0.8 to 2 text heights,
/// aspect 0.75–1.33) that fills at least 82 % of its box (a blurred square
/// does; letters and digits, blobs too on such a page, leave their box
/// corners and counters open and fill 60–75 %). The binary state is only
/// provisional (blur fills an empty frame too):
/// [`refine_blob_checkboxes`] decides it from the grey levels.
pub fn find_blob_checkboxes(
    binary: &Binary,
    comps: &Components,
    members: &[u32],
    text_height: f64,
) -> Vec<Checkbox> {
    let h = text_height.max(1.0);
    let mut out = Vec::new();
    for &m in members {
        let c = &comps.components[m as usize];
        let (w, ht) = (c.width() as f64, c.height() as f64);
        let side = w.max(ht);
        if side < 0.8 * h || side > 2.0 * h || side < 8.0 || w / ht < 0.75 || w / ht > 1.33 {
            continue;
        }
        if (c.area as f64) < 0.82 * w * ht {
            continue;
        }
        let b = c.bbox;
        let (qx, qy) = (b.width() / 4, b.height() / 4);
        let inner = PixelBox {
            x0: b.x0 + qx,
            y0: b.y0 + qy,
            x1: b.x1 - qx,
            y1: b.y1 - qy,
        };
        let area = (inner.width() * inner.height()).max(1) as f64;
        let fill_ratio = binary.ink_in(inner) as f64 / area;
        let selected = fill_ratio >= 0.7;
        out.push(Checkbox {
            bbox: b,
            component: m,
            selected,
            fill_ratio,
            confidence: ((fill_ratio - 0.7).abs() / 0.3).clamp(0.0, 1.0),
        });
    }
    out
}

/// Decides the state of blob checkboxes from the grey page: blur makes an
/// empty frame a dark ring around a lighter middle, while a filled box is
/// as dark in its middle as anywhere. Selected when the central half's mean
/// darkness (below white) is at least 94 % of the box's darkest pixel.
pub fn refine_blob_checkboxes(gray: &crate::image::Gray, boxes: &mut [Checkbox]) {
    for cb in boxes.iter_mut() {
        let b = cb.bbox;
        let (qx, qy) = (b.width() / 4, b.height() / 4);
        let (mut darkest, mut mid, mut nm) = (0.0f64, 0.0f64, 0u32);
        for y in b.y0..b.y1.min(gray.height) {
            for x in b.x0..b.x1.min(gray.width) {
                let dark = 255.0 - gray.get(x, y) as f64;
                darkest = darkest.max(dark);
                if x >= b.x0 + qx && x < b.x1 - qx && y >= b.y0 + qy && y < b.y1 - qy {
                    mid += dark;
                    nm += 1;
                }
            }
        }
        if nm == 0 || darkest <= 0.0 {
            continue;
        }
        let ratio = (mid / nm as f64) / darkest;
        cb.fill_ratio = ratio.clamp(0.0, 1.0);
        cb.selected = ratio >= BLOB_SELECTED_RATIO;
        cb.confidence = ((ratio - BLOB_SELECTED_RATIO).abs() / 0.06).clamp(0.0, 1.0);
    }
}

/// [`refine_blob_checkboxes`]'s decision point.
pub const BLOB_SELECTED_RATIO: f64 = 0.94;

/// Components fully inside a checkbox (a separate tick or cross).
pub fn marks_inside(comps: &Components, members: &[u32], boxes: &[Checkbox]) -> Vec<u32> {
    members
        .iter()
        .copied()
        .filter(|&m| {
            let c = comps.components[m as usize].bbox;
            boxes.iter().any(|b| {
                b.component != m
                    && c.x0 >= b.bbox.x0
                    && c.y0 >= b.bbox.y0
                    && c.x1 <= b.bbox.x1
                    && c.y1 <= b.bbox.y1
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::connected_components;

    fn frame(b: &mut Binary, x0: u32, y0: u32, s: u32) {
        for i in 0..s {
            for t in 0..3 {
                b.set(x0 + i, y0 + t, true);
                b.set(x0 + i, y0 + s - 1 - t, true);
                b.set(x0 + t, y0 + i, true);
                b.set(x0 + s - 1 - t, y0 + i, true);
            }
        }
    }

    #[test]
    fn empty_ticked_and_letter_shapes() {
        let mut b = Binary::new(300, 80);
        frame(&mut b, 10, 10, 30); // empty
        frame(&mut b, 60, 10, 30); // crossed, touching the frame
        for i in 3..27 {
            for d in 0..3 {
                b.set(60 + i, (10 + i + d).min(39), true);
                b.set(60 + i, (39 - i - d).max(10), true);
            }
        }
        frame(&mut b, 110, 10, 30); // a separate tick inside
        for i in 0..12 {
            for d in 0..3 {
                b.set(118 + i, 20 + i / 2 + d, true);
            }
        }
        // A solid square (a bullet) and an "O" are not checkboxes.
        for y in 10..40 {
            for x in 160..190 {
                b.set(x, y, true);
            }
        }
        for y in 10..40i32 {
            for x in 210..240i32 {
                let d = ((x - 225).pow(2) + (y - 25).pow(2)) as f64;
                if (12.0f64.powi(2)..=15.0f64.powi(2)).contains(&d) {
                    b.set(x as u32, y as u32, true);
                }
            }
        }
        let comps = connected_components(&b);
        let members: Vec<u32> = (0..comps.len() as u32).collect();
        let boxes = find_checkboxes(&b, &comps, &members, 24.0);
        assert_eq!(boxes.len(), 3, "{boxes:?}");
        assert!(
            !boxes[0].selected && boxes[1].selected && boxes[2].selected,
            "{boxes:?}"
        );
        assert_eq!(marks_inside(&comps, &members, &boxes).len(), 1);
    }
}
