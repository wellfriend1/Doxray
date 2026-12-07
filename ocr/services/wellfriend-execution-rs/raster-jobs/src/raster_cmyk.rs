//! Preserve CMYK/YCCK and all TIFF planes before native ICC processing. Go
//! continues to own source custody, job authority and output publication.
use crate::codec::{Decoded, dimensions};
use crate::raster_profiles::{self, SourceSpace};
use crate::{Failure, Result};
use image::{DynamicImage, ImageBuffer, RgbaImage, metadata::Orientation};
use std::io::Cursor;
use tiff::decoder::{BufferLayoutPreference, DecodingResult};
use zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};

fn bound(width: u32, height: u32, depth: u8, max_pixels: u64, max_decoded: u64) -> Result<usize> {
    dimensions(width, height)?;
    let pixels = u64::from(width) * u64::from(height);
    // Raw inks plus the resulting RGBA view. This is a frame allocation bound,
    // not a claim of whole-process/decoder/LUT memory enforcement.
    let bytes = pixels
        .checked_mul(if depth == 16 { 12 } else { 8 })
        .ok_or(Failure("IMAGE_TOO_LARGE"))?;
    if pixels > max_pixels || bytes > max_decoded {
        return Err(Failure("IMAGE_TOO_LARGE"));
    }
    usize::try_from(pixels).map_err(|_| Failure("IMAGE_TOO_LARGE"))
}
fn finish(
    pixels: RgbaImage,
    format: &'static str,
    orientation: Orientation,
    auto_rotate: bool,
) -> Decoded {
    let (width, height) = pixels.dimensions();
    let mut decoded = DynamicImage::ImageRgba8(pixels);
    if auto_rotate {
        decoded.apply_orientation(orientation);
    }
    let (normalized_width, normalized_height) = if (5..=8).contains(&orientation.to_exif()) {
        (height, width)
    } else {
        (width, height)
    };
    Decoded {
        pixels: decoded.into_rgba8(),
        wide_pixels: None,
        format,
        width: normalized_width,
        height: normalized_height,
        has_alpha: false,
        orientation: orientation.to_exif(),
    }
}
pub(super) fn jpeg(
    bytes: &[u8],
    auto_rotate: bool,
    max_pixels: u64,
    max_decoded: u64,
    max_metadata: u64,
) -> Result<Option<Decoded>> {
    let options = DecoderOptions::default()
        .set_strict_mode(false)
        .set_max_width(20000)
        .set_max_height(20000);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder
        .decode_headers()
        .map_err(|_| Failure("INVALID_IMAGE"))?;
    let colorspace = decoder.input_colorspace().ok_or(Failure("INVALID_IMAGE"))?;
    if !matches!(colorspace, ColorSpace::CMYK | ColorSpace::YCCK) {
        return Ok(None);
    }
    let (width, height) = decoder.dimensions().ok_or(Failure("INVALID_IMAGE"))?;
    let width = u32::try_from(width).map_err(|_| Failure("IMAGE_TOO_LARGE"))?;
    let height = u32::try_from(height).map_err(|_| Failure("IMAGE_TOO_LARGE"))?;
    let pixels = bound(width, height, 8, max_pixels, max_decoded)?;
    let icc = decoder.icc_profile();
    if icc
        .as_ref()
        .is_some_and(|value| value.len() as u64 > max_metadata)
        || decoder
            .exif()
            .is_some_and(|value| value.len() as u64 > max_metadata)
    {
        return Err(Failure("IMAGE_TOO_LARGE"));
    }
    let orientation = decoder
        .exif()
        .and_then(|exif| Orientation::from_exif_chunk(exif))
        .unwrap_or(Orientation::NoTransforms);
    // The existing native decoder preserves all four raw components when
    // source and destination spaces match; no early CMYK-to-RGB approximation.
    decoder.set_options(options.jpeg_set_out_colorspace(colorspace));
    let size = pixels.checked_mul(4).ok_or(Failure("IMAGE_TOO_LARGE"))?;
    if decoder.output_buffer_size() != Some(size) {
        return Err(Failure("INVALID_IMAGE"));
    }
    let mut inks = vec![0u8; size];
    decoder
        .decode_into(&mut inks)
        .map_err(|_| Failure("INVALID_IMAGE"))?;
    for ink in inks.chunks_exact_mut(4) {
        if colorspace == ColorSpace::YCCK {
            let y = i32::from(ink[0]);
            let cb = i32::from(ink[1]) - 128;
            let cr = i32::from(ink[2]) - 128;
            // Original libjpeg integer YCCK conversion followed by libvips'
            // unconditional CMYK inversion. APP14 does not select inversion.
            ink[0] = (y + ((91881 * cr + 32768) >> 16)).clamp(0, 255) as u8;
            ink[1] = (y + ((-22554 * cb - 46802 * cr + 32768) >> 16)).clamp(0, 255) as u8;
            ink[2] = (y + ((116130 * cb + 32768) >> 16)).clamp(0, 255) as u8;
            ink[3] = 255 - ink[3];
        } else {
            for sample in ink.iter_mut() {
                *sample = 255 - *sample;
            }
        }
    }
    let output = convert8(width, height, icc.as_deref(), |row| {
        let start = row * width as usize * 4;
        inks[start..start + width as usize * 4].to_vec()
    })?;
    Ok(Some(finish(output, "jpeg", orientation, auto_rotate)))
}
fn convert8(
    width: u32,
    height: u32,
    icc: Option<&[u8]>,
    mut row: impl FnMut(usize) -> Vec<u8>,
) -> Result<RgbaImage> {
    let (profile, intent) = raster_profiles::input(icc, SourceSpace::Cmyk)?;
    let transform = profile
        .create_transform_8bit(
            // Four ink components use Layout::Rgba; K is not alpha.
            moxcms::Layout::Rgba,
            &raster_profiles::destination(false)?,
            moxcms::Layout::Rgb,
            raster_profiles::options(intent),
        )
        .map_err(|_| Failure("NATIVE_COLOR_PROFILE_PENDING"))?;
    let mut output: RgbaImage = ImageBuffer::new(width, height);
    let mut rgb = vec![0u8; width as usize * 3];
    for (index, destination) in output
        .as_mut()
        .chunks_exact_mut(width as usize * 4)
        .enumerate()
    {
        transform
            .transform(&row(index), &mut rgb)
            .map_err(|_| Failure("INVALID_IMAGE"))?;
        for (source, destination) in rgb.chunks_exact(3).zip(destination.chunks_exact_mut(4)) {
            destination[..3].copy_from_slice(source);
            destination[3] = 255;
        }
    }
    Ok(output)
}
fn convert16(
    width: u32,
    height: u32,
    icc: Option<&[u8]>,
    mut row: impl FnMut(usize) -> Vec<u16>,
) -> Result<RgbaImage> {
    let (profile, intent) = raster_profiles::input(icc, SourceSpace::Cmyk)?;
    let transform = profile
        .create_transform_16bit(
            moxcms::Layout::Rgba,
            &raster_profiles::destination(false)?,
            moxcms::Layout::Rgb,
            raster_profiles::options(intent),
        )
        .map_err(|_| Failure("NATIVE_COLOR_PROFILE_PENDING"))?;
    let mut output: RgbaImage = ImageBuffer::new(width, height);
    let mut rgb = vec![0u16; width as usize * 3];
    for (index, destination) in output
        .as_mut()
        .chunks_exact_mut(width as usize * 4)
        .enumerate()
    {
        transform
            .transform(&row(index), &mut rgb)
            .map_err(|_| Failure("INVALID_IMAGE"))?;
        for (source, destination) in rgb.chunks_exact(3).zip(destination.chunks_exact_mut(4)) {
            // CMYK interpretation selects original 8-bit sRGB processing even
            // for ushort inks. Retain all input bits through the ICC transform.
            // Exact mixed-depth LittleCMS quantization remains unqualified.
            for channel in 0..3 {
                destination[channel] = ((u32::from(source[channel]) + 128) / 257) as u8;
            }
            destination[3] = 255;
        }
    }
    Ok(output)
}
struct Rows {
    row_stride: usize,
    plane_stride: usize,
    planar: bool,
    width: usize,
}
impl Rows {
    fn new(layout: &BufferLayoutPreference, width: u32, height: u32, size: usize) -> Result<Self> {
        if !matches!(layout.planes, 1 | 4) {
            return Err(Failure("INVALID_IMAGE"));
        }
        let planar = layout.planes == 4;
        let row_stride = layout.row_stride.ok_or(Failure("INVALID_IMAGE"))?.get();
        let plane_stride = layout.plane_stride.ok_or(Failure("INVALID_IMAGE"))?.get();
        let minimum = width as usize * size * if planar { 1 } else { 4 };
        let rows = row_stride
            .checked_mul(height as usize)
            .ok_or(Failure("IMAGE_TOO_LARGE"))?;
        let all = plane_stride
            .checked_mul(layout.planes)
            .ok_or(Failure("IMAGE_TOO_LARGE"))?;
        if row_stride < minimum
            || plane_stride < rows
            || all > layout.complete_len
            || row_stride % size != 0
            || plane_stride % size != 0
        {
            return Err(Failure("INVALID_IMAGE"));
        }
        Ok(Self {
            row_stride: row_stride / size,
            plane_stride: plane_stride / size,
            planar,
            width: width as usize,
        })
    }
    fn row<T: Copy>(&self, data: &[T], y: usize) -> Vec<T> {
        let start = y * self.row_stride;
        if !self.planar {
            return data[start..start + self.width * 4].to_vec();
        }
        let mut output = Vec::with_capacity(self.width * 4);
        for x in 0..self.width {
            for channel in 0..4 {
                output.push(data[channel * self.plane_stride + start + x]);
            }
        }
        output
    }
}
pub(super) fn tiff(
    bytes: &[u8],
    auto_rotate: bool,
    max_pixels: u64,
    max_decoded: u64,
    max_metadata: u64,
) -> Result<Option<Decoded>> {
    let cap = usize::try_from(max_decoded).map_err(|_| Failure("IMAGE_TOO_LARGE"))?;
    let mut limits = tiff::decoder::Limits::default();
    limits.decoding_buffer_size = cap;
    limits.intermediate_buffer_size = cap;
    limits.ifd_value_size =
        usize::try_from(max_metadata).map_err(|_| Failure("IMAGE_TOO_LARGE"))?;
    let mut decoder = tiff::decoder::Decoder::new(Cursor::new(bytes))
        .map_err(|_| Failure("INVALID_IMAGE"))?
        .with_limits(limits);
    let depth = match decoder.colortype().map_err(|_| Failure("INVALID_IMAGE"))? {
        tiff::ColorType::CMYK(8) => 8,
        tiff::ColorType::CMYK(16) => 16,
        _ => return Ok(None),
    };
    let (width, height) = decoder.dimensions().map_err(|_| Failure("INVALID_IMAGE"))?;
    bound(width, height, depth, max_pixels, max_decoded)?;
    if decoder.more_images() {
        return Err(Failure("ANIMATED_IMAGE_UNSUPPORTED"));
    }
    let orientation = decoder
        .find_tag_unsigned::<u16>(tiff::tags::Tag::Orientation)
        .map_err(|_| Failure("INVALID_IMAGE"))?
        .and_then(|value| u8::try_from(value).ok())
        .and_then(Orientation::from_exif)
        .unwrap_or(Orientation::NoTransforms);
    let icc = decoder
        .find_tag_unsigned_vec::<u8>(tiff::tags::Tag::IccProfile)
        .map_err(|_| Failure("INVALID_IMAGE"))?;
    if icc
        .as_ref()
        .is_some_and(|value| value.len() as u64 > max_metadata)
    {
        return Err(Failure("IMAGE_TOO_LARGE"));
    }
    let layout = decoder
        .image_buffer_layout()
        .map_err(|_| Failure("INVALID_IMAGE"))?;
    if layout.complete_len > cap {
        return Err(Failure("IMAGE_TOO_LARGE"));
    }
    let mut samples = DecodingResult::U8(Vec::new());
    let layout = decoder
        .read_image_to_buffer(&mut samples)
        .map_err(|_| Failure("INVALID_IMAGE"))?;
    // read_image() silently returns just the first planar channel. The typed
    // full-buffer API also falls back to one plane when its cap is insufficient.
    if samples.as_buffer(0).as_bytes().len() < layout.complete_len {
        return Err(Failure("IMAGE_TOO_LARGE"));
    }
    let output = match samples {
        DecodingResult::U8(data) if depth == 8 => {
            let rows = Rows::new(&layout, width, height, 1)?;
            convert8(width, height, icc.as_deref(), |y| rows.row(&data, y))?
        }
        DecodingResult::U16(data) if depth == 16 => {
            let rows = Rows::new(&layout, width, height, 2)?;
            convert16(width, height, icc.as_deref(), |y| rows.row(&data, y))?
        }
        _ => return Err(Failure("INVALID_IMAGE")),
    };
    Ok(Some(finish(output, "tiff", orientation, auto_rotate)))
}
