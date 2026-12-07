//! Native installed-loader AVIF color arithmetic. Preserve f32 operation
//! order, source-depth clipping and the distinct default decode/transform
//! chroma routes; mathematical full-range normalization changes the pixels.
use crate::{
    Failure, Result,
    avif::Frame,
    avif_color_route::{ColorKind, Route, Signal},
};
use image::Rgba;

#[derive(Clone, Copy)]
struct Coefficients {
    r_cr: f32,
    g_cb: f32,
    g_cr: f32,
    b_cb: f32,
}
fn primaries(index: u32) -> [f32; 8] {
    // green x/y, blue x/y, red x/y, white x/y from original NCLX source.
    match index {
        1 => [0.300, 0.600, 0.150, 0.060, 0.640, 0.330, 0.3127, 0.3290],
        4 => [0.21, 0.71, 0.14, 0.08, 0.67, 0.33, 0.310, 0.316],
        5 => [0.29, 0.60, 0.15, 0.06, 0.64, 0.33, 0.3127, 0.3290],
        6 | 7 => [0.310, 0.595, 0.155, 0.070, 0.630, 0.340, 0.3127, 0.3290],
        8 => [0.243, 0.692, 0.145, 0.049, 0.681, 0.319, 0.310, 0.316],
        9 => [0.170, 0.797, 0.131, 0.046, 0.708, 0.292, 0.3127, 0.3290],
        10 => [0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.333333, 0.33333],
        11 => [0.265, 0.690, 0.150, 0.060, 0.680, 0.320, 0.314, 0.351],
        12 => [0.265, 0.690, 0.150, 0.060, 0.680, 0.320, 0.3127, 0.3290],
        22 => [0.295, 0.605, 0.155, 0.077, 0.630, 0.340, 0.3127, 0.3290],
        _ => [0.0; 8],
    }
}
fn weights(matrix: u32, primary: u32) -> (f32, f32) {
    if matches!(matrix, 12 | 13) {
        let [gx, gy, bx, by, rx, ry, wx, wy] = primaries(primary);
        let zr = 1.0 - (rx + ry);
        let zg = 1.0 - (gx + gy);
        let zb = 1.0 - (bx + by);
        let zw = 1.0 - (wx + wy);
        let denominator =
            wy * (rx * (gy * zb - by * zg) + gx * (by * zr - ry * zb) + bx * (ry * zg - gy * zr));
        if denominator == 0.0 {
            return (0.0, 0.0);
        }
        let kr = (ry
            * (wx * (gy * zb - by * zg) + wy * (bx * zg - gx * zb) + zw * (gx * by - bx * gy)))
            / denominator;
        let kb = (by
            * (wx * (ry * zg - gy * zr) + wy * (gx * zr - rx * zg) + zw * (rx * gy - gx * ry)))
            / denominator;
        return (kr, kb);
    }
    match matrix {
        1 => (0.2126, 0.0722),
        4 => (0.30, 0.11),
        5 | 6 => (0.299, 0.114),
        7 => (0.212, 0.087),
        // The installed original routes BT2020 CL through NCL coefficients.
        9 | 10 => (0.2627, 0.0593),
        _ => (0.0, 0.0),
    }
}
fn coefficients(matrix: u32, primary: u32) -> Coefficients {
    let (kr, kb) = weights(matrix, primary);
    if kr == 0.0 && kb == 0.0 {
        return Coefficients {
            r_cr: 1.402,
            g_cb: -0.344136,
            g_cr: -0.714136,
            b_cb: 1.772,
        };
    }
    Coefficients {
        r_cr: 2.0 * (-kr + 1.0),
        g_cb: 2.0 * kb * (-kb + 1.0) / (kb + kr - 1.0),
        g_cr: 2.0 * kr * (-kr + 1.0) / (kb + kr - 1.0),
        b_cb: 2.0 * (-kb + 1.0),
    }
}
fn clip(value: i32, maximum: i32) -> u16 {
    value.clamp(0, maximum) as u16
}
fn clip_float(value: f32, maximum: i32) -> u16 {
    clip((value + 0.5).trunc() as i32, maximum)
}
fn adjust_depth(value: u16, from: u8, to: u8) -> u16 {
    if from > to {
        value >> (from - to)
    } else if from < to {
        (value << (to - from)) | (value >> (2 * from - to))
    } else {
        value
    }
}

