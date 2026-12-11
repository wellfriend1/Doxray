//! Image decoding for intake (architecture §5.2): type from magic bytes,
//! dimensions from headers before decoding, and every frame converted to
//! 8-bit sRGB with transparency flattened on white.

use std::io::Cursor;

use image::{DynamicImage, ImageDecoder, ImageReader, RgbImage, RgbaImage};
use ocr_core::{OcrError, OcrErrorCode, OcrResult};

/// Decoded pixels per image (architecture §5.2: 60 megapixels).
pub const MAX_PIXELS: u64 = 60_000_000;
/// Frames one multi-page TIFF may have (each is a page; the job's 2,000-page
/// cap is enforced by intake). More is `file_too_large`, like a PDF over the
/// cap, never a silently shortened file.
const MAX_TIFF_FRAMES: usize = 2_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ImageFormat {
    Jpeg,
    Png,
    WebP,
    Tiff,
    Bmp,
    Gif,
    Avif,
}

impl ImageFormat {
    pub fn media_type(self) -> &'static str {
        match self {
            ImageFormat::Jpeg => "image/jpeg",
            ImageFormat::Png => "image/png",
            ImageFormat::WebP => "image/webp",
            ImageFormat::Tiff => "image/tiff",
            ImageFormat::Bmp => "image/bmp",
            ImageFormat::Gif => "image/gif",
            ImageFormat::Avif => "image/avif",
        }
    }
}

/// The image format from magic bytes, never from a file name.
pub fn sniff_image(bytes: &[u8]) -> Option<ImageFormat> {
    let b = bytes;
    if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(ImageFormat::Jpeg)
    } else if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(ImageFormat::Png)
    } else if b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Some(ImageFormat::WebP)
    } else if b.starts_with(b"II*\0") || b.starts_with(b"MM\0*") {
        Some(ImageFormat::Tiff)
    } else if b.starts_with(b"BM") && b.len() >= 26 {
        Some(ImageFormat::Bmp)
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        Some(ImageFormat::Gif)
    } else if b.len() >= 12 && &b[4..8] == b"ftyp" && (&b[8..12] == b"avif" || &b[8..12] == b"avis")
    {
        Some(ImageFormat::Avif)
    } else {
        None
    }
}

/// Header facts about an image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageInfo {
    pub format: ImageFormat,
    pub width: u32,
    pub height: u32,
    /// Pages in a TIFF; 1 otherwise (animations count as their first frame).
    pub frames: u32,
}

fn corrupt(detail: impl Into<String>) -> OcrError {
    OcrError::new(OcrErrorCode::FileCorrupt, detail)
}

fn too_large(w: u32, h: u32) -> OcrError {
    OcrError::new(
        OcrErrorCode::ImageTooLarge,
        format!("{w}x{h} exceeds {MAX_PIXELS} pixels"),
    )
}

fn image_format(f: ImageFormat) -> image::ImageFormat {
    match f {
        ImageFormat::Jpeg => image::ImageFormat::Jpeg,
        ImageFormat::Png => image::ImageFormat::Png,
        ImageFormat::WebP => image::ImageFormat::WebP,
        ImageFormat::Tiff => image::ImageFormat::Tiff,
        ImageFormat::Bmp => image::ImageFormat::Bmp,
        ImageFormat::Gif => image::ImageFormat::Gif,
        ImageFormat::Avif => image::ImageFormat::Avif,
    }
}

