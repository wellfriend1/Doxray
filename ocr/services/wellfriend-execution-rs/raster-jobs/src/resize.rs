//! Native bounded resize geometry and premultiplied-alpha filtering.
use crate::{Failure, Result, options};
use image::{Rgba, RgbaImage};
use serde_json::{Map, Value};
pub struct Plan {
    pub width: u32,
    pub height: u32,
    pub mode: String,
    pub fit: String,
    pub kernel: String,
    pub warnings: Vec<String>,
}
pub fn plan(params: &Map<String, Value>, width: u32, height: u32) -> Result<Plan> {
    let mode = options::string(params.get("mode"), "pixels");
    let kernel = options::string(params.get("kernel"), "lanczos3");
    let aspect = options::boolean(params.get("maintainAspect"), true);
    // QF-5746: "Keep proportions" off stretches the image to the width and height given (a side left out keeps
    // the image's own); before, `fit` (inside by default) kept the proportions anyway and the switch did nothing.
    let stretch = mode != "percentage" && !aspect;
    let fit = if stretch { "fill".to_owned() } else { options::string(params.get("fit"), "inside") };
    let no_enlarge = options::boolean(params.get("noEnlarge"), true);
    let mut w = options::integer(params.get("width"), 0.0);
    let mut h = options::integer(params.get("height"), 0.0);
    if mode == "percentage" {
        let p = options::integer(params.get("percentage"), 100.0).clamp(1.0, 400.0);
        w = (f64::from(width) * p / 100.0 + 0.5).floor().max(1.0);
        h = (f64::from(height) * p / 100.0 + 0.5).floor().max(1.0);
    } else if stretch {
        if w <= 0.0 {
            w = f64::from(width);
        }
        if h <= 0.0 {
            h = f64::from(height);
        }
    } else if aspect {
        if w > 0.0 && h <= 0.0 {
            h = (f64::from(height) * w / f64::from(width) + 0.5)
                .floor()
                .max(1.0);
        }
        if h > 0.0 && w <= 0.0 {
            w = (f64::from(width) * h / f64::from(height) + 0.5)
                .floor()
                .max(1.0);
        }
    }
    if w < 1.0 || h < 1.0 || w > 20000.0 || h > 20000.0 || w * h > 100_000_000.0 {
        return Err(Failure("INVALID_DIMENSIONS"));
    }
    let mut warnings = Vec::new();
    if no_enlarge && (w > f64::from(width) || h > f64::from(height)) {
        w = w.min(f64::from(width));
        h = h.min(f64::from(height));
        warnings.push("The image was kept within its original dimensions.".into());
    }
    let (mut ow, mut oh) = (w as u32, h as u32);
    if fit != "fill" {
        let scale = if fit == "cover" {
            (w / f64::from(width)).max(h / f64::from(height))
        } else {
            (w / f64::from(width)).min(h / f64::from(height))
        };
        ow = (f64::from(width) * scale + 0.5).floor().max(1.0) as u32;
        oh = (f64::from(height) * scale + 0.5).floor().max(1.0) as u32;
    }
    if u64::from(ow) * u64::from(oh) > 100_000_000 || ow > 20000 || oh > 20000 {
        return Err(Failure("IMAGE_TOO_LARGE"));
    }
    support(&kernel)?;
    // Keep requested cover size as crop geometry, after filtering to its aspect.
    Ok(Plan {
        width: if fit == "cover" { w as u32 } else { ow },
        height: if fit == "cover" { h as u32 } else { oh },
        mode,
        fit,
        kernel,
        warnings,
    })
}
fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-12 {
        1.0
    } else {
        let x = x * std::f64::consts::PI;
        x.sin() / x
    }
}
fn support(kernel: &str) -> Result<f64> {
    Ok(match kernel {
        "nearest" => 0.5,
        "linear" => 1.0,
        "cubic" | "mitchell" | "lanczos2" => 2.0,
        "lanczos3" => 3.0,
        "mks2013" => 2.5,
        "mks2021" => 4.5,
        _ => return Err(Failure("INVALID_RESAMPLING_KERNEL")),
    })
}
fn weight(kernel: &str, x: f64) -> f64 {
    let x = x.abs();
    match kernel {
        "nearest" => {
            if x <= 0.5 {
                1.0
            } else {
                0.0
            }
        }
        "linear" => (1.0 - x).max(0.0),
        "cubic" => {
            if x < 1.0 {
                1.5 * x * x * x - 2.5 * x * x + 1.0
            } else if x < 2.0 {
                -0.5 * x * x * x + 2.5 * x * x - 4.0 * x + 2.0
            } else {
                0.0
            }
        }
        "mitchell" => {
            let (b, c) = (1.0 / 3.0, 1.0 / 3.0);
            if x < 1.0 {
                ((12.0 - 9.0 * b - 6.0 * c) * x * x * x
                    + (-18.0 + 12.0 * b + 6.0 * c) * x * x
                    + (6.0 - 2.0 * b))
                    / 6.0
            } else if x < 2.0 {
                ((-b - 6.0 * c) * x * x * x
                    + (6.0 * b + 30.0 * c) * x * x
                    + (-12.0 * b - 48.0 * c) * x
                    + (8.0 * b + 24.0 * c))
                    / 6.0
            } else {
                0.0
            }
        }
        "lanczos2" => {
            if x < 2.0 {
                sinc(x) * sinc(x / 2.0)
            } else {
                0.0
            }
        }
        "lanczos3" => {
            if x < 3.0 {
                sinc(x) * sinc(x / 3.0)
            } else {
                0.0
            }
        }
        // Magic Kernel Sharp's finite piecewise quadratic kernels. These
        // coefficients describe the published mathematical filters; execution
        // remains in this Rust sampler, with no external image engine.
        "mks2013" => {
            if x >= 2.5 {
                0.0
            } else if x >= 1.5 {
                -(x - 2.5).powi(2) / 8.0
            } else if x >= 0.5 {
                (4.0 * x * x - 11.0 * x + 7.0) / 4.0
            } else {
                17.0 / 16.0 - 7.0 * x * x / 4.0
            }
        }
        "mks2021" => {
            if x >= 4.5 {
                0.0
            } else if x >= 3.5 {
                -(4.0 * x * x - 36.0 * x + 81.0) / 1152.0
            } else if x >= 2.5 {
                (4.0 * x * x - 27.0 * x + 45.0) / 144.0
            } else if x >= 1.5 {
                -(24.0 * x * x - 113.0 * x + 130.0) / 144.0
            } else if x >= 0.5 {
                (140.0 * x * x - 379.0 * x + 239.0) / 144.0
            } else {
                577.0 / 576.0 - 239.0 * x * x / 144.0
            }
        }
        _ => 0.0,
    }
}
fn taps(source: u32, target: u32, kernel: &str) -> Result<Vec<Vec<(u32, f64)>>> {
    // The original reduction kernels use cubic interpolation when enlarging,
    // except for nearest and linear. Preserve the caller's kernel in metadata.
    support(kernel)?;
    let kernel = if target > source && !matches!(kernel, "nearest" | "linear") {
        "cubic"
    } else {
        kernel
    };
    let scale = f64::from(source) / f64::from(target);
    let broaden = scale.max(1.0);
    let radius = support(kernel)? * broaden;
    let mut total = 0usize;
    let mut out = Vec::with_capacity(target as usize);
    for n in 0..target {
        let center = (f64::from(n) + 0.5) * scale - 0.5;
        if kernel == "nearest" {
            out.push(vec![(
                center.round().clamp(0.0, f64::from(source - 1)) as u32,
                1.0,
            )]);
            continue;
        }
        let first = (center - radius).ceil() as i64;
        let last = (center + radius).floor() as i64;
        total = total.saturating_add((last - first + 1).max(0) as usize);
        if total > 2_000_000 {
            return Err(Failure("IMAGE_TOO_LARGE"));
        }
        let mut samples = Vec::new();
        let mut sum = 0.0;
        for s in first..=last {
            let w = weight(kernel, (center - s as f64) / broaden);
            if w != 0.0 {
                samples.push((s.clamp(0, i64::from(source - 1)) as u32, w));
                sum += w;
            }
        }
        if sum.abs() < 1e-12 {
            return Err(Failure("PROCESSING_FAILED"));
        }
        for (_, w) in &mut samples {
            *w /= sum;
        }
        out.push(samples);
    }
    Ok(out)
}
pub fn execute(input: &RgbaImage, plan: &Plan) -> Result<RgbaImage> {
    let (w, h) = (input.width(), input.height());
    let (mut rw, mut rh) = (plan.width, plan.height);
    if plan.fit == "cover" {
        let scale = (f64::from(rw) / f64::from(w)).max(f64::from(rh) / f64::from(h));
        rw = (f64::from(w) * scale + 0.5).floor().max(f64::from(rw)) as u32;
        rh = (f64::from(h) * scale + 0.5).floor().max(f64::from(rh)) as u32;
    }
    if rw > 20000 || rh > 20000 || u64::from(rw) * u64::from(rh) > 100_000_000 {
        return Err(Failure("IMAGE_TOO_LARGE"));
    }
    support(&plan.kernel)?;
    // The original centre gravity puts an odd spare pixel on the leading edge.
    let cx = (rw - plan.width).div_ceil(2);
    let cy = (rh - plan.height).div_ceil(2);
    if rw == w && rh == h {
        // A no-resize operation must keep hidden RGB and alpha bytes unchanged.
        return Ok(image::imageops::crop_imm(input, cx, cy, plan.width, plan.height).to_image());
    }
    let xt = taps(w, rw, &plan.kernel)?;
    let yt = taps(h, rh, &plan.kernel)?;
    // Row cache stores only the vertical filter's live source rows. Every
    // alpha channel is filtered with premultiplied color, then unpremultiplied.
    let mut cache = std::collections::BTreeMap::<u32, Vec<[f64; 4]>>::new();
    let mut result = RgbaImage::new(plan.width, plan.height);
    for (dy, vertical) in yt
        .iter()
        .enumerate()
        .skip(cy as usize)
        .take(plan.height as usize)
    {
        let needed = vertical
            .iter()
            .map(|v| v.0)
            .collect::<std::collections::BTreeSet<_>>();
        cache.retain(|row, _| needed.contains(row));
        if needed
            .len()
            .checked_mul(plan.width as usize)
            .and_then(|n| n.checked_mul(std::mem::size_of::<[f64; 4]>()))
            .is_none_or(|n| n > 512 << 20)
        {
            return Err(Failure("IMAGE_TOO_LARGE"));
        }
        for &sy in &needed {
            if cache.contains_key(&sy) {
                continue;
            }
            let mut row = Vec::with_capacity(plan.width as usize);
            for horizontal in xt.iter().skip(cx as usize).take(plan.width as usize) {
                let mut pixel = [0.0; 4];
                for &(sx, weight) in horizontal {
                    let p = input.get_pixel(sx, sy).0;
                    let a = f64::from(p[3]) / 255.0;
                    for c in 0..3 {
                        pixel[c] += f64::from(p[c]) * a * weight;
                    }
                    pixel[3] += f64::from(p[3]) * weight;
                }
                row.push(pixel);
            }
            cache.insert(sy, row);
        }
        for x in 0..plan.width as usize {
            let mut p = [0.0; 4];
            for &(row, weight) in vertical {
                for c in 0..4 {
                    p[c] += cache[&row][x][c] * weight;
                }
            }
            let alpha = p[3].clamp(0.0, 255.0);
            let mut output = [0; 4];
            output[3] = (alpha + 0.5).floor() as u8;
            if alpha > 0.0 {
                for c in 0..3 {
                    output[c] = (p[c] * 255.0 / alpha + 0.5).floor().clamp(0.0, 255.0) as u8;
                }
            }
            result.put_pixel(x as u32, dy as u32 - cy, Rgba(output));
        }
    }
    Ok(result)
}

