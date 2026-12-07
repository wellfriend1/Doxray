//! Original image-worker crop and rotate semantics on the native sample carrier.
//! Geometry receives already oriented/profile-processed pixels; it owns no jobs.
use crate::{Failure, Result, options, raster_samples::WidePixels};
use image::{ImageBuffer, Primitive, Rgba, RgbaImage};
use serde_json::{Map, Value, json};

pub(super) struct Crop {
    pub left: u32,
    pub top: u32,
    pub width: u32,
    pub height: u32,
}
pub(super) fn crop_plan(params: &Map<String, Value>, width: u32, height: u32) -> Result<Crop> {
    let left = options::integer(params.get("x"), -1.0);
    let top = options::integer(params.get("y"), -1.0);
    let w = options::integer(params.get("width"), 0.0);
    let h = options::integer(params.get("height"), 0.0);
    if left < 0.0
        || top < 0.0
        || w < 1.0
        || h < 1.0
        || left + w > f64::from(width)
        || top + h > f64::from(height)
    {
        return Err(Failure("INVALID_CROP_BOX"));
    }
    Ok(Crop {
        left: left as u32,
        top: top as u32,
        width: w as u32,
        height: h as u32,
    })
}

pub(super) struct Rotation {
    angle: f64,
    horizontal: bool,
    vertical: bool,
    pub applied: Value,
}
pub(super) fn rotation_plan(params: &Map<String, Value>) -> Rotation {
    let action = options::string(params.get("action"), "right");
    let exact = params
        .get("angle")
        .filter(|v| !v.is_null())
        .map(options::js_string)
        .unwrap_or_default();
    let exact = !exact.trim_matches(options::whitespace).is_empty();
    let angle = if exact {
        options::float(params.get("angle"), 0.0)
    } else {
        match action.as_str() {
            "left" => -90.0,
            "right" => 90.0,
            "180" => 180.0,
            _ => 0.0,
        }
    };
    Rotation {
        angle,
        horizontal: action == "flip-horizontal",
        vertical: action == "flip-vertical",
        applied: if exact {
            json!(if angle == 0.0 { 0.0 } else { angle })
        } else {
            json!(action)
        },
    }
}

trait Sample: Primitive + Default {
    const MAX: u32;
    const BACKGROUND_SCALE: u32;
    fn integer(self) -> u32;
    fn sample(value: u32) -> Self;
}
impl Sample for u8 {
    const MAX: u32 = 255;
    const BACKGROUND_SCALE: u32 = 1;
    fn integer(self) -> u32 {
        u32::from(self)
    }
    fn sample(value: u32) -> Self {
        value.min(u32::from(u8::MAX)) as u8
    }
}
impl Sample for u16 {
    const MAX: u32 = 65535;
    const BACKGROUND_SCALE: u32 = 256;
    fn integer(self) -> u32 {
        u32::from(self)
    }
    fn sample(value: u32) -> Self {
        value.min(u32::from(u16::MAX)) as u16
    }
}