pub(super) struct Converter {
    coefficients: Coefficients,
    fixed: [i32; 4],
    fixed_420: bool,
    direct_high_420: bool,
    signal: Signal,
}
impl Converter {
    pub(super) fn new(frame: &Frame, route: Route) -> Result<Self> {
        if !matches!(frame.depth, 8 | 10 | 12)
            || frame
                .alpha_depth
                .is_some_and(|depth| !matches!(depth, 8 | 10 | 12))
        {
            return Err(Failure("INVALID_IMAGE"));
        }
        let c = coefficients(route.signal.matrix, route.signal.primaries);
        let fixed = [c.r_cr, c.g_cb, c.g_cr, c.b_cb].map(|value| (256.0 * value).round() as i32);
        Ok(Self {
            coefficients: c,
            fixed,
            fixed_420: matches!(route.kind, ColorKind::Fixed420),
            direct_high_420: matches!(route.kind, ColorKind::High420),
            signal: route.signal,
        })
    }
    pub(super) fn samples(&self, frame: &Frame, x: u32, y: u32) -> [u16; 4] {
        let depth = frame.depth;
        let maximum = (1i32 << depth) - 1;
        let center = 1i32 << (depth - 1);
        let raw_y = i32::from(frame.sample(0, x, y));
        let (raw_cb, raw_cr) = if frame.layout == 0 {
            (center, center)
        } else {
            (
                i32::from(frame.sample(1, x, y)),
                i32::from(frame.sample(2, x, y)),
            )
        };
        let alpha = if let Some(alpha_depth) = frame.alpha_depth {
            adjust_depth(frame.sample(3, x, y), alpha_depth, depth)
        } else {
            maximum as u16
        };
        // High-depth mono first passes through neutral YCbCr with the
        // original operation's undefined/full-range NCLX output state.
        // Its declared matrix and limited-range flag do not remap raw Y.
        let rgb = if frame.layout == 0 {
            [raw_y as u16; 3]
        } else if self.fixed_420 {
            let [r_cr, g_cb, g_cr, b_cb] = self.fixed;
            let (cb, cr) = (raw_cb - center, raw_cr - center);
            [
                clip(raw_y + ((r_cr * cr + 128) >> 8), 255),
                clip(raw_y + ((g_cb * cb + g_cr * cr + 128) >> 8), 255),
                clip(raw_y + ((b_cb * cb + 128) >> 8), 255),
            ]
        } else if self.signal.matrix == 0 {
            if self.signal.full {
                [raw_cr as u16, raw_y as u16, raw_cb as u16]
            } else {
                let offset = (16i32 << (depth - 8)) as f32;
                [
                    clip_float((raw_cr as f32 - offset) * 1.1429, maximum),
                    clip_float((raw_y as f32 - offset) * 1.1689, maximum),
                    clip_float((raw_cb as f32 - offset) * 1.1429, maximum),
                ]
            }
        } else if self.signal.matrix == 8 {
            let (cb, cr) = (raw_cb - center, raw_cr - center);
            // Original YCgCo clips to 8 bits even in its u16 template.
            [
                clip(raw_y - cb + cr, 255),
                clip(raw_y + cb, 255),
                clip(raw_y - cb - cr, 255),
            ]
        } else if self.signal.matrix == 16 && !self.direct_high_420 {
            let (cb, cr) = (raw_cb - center, raw_cr - center);
            let t = raw_y - (cb >> 1);
            let g = t + cb;
            let b = t - (cr >> 1);
            let r = b + cr;
            [
                clip(r * 4, maximum),
                clip(g * 4, maximum),
                clip(b * 4, maximum),
            ]
        } else {
            let mut yy = raw_y as f32;
            let mut cb = (raw_cb - center) as f32;
            let mut cr = (raw_cr - center) as f32;
            if !self.signal.full {
                yy = (yy - (16i32 << (depth - 8)) as f32) * 1.1689;
                cb *= 1.1429;
                cr *= 1.1429;
            }
            let c = self.coefficients;
            [
                clip_float(yy + c.r_cr * cr, maximum),
                clip_float(yy + c.g_cb * cb + c.g_cr * cr, maximum),
                clip_float(yy + c.b_cb * cb, maximum),
            ]
        };
        [rgb[0], rgb[1], rgb[2], alpha]
    }
    pub(super) fn pixel(&self, frame: &Frame, x: u32, y: u32) -> Rgba<u8> {
        // The original high-depth loader left-aligns samples in16 bits and
        // RGB16-to-sRGB discards the lower8 bits. The wider resize/profile
        // pipeline remains separate; never normalize by(2^depth-1) here.
        Rgba(
            self.samples(frame, x, y)
                .map(|sample| (sample >> (frame.depth - 8)) as u8),
        )
    }
}
