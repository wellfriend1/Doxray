//! The two image buffers every algorithm works on: 8-bit greyscale (0 is
//! black, 255 is white) and a binary ink mask (1 is ink). Both are plain
//! row-major `Vec<u8>` so callers convert from any decoder without copies.

use ocr_core::PixelBox;

/// An 8-bit greyscale image, row-major, 0 = black, 255 = white.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gray {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// A binary ink mask, row-major, 1 = ink, 0 = background.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binary {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl Gray {
    /// A white image.
    pub fn new(width: u32, height: u32) -> Gray {
        Gray::filled(width, height, 255)
    }

    pub fn filled(width: u32, height: u32, value: u8) -> Gray {
        Gray {
            width,
            height,
            data: vec![value; width as usize * height as usize],
        }
    }

    /// Wraps a row-major buffer; `None` when its length does not match.
    pub fn from_raw(width: u32, height: u32, data: Vec<u8>) -> Option<Gray> {
        (data.len() == width as usize * height as usize).then_some(Gray {
            width,
            height,
            data,
        })
    }

    #[inline]
    pub fn get(&self, x: u32, y: u32) -> u8 {
        self.data[y as usize * self.width as usize + x as usize]
    }

    #[inline]
    pub fn set(&mut self, x: u32, y: u32, v: u8) {
        let w = self.width as usize;
        self.data[y as usize * w + x as usize] = v;
    }

    pub fn row(&self, y: u32) -> &[u8] {
        let w = self.width as usize;
        &self.data[y as usize * w..(y as usize + 1) * w]
    }

    /// Bilinear sample at a real position; outside the image returns `fill`.
    #[inline]
    pub fn sample_bilinear(&self, x: f64, y: f64, fill: u8) -> u8 {
        let (w, h) = (self.width as i64, self.height as i64);
        if !(x > -1.0 && y > -1.0 && x < w as f64 && y < h as f64) {
            return fill;
        }
        let (x0, y0) = (x.floor() as i64, y.floor() as i64);
        let (fx, fy) = (x - x0 as f64, y - y0 as f64);
        let px = |xx: i64, yy: i64| -> f64 {
            if xx < 0 || yy < 0 || xx >= w || yy >= h {
                fill as f64
            } else {
                self.data[(yy * w + xx) as usize] as f64
            }
        };
        let top = px(x0, y0) * (1.0 - fx) + px(x0 + 1, y0) * fx;
        let bottom = px(x0, y0 + 1) * (1.0 - fx) + px(x0 + 1, y0 + 1) * fx;
        (top * (1.0 - fy) + bottom * fy).round().clamp(0.0, 255.0) as u8
    }

    /// The image rotated by a multiple of 90 degrees clockwise.
    pub fn rotate90s(&self, clockwise_degrees: u16) -> Gray {
        let data = rotate90s(&self.data, self.width, self.height, clockwise_degrees);
        let (width, height) = if clockwise_degrees % 180 == 90 {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        };
        Gray {
            width,
            height,
            data,
        }
    }

    /// Area-average downscale by an integer factor (partial edge cells average what they cover).
    pub fn downscale(&self, factor: u32) -> Gray {
        let f = factor.max(1);
        if f == 1 {
            return self.clone();
        }
        let (nw, nh) = (self.width.div_ceil(f), self.height.div_ceil(f));
        let mut sums = vec![0u32; nw as usize];
        let mut counts = vec![0u32; nw as usize];
        let mut out = Vec::with_capacity(nw as usize * nh as usize);
        for by in 0..nh {
            sums.iter_mut().for_each(|s| *s = 0);
            counts.iter_mut().for_each(|c| *c = 0);
            for y in by * f..((by + 1) * f).min(self.height) {
                for (x, &v) in self.row(y).iter().enumerate() {
                    let bx = x / f as usize;
                    sums[bx] += v as u32;
                    counts[bx] += 1;
                }
            }
            out.extend(
                sums.iter()
                    .zip(&counts)
                    .map(|(s, c)| (s / (*c).max(1)) as u8),
            );
        }
        Gray {
            width: nw,
            height: nh,
            data: out,
        }
    }

    /// Bilinear upscale by an integer factor. Pixel centres map as
    /// `x_src = (x + 0.5) / factor - 0.5`, so the image keeps its extent:
    /// a box `b` here is `b / factor` on the source.
    pub fn upscale(&self, factor: u32) -> Gray {
        use rayon::prelude::*;
        let f = factor.max(1);
        if f == 1 || self.width == 0 || self.height == 0 {
            return self.clone();
        }
        let (w, h) = (self.width * f, self.height * f);
        let (mx, my) = ((self.width - 1) as f64, (self.height - 1) as f64);
        let mut data = vec![0u8; w as usize * h as usize];
        data.par_chunks_mut(w as usize)
            .enumerate()
            .for_each(|(y, row)| {
                let sy = ((y as f64 + 0.5) / f as f64 - 0.5).clamp(0.0, my);
                for (x, v) in row.iter_mut().enumerate() {
                    let sx = ((x as f64 + 0.5) / f as f64 - 0.5).clamp(0.0, mx);
                    *v = self.sample_bilinear(sx, sy, 255);
                }
            });
        Gray {
            width: w,
            height: h,
            data,
        }
    }

    pub fn crop(&self, b: PixelBox) -> Gray {
        let b = clamp_box(b, self.width, self.height);
        let mut data = Vec::with_capacity(b.width() as usize * b.height() as usize);
        for y in b.y0..b.y1 {
            data.extend_from_slice(&self.row(y)[b.x0 as usize..b.x1 as usize]);
        }
        Gray {
            width: b.width(),
            height: b.height(),
            data,
        }
    }
}