/// Dimensions read straight from the header bytes, so the pixel cap holds
/// even when the rest of the file is damaged or deliberately truncated.
fn header_dimensions(b: &[u8], format: ImageFormat) -> Option<(u32, u32)> {
    let be32 = |at: usize| {
        b.get(at..at + 4)
            .map(|v| u32::from_be_bytes([v[0], v[1], v[2], v[3]]))
    };
    let le16 = |at: usize| {
        b.get(at..at + 2)
            .map(|v| u16::from_le_bytes([v[0], v[1]]) as u32)
    };
    let le24 = |at: usize| {
        b.get(at..at + 3)
            .map(|v| v[0] as u32 | (v[1] as u32) << 8 | (v[2] as u32) << 16)
    };
    match format {
        ImageFormat::Png => (b.get(12..16) == Some(b"IHDR"))
            .then(|| Some((be32(16)?, be32(20)?)))
            .flatten(),
        ImageFormat::Gif => Some((le16(6)?, le16(8)?)),
        ImageFormat::Bmp => {
            let w = i32::from_le_bytes(b.get(18..22)?.try_into().ok()?);
            let h = i32::from_le_bytes(b.get(22..26)?.try_into().ok()?);
            Some((w.unsigned_abs(), h.unsigned_abs()))
        }
        ImageFormat::Jpeg => {
            let mut i = 2usize;
            while i + 9 < b.len() {
                if b[i] != 0xFF {
                    return None;
                }
                let marker = b[i + 1];
                if marker == 0xFF {
                    i += 1;
                    continue;
                }
                let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
                let is_sof =
                    (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
                if is_sof {
                    let h = u16::from_be_bytes([b[i + 5], b[i + 6]]) as u32;
                    let w = u16::from_be_bytes([b[i + 7], b[i + 8]]) as u32;
                    return Some((w, h));
                }
                i += 2 + len;
            }
            None
        }
        ImageFormat::WebP => match b.get(12..16)? {
            b"VP8X" => Some((le24(24)? + 1, le24(27)? + 1)),
            b"VP8L" => {
                let v = b.get(21..25)?;
                let bits = u32::from_le_bytes([v[0], v[1], v[2], v[3]]);
                Some(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1))
            }
            b"VP8 " => Some((le16(26)? & 0x3FFF, le16(28)? & 0x3FFF)),
            _ => None,
        },
        ImageFormat::Tiff | ImageFormat::Avif => None,
    }
}

/// Reads the AVIF primary item's `ispe` (image spatial extents) box.
fn avif_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let pos = bytes.windows(4).position(|w| w == b"ispe")?;
    let at = pos + 8; // type, then version and flags
    let w = u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?);
    let h = u32::from_be_bytes(bytes.get(at + 4..at + 8)?.try_into().ok()?);
    Some((w, h))
}

fn tiff_frames(bytes: &[u8], max_pixels: u64) -> OcrResult<Vec<(u32, u32)>> {
    let mut dec = tiff::decoder::Decoder::new(Cursor::new(bytes))
        .map_err(|e| corrupt(format!("tiff: {e}")))?;
    let mut dims = Vec::new();
    loop {
        let (w, h) = dec
            .dimensions()
            .map_err(|e| corrupt(format!("tiff: {e}")))?;
        if w as u64 * h as u64 > max_pixels {
            return Err(too_large(w, h));
        }
        dims.push((w, h));
        if !dec.more_images() {
            break;
        }
        if dims.len() >= MAX_TIFF_FRAMES {
            return Err(OcrError::new(
                OcrErrorCode::FileTooLarge,
                format!("more than {MAX_TIFF_FRAMES} frames"),
            ));
        }
        dec.next_image()
            .map_err(|e| corrupt(format!("tiff: {e}")))?;
    }
    Ok(dims)
}

/// Header-only inspection: format, size and frame count, enforcing the
/// pixel cap without decoding any pixels.
pub fn image_info_with_cap(bytes: &[u8], max_pixels: u64) -> OcrResult<ImageInfo> {
    let format = sniff_image(bytes)
        .ok_or_else(|| OcrError::new(OcrErrorCode::UnsupportedFileType, "not a supported image"))?;
    let (width, height, frames) = match format {
        ImageFormat::Avif => {
            let (w, h) = avif_dimensions(bytes).ok_or_else(|| corrupt("avif without ispe"))?;
            (w, h, 1)
        }
        ImageFormat::Tiff => {
            let dims = tiff_frames(bytes, max_pixels)?;
            (dims[0].0, dims[0].1, dims.len() as u32)
        }
        _ => match header_dimensions(bytes, format) {
            Some((w, h)) => (w, h, 1),
            None => {
                let reader = ImageReader::with_format(Cursor::new(bytes), image_format(format));
                let (w, h) = reader
                    .into_dimensions()
                    .map_err(|e| corrupt(format!("{format:?}: {e}")))?;
                (w, h, 1)
            }
        },
    };
    if width == 0 || height == 0 {
        return Err(corrupt("zero-sized image"));
    }
    if width as u64 * height as u64 > max_pixels {
        return Err(too_large(width, height));
    }
    Ok(ImageInfo {
        format,
        width,
        height,
        frames,
    })
}