/// The sample-generic operations, generated once per sample type: `image`
/// bounds `Rgba<T>` by a trait it does not export, so they cannot be generic.
macro_rules! sampled {
    ($module:ident, $sample:ty) => {
        mod $module {
            use super::*;
            type T = $sample;
            pub(super) fn frame(width: u32, height: u32) -> Result<ImageBuffer<Rgba<T>, Vec<T>>> {
                let count = u64::from(width)
                    .checked_mul(u64::from(height))
                    .and_then(|n| n.checked_mul(4))
                    .ok_or(Failure("IMAGE_TOO_LARGE"))?;
                if width == 0
                    || height == 0
                    || width > 20000
                    || height > 20000
                    || u64::from(width) * u64::from(height) > 100_000_000
                    || count * std::mem::size_of::<T>() as u64 > crate::MAX_OUTPUT
                {
                    return Err(Failure("IMAGE_TOO_LARGE"));
                }
                let count = usize::try_from(count).map_err(|_| Failure("IMAGE_TOO_LARGE"))?;
                let mut bytes = Vec::new();
                bytes
                    .try_reserve_exact(count)
                    .map_err(|_| Failure("IMAGE_TOO_LARGE"))?;
                bytes.resize(count, T::default());
                ImageBuffer::from_raw(width, height, bytes).ok_or(Failure("PROCESSING_FAILED"))
            }
            pub(super) fn crop(
                input: &ImageBuffer<Rgba<T>, Vec<T>>,
                plan: &Crop,
            ) -> Result<ImageBuffer<Rgba<T>, Vec<T>>> {
                if plan
                    .left
                    .checked_add(plan.width)
                    .is_none_or(|n| n > input.width())
                    || plan
                        .top
                        .checked_add(plan.height)
                        .is_none_or(|n| n > input.height())
                {
                    return Err(Failure("INVALID_CROP_BOX"));
                }
                let mut output = frame(plan.width, plan.height)?;
                for (x, y, pixel) in output.enumerate_pixels_mut() {
                    *pixel = *input.get_pixel(plan.left + x, plan.top + y);
                }
                Ok(output)
            }
            pub(super) fn source(
                input: &ImageBuffer<Rgba<T>, Vec<T>>,
                plan: &Rotation,
                x: i64,
                y: i64,
                background: Rgba<T>,
            ) -> Rgba<T> {
                if x < 0 || y < 0 || x >= i64::from(input.width()) || y >= i64::from(input.height()) {
                    return background;
                }
                let x = if plan.horizontal {
                    input.width() - 1 - x as u32
                } else {
                    x as u32
                };
                let y = if plan.vertical {
                    input.height() - 1 - y as u32
                } else {
                    y as u32
                };
                *input.get_pixel(x, y)
            }
            pub(super) fn interpolate(samples: [Rgba<T>; 4], x: f64, y: f64, alpha: bool) -> Rgba<T> {
                let mut out = [T::default(); 4];
                if !alpha {
                    // Original bilinear integer path uses 12-bit factors for both ushort
                    // and uchar, retaining its c1/c3 residual and half-unit rounding.
                    let x = (x * 4096.0) as u32;
                    let y = (y * 4096.0) as u32;
                    let yd = 4096 - y;
                    let c4 = (y * x) >> 12;
                    let c2 = (yd * x) >> 12;
                    let coefficients = [yd - c2, c2, y - c4, c4];
                    for channel in 0..3 {
                        let sum: u32 = samples
                            .iter()
                            .zip(coefficients)
                            .map(|(p, factor)| p[channel].integer() * factor)
                            .sum();
                        out[channel] = T::sample((sum + 2048) >> 12);
                    }
                    out[3] = T::sample(<T as Sample>::MAX);
                } else {
                    // Affine interpolates an internally premultiplied float carrier even
                    // when Sharp itself has no resize/blur/composite premultiply stage.
                    let yd = 1.0 - y;
                    let c4 = y * x;
                    let c2 = yd * x;
                    let coefficients = [yd - c2, c2, y - c4, c4];
                    let maximum = <T as Sample>::MAX as f32;
                    let mut values = [0.0f32; 4];
                    for channel in 0..4 {
                        let mut sum = 0.0;
                        for (p, factor) in samples.iter().zip(coefficients) {
                            let a = p[3].integer() as f32;
                            let normalized = (f64::from(a) / f64::from(maximum)) as f32;
                            let sample = if channel == 3 {
                                a
                            } else {
                                p[channel].integer() as f32 * normalized
                            };
                            sum += f64::from(sample) * factor;
                        }
                        values[channel] = sum as f32;
                    }
                    let a = values[3];
                    let factor = if a.abs() < 0.01 {
                        0.0
                    } else {
                        (f64::from(maximum) / f64::from(a)) as f32
                    };
                    for channel in 0..3 {
                        let value = factor * values[channel];
                        out[channel] = T::sample(value.clamp(0.0, maximum) as u32);
                    }
                    out[3] = T::sample(a.clamp(0.0, maximum) as u32);
                }
                Rgba(out)
            }
            pub(super) fn rotate(
                input: &ImageBuffer<Rgba<T>, Vec<T>>,
                plan: &Rotation,
                background: [u8; 4],
                alpha: bool,
            ) -> Result<ImageBuffer<Rgba<T>, Vec<T>>> {
                let background = Rgba([
                    T::sample(u32::from(background[0]) * T::BACKGROUND_SCALE),
                    T::sample(u32::from(background[1]) * T::BACKGROUND_SCALE),
                    T::sample(u32::from(background[2]) * T::BACKGROUND_SCALE),
                    T::sample(u32::from(background[3]) * <T as Sample>::MAX / 255),
                ]);
                if plan.angle % 90.0 == 0.0 {
                    let quarter = (plan.angle / 90.0).rem_euclid(4.0) as u8;
                    let (width, height) = if quarter % 2 == 1 {
                        (input.height(), input.width())
                    } else {
                        input.dimensions()
                    };
                    let mut output = frame(width, height)?;
                    for (x, y, pixel) in output.enumerate_pixels_mut() {
                        let (sx, sy) = match quarter {
                            1 => (y, input.height() - 1 - x),
                            2 => (input.width() - 1 - x, input.height() - 1 - y),
                            3 => (input.width() - 1 - y, x),
                            _ => (x, y),
                        };
                        // Requested flips precede requested rotation in the actual pipeline.
                        // All lossless operations conserve hidden RGB at zero alpha.
                        *pixel = source(input, plan, i64::from(sx), i64::from(sy), background);
                    }
                    return Ok(output);
                }
                let transform = affine(plan.angle, input.width(), input.height())?;
                let mut output = frame(transform.width, transform.height)?;
                for y in 0..transform.height {
                    let oy = f64::from(y) + transform.top;
                    // Retain the original added border in the floating coordinate system:
                    // adding and later removing one is not exact at every binary64 value.
                    let mut ix = transform.inverse_a * transform.left + transform.inverse_b * oy + 1.0;
                    let mut iy = transform.inverse_c * transform.left + transform.inverse_d * oy + 1.0;
                    for x in 0..transform.width {
                        let bx = ix.floor() as i64 - 1;
                        let by = iy.floor() as i64 - 1;
                        let value = if bx < -1
                            || by < -1
                            || bx >= i64::from(input.width())
                            || by >= i64::from(input.height())
                        {
                            background
                        } else {
                            interpolate(
                                [
                                    source(input, plan, bx, by, background),
                                    source(input, plan, bx + 1, by, background),
                                    source(input, plan, bx, by + 1, background),
                                    source(input, plan, bx + 1, by + 1, background),
                                ],
                                ix - ix.floor(),
                                iy - iy.floor(),
                                alpha,
                            )
                        };
                        output.put_pixel(x, y, value);
                        ix += transform.inverse_a;
                        iy += transform.inverse_c;
                    }
                }
                Ok(output)
            }
        }
    };
}
sampled!(s8, u8);
sampled!(s16, u16);

