//! Original selected-area mask/edit/difference stages, without a legacy engine.
use crate::{Failure, Result, ai_image_edit, codec, options, raster_samples, raster_watermark, resize};
use image::{ColorType, GrayImage, ImageDecoder, ImageReader, Limits, RgbaImage};
use serde_json::{Map, Value};
use std::io::Cursor;

pub(super) struct SelectionMask {
    pub weights: GrayImage,
    pub coverage: u64,
}

struct Luminance {
    linear: Vec<f32>,
    encoded: [u16; 257],
}
impl Luminance {
    fn new(wide: bool) -> Self {
        // Standard sRGB transfer and CIE luminance, with the original float
        // lookup/interpolation/nearest-even quantization stages. Mathematical
        // reference: libvips v8.17.3 colour/LabQ2sRGB.c (no linked library).
        let maximum = if wide { 65535 } else { 255 };
        let linear = (0..=maximum).map(|index| {
            let value = index as f32 / maximum as f32;
            if value <= 0.04045 { value / 12.92 } else { ((value + 0.055) / (1.0 + 0.055)).powf(2.4) }
        }).collect();
        let mut encoded = [0; 257];
        for (index, entry) in encoded.iter_mut().enumerate().take(256) {
            let value = index as f32 / 255.0;
            let encoded_value = if value <= 0.0031308 { 12.92 * value } else { (1.0 + 0.055) * value.powf(1.0 / 2.4) - 0.055 };
            *entry = (encoded_value * 255.0).round_ties_even().clamp(0.0, 255.0) as u16;
        }
        encoded[256] = encoded[255];
        Self { linear, encoded }
    }
    fn pixel(&self, colors: [u16; 3]) -> u8 {
        let value = (0.2126 * self.linear[usize::from(colors[0])]
            + 0.7152 * self.linear[usize::from(colors[1])]
            + 0.0722 * self.linear[usize::from(colors[2])]) * 255.0;
        let value = value.clamp(0.0, 255.0);
        let index = value as usize;
        (f32::from(self.encoded[index])
            + (f32::from(self.encoded[index + 1]) - f32::from(self.encoded[index])) * (value - index as f32))
            .round_ties_even().clamp(0.0, 255.0) as u8
    }
}

fn unprofiled_grey8(bytes: &[u8]) -> Result<bool> {
    let format = image::guess_format(bytes).map_err(|_| Failure("AI_MASK_UNREADABLE"))?;
    if format == image::ImageFormat::Avif { return Ok(false); }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(20000);
    limits.max_image_height = Some(20000);
    limits.max_alloc = Some(512 << 20);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(|_| Failure("AI_MASK_UNREADABLE"))?;
    let grey = matches!(decoder.color_type(), ColorType::L8 | ColorType::La8);
    let profile = decoder.icc_profile().map_err(|_| Failure("AI_MASK_UNREADABLE"))?;
    if profile.as_ref().is_some_and(|p| p.len() > 16 << 20) { return Err(Failure("AI_MASK_TOO_LARGE")); }
    Ok(grey && profile.as_ref().is_none_or(|p| p.is_empty()))
}

pub(super) fn prepare_mask(bytes: &[u8], source: &codec::Decoded) -> Result<SelectionMask> {
    let decoded = codec::decode(bytes, false).map_err(|_| Failure("AI_MASK_UNREADABLE"))?;
    // Mask metadata does not rotate; compare physical mask dimensions with the
    // normalized original main image, as the original selectionMask does.
    let (width, height) = decoded.pixels.dimensions();
    if width != source.width || height != source.height { return Err(Failure("AI_MASK_DIMENSIONS")); }
    let grey8 = unprofiled_grey8(bytes)?;
    let luminance = Luminance::new(decoded.wide_pixels.is_some());
    let length = (u64::from(width) * u64::from(height)) as usize;
    let mut weights = Vec::new();
    weights.try_reserve_exact(length).map_err(|_| Failure("IMAGE_TOO_LARGE"))?;
    let mut maximum = 0;
    let mut coverage = 0u64;
    for y in 0..height {
        for x in 0..width {
            let pixel = decoded.pixels.get_pixel(x, y);
            let gray = if grey8 { pixel[0] } else if let Some(wide) = &decoded.wide_pixels {
                let pixel = wide.get_pixel(x, y);
                luminance.pixel([pixel[0], pixel[1], pixel[2]])
            } else { luminance.pixel([u16::from(pixel[0]), u16::from(pixel[1]), u16::from(pixel[2])]) };
            // greyscale().raw() extracts the first band, not interleaved alpha.
            // Alpha is read separately and normalized to the original uchar.
            let alpha = if decoded.has_alpha { pixel[3] } else { 255 };
            let weight = ((u32::from(gray) * u32::from(alpha) + 127) / 255) as u8;
            maximum = maximum.max(weight);
            if weight > 8 { coverage += 1; }
            weights.push(weight);
        }
    }
    if maximum <= 8 || coverage < (8u64).max((length as f64 * 0.00005).floor() as u64) { return Err(Failure("EMPTY_MASK")); }
    Ok(SelectionMask {
        weights: GrayImage::from_raw(width, height, weights).ok_or(Failure("AI_MASK_UNREADABLE"))?, coverage,
    })
}

