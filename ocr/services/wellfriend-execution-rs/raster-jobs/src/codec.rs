//! Native raster decoding, orientation, color conversion and bounded encoders.
use crate::{Failure, MAX_OUTPUT, Result};
use image::{
    DynamicImage, ExtendedColorType, ImageDecoder, ImageEncoder, ImageFormat, ImageReader, Limits,
    RgbaImage,
};
use std::io::{Cursor, Seek, SeekFrom, Write};

pub struct Decoded {
    pub pixels: RgbaImage,
    pub wide_pixels: Option<crate::raster_samples::WidePixels>,
    pub format: &'static str,
    pub width: u32,
    pub height: u32,
    pub has_alpha: bool,
    pub orientation: u8,
}
pub fn decoder_identity(format: &str) -> &'static str {
    match format {
        "avif" => "wellfriend-bmff-v1+avif-parse-2.1.0+rav1d-1.1.0-rust",
        "jpeg" => "image-0.25.10+wellfriend-cmyk-v1+zune-jpeg-0.5.15-rust",
        "tiff" => "image-0.25.10+wellfriend-planar-v1+tiff-0.11.3-rust",
        _ => "image-0.25.10-rust",
    }
}
pub fn encoder_identity(format: &str) -> &'static str {
    match format {
        "jpeg" => "jpeg-encoder-0.6.1-rust",
        "png" => "image-0.25.10-png-rust",
        "tiff" => "tiff-0.11.3-rust",
        "webp" => "oxideav-webp-0.3.1+oxideav-vp8-0.2.7-rust",
        "avif" => "image-0.25.10+ravif-0.13.0+rav1e-0.8.1-rust",
        _ => "invalid",
    }
}
pub fn candidate_encoder_identity(format: &str, compress: bool, quality: u8) -> &'static str {
    if format == "png" && compress && quality < 90 {
        "color_quant-1.1.0+png-0.18.1-rust"
    } else {
        encoder_identity(format)
    }
}
pub fn dimensions(width: u32, height: u32) -> Result<()> {
    if width == 0 || height == 0 {
        return Err(Failure("INVALID_IMAGE_DIMENSIONS"));
    }
    if width > 20000 || height > 20000 || u64::from(width) * u64::from(height) > 100_000_000 {
        return Err(Failure("IMAGE_TOO_LARGE"));
    }
    Ok(())
}
pub fn name(format: ImageFormat) -> Result<&'static str> {
    match format {
        ImageFormat::Jpeg => Ok("jpeg"),
        ImageFormat::Png => Ok("png"),
        ImageFormat::WebP => Ok("webp"),
        ImageFormat::Tiff => Ok("tiff"),
        ImageFormat::Avif => Ok("avif"),
        _ => Err(Failure("UNSUPPORTED_IMAGE_TYPE")),
    }
}
fn single_frame(bytes: &[u8], format: ImageFormat) -> Result<()> {
    match format {
        ImageFormat::Png => {
            let mut cursor = 8usize;
            let mut chunks = 0;
            while cursor < bytes.len() {
                chunks += 1;
                if chunks > 1_000_000 || bytes.len() - cursor < 12 {
                    return Err(Failure("INVALID_IMAGE"));
                }
                let size =
                    u32::from_be_bytes(bytes[cursor..cursor + 4].try_into().unwrap()) as usize;
                let end = cursor
                    .checked_add(12)
                    .and_then(|n| n.checked_add(size))
                    .filter(|n| *n <= bytes.len())
                    .ok_or(Failure("INVALID_IMAGE"))?;
                let kind = &bytes[cursor + 4..cursor + 8];
                if kind == b"acTL" {
                    if size != 8 {
                        return Err(Failure("INVALID_IMAGE"));
                    }
                    let frames =
                        u32::from_be_bytes(bytes[cursor + 8..cursor + 12].try_into().unwrap());
                    if frames > 1 {
                        return Err(Failure("ANIMATED_IMAGE_UNSUPPORTED"));
                    }
                    if frames == 0 {
                        return Err(Failure("INVALID_IMAGE"));
                    }
                }
                cursor = end;
                if kind == b"IEND" {
                    break;
                }
            }
        }
        ImageFormat::WebP => {
            if bytes.len() < 12 {
                return Err(Failure("INVALID_IMAGE"));
            }
            let declared = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
            let limit = declared
                .checked_add(8)
                .filter(|n| *n <= bytes.len())
                .ok_or(Failure("INVALID_IMAGE"))?;
            let mut cursor = 12usize;
            let mut frames = 0;
            let mut chunks = 0;
            while cursor < limit {
                chunks += 1;
                if chunks > 1_000_000 || limit - cursor < 8 {
                    return Err(Failure("INVALID_IMAGE"));
                }
                let size =
                    u32::from_le_bytes(bytes[cursor + 4..cursor + 8].try_into().unwrap()) as usize;
                if &bytes[cursor..cursor + 4] == b"ANMF" {
                    frames += 1;
                    if frames > 1 {
                        return Err(Failure("ANIMATED_IMAGE_UNSUPPORTED"));
                    }
                }
                cursor = cursor
                    .checked_add(8)
                    .and_then(|n| n.checked_add(size))
                    .and_then(|n| n.checked_add(size & 1))
                    .filter(|n| *n <= limit)
                    .ok_or(Failure("INVALID_IMAGE"))?;
            }
        }
        ImageFormat::Tiff => {
            let mut decoder = tiff::decoder::Decoder::new(Cursor::new(bytes))
                .map_err(|_| Failure("INVALID_IMAGE"))?;
            let (width, height) = decoder.dimensions().map_err(|_| Failure("INVALID_IMAGE"))?;
            dimensions(width, height)?;
            if decoder.more_images() {
                return Err(Failure("ANIMATED_IMAGE_UNSUPPORTED"));
            }
        }
        _ => {}
    }
    Ok(())
}
pub fn decode(bytes: &[u8], auto_rotate: bool) -> Result<Decoded> {
    decode_bounded(bytes, auto_rotate, 100_000_000, 512 << 20, 16 << 20)
}
pub fn decode_bounded(
    bytes: &[u8],
    auto_rotate: bool,
    max_pixels: u64,
    max_decoded: u64,
    max_metadata: u64,
) -> Result<Decoded> {
    let format = image::guess_format(bytes).map_err(|_| Failure("INVALID_IMAGE"))?;
    if format == ImageFormat::Avif {
        return crate::avif::decode_bounded(bytes, max_pixels, max_decoded, max_metadata);
    }
    let format_name = name(format)?;
    single_frame(bytes, format)?;
    let inks = match format {
        ImageFormat::Jpeg => {
            crate::raster_cmyk::jpeg(bytes, auto_rotate, max_pixels, max_decoded, max_metadata)?
        }
        ImageFormat::Tiff => {
            crate::raster_cmyk::tiff(bytes, auto_rotate, max_pixels, max_decoded, max_metadata)?
        }
        _ => None,
    };
    if let Some(decoded) = inks {
        return Ok(decoded);
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(20000);
    limits.max_image_height = Some(20000);
    limits.max_alloc = Some(max_decoded);
    reader.limits(limits);
    let mut decoder = reader
        .into_decoder()
        .map_err(|_| Failure("INVALID_IMAGE"))?;
    let (width, height) = decoder.dimensions();
    dimensions(width, height)?;
    if u64::from(width) * u64::from(height) > max_pixels
        || u64::from(width) * u64::from(height) * 4 > max_decoded
        || decoder.total_bytes() > max_decoded
    {
        return Err(Failure("IMAGE_TOO_LARGE"));
    }
    let has_alpha = decoder.color_type().has_alpha();
    let orientation = decoder
        .orientation()
        .map_err(|_| Failure("INVALID_IMAGE"))?;
    let icc = decoder
        .icc_profile()
        .map_err(|_| Failure("INVALID_IMAGE"))?;
    if icc.as_ref().is_some_and(|v| v.len() as u64 > max_metadata) {
        return Err(Failure("IMAGE_TOO_LARGE"));
    }
    let mut decoded = DynamicImage::from_decoder(decoder).map_err(|_| Failure("INVALID_IMAGE"))?;
    if auto_rotate {
        decoded.apply_orientation(orientation);
    }
    let grey8 = matches!(
        &decoded,
        DynamicImage::ImageLuma8(_) | DynamicImage::ImageLumaA8(_)
    );
    let grey16 = matches!(
        &decoded,
        DynamicImage::ImageLuma16(_) | DynamicImage::ImageLumaA16(_)
    );
    let is_wide = matches!(
        &decoded,
        DynamicImage::ImageLuma16(_)
            | DynamicImage::ImageLumaA16(_)
            | DynamicImage::ImageRgb16(_)
            | DynamicImage::ImageRgba16(_)
    );
    let (pixels, wide_pixels) = if is_wide {
        if u64::from(width) * u64::from(height) * 12 > max_decoded {
            return Err(Failure("IMAGE_TOO_LARGE"));
        }
        let mut wide = decoded.into_rgba16();
        crate::raster_samples::profile16(&mut wide, icc.as_deref(), grey16)?;
        (crate::raster_samples::narrow(&wide), Some(wide))
    } else {
        let mut pixels = decoded.into_rgba8();
        crate::raster_samples::profile8(&mut pixels, icc.as_deref(), grey8)?;
        (pixels, None)
    };
    let (normalized_width, normalized_height) = if (5..=8).contains(&orientation.to_exif()) {
        (height, width)
    } else {
        (width, height)
    };
    Ok(Decoded {
        pixels,
        wide_pixels,
        format: format_name,
        width: normalized_width,
        height: normalized_height,
        has_alpha,
        orientation: orientation.to_exif(),
    })
}

// TIFF needs seeking; enforce the limit at every write and seek, rather than
// allowing a final-size check after allocating an unbounded encoder buffer.
pub struct BoundedBuffer {
    inner: Cursor<Vec<u8>>,
}
impl BoundedBuffer {
    pub fn new() -> Self {
        Self {
            inner: Cursor::new(Vec::new()),
        }
    }
    pub fn bytes(self) -> Vec<u8> {
        self.inner.into_inner()
    }
}
impl Write for BoundedBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self
            .inner
            .position()
            .checked_add(bytes.len() as u64)
            .is_none_or(|end| end > MAX_OUTPUT)
        {
            return Err(std::io::Error::other("raster output limit"));
        }
        self.inner.write(bytes)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl Seek for BoundedBuffer {
    fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
        let target = match position {
            SeekFrom::Start(n) => i128::from(n),
            SeekFrom::Current(n) => i128::from(self.inner.position()) + i128::from(n),
            SeekFrom::End(n) => self.inner.get_ref().len() as i128 + i128::from(n),
        };
        if target < 0 || target > i128::from(MAX_OUTPUT) {
            return Err(std::io::Error::other("raster output limit"));
        }
        self.inner.seek(SeekFrom::Start(target as u64))
    }
}
fn rgb(pixels: &RgbaImage, background: [u8; 3], flatten: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(pixels.width() as usize * pixels.height() as usize * 3);
    for p in pixels.pixels() {
        for (channel, &background) in background.iter().enumerate() {
            let value = if flatten {
                (u32::from(p[channel]) * u32::from(p[3])
                    + u32::from(background) * (255 - u32::from(p[3])))
                    / 255
            } else {
                u32::from(p[channel])
            };
            out.push(value as u8);
        }
    }
    out
}
// The original unsigned-byte flatten stage truncates the blended channel and
// executes before resize/premultiplication, even when encoding is appended last.
pub fn flatten(pixels: &mut RgbaImage, background: [u8; 3]) {
    for pixel in pixels.pixels_mut() {
        let alpha = u32::from(pixel[3]);
        for (channel, &background) in background.iter().enumerate() {
            pixel[channel] = ((u32::from(pixel[channel]) * alpha
                + u32::from(background) * (255 - alpha))
                / 255) as u8;
        }
        pixel[3] = 255;
    }
}
pub fn encode(
    pixels: &RgbaImage,
    format: &str,
    quality: u8,
    background: [u8; 3],
    compress: bool,
    has_alpha: bool,
) -> Result<Vec<u8>> {
    dimensions(pixels.width(), pixels.height())?;
    let mut output = BoundedBuffer::new();
    match format {
        "jpeg" => {
            let bytes = rgb(pixels, background, !compress);
            let mut encoder = jpeg_encoder::Encoder::new(&mut output, quality);
            encoder.set_progressive(!compress);
            encoder.set_sampling_factor(jpeg_encoder::SamplingFactor::F_2_2);
            encoder.set_optimized_huffman_tables(true);
            encoder
                .encode(
                    &bytes,
                    pixels.width() as u16,
                    pixels.height() as u16,
                    jpeg_encoder::ColorType::Rgb,
                )
                .map_err(|_| Failure("PROCESSING_FAILED"))?;
        }
        "png" => {
            // The original PNG compression option selects a palette below90;
            // its numeric quality is not forwarded as PNG quantizer quality.
            // Full original quantizer/effort/fidelity still needs closure.
            if compress && quality < 90 {
                crate::palette::encode(pixels, has_alpha, &mut output)?;
            } else {
                let encoder = image::codecs::png::PngEncoder::new_with_quality(
                    &mut output,
                    image::codecs::png::CompressionType::Level(9),
                    if compress {
                        image::codecs::png::FilterType::NoFilter
                    } else {
                        image::codecs::png::FilterType::Adaptive
                    },
                );
                if has_alpha {
                    encoder.write_image(
                        pixels.as_raw(),
                        pixels.width(),
                        pixels.height(),
                        ExtendedColorType::Rgba8,
                    )
                } else {
                    encoder.write_image(
                        &rgb(pixels, background, false),
                        pixels.width(),
                        pixels.height(),
                        ExtendedColorType::Rgb8,
                    )
                }
                .map_err(|_| Failure("PROCESSING_FAILED"))?;
            }
        }
        "tiff" => {
            let mut encoder = tiff::encoder::TiffEncoder::new(&mut output)
                .map_err(|_| Failure("PROCESSING_FAILED"))?
                .with_compression(tiff::encoder::Compression::Lzw);
            if has_alpha {
                encoder.write_image::<tiff::encoder::colortype::RGBA8>(
                    pixels.width(),
                    pixels.height(),
                    pixels.as_raw(),
                )
            } else {
                encoder.write_image::<tiff::encoder::colortype::RGB8>(
                    pixels.width(),
                    pixels.height(),
                    &rgb(pixels, background, false),
                )
            }
            .map_err(|_| Failure("PROCESSING_FAILED"))?;
        }
        "webp" => {
            let options = oxideav_webp::EncodeOptions::new()
                .with_quality(f32::from(quality))
                .with_metadata(false, false, false);
            // This is actual lossy VP8 with a lossless ALPH plane, not a
            // lossless substitute. Full original method/effort behavior remains
            // an explicit source-fidelity requirement before qualification.
            let bytes = oxideav_webp::encode_rgba8(
                pixels.width(),
                pixels.height(),
                pixels.as_raw(),
                &options,
            )
            .map_err(|_| Failure("PROCESSING_FAILED"))?;
            output
                .write_all(&bytes)
                .map_err(|_| Failure("IMAGE_TOO_LARGE"))?;
        }
        "avif" => {
            // The codec runs Rust rav1e without assembly/C engines. Its speed
            // scale is distinct from libaom's original effort scale; exact
            // output/profile fidelity remains unfinished and unqualified.
            let encoder =
                image::codecs::avif::AvifEncoder::new_with_speed_quality(&mut output, 6, quality)
                    .with_num_threads(Some(1));
            encoder
                .write_image(
                    pixels.as_raw(),
                    pixels.width(),
                    pixels.height(),
                    ExtendedColorType::Rgba8,
                )
                .map_err(|_| Failure("PROCESSING_FAILED"))?;
        }
        _ => return Err(Failure("UNSUPPORTED_OUTPUT_FORMAT")),
    }
    let bytes = output.bytes();
    if bytes.is_empty() {
        return Err(Failure("INVALID_NATIVE_OUTPUT"));
    }
    Ok(bytes)
}