impl Binary {
    pub fn new(width: u32, height: u32) -> Binary {
        Binary {
            width,
            height,
            data: vec![0; width as usize * height as usize],
        }
    }

    #[inline]
    pub fn get(&self, x: u32, y: u32) -> bool {
        self.data[y as usize * self.width as usize + x as usize] != 0
    }

    #[inline]
    pub fn set(&mut self, x: u32, y: u32, ink: bool) {
        let w = self.width as usize;
        self.data[y as usize * w + x as usize] = ink as u8;
    }

    pub fn row(&self, y: u32) -> &[u8] {
        let w = self.width as usize;
        &self.data[y as usize * w..(y as usize + 1) * w]
    }

    /// Number of ink pixels.
    pub fn ink_count(&self) -> u64 {
        self.data.iter().map(|&v| (v != 0) as u64).sum()
    }

    /// Share of ink pixels, 0..=1.
    pub fn ink_fraction(&self) -> f64 {
        let n = self.data.len().max(1) as f64;
        self.ink_count() as f64 / n
    }

    /// Ink pixels inside a box.
    pub fn ink_in(&self, b: PixelBox) -> u64 {
        let b = clamp_box(b, self.width, self.height);
        (b.y0..b.y1)
            .map(|y| {
                self.row(y)[b.x0 as usize..b.x1 as usize]
                    .iter()
                    .map(|&v| (v != 0) as u64)
                    .sum::<u64>()
            })
            .sum()
    }

    /// `self AND NOT other`.
    pub fn subtract(&self, other: &Binary) -> Binary {
        assert_eq!(
            (self.width, self.height),
            (other.width, other.height),
            "mask sizes differ"
        );
        Binary {
            width: self.width,
            height: self.height,
            data: self
                .data
                .iter()
                .zip(&other.data)
                .map(|(&a, &b)| (a != 0 && b == 0) as u8)
                .collect(),
        }
    }

    /// The mask as a greyscale image (ink black).
    pub fn to_gray(&self) -> Gray {
        Gray {
            width: self.width,
            height: self.height,
            data: self
                .data
                .iter()
                .map(|&v| if v != 0 { 0 } else { 255 })
                .collect(),
        }
    }

    pub fn rotate90s(&self, clockwise_degrees: u16) -> Binary {
        let data = rotate90s(&self.data, self.width, self.height, clockwise_degrees);
        let (width, height) = if clockwise_degrees % 180 == 90 {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        };
        Binary {
            width,
            height,
            data,
        }
    }