/// [`image_info_with_cap`] at [`MAX_PIXELS`].
pub fn image_info(bytes: &[u8]) -> OcrResult<ImageInfo> {
    image_info_with_cap(bytes, MAX_PIXELS)
}

/// Flattens RGBA onto white.
pub fn flatten_on_white(rgba: &RgbaImage) -> RgbImage {
    let (w, h) = rgba.dimensions();
    let mut out = Vec::with_capacity(w as usize * h as usize * 3);
    for p in rgba.pixels() {
        let a = p[3] as u32;
        for c in 0..3 {
            out.push(((p[c] as u32 * a + 255 * (255 - a) + 127) / 255) as u8);
        }
    }
    RgbImage::from_raw(w, h, out).unwrap_or_default()
}

fn is_animated(bytes: &[u8], format: ImageFormat) -> bool {
    match format {
        ImageFormat::Png => bytes.windows(4).any(|w| w == b"acTL"),
        ImageFormat::WebP => bytes.windows(4).any(|w| w == b"ANMF"),
        _ => false,
    }
}

fn decode_with_image(bytes: &[u8], format: ImageFormat) -> OcrResult<RgbImage> {
    let reader = ImageReader::with_format(Cursor::new(bytes), image_format(format));
    let mut decoder = reader
        .into_decoder()
        .map_err(|e| corrupt(format!("{format:?}: {e}")))?;
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img =
        DynamicImage::from_decoder(decoder).map_err(|e| corrupt(format!("{format:?}: {e}")))?;
    img.apply_orientation(orientation);
    Ok(flatten_on_white(&img.into_rgba8()))
}

fn tiff_frame_to_rgb(dec: &mut tiff::decoder::Decoder<Cursor<&[u8]>>) -> OcrResult<RgbImage> {
    use tiff::ColorType;
    use tiff::decoder::DecodingResult;
    let (w, h) = dec
        .dimensions()
        .map_err(|e| corrupt(format!("tiff: {e}")))?;
    let color = dec.colortype().map_err(|e| corrupt(format!("tiff: {e}")))?;
    let white_is_zero = matches!(
        dec.get_tag_u32(tiff::tags::Tag::PhotometricInterpretation),
        Ok(0)
    );
    let data = dec
        .read_image()
        .map_err(|e| corrupt(format!("tiff: {e}")))?;
    let n = w as usize * h as usize;
    // Samples as 8-bit, row-major, `channels` per pixel.
    let (samples, channels): (Vec<u8>, usize) = match (data, color) {
        (DecodingResult::U8(v), ColorType::Gray(1)) => {
            let row_bytes = (w as usize).div_ceil(8);
            let mut out = Vec::with_capacity(n);
            for y in 0..h as usize {
                for x in 0..w as usize {
                    let bit = v
                        .get(y * row_bytes + x / 8)
                        .map(|b| (b >> (7 - x % 8)) & 1)
                        .unwrap_or(0);
                    out.push(if bit == 1 { 255 } else { 0 });
                }
            }
            (out, 1)
        }
        (DecodingResult::U8(v), ColorType::Gray(8)) => (v, 1),
        (DecodingResult::U16(v), ColorType::Gray(16)) => {
            (v.iter().map(|&s| (s >> 8) as u8).collect(), 1)
        }
        (DecodingResult::U8(v), ColorType::GrayA(8)) => (v, 2),
        (DecodingResult::U8(v), ColorType::RGB(8)) => (v, 3),
        (DecodingResult::U16(v), ColorType::RGB(16)) => {
            (v.iter().map(|&s| (s >> 8) as u8).collect(), 3)
        }
        (DecodingResult::U8(v), ColorType::RGBA(8)) => (v, 4),
        (DecodingResult::U16(v), ColorType::RGBA(16)) => {
            (v.iter().map(|&s| (s >> 8) as u8).collect(), 4)
        }
        (DecodingResult::U8(v), ColorType::CMYK(8)) => (v, 5),
        (_, other) => {
            return Err(OcrError::new(
                OcrErrorCode::UnsupportedFileType,
                format!("tiff colour type {other:?}"),
            ));
        }
    };
    let need = n * if channels == 5 { 4 } else { channels };
    if samples.len() < need {
        return Err(corrupt("tiff frame is short"));
    }
    let mut out = Vec::with_capacity(n * 3);
    for i in 0..n {
        match channels {
            1 | 2 => {
                let mut g = samples[i * channels];
                if white_is_zero {
                    g = 255 - g;
                }
                if channels == 2 {
                    let a = samples[i * 2 + 1] as u32;
                    g = ((g as u32 * a + 255 * (255 - a)) / 255) as u8;
                }
                out.extend([g, g, g]);
            }
            3 => out.extend_from_slice(&samples[i * 3..i * 3 + 3]),
            4 => {
                let p = &samples[i * 4..i * 4 + 4];
                let a = p[3] as u32;
                out.extend(
                    p[..3]
                        .iter()
                        .map(|&c| ((c as u32 * a + 255 * (255 - a)) / 255) as u8),
                );
            }
            _ => {
                // Naive CMYK to RGB (no profile: good enough to read text).
                let p = &samples[i * 4..i * 4 + 4];
                let k = 255 - p[3] as u32;
                out.extend(p[..3].iter().map(|&c| ((255 - c as u32) * k / 255) as u8));
            }
        }
    }
    RgbImage::from_raw(w, h, out).ok_or_else(|| corrupt("tiff frame size"))
}

