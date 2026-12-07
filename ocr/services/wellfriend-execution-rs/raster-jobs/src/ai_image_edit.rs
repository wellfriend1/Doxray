//! Native post-provider image work. Admission, provider effects and fallback
//! eligibility remain with the original Go job owner.
use crate::{Failure, Result, codec, options, raster_samples, resize};
use image::{ImageBuffer, Rgba, RgbaImage};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FaceRegion {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub confidence: Option<f64>,
}

pub(super) fn output_format(params: &Map<String, Value>, fallback: &str) -> String {
    let requested = options::string(params.get("outputFormat"), fallback).to_lowercase();
    match requested.as_str() {
        "jpg" => "jpeg".into(),
        "jpeg" | "png" | "webp" | "avif" | "tiff" => requested,
        _ => fallback.into(),
    }
}

pub(super) fn filename(params: &Map<String, Value>, tool: &str, format: &str) -> String {
    // The AI oracle uses outputFilenameFor: no scratch filename as fallback.
    let input = options::stem(&options::string(params.get("inputName"), tool), tool);
    let output = options::stem(&options::string(params.get("outputName"), &input), &input);
    let suffix = if tool == "upscale-image" { "upscaled" } else { "faces-blurred" };
    let extension = if format == "jpeg" { "jpg" } else { format };
    format!("{output}-{suffix}.{extension}")
}

fn plan(width: u32, height: u32, kernel: &str) -> resize::Plan {
    resize::Plan {
        width, height, kernel: kernel.into(), fit: "fill".into(),
        mode: "pixels".into(), warnings: Vec::new(),
    }
}

pub(super) fn scale(params: &Map<String, Value>, source: &codec::Decoded) -> Result<u32> {
    let requested = options::integer(params.get("scale"), 2.0);
    if requested != 2.0 && requested != 4.0 {
        return Err(Failure("INVALID_SCALE"));
    }
    let scale = requested as u32;
    if u64::from(source.width) * u64::from(source.height) * u64::from(scale * scale) > 132_000_000 {
        return Err(Failure("AI_UPSCALE_REQUEST_TOO_LARGE"));
    }
    Ok(scale)
}

pub(super) fn local_upscale(source: &codec::Decoded, scale: u32) -> Result<RgbaImage> {
    let width = source.width.checked_mul(scale).ok_or(Failure("IMAGE_TOO_LARGE"))?;
    let height = source.height.checked_mul(scale).ok_or(Failure("IMAGE_TOO_LARGE"))?;
    let geometry = plan(width, height, "lanczos3");
    // Preserve wide samples through resizing, then the original PNG8 stage.
    if let Some(wide) = &source.wide_pixels {
        let resized = resize::execute16(wide, &geometry, source.has_alpha)?;
        Ok(raster_samples::narrow(&resized))
    } else {
        resize::execute(&source.pixels, &geometry)
    }
}

pub(super) fn validate_upscale(source: &codec::Decoded, output: &RgbaImage) -> Result<()> {
    if f64::from(output.width()) < f64::from(source.width) * 1.5
        || f64::from(output.height()) < f64::from(source.height) * 1.5
    {
        return Err(Failure("AI_UPSCALE_NOT_ENLARGED"));
    }
    if u64::from(output.width()) * u64::from(output.height()) > 132_000_000 {
        return Err(Failure("AI_UPSCALE_OUTPUT_TOO_LARGE"));
    }
    Ok(())
}