pub(super) fn crop8(input: &RgbaImage, plan: &Crop) -> Result<RgbaImage> {
    s8::crop(input, plan)
}
pub(super) fn crop16(input: &WidePixels, plan: &Crop) -> Result<WidePixels> {
    s16::crop(input, plan)
}

struct Affine {
    width: u32,
    height: u32,
    left: f64,
    top: f64,
    inverse_a: f64,
    inverse_b: f64,
    inverse_c: f64,
    inverse_d: f64,
}
fn affine(angle: f64, width: u32, height: u32) -> Result<Affine> {
    // The original similarity transform uses edge corners and rounds spans,
    // rather than centres or independently rounded right/bottom edges.
    if angle.abs() > 10_000_000.0 {
        return Err(Failure("PROCESSING_FAILED"));
    }
    let radians = (angle / 360.0) * 2.0 * std::f64::consts::PI;
    let a = radians.cos();
    let b = -radians.sin();
    let c = -b;
    let d = a;
    let w = f64::from(width);
    let h = f64::from(height);
    let xs = [0.0, a * w, b * h, a * w + b * h];
    let ys = [0.0, c * w, d * h, c * w + d * h];
    let left = xs.into_iter().fold(f64::INFINITY, f64::min);
    let top = ys.into_iter().fold(f64::INFINITY, f64::min);
    let right = xs.into_iter().fold(f64::NEG_INFINITY, f64::max);
    let bottom = ys.into_iter().fold(f64::NEG_INFINITY, f64::max);
    let ow = (right - left).round();
    let oh = (bottom - top).round();
    let determinant = a * d - b * c;
    if !ow.is_finite()
        || !oh.is_finite()
        || !determinant.is_finite()
        || determinant == 0.0
        || ow < 1.0
        || oh < 1.0
    {
        return Err(Failure("PROCESSING_FAILED"));
    }
    if ow > 20000.0 || oh > 20000.0 || ow * oh > 100_000_000.0 {
        return Err(Failure("IMAGE_TOO_LARGE"));
    }
    let inverse = 1.0 / determinant;
    Ok(Affine {
        width: ow as u32,
        height: oh as u32,
        left: left.round(),
        top: top.round(),
        inverse_a: inverse * d,
        inverse_b: -inverse * b,
        inverse_c: -inverse * c,
        inverse_d: inverse * a,
    })
}



pub(super) fn rotate8(
    input: &RgbaImage,
    plan: &Rotation,
    background: [u8; 3],
    alpha: bool,
) -> Result<RgbaImage> {
    s8::rotate(
        input,
        plan,
        [background[0], background[1], background[2], 255],
        alpha,
    )
}
pub(super) fn rotate16(
    input: &WidePixels,
    plan: &Rotation,
    background: [u8; 3],
    alpha: bool,
) -> Result<WidePixels> {
    s16::rotate(
        input,
        plan,
        [background[0], background[1], background[2], 255],
        alpha,
    )
}

// The original watermark rotates its overlay against transparent black before
// opacity/placement. Reuse exactly the same bounded affine/quarter machinery.
pub(super) fn rotate_overlay8(input: &RgbaImage, angle: f64) -> Result<RgbaImage> {
    let plan = Rotation {
        angle,
        horizontal: false,
        vertical: false,
        applied: serde_json::json!(angle),
    };
    s8::rotate(input, &plan, [0, 0, 0, 0], true)
}
pub(super) fn rotate_overlay16(input: &WidePixels, angle: f64) -> Result<WidePixels> {
    let plan = Rotation {
        angle,
        horizontal: false,
        vertical: false,
        applied: serde_json::json!(angle),
    };
    s16::rotate(input, &plan, [0, 0, 0, 0], true)
}