pub(super) fn blur_selected(source: &codec::Decoded, params: &Map<String, Value>, mask: &SelectionMask, format: &str) -> Result<RgbaImage> {
    if mask.weights.dimensions() != (source.width, source.height) { return Err(Failure("AI_MASK_DIMENSIONS")); }
    let strength = options::string(params.get("strength"), "medium");
    let pixelation = options::string(params.get("blurMode"), "blur") == "pixelate";
    let (sigma, step) = match strength.as_str() { "strong" => (24.0, 18), "light" => (9.0, 8), _ => (16.0, 12) };
    let reduced = if pixelation { Some(ai_image_edit::pixelate_reduced(source, 0, 0, source.width, source.height, step)?) } else { None };
    let mut base = ai_image_edit::composite_base(source, format);
    let mut first_y = 0;
    while first_y < source.height {
        let last_y = (first_y + 64).min(source.height);
        let blurred = if reduced.is_none() {
            Some(ai_image_edit::blur_patch(source, 0, 0, source.width, source.height, first_y, last_y, sigma)?)
        } else { None };
        for y in first_y..last_y {
            for x in 0..source.width {
                let edited = if let Some(reduced) = &reduced {
                    ai_image_edit::nearest_pixel(reduced, source.width, source.height, x, y)
                } else { *blurred.as_ref().ok_or(Failure("INVALID_NATIVE_OUTPUT"))?.get_pixel(x, y - first_y) };
                // Original dest-in -> PNG8 is a distinct quantization before
                // edited pixels are composited over the original base.
                let weight = f32::from(mask.weights.get_pixel(x, y)[0]) / 255.0;
                let premultiplied = raster_watermark::premultiplied_rgba(edited).map(|v| v * weight);
                let masked = raster_watermark::finish_premultiplied(premultiplied);
                let original = raster_watermark::premultiplied_rgba(*base.get_pixel(x, y));
                base.put_pixel(x, y, raster_watermark::finish_premultiplied(raster_watermark::over_premultiplied(original, masked)));
            }
        }
        first_y = last_y;
    }
    Ok(base)
}

fn small_rgb(source: &codec::Decoded) -> Result<RgbaImage> {
    let geometry = resize::Plan {
        width:96,height:96,mode:"pixels".into(),fit:"fill".into(),kernel:"lanczos3".into(),warnings:Vec::new(),
    };
    if let Some(wide) = &source.wide_pixels {
        Ok(raster_samples::narrow(&resize::execute16(wide, &geometry, source.has_alpha)?))
    } else { resize::execute(&source.pixels, &geometry) }
}

pub(super) fn change_score(original_bytes: &[u8], output: &codec::Decoded, mask: &SelectionMask) -> Result<f64> {
    // The difference oracle deliberately does not auto-orient its input.
    let original = codec::decode(original_bytes, false)?;
    let before = small_rgb(&original)?;
    let after = small_rgb(output)?;
    let mut total = 0.0;
    let mut total_weight = 0.0;
    for y in 0..96 {
        for x in 0..96 {
            let mx = (((f64::from(x) + 0.5) * f64::from(mask.weights.width()) / 96.0 - 0.5).round())
                .clamp(0.0, f64::from(mask.weights.width() - 1)) as u32;
            let my = (((f64::from(y) + 0.5) * f64::from(mask.weights.height()) / 96.0 - 0.5).round())
                .clamp(0.0, f64::from(mask.weights.height() - 1)) as u32;
            let weight = f64::from(mask.weights.get_pixel(mx, my)[0]) / 255.0;
            if weight == 0.0 { continue; }
            total_weight += weight;
            for channel in 0..3 {
                total += weight * (f64::from(before.get_pixel(x, y)[channel]) - f64::from(after.get_pixel(x, y)[channel])).abs();
            }
        }
    }
    Ok(if total_weight > 0.0 { total / (total_weight * 3.0) } else { 0.0 })
}