    /// Square dilation by `radius` pixels (separable max filter).
    pub fn dilate(&self, radius: u32) -> Binary {
        if radius == 0 {
            return self.clone();
        }
        let (w, h, r) = (self.width as usize, self.height as usize, radius as usize);
        let mut tmp = vec![0u8; w * h];
        for y in 0..h {
            let row = &self.data[y * w..(y + 1) * w];
            let out = &mut tmp[y * w..(y + 1) * w];
            // Running count of ink in the window.
            let mut count = 0usize;
            for &v in row.iter().take(r.min(w)) {
                count += v as usize;
            }
            for x in 0..w {
                if x + r < w {
                    count += row[x + r] as usize;
                }
                if x > r {
                    count -= row[x - r - 1] as usize;
                }
                out[x] = (count > 0) as u8;
            }
        }
        let mut data = vec![0u8; w * h];
        let mut counts = vec![0usize; w];
        for y in 0..h.min(r) {
            for x in 0..w {
                counts[x] += tmp[y * w + x] as usize;
            }
        }
        for y in 0..h {
            if y + r < h {
                for x in 0..w {
                    counts[x] += tmp[(y + r) * w + x] as usize;
                }
            }
            if y > r {
                for x in 0..w {
                    counts[x] -= tmp[(y - r - 1) * w + x] as usize;
                }
            }
            for x in 0..w {
                data[y * w + x] = (counts[x] > 0) as u8;
            }
        }
        Binary {
            width: self.width,
            height: self.height,
            data,
        }
    }
}

pub(crate) fn clamp_box(b: PixelBox, width: u32, height: u32) -> PixelBox {
    let x0 = b.x0.min(width);
    let y0 = b.y0.min(height);
    PixelBox {
        x0,
        y0,
        x1: b.x1.clamp(x0, width),
        y1: b.y1.clamp(y0, height),
    }
}

fn rotate90s(src: &[u8], w: u32, h: u32, clockwise_degrees: u16) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    match clockwise_degrees % 360 {
        90 => {
            // out is h wide, w tall: out(x', y') = src(x = y', y = h-1-x').
            let mut out = vec![0u8; w * h];
            for y in 0..h {
                for x in 0..w {
                    out[x * h + (h - 1 - y)] = src[y * w + x];
                }
            }
            out
        }
        180 => src.iter().rev().copied().collect(),
        270 => {
            let mut out = vec![0u8; w * h];
            for y in 0..h {
                for x in 0..w {
                    out[(w - 1 - x) * h + y] = src[y * w + x];
                }
            }
            out
        }
        _ => src.to_vec(),
    }
}

/// Area of a pixel box.
pub fn box_area(b: &PixelBox) -> u64 {
    b.width() as u64 * b.height() as u64
}

/// Overlap area of two pixel boxes.
pub fn box_overlap(a: &PixelBox, b: &PixelBox) -> u64 {
    let w = a.x1.min(b.x1).saturating_sub(a.x0.max(b.x0)) as u64;
    let h = a.y1.min(b.y1).saturating_sub(a.y0.max(b.y0)) as u64;
    w * h
}

/// Intersection over union of two pixel boxes.
pub fn box_iou(a: &PixelBox, b: &PixelBox) -> f64 {
    let inter = box_overlap(a, b);
    let union = box_area(a) + box_area(b) - inter;
    if union == 0 {
        0.0
    } else {
        inter as f64 / union as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotations_compose_to_identity() {
        let g = Gray::from_raw(3, 2, vec![1, 2, 3, 4, 5, 6]).unwrap();
        let r90 = g.rotate90s(90);
        assert_eq!((r90.width, r90.height), (2, 3));
        // Clockwise: the bottom-left pixel (4) moves to the top-left.
        assert_eq!(r90.data, vec![4, 1, 5, 2, 6, 3]);
        assert_eq!(r90.rotate90s(270), g);
        assert_eq!(g.rotate90s(180).rotate90s(180), g);
    }

    #[test]
    fn dilation_grows_by_radius() {
        let mut b = Binary::new(7, 7);
        b.set(3, 3, true);
        let d = b.dilate(1);
        assert_eq!(d.ink_count(), 9);
        assert!(d.get(2, 2) && d.get(4, 4) && !d.get(1, 3));
    }

    #[test]
    fn downscale_averages_blocks() {
        let g = Gray::from_raw(4, 2, vec![0, 255, 10, 10, 255, 0, 10, 10]).unwrap();
        let d = g.downscale(2);
        assert_eq!(d.data, vec![127, 10]);
    }
}