// Wide sample path shares the same admitted geometry and tap generation.
pub fn execute16(
    input: &crate::raster_samples::WidePixels,
    plan: &Plan,
    has_alpha: bool,
) -> Result<crate::raster_samples::WidePixels> {
    let (w, h) = (input.width(), input.height());
    let (mut rw, mut rh) = (plan.width, plan.height);
    if plan.fit == "cover" {
        let scale = (f64::from(rw) / f64::from(w)).max(f64::from(rh) / f64::from(h));
        rw = (f64::from(w) * scale + 0.5).floor().max(f64::from(rw)) as u32;
        rh = (f64::from(h) * scale + 0.5).floor().max(f64::from(rh)) as u32;
    }
    if rw > 20000 || rh > 20000 || u64::from(rw) * u64::from(rh) > 100_000_000 {
        return Err(Failure("IMAGE_TOO_LARGE"));
    }
    support(&plan.kernel)?;
    // The original centre gravity puts an odd spare pixel on the leading edge.
    let cx = (rw - plan.width).div_ceil(2);
    let cy = (rh - plan.height).div_ceil(2);
    if rw == w && rh == h {
        // A no-resize operation must keep hidden RGB and alpha bytes unchanged.
        return Ok(image::imageops::crop_imm(input, cx, cy, plan.width, plan.height).to_image());
    }
    let xt = taps(w, rw, &plan.kernel)?;
    let yt = taps(h, rh, &plan.kernel)?;
    // Row cache stores only the vertical filter's live source rows. Every
    // alpha channel is filtered with premultiplied color, then unpremultiplied.
    let mut cache = std::collections::BTreeMap::<u32, Vec<[f64; 4]>>::new();
    let mut result = crate::raster_samples::WidePixels::new(plan.width, plan.height);
    for (dy, vertical) in yt
        .iter()
        .enumerate()
        .skip(cy as usize)
        .take(plan.height as usize)
    {
        let needed = vertical
            .iter()
            .map(|v| v.0)
            .collect::<std::collections::BTreeSet<_>>();
        cache.retain(|row, _| needed.contains(row));
        if needed
            .len()
            .checked_mul(plan.width as usize)
            .and_then(|n| n.checked_mul(std::mem::size_of::<[f64; 4]>()))
            .is_none_or(|n| n > 512 << 20)
        {
            return Err(Failure("IMAGE_TOO_LARGE"));
        }
        for &sy in &needed {
            if cache.contains_key(&sy) {
                continue;
            }
            let mut row = Vec::with_capacity(plan.width as usize);
            for horizontal in xt.iter().skip(cx as usize).take(plan.width as usize) {
                let mut pixel = [0.0; 4];
                for &(sx, weight) in horizontal {
                    let p = input.get_pixel(sx, sy).0;
                    let a = if has_alpha {
                        f64::from(p[3]) / 65535.0
                    } else {
                        1.0
                    };
                    for c in 0..3 {
                        pixel[c] += f64::from(p[c]) * a * weight;
                    }
                    pixel[3] += if has_alpha {
                        f64::from(p[3]) * weight
                    } else {
                        65535.0 * weight
                    };
                }
                row.push(pixel);
            }
            cache.insert(sy, row);
        }
        for x in 0..plan.width as usize {
            let mut p = [0.0; 4];
            for &(row, weight) in vertical {
                for c in 0..4 {
                    p[c] += cache[&row][x][c] * weight;
                }
            }
            let alpha = p[3].clamp(0.0, 65535.0);
            let mut output = [0; 4];
            output[3] = if has_alpha {
                alpha.trunc() as u16
            } else {
                65535
            };
            if alpha > 0.0 {
                for c in 0..3 {
                    let value = p[c] * 65535.0 / alpha;
                    // Original wide premultiply/unpremultiply ends with an unsigned cast.
                    output[c] = if has_alpha {
                        value.trunc()
                    } else {
                        (value + 0.5).floor()
                    }
                    .clamp(0.0, 65535.0) as u16;
                }
            }
            result.put_pixel(x as u32, dy as u32 - cy, Rgba(output));
        }
    }
    Ok(result)
}