/// Decodes `frames` TIFF frames, handing each over (or why it could not be
/// decoded) before the next is read.
fn decode_tiff_frames(
    bytes: &[u8],
    frames: u32,
    each: &mut dyn FnMut(OcrResult<RgbImage>) -> OcrResult<()>,
) -> OcrResult<()> {
    let mut dec = tiff::decoder::Decoder::new(Cursor::new(bytes))
        .map_err(|e| corrupt(format!("tiff: {e}")))?;
    for k in 0..frames {
        if k > 0 {
            dec.next_image()
                .map_err(|e| corrupt(format!("tiff: {e}")))?;
        }
        each(tiff_frame_to_rgb(&mut dec))?;
    }
    Ok(())
}

/// Every page of an image as 8-bit sRGB: each TIFF frame, otherwise the
/// first (or only) frame. The pixel cap is checked from headers first.
/// All frames are held at once; intake uses [`decode_frames_each_with_cap`].
pub fn decode_frames_with_cap(bytes: &[u8], max_pixels: u64) -> OcrResult<Vec<RgbImage>> {
    let mut frames = Vec::new();
    decode_frames_each_with_cap(bytes, max_pixels, |f| {
        frames.push(f?);
        Ok(())
    })?;
    Ok(frames)
}

/// [`decode_frames_with_cap`] one frame at a time: `each` gets every frame,
/// or the reason that frame could not be decoded, before the next is
/// decoded, so a multi-page TIFF never holds more than one decoded frame and
/// a bad frame costs only its page. `Err` is a file that could not be read
/// at all, or an error `each` returned (which stops decoding).
pub fn decode_frames_each_with_cap(
    bytes: &[u8],
    max_pixels: u64,
    mut each: impl FnMut(OcrResult<RgbImage>) -> OcrResult<()>,
) -> OcrResult<()> {
    let info = image_info_with_cap(bytes, max_pixels)?;
    decode_inventory(bytes, max_pixels, info, &mut each)
}