fn face_box(face: &FaceRegion, width: u32, height: u32) -> Result<Option<(u32, u32, u32, u32)>> {
    if ![face.x, face.y, face.width, face.height].iter().all(|v| v.is_finite()) {
        return Err(Failure("INVALID_NATIVE_OUTPUT"));
    }
    let normalized = face.x >= 0.0 && face.y >= 0.0 && face.width > 0.0 && face.height > 0.0
        && face.x <= 1.0 && face.y <= 1.0 && face.width <= 1.0 && face.height <= 1.0;
    let round = |v: f64| (v + 0.5).floor(); // ECMAScript Math.round, including negatives.
    let x = round(if normalized { face.x * f64::from(width) } else { face.x })
        .clamp(0.0, f64::from(width - 1)) as u32;
    let y = round(if normalized { face.y * f64::from(height) } else { face.y })
        .clamp(0.0, f64::from(height - 1)) as u32;
    let w = (round(if normalized { face.width * f64::from(width) } else { face.width })
        .clamp(1.0, f64::from(width)) as u32).min(width - x);
    let h = (round(if normalized { face.height * f64::from(height) } else { face.height })
        .clamp(1.0, f64::from(height)) as u32).min(height - y);
    Ok((u64::from(w) * u64::from(h) >= 16).then_some((x, y, w, h)))
}

pub(super) fn pixelate_reduced(source: &codec::Decoded, x: u32, y: u32, width: u32, height: u32, step: u32) -> Result<RgbaImage> {
    let reduced_width = (f64::from(width) / f64::from(step) + 0.5).floor().max(1.0) as u32;
    let reduced_height = (f64::from(height) / f64::from(step) + 0.5).floor().max(1.0) as u32;
    let reduced_geometry = plan(reduced_width, reduced_height, "nearest");
    if let Some(wide) = &source.wide_pixels {
        let patch = image::imageops::crop_imm(wide, x, y, width, height).to_image();
        Ok(raster_samples::narrow(&resize::execute16(&patch, &reduced_geometry, source.has_alpha)?))
    } else {
        let patch = image::imageops::crop_imm(&source.pixels, x, y, width, height).to_image();
        resize::execute(&patch, &reduced_geometry)
    }
}

fn gaussian_kernel(sigma: f64) -> Vec<u64> {
    // Mathematical integer separable Gaussian model; rewritten in Rust, no
    // libvips library/CLI. Algorithm references (not a parity certification):
    // libvips v8.17.3 create/gaussmat.c, convolution/gaussblur.c and convi.c.
    // The original blur call omits minAmplitude; libvips default is 0.2.
    let mut radius = 0i32;
    for distance in 0..(8.0 * sigma) as i32 {
        let amplitude = (-(f64::from(distance * distance)) / (2.0 * sigma * sigma)).exp();
        if amplitude < 0.2 { radius = (distance - 1).max(0); break; }
    }
    (-radius..=radius).map(|distance| {
        (20.0 * (-(f64::from(distance * distance)) / (2.0 * sigma * sigma)).exp())
            .round_ties_even() as u64
    }).collect()
}

// Convolve one source row into bounded wide working samples. Premultiplication
// is before the integer convolution and cast; no hidden-RGB color averaging.
fn horizontal_row<F>(width: u32, y: u32, max: u16, has_alpha: bool, kernel: &[u64], sample: &F) -> Result<Vec<[u16; 4]>>
where F: Fn(u32, u32) -> [u16; 4] {
    let mut row = Vec::new();
    row.try_reserve_exact(width as usize).map_err(|_| Failure("IMAGE_TOO_LARGE"))?;
    let radius = (kernel.len() / 2) as i64;
    let scale: u64 = kernel.iter().sum();
    for x in 0..width {
        let mut sum = [0u64; 4];
        for (offset, coefficient) in kernel.iter().enumerate() {
            let sx = (i64::from(x) + offset as i64 - radius).clamp(0, i64::from(width - 1)) as u32;
            let mut pixel = sample(sx, y);
            if has_alpha {
                for channel in 0..3 {
                    pixel[channel] = (f32::from(pixel[channel]) * f32::from(pixel[3]) / f32::from(max)) as u16;
                }
            }
            for channel in 0..4 { sum[channel] += coefficient * u64::from(pixel[channel]); }
        }
        row.push(sum.map(|value| ((value + scale / 2) / scale).min(u64::from(max)) as u16));
    }
    Ok(row)
}

