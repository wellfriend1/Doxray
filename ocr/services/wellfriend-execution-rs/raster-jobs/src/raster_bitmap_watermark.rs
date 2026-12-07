//! Native OpenType embedded strike samples and clipped text-group painting.
//! No host font engine, process, external image URL or alternate font selection.
use crate::{Failure, Result, TextRasterLimits};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbaImage};
use rustybuzz::ttf_parser::{RasterGlyphImage, RasterImageFormat};
use std::{
    io::Cursor,
    sync::atomic::{AtomicBool, Ordering},
};

pub(super) struct TextSurface {
    width: usize,
    height: usize,
    // Linear arithmetic on sRGB-encoded premultiplied channels, matching the
    // text image surface stage; the text element opacity is applied only once.
    samples: Vec<[f64; 4]>,
}
impl TextSurface {
    pub(super) fn new(width: u32, height: u32, limits: TextRasterLimits) -> Result<Self> {
        let count = (width as usize)
            .checked_mul(height as usize)
            .filter(|n| *n <= limits.max_pixels)
            .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
        if width == 0 || height == 0 {
            return Err(Failure("INVALID_WATERMARK_TEXT_LAYOUT"));
        }
        let mut samples = Vec::new();
        samples
            .try_reserve_exact(count)
            .map_err(|_| Failure("ALLOCATION_FAILED"))?;
        samples.resize(count, [0.0; 4]);
        Ok(Self {
            width: width as usize,
            height: height as usize,
            samples,
        })
    }
    pub(super) fn over(&mut self, x: usize, y: usize, source: [f64; 4]) {
        if x >= self.width || y >= self.height {
            return;
        }
        let target = &mut self.samples[y * self.width + x];
        for band in 0..4 {
            target[band] = source[band] + target[band] * (1.0 - source[3]);
        }
    }
    pub(super) fn mask(&mut self, x: usize, y: usize, coverage: u8, color: [u8; 4]) {
        let a = f64::from(coverage) / 255.0 * (f64::from(color[3]) / 255.0);
        self.over(
            x,
            y,
            [
                f64::from(color[0]) / 255.0 * a,
                f64::from(color[1]) / 255.0 * a,
                f64::from(color[2]) / 255.0 * a,
                a,
            ],
        );
    }
    pub(super) fn bitmap(
        &mut self,
        bitmap: RasterGlyphImage<'_>,
        left: f64,
        baseline: f64,
        font_size: u32,
        color: [u8; 3],
        limits: TextRasterLimits,
        remaining_work: &mut usize,
        cancel: &AtomicBool,
    ) -> Result<()> {
        if bitmap.pixels_per_em == 0 {
            return Err(Failure("WATERMARK_GLYPH_INVALID"));
        }
        let scale = f64::from(font_size) / f64::from(bitmap.pixels_per_em);
        // ttf-parser expresses both sbix and EBDT/CBDT y as a bottom bearing,
        // in strike pixels. Shaping offsets are already in requested pixels.
        let x0 = left + f64::from(bitmap.x) * scale;
        let y0 = baseline - (f64::from(bitmap.y) + f64::from(bitmap.height)) * scale;
        let x1 = x0 + f64::from(bitmap.width) * scale;
        let y1 = y0 + f64::from(bitmap.height) * scale;
        if [scale, x0, y0, x1, y1].iter().any(|n| !n.is_finite()) || scale <= 0.0 {
            return Err(Failure("WATERMARK_GLYPH_INVALID"));
        }
        // Include the bilinear surface footprint at fractional glyph origins,
        // clipping before iteration so off-canvas strikes cannot enlarge work.
        let begin_x = (x0 - scale / 2.0).floor().clamp(0.0, self.width as f64) as usize;
        let begin_y = (y0 - scale / 2.0).floor().clamp(0.0, self.height as f64) as usize;
        let end_x = (x1 + scale / 2.0).ceil().clamp(0.0, self.width as f64) as usize;
        let end_y = (y1 + scale / 2.0).ceil().clamp(0.0, self.height as f64) as usize;
        let work = usize::from(bitmap.width)
            .checked_mul(usize::from(bitmap.height))
            .and_then(|n| n.checked_add((end_x - begin_x).checked_mul(end_y - begin_y)?))
            .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
        *remaining_work = remaining_work
            .checked_sub(work)
            .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
        let image = decode(bitmap, color, limits, cancel)?;
        for y in begin_y..end_y {
            if cancel.load(Ordering::Relaxed) {
                return Err(Failure("CANCELLED"));
            }
            for x in begin_x..end_x {
                let source_x = (x as f64 + 0.5 - x0) / scale - 0.5;
                let source_y = (y as f64 + 0.5 - y0) / scale - 0.5;
                self.over(x, y, image.sample(source_x, source_y));
            }
        }
        Ok(())
    }
    pub(super) fn finish(self, opacity: f64, cancel: &AtomicBool) -> Result<RgbaImage> {
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(
                self.samples
                    .len()
                    .checked_mul(4)
                    .ok_or(Failure("TEXT_RASTER_LIMIT"))?,
            )
            .map_err(|_| Failure("ALLOCATION_FAILED"))?;
        for (index, sample) in self.samples.into_iter().enumerate() {
            if index % 4096 == 0 && cancel.load(Ordering::Relaxed) {
                return Err(Failure("CANCELLED"));
            }
            let alpha = (sample[3] * opacity * 255.0 + 0.5)
                .floor()
                .clamp(0.0, 255.0) as u8;
            if alpha == 0 || sample[3] == 0.0 {
                bytes.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                for value in &sample[..3] {
                    bytes.push((value / sample[3] * 255.0 + 0.5).floor().clamp(0.0, 255.0) as u8);
                }
                bytes.push(alpha);
            }
        }
        RgbaImage::from_raw(self.width as u32, self.height as u32, bytes)
            .ok_or(Failure("INVALID_NATIVE_OUTPUT"))
    }
}
struct Bitmap {
    width: usize,
    height: usize,
    samples: Vec<[f64; 4]>,
}
impl Bitmap {
    fn pixel(&self, x: i64, y: i64) -> [f64; 4] {
        if x < 0 || y < 0 || x >= self.width as i64 || y >= self.height as i64 {
            [0.0; 4]
        } else {
            self.samples[y as usize * self.width + x as usize]
        }
    }
    fn sample(&self, x: f64, y: f64) -> [f64; 4] {
        let ix = x.floor() as i64;
        let iy = y.floor() as i64;
        let dx = x - ix as f64;
        let dy = y - iy as f64;
        let p = [
            self.pixel(ix, iy),
            self.pixel(ix + 1, iy),
            self.pixel(ix, iy + 1),
            self.pixel(ix + 1, iy + 1),
        ];
        let weights = [
            (1.0 - dx) * (1.0 - dy),
            dx * (1.0 - dy),
            (1.0 - dx) * dy,
            dx * dy,
        ];
        let mut out = [0.0; 4];
        for band in 0..4 {
            for i in 0..4 {
                out[band] += p[i][band] * weights[i];
            }
        }
        out
    }
}
fn mask(value: u8, color: [u8; 3]) -> [f64; 4] {
    let a = f64::from(value) / 255.0;
    [
        f64::from(color[0]) / 255.0 * a,
        f64::from(color[1]) / 255.0 * a,
        f64::from(color[2]) / 255.0 * a,
        a,
    ]
}
fn decode(
    bitmap: RasterGlyphImage<'_>,
    color: [u8; 3],
    limits: TextRasterLimits,
    cancel: &AtomicBool,
) -> Result<Bitmap> {
    let width = usize::from(bitmap.width);
    let height = usize::from(bitmap.height);
    let count = width
        .checked_mul(height)
        .filter(|n| *n > 0 && *n <= limits.max_cells_per_glyph && *n <= limits.max_pixels)
        .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
    if bitmap.data.is_empty()
        || bitmap.data.len() > limits.max_font_bytes
        || count
            .checked_mul(64)
            .is_none_or(|n| n > limits.max_scratch_bytes)
    {
        return Err(Failure("TEXT_RASTER_LIMIT"));
    }
    let mut samples = Vec::new();
    samples
        .try_reserve_exact(count)
        .map_err(|_| Failure("ALLOCATION_FAILED"))?;
    match bitmap.format {
        RasterImageFormat::PNG => {
            if !bitmap.data.starts_with(b"\x89PNG\r\n\x1a\n") {
                return Err(Failure("WATERMARK_GLYPH_INVALID"));
            }
            let mut reader = ImageReader::with_format(Cursor::new(bitmap.data), ImageFormat::Png);
            let mut bound = Limits::default();
            bound.max_image_width = Some(bitmap.width.into());
            bound.max_image_height = Some(bitmap.height.into());
            bound.max_alloc = Some((count as u64 * 8).min(limits.max_scratch_bytes as u64));
            reader.limits(bound);
            let decoder = reader
                .into_decoder()
                .map_err(|_| Failure("WATERMARK_GLYPH_INVALID"))?;
            if decoder.dimensions() != (bitmap.width.into(), bitmap.height.into())
                || decoder.total_bytes() > count as u64 * 8
            {
                return Err(Failure("WATERMARK_GLYPH_INVALID"));
            }
            // Font PNG loading does not apply embedded ICC or EXIF. Preserve
            // the original PNG strip16 stage before premultiplied painting.
            let decoded = DynamicImage::from_decoder(decoder)
                .map_err(|_| Failure("WATERMARK_GLYPH_INVALID"))?;
            let pixels = match decoded {
                DynamicImage::ImageLuma16(_)
                | DynamicImage::ImageLumaA16(_)
                | DynamicImage::ImageRgb16(_)
                | DynamicImage::ImageRgba16(_) => {
                    let wide = decoded.to_rgba16();
                    RgbaImage::from_fn(bitmap.width.into(), bitmap.height.into(), |x, y| {
                        image::Rgba(wide.get_pixel(x, y).0.map(|n| (n >> 8) as u8))
                    })
                }
                other => other.to_rgba8(),
            };
            for (i, pixel) in pixels.pixels().enumerate() {
                if i % 4096 == 0 && cancel.load(Ordering::Relaxed) {
                    return Err(Failure("CANCELLED"));
                }
                // Original font PNG samples are quantized to byte-premultiplied
                // color before the surface filter. Keep that rounding stage;
                // ideal floating premultiplication changes translucent glyphs.
                let premul = |value: u8| {
                    let product = u32::from(value) * u32::from(pixel[3]) + 128;
                    f64::from((product + (product >> 8)) >> 8) / 255.0
                };
                samples.push([
                    premul(pixel[0]),
                    premul(pixel[1]),
                    premul(pixel[2]),
                    f64::from(pixel[3]) / 255.0,
                ]);
            }
        }
        RasterImageFormat::BitmapPremulBgra32 => {
            if bitmap.data.len() != count.checked_mul(4).ok_or(Failure("TEXT_RASTER_LIMIT"))? {
                return Err(Failure("WATERMARK_GLYPH_INVALID"));
            }
            for (i, pixel) in bitmap.data.chunks_exact(4).enumerate() {
                if i % 4096 == 0 && cancel.load(Ordering::Relaxed) {
                    return Err(Failure("CANCELLED"));
                }
                // Already premultiplied: do not multiply the color by alpha twice.
                if pixel[..3].iter().any(|c| *c > pixel[3]) {
                    return Err(Failure("WATERMARK_GLYPH_INVALID"));
                }
                samples.push([
                    f64::from(pixel[2]) / 255.0,
                    f64::from(pixel[1]) / 255.0,
                    f64::from(pixel[0]) / 255.0,
                    f64::from(pixel[3]) / 255.0,
                ]);
            }
        }
        format => {
            let (depth, packed) = match format {
                RasterImageFormat::BitmapMono => (1usize, false),
                RasterImageFormat::BitmapMonoPacked => (1, true),
                RasterImageFormat::BitmapGray2 => (2, false),
                RasterImageFormat::BitmapGray2Packed => (2, true),
                RasterImageFormat::BitmapGray4 => (4, false),
                RasterImageFormat::BitmapGray4Packed => (4, true),
                RasterImageFormat::BitmapGray8 => (8, false),
                _ => return Err(Failure("WATERMARK_GLYPH_INVALID")),
            };
            let row_bits = width
                .checked_mul(depth)
                .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
            let stride = if packed {
                row_bits
            } else {
                row_bits
                    .checked_add(7)
                    .ok_or(Failure("TEXT_RASTER_LIMIT"))?
                    / 8
                    * 8
            };
            let bits = stride
                .checked_mul(height)
                .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
            if bitmap.data.len() != bits.checked_add(7).ok_or(Failure("TEXT_RASTER_LIMIT"))? / 8 {
                return Err(Failure("WATERMARK_GLYPH_INVALID"));
            }
            let maximum = (1u16 << depth) - 1;
            for y in 0..height {
                if cancel.load(Ordering::Relaxed) {
                    return Err(Failure("CANCELLED"));
                }
                for x in 0..width {
                    let bit = y * stride + x * depth;
                    let value =
                        (u16::from(bitmap.data[bit / 8]) >> (8 - depth - bit % 8)) & maximum;
                    let alpha = ((value * 255 + maximum / 2) / maximum) as u8;
                    samples.push(mask(alpha, color));
                }
            }
        }
    }
    if samples.len() != count {
        return Err(Failure("WATERMARK_GLYPH_INVALID"));
    }
    Ok(Bitmap {
        width,
        height,
        samples,
    })
}