/// Read one 1-based physical frame after validating the entire header inventory.
/// For multipage TIFFs, preceding directories are read without decoding pixels.
pub fn decode_frame_with_cap(bytes: &[u8], page: u32, max_pixels: u64) -> OcrResult<RgbImage> {
    let info = image_info_with_cap(bytes, max_pixels)?;
    if !(1..=info.frames).contains(&page) {
        return Err(corrupt("requested frame is outside the image inventory"));
    }
    if info.format == ImageFormat::Tiff && info.frames > 1 {
        let mut decoder = tiff::decoder::Decoder::new(Cursor::new(bytes))
            .map_err(|error| corrupt(format!("tiff: {error}")))?;
        for _ in 1..page {
            decoder
                .next_image()
                .map_err(|error| corrupt(format!("tiff: {error}")))?;
        }
        return tiff_frame_to_rgb(&mut decoder);
    }
    let mut frame = None;
    decode_inventory(bytes, max_pixels, info, &mut |decoded| {
        frame = Some(decoded?);
        Ok(())
    })?;
    frame.ok_or_else(|| corrupt("requested frame was not decoded"))
}

fn decode_inventory(
    bytes: &[u8],
    max_pixels: u64,
    info: ImageInfo,
    each: &mut dyn FnMut(OcrResult<RgbImage>) -> OcrResult<()>,
) -> OcrResult<()> {
    let canonical = match info.format {
        ImageFormat::Jpeg | ImageFormat::Avif => true,
        ImageFormat::Png | ImageFormat::WebP => !is_animated(bytes, info.format),
        ImageFormat::Tiff => info.frames == 1,
        ImageFormat::Bmp | ImageFormat::Gif => false,
    };
    if canonical {
        match wellfriend_raster_jobs::decode_canonical_raster_with_pixel_cap(bytes, max_pixels) {
            Ok(decoded) => return each(Ok(flatten_on_white(&decoded.pixels))),
            Err(f) if f.0 == "IMAGE_TOO_LARGE" => return Err(too_large(info.width, info.height)),
            // AVIF has no other decoder; single-frame TIFFs the canonical
            // decoder refuses (bilevel fax) fall through to `tiff`.
            Err(f) if info.format == ImageFormat::Avif => {
                return Err(corrupt(format!("avif: {}", f.0)));
            }
            Err(_) => {}
        }
    }
    match info.format {
        ImageFormat::Tiff => decode_tiff_frames(bytes, info.frames, each),
        _ => each(Ok(decode_with_image(bytes, info.format)?)),
    }
}

/// [`decode_frames_with_cap`] at [`MAX_PIXELS`].
pub fn decode_frames(bytes: &[u8]) -> OcrResult<Vec<RgbImage>> {
    decode_frames_with_cap(bytes, MAX_PIXELS)
}

