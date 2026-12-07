//! Ink coverage: a summed-area table of the binarized page answers "how much
//! ink is in this box" in O(1). The verify stage uses it both ways (plan §2):
//! ink that no word box covers ("missed text") and word boxes with no ink
//! under them ("hallucination checks").

use ocr_core::{BoxN, PixelBox};
use rayon::prelude::*;

use crate::components::Components;
use crate::image::{Binary, clamp_box};

/// Summed-area table of a binary mask.
#[derive(Clone, Debug)]
pub struct InkMap {
    pub width: u32,
    pub height: u32,
    sat: Vec<u32>,
}

impl InkMap {
    pub fn new(binary: &Binary) -> InkMap {
        let (w, h) = (binary.width as usize, binary.height as usize);
        let stride = w + 1;
        // Row prefix sums in parallel, then a running column sum.
        let mut sat = vec![0u32; stride * (h + 1)];
        sat[stride..]
            .par_chunks_mut(stride)
            .enumerate()
            .for_each(|(y, row)| {
                let src = binary.row(y as u32);
                let mut acc = 0u32;
                for x in 0..w {
                    acc += src[x] as u32;
                    row[x + 1] = acc;
                }
            });
        for y in 1..=h {
            let (prev, cur) = sat.split_at_mut(y * stride);
            let prev = &prev[(y - 1) * stride..];
            for x in 0..stride {
                cur[x] += prev[x];
            }
        }
        InkMap {
            width: binary.width,
            height: binary.height,
            sat,
        }
    }

    /// Ink pixels inside a pixel box.
    pub fn ink_in(&self, b: PixelBox) -> u32 {
        let b = clamp_box(b, self.width, self.height);
        let s = self.width as usize + 1;
        let at = |x: u32, y: u32| self.sat[y as usize * s + x as usize];
        at(b.x1, b.y1) + at(b.x0, b.y0) - at(b.x0, b.y1) - at(b.x1, b.y0)
    }

    /// Ink share of a pixel box (0 for an empty box).
    pub fn ink_fraction(&self, b: PixelBox) -> f64 {
        let b = clamp_box(b, self.width, self.height);
        let area = b.width() as f64 * b.height() as f64;
        if area == 0.0 {
            0.0
        } else {
            self.ink_in(b) as f64 / area
        }
    }

    /// A page-relative box on this map.
    pub fn pixels(&self, b: &BoxN) -> PixelBox {
        b.to_pixels(self.width, self.height)
    }

    /// Ink share of a page-relative box.
    pub fn ink_fraction_n(&self, b: &BoxN) -> f64 {
        self.ink_fraction(self.pixels(b))
    }

    /// Total ink.
    pub fn total(&self) -> u32 {
        self.ink_in(PixelBox {
            x0: 0,
            y0: 0,
            x1: self.width,
            y1: self.height,
        })
    }
}

/// Ink that no word accounts for: components (of `comps`, at least
/// `min_area` pixels) less than half covered by the union of `words`,
/// grouped with neighbours closer than `join` pixels. Returns the boxes of
/// the groups, largest first.
pub fn uncovered_ink(
    comps: &Components,
    words: &[PixelBox],
    min_area: u32,
    join: u32,
) -> Vec<PixelBox> {
    // Coverage of a component by word boxes, approximated by box overlap
    // (word boxes on one page rarely overlap each other).
    let mut loose: Vec<PixelBox> = comps
        .components
        .par_iter()
        .filter(|c| c.area >= min_area)
        .filter(|c| {
            let area = (c.width() as u64 * c.height() as u64).max(1);
            let covered: u64 = words
                .iter()
                .map(|w| crate::image::box_overlap(&c.bbox, w))
                .sum();
            covered * 2 < area
        })
        .map(|c| c.bbox)
        .collect();
    // Group nearby boxes.
    let mut merged = true;
    while merged {
        merged = false;
        let mut out: Vec<PixelBox> = Vec::with_capacity(loose.len());
        for b in loose {
            let near = |a: &PixelBox| {
                a.x0 <= b.x1 + join
                    && b.x0 <= a.x1 + join
                    && a.y0 <= b.y1 + join
                    && b.y0 <= a.y1 + join
            };
            if let Some(a) = out.iter_mut().find(|a| near(a)) {
                *a = a.union(&b);
                merged = true;
            } else {
                out.push(b);
            }
        }
        loose = out;
    }
    loose.sort_by_key(|b| std::cmp::Reverse(b.width() as u64 * b.height() as u64));
    loose
}

/// Indices of `words` whose box has less than `min_fraction` ink: text the
/// read reported where the page has nothing.
pub fn inkless_words(ink: &InkMap, words: &[PixelBox], min_fraction: f64) -> Vec<usize> {
    words
        .iter()
        .enumerate()
        .filter(|(_, b)| ink.ink_fraction(**b) < min_fraction)
        .map(|(i, _)| i)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::connected_components;

    #[test]
    fn box_sums_and_coverage_checks() {
        let mut b = Binary::new(100, 50);
        for y in 10..20 {
            for x in 10..30 {
                b.set(x, y, true);
            }
            for x in 60..70 {
                b.set(x, y, true);
            }
        }
        let ink = InkMap::new(&b);
        assert_eq!(ink.total(), 300);
        assert_eq!(
            ink.ink_in(PixelBox {
                x0: 0,
                y0: 0,
                x1: 20,
                y1: 15
            }),
            50
        );
        assert!(
            (ink.ink_fraction(PixelBox {
                x0: 10,
                y0: 10,
                x1: 30,
                y1: 20
            }) - 1.0)
                .abs()
                < 1e-9
        );
        let comps = connected_components(&b);
        let words = [
            PixelBox {
                x0: 8,
                y0: 8,
                x1: 32,
                y1: 22,
            },
            PixelBox {
                x0: 80,
                y0: 30,
                x1: 95,
                y1: 45,
            },
        ];
        let missed = uncovered_ink(&comps, &words, 5, 3);
        assert_eq!(
            missed,
            vec![PixelBox {
                x0: 60,
                y0: 10,
                x1: 70,
                y1: 20
            }]
        );
        assert_eq!(inkless_words(&ink, &words, 0.02), vec![1]);
    }
}