fn gaussian<F>(width: u32, height: u32, first_y: u32, last_y: u32, max: u16, has_alpha: bool, sigma: f64, sample: F) -> Result<RgbaImage>
where F: Fn(u32, u32) -> [u16; 4] {
    codec::dimensions(width, height)?;
    if first_y >= last_y || last_y > height { return Err(Failure("INVALID_NATIVE_OUTPUT")); }
    let kernel = gaussian_kernel(sigma);
    if kernel.is_empty() || kernel.len() > 129 { return Err(Failure("IMAGE_TOO_LARGE")); }
    let radius = kernel.len() as u32 / 2;
    let scale: u64 = kernel.iter().sum();
    let length = (u64::from(width) * u64::from(last_y - first_y) * 4) as usize;
    let mut samples = Vec::new();
    samples.try_reserve_exact(length).map_err(|_| Failure("IMAGE_TOO_LARGE"))?;
    samples.resize(length, 0u8);
    let mut output = ImageBuffer::from_raw(width, last_y - first_y, samples).ok_or(Failure("INVALID_NATIVE_OUTPUT"))?;
    // Only the kernel's live horizontal rows are retained, not another whole
    // premultiplied image. Go must still enforce whole-process memory/CPU limits.
    let mut rows: BTreeMap<u32, Vec<[u16; 4]>> = BTreeMap::new();
    for y in first_y..last_y {
        let first = y.saturating_sub(radius);
        let last = y.saturating_add(radius).min(height - 1);
        rows.retain(|key, _| *key >= first);
        for sy in first..=last {
            if !rows.contains_key(&sy) {
                rows.insert(sy, horizontal_row(width, sy, max, has_alpha, &kernel, &sample)?);
            }
        }
        for x in 0..width {
            let mut sum = [0u64; 4];
            for (offset, coefficient) in kernel.iter().enumerate() {
                let sy = (i64::from(y) + offset as i64 - i64::from(radius)).clamp(0, i64::from(height - 1)) as u32;
                let row = rows.get(&sy).ok_or(Failure("INVALID_NATIVE_OUTPUT"))?;
                for channel in 0..4 { sum[channel] += coefficient * u64::from(row[x as usize][channel]); }
            }
            let mut pixel = sum.map(|value| ((value + scale / 2) / scale).min(u64::from(max)) as u16);
            if has_alpha {
                for channel in 0..3 {
                    pixel[channel] = if pixel[3] == 0 { 0 } else {
                        (f32::from(pixel[channel]) * f32::from(max) / f32::from(pixel[3]))
                            .clamp(0.0, f32::from(max)) as u16
                    };
                }
            }
            // The edited patch's original PNG stage narrows RGB16 after blur.
            output.put_pixel(x, y - first_y, Rgba(pixel.map(|v| if max == u16::MAX { (v >> 8) as u8 } else { v as u8 })));
        }
    }
    Ok(output)
}

pub(super) fn blur_patch(source: &codec::Decoded, x: u32, y: u32, width: u32, height: u32, first_y: u32, last_y: u32, sigma: f64) -> Result<RgbaImage> {
    if let Some(wide) = &source.wide_pixels {
        gaussian(width, height, first_y, last_y, u16::MAX, source.has_alpha, sigma, |sx, sy| wide.get_pixel(x + sx, y + sy).0)
    } else {
        gaussian(width, height, first_y, last_y, 255, source.has_alpha, sigma, |sx, sy| source.pixels.get_pixel(x + sx, y + sy).0.map(u16::from))
    }
}

pub(super) fn composite_base(source: &codec::Decoded, format: &str) -> RgbaImage {
    // Final JPEG flatten is before composite in the actual Sharp pipeline;
    // each overlay is extracted/edited from the unchanged original input.
    if let Some(wide) = &source.wide_pixels {
        if format == "jpeg" && source.has_alpha {
            let mut wide_base = wide.clone();
            raster_samples::flatten(&mut wide_base, [255; 3]);
            raster_samples::narrow(&wide_base)
        } else { raster_samples::narrow(wide) }
    } else {
        let mut base = source.pixels.clone();
        if format == "jpeg" && source.has_alpha { codec::flatten(&mut base, [255; 3]); }
        base
    }
}