/// The first page of an image.
pub fn decode_first_frame(bytes: &[u8]) -> OcrResult<RgbImage> {
    decode_frames(bytes)?
        .into_iter()
        .next()
        .ok_or_else(|| corrupt("no frames"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageEncoder, Rgba};

    fn png_rgba(w: u32, h: u32, f: impl Fn(u32, u32) -> Rgba<u8>) -> Vec<u8> {
        let img = RgbaImage::from_fn(w, h, f);
        let mut out = Vec::new();
        image::codecs::png::PngEncoder::new(&mut out)
            .write_image(img.as_raw(), w, h, image::ExtendedColorType::Rgba8)
            .unwrap();
        out
    }

    #[test]
    fn sniffing_ignores_names_and_reads_magic() {
        assert_eq!(
            sniff_image(&png_rgba(1, 1, |_, _| Rgba([0, 0, 0, 255]))),
            Some(ImageFormat::Png)
        );
        assert_eq!(sniff_image(b"GIF89a......"), Some(ImageFormat::Gif));
        assert_eq!(sniff_image(b"II*\0\x08\0\0\0"), Some(ImageFormat::Tiff));
        assert_eq!(
            sniff_image(b"\0\0\0\x1cftypavif\0\0\0\0"),
            Some(ImageFormat::Avif)
        );
        assert_eq!(sniff_image(b"%PDF-1.7"), None);
        assert_eq!(sniff_image(b"MZ\x90\0"), None);
    }

    #[test]
    fn transparency_is_flattened_on_white() {
        let bytes = png_rgba(4, 2, |x, _| {
            if x < 2 {
                Rgba([0, 0, 0, 0])
            } else {
                Rgba([0, 0, 0, 128])
            }
        });
        let img = decode_first_frame(&bytes).unwrap();
        assert_eq!(img.get_pixel(0, 0).0, [255, 255, 255]);
        let half = img.get_pixel(3, 1).0[0];
        assert!((120..=135).contains(&half), "{half}");
    }

    #[test]
    fn pixel_cap_is_enforced_from_the_header() {
        // A PNG header claiming 10000 x 10000 with no pixel data at all.
        let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        bytes.extend(10_000u32.to_be_bytes());
        bytes.extend(10_000u32.to_be_bytes());
        bytes.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
        let err = decode_frames_with_cap(&bytes, 60_000_000).unwrap_err();
        assert_eq!(err.code, OcrErrorCode::ImageTooLarge);
        // A GIF and a JPEG header claiming more than the cap.
        let gif = [b"GIF89a".as_slice(), &[0x40, 0x1F, 0x40, 0x1F, 0, 0, 0]].concat();
        assert_eq!(
            image_info(&gif).unwrap_err().code,
            OcrErrorCode::ImageTooLarge
        );
        let jpeg = [
            0xFF, 0xD8, 0xFF, 0xC0, 0, 17, 8, 0x27, 0x10, 0x27, 0x10, 3, 1, 0x22, 0, 2, 0x11, 1, 3,
            0x11, 1,
        ];
        assert_eq!(
            image_info(&jpeg).unwrap_err().code,
            OcrErrorCode::ImageTooLarge
        );
        let small = png_rgba(30, 30, |_, _| Rgba([9, 9, 9, 255]));
        assert_eq!(image_info(&small).unwrap().width, 30);
        assert_eq!(
            decode_frames_with_cap(&small, 899).unwrap_err().code,
            OcrErrorCode::ImageTooLarge
        );
        assert!(decode_frames_with_cap(&small, 900).is_ok());
    }

    #[test]
    fn multi_page_tiff_gives_every_frame() {
        use tiff::encoder::{TiffEncoder, colortype};
        let mut buf = Cursor::new(Vec::new());
        {
            let mut enc = TiffEncoder::new(&mut buf).unwrap();
            for page in 0..3u8 {
                let data: Vec<u8> = (0..20 * 10)
                    .map(|i| if i % 20 < 10 { page * 50 } else { 255 })
                    .collect();
                enc.write_image::<colortype::Gray8>(20, 10, &data).unwrap();
            }
        }
        let bytes = buf.into_inner();
        let info = image_info(&bytes).unwrap();
        assert_eq!((info.width, info.height, info.frames), (20, 10, 3));
        let frames = decode_frames(&bytes).unwrap();
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[2].get_pixel(0, 0).0, [100, 100, 100]);
        assert_eq!(frames[2].get_pixel(15, 0).0, [255, 255, 255]);
    }

    #[test]
    fn exif_orientation_is_applied() {
        // A 4x2 JPEG with EXIF orientation 6 (rotate 90 clockwise) decodes 2x4.
        let img = RgbImage::from_fn(4, 2, |x, _| {
            if x == 0 {
                image::Rgb([0, 0, 0])
            } else {
                image::Rgb([255, 255, 255])
            }
        });
        let mut jpeg = Vec::new();
        jpeg_encoder::Encoder::new(&mut jpeg, 95)
            .encode(img.as_raw(), 4, 2, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        // Insert an APP1 Exif segment after SOI.
        let mut tiff = b"MM\0*\0\0\0\x08\0\x01".to_vec();
        tiff.extend([0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, 6, 0, 0, 0, 0, 0, 0]);
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend(tiff);
        let mut with_exif = vec![0xFF, 0xD8, 0xFF, 0xE1];
        with_exif.extend(((app1.len() + 2) as u16).to_be_bytes());
        with_exif.extend(app1);
        with_exif.extend(&jpeg[2..]);
        let out = decode_first_frame(&with_exif).unwrap();
        assert_eq!(out.dimensions(), (2, 4));
        // The dark left column is now the top row.
        assert!(
            out.get_pixel(0, 0).0[0] < 80 && out.get_pixel(1, 0).0[0] < 80,
            "{:?}",
            out.get_pixel(0, 0)
        );
        assert!(out.get_pixel(0, 3).0[0] > 180);
    }
}