pub(super) fn nearest_pixel(reduced: &RgbaImage, width: u32, height: u32, x: u32, y: u32) -> Rgba<u8> {
    let sx = (((f64::from(x) + 0.5) * f64::from(reduced.width()) / f64::from(width) - 0.5).round())
        .clamp(0.0, f64::from(reduced.width() - 1)) as u32;
    let sy = (((f64::from(y) + 0.5) * f64::from(reduced.height()) / f64::from(height) - 0.5).round())
        .clamp(0.0, f64::from(reduced.height() - 1)) as u32;
    let mut pixel = *reduced.get_pixel(sx, sy);
    if pixel[3] == 0 { pixel = Rgba([0; 4]); }
    pixel
}

pub(super) fn blur_faces(source: &codec::Decoded, params: &Map<String, Value>, faces: &[FaceRegion], format: &str) -> Result<(RgbaImage, usize)> {
    let strength = options::string(params.get("strength"), "medium");
    let pixelation = options::string(params.get("blurMode"), "blur") == "pixelate";
    let (sigma, step) = match strength.as_str() { "strong" => (24.0, 18), "light" => (9.0, 8), _ => (16.0, 12) };
    let mut prepared = Vec::new();
    for face in faces.iter().take(40) {
        let Some((x, y, width, height)) = face_box(face, source.width, source.height)? else { continue; };
        let reduced = if pixelation { Some(pixelate_reduced(source, x, y, width, height, step)?) } else { None };
        prepared.push((x, y, width, height, reduced));
    }
    if prepared.is_empty() { return Err(Failure("NO_FACE_DETECTED")); }
    let mut base = composite_base(source, format);
    // The original composite receives every patch together. Preserve its
    // floating accumulator across overlapping faces; a byte cast per face
    // would accumulate rounding error. Small strips bound accumulator memory.
    let mut first_y = 0;
    while first_y < source.height {
        let last_y = (first_y + 64).min(source.height);
        let strip_height = last_y - first_y;
        let mut strip = Vec::new();
        strip.try_reserve_exact((source.width * strip_height) as usize).map_err(|_| Failure("IMAGE_TOO_LARGE"))?;
        for y in first_y..last_y {
            for x in 0..source.width {
                strip.push(crate::raster_watermark::premultiplied_rgba(*base.get_pixel(x, y)));
            }
        }
        for (x, y, width, height, reduced) in &prepared {
            let top = first_y.max(*y);
            let bottom = last_y.min(y + height);
            if top >= bottom { continue; }
            let blurred = if reduced.is_none() {
                Some(blur_patch(source, *x, *y, *width, *height, top - y, bottom - y, sigma)?)
            } else { None };
            for dy in top..bottom {
                for dx in 0..*width {
                    let overlay = if let Some(reduced) = reduced {
                        // Same centre/nearest tap as the reused native resize.
                        nearest_pixel(reduced, *width, *height, dx, dy - *y)
                    } else {
                        *blurred.as_ref().ok_or(Failure("INVALID_NATIVE_OUTPUT"))?.get_pixel(dx, dy - top)
                    };
                    let index = ((dy - first_y) * source.width + x + dx) as usize;
                    strip[index] = crate::raster_watermark::over_premultiplied(strip[index], overlay);
                }
            }
        }
        for y in first_y..last_y {
            for x in 0..source.width {
                let index = ((y - first_y) * source.width + x) as usize;
                base.put_pixel(x, y, crate::raster_watermark::finish_premultiplied(strip[index]));
            }
        }
        first_y = last_y;
    }
    Ok((base, prepared.len()))
}
