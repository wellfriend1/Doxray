//! Images for models and for geometry: greyscale, Lanczos3 downscaling to a
//! model's long edge (never upscaling), JPEG at quality 85, PNG, and
//! overlapping tiles for very tall pages (architecture §5.2 rule 5).

use image::imageops::FilterType;
use image::{GrayImage, ImageEncoder, RgbImage};
use ocr_core::{OcrError, OcrErrorCode, OcrResult, PageImage};

/// JPEG quality for model images.
pub const MODEL_JPEG_QUALITY: u8 = 85;

/// ITU-R BT.601 luma, rounded.
pub fn to_gray(img: &RgbImage) -> GrayImage {
    let (w, h) = img.dimensions();
    let data = img
        .as_raw()
        .chunks_exact(3)
        .map(|p| ((299 * p[0] as u32 + 587 * p[1] as u32 + 114 * p[2] as u32 + 500) / 1000) as u8)
        .collect();
    GrayImage::from_raw(w, h, data).unwrap_or_default()
}

/// Lanczos3 resize so the long edge is at most `long_edge`; images already
/// that small are returned unchanged (never upscaled).
pub fn resize_long_edge(img: &RgbImage, long_edge: u32) -> RgbImage {
    let (w, h) = img.dimensions();
    let long = w.max(h);
    if long <= long_edge || long_edge == 0 {
        return img.clone();
    }
    rescale_long_edge(img, long_edge)
}

/// Rescale positioned OCR input; callers bound the requested dimensions.
pub fn rescale_long_edge(img: &RgbImage, long_edge: u32) -> RgbImage {
    let (w, h) = img.dimensions();
    let long = w.max(h);
    if long == 0 || long_edge == 0 || long == long_edge {
        return img.clone();
    }
    let scale = long_edge as f64 / long as f64;
    let nw = ((w as f64 * scale).round() as u32).max(1);
    let nh = ((h as f64 * scale).round() as u32).max(1);
    image::imageops::resize(img, nw, nh, FilterType::Lanczos3)
}

fn internal(e: impl std::fmt::Display) -> OcrError {
    OcrError::new(OcrErrorCode::InternalError, e.to_string())
}

/// Baseline JPEG with optimized Huffman tables, no metadata.
pub fn encode_jpeg(img: &RgbImage, quality: u8) -> OcrResult<Vec<u8>> {
    let (w, h) = img.dimensions();
    let (w16, h16) = (
        u16::try_from(w).map_err(internal)?,
        u16::try_from(h).map_err(internal)?,
    );
    let mut out = Vec::new();
    let mut enc = jpeg_encoder::Encoder::new(&mut out, quality);
    enc.set_optimized_huffman_tables(true);
    enc.encode(img.as_raw(), w16, h16, jpeg_encoder::ColorType::Rgb)
        .map_err(internal)?;
    Ok(out)
}

/// Greyscale JPEG.
pub fn encode_jpeg_gray(img: &GrayImage, quality: u8) -> OcrResult<Vec<u8>> {
    let (w, h) = img.dimensions();
    let (w16, h16) = (
        u16::try_from(w).map_err(internal)?,
        u16::try_from(h).map_err(internal)?,
    );
    let mut out = Vec::new();
    let mut enc = jpeg_encoder::Encoder::new(&mut out, quality);
    enc.set_optimized_huffman_tables(true);
    enc.encode(img.as_raw(), w16, h16, jpeg_encoder::ColorType::Luma)
        .map_err(internal)?;
    Ok(out)
}

pub fn encode_png(img: &RgbImage) -> OcrResult<Vec<u8>> {
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new(&mut out)
        .write_image(
            img.as_raw(),
            img.width(),
            img.height(),
            image::ExtendedColorType::Rgb8,
        )
        .map_err(internal)?;
    Ok(out)
}

pub fn encode_png_gray(img: &GrayImage) -> OcrResult<Vec<u8>> {
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new(&mut out)
        .write_image(
            img.as_raw(),
            img.width(),
            img.height(),
            image::ExtendedColorType::L8,
        )
        .map_err(internal)?;
    Ok(out)
}

/// The model image: resized to `long_edge` (never upscaled) and encoded as
/// JPEG at quality 85.
pub fn model_image(reference: &RgbImage, long_edge: u32, dpi: Option<f32>) -> OcrResult<PageImage> {
    let resized = resize_long_edge(reference, long_edge);
    let scale = resized.width() as f32 / reference.width().max(1) as f32;
    Ok(PageImage {
        media_type: "image/jpeg".into(),
        bytes: encode_jpeg(&resized, MODEL_JPEG_QUALITY)?,
        width: resized.width(),
        height: resized.height(),
        dpi: dpi.map(|d| d * scale),
        pdf_points: None,
    })
}

/// A horizontal band of a tall page, at its offset on the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tile {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Tiles for a page taller than `max_aspect` times its width (architecture
/// uses 4): bands `tile_aspect` widths tall (2 by default) overlapping by
/// `overlap` of a band, the last one aligned to the bottom edge. A page
/// within the ratio is one tile.
pub fn tile_tall(
    width: u32,
    height: u32,
    max_aspect: f64,
    tile_aspect: f64,
    overlap: f64,
) -> Vec<Tile> {
    if width == 0 || height == 0 || (height as f64) <= max_aspect * width as f64 {
        return vec![Tile {
            x: 0,
            y: 0,
            width,
            height,
        }];
    }
    let tile_h = ((tile_aspect * width as f64).round() as u32).clamp(1, height);
    let step = ((tile_h as f64 * (1.0 - overlap.clamp(0.0, 0.9))).round() as u32).max(1);
    let mut tiles = Vec::new();
    let mut y = 0u32;
    loop {
        if y + tile_h >= height {
            tiles.push(Tile {
                x: 0,
                y: height - tile_h,
                width,
                height: tile_h,
            });
            break;
        }
        tiles.push(Tile {
            x: 0,
            y,
            width,
            height: tile_h,
        });
        y += step;
    }
    tiles
}

/// Crops tiles out of an image.
pub fn crop_tiles(img: &RgbImage, tiles: &[Tile]) -> Vec<(Tile, RgbImage)> {
    tiles
        .iter()
        .map(|t| {
            (
                *t,
                image::imageops::crop_imm(img, t.x, t.y, t.width, t.height).to_image(),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_never_upscales_and_keeps_aspect() {
        let img = RgbImage::from_pixel(3000, 1500, image::Rgb([10, 20, 30]));
        let r = resize_long_edge(&img, 1568);
        assert_eq!(r.dimensions(), (1568, 784));
        let small = RgbImage::from_pixel(300, 200, image::Rgb([1, 2, 3]));
        assert_eq!(resize_long_edge(&small, 1568).dimensions(), (300, 200));
        let m = model_image(&img, 1568, Some(300.0)).unwrap();
        assert_eq!(
            (m.width, m.height, m.media_type.as_str()),
            (1568, 784, "image/jpeg")
        );
        assert!(m.bytes.starts_with(&[0xFF, 0xD8]));
        assert!((m.dpi.unwrap() - 156.8).abs() < 0.01);
    }

    #[test]
    fn tall_pages_tile_with_overlap_and_cover_everything() {
        assert_eq!(tile_tall(1000, 3000, 4.0, 2.0, 0.1).len(), 1);
        let tiles = tile_tall(500, 4000, 4.0, 2.0, 0.1);
        assert!(tiles.len() >= 4);
        assert_eq!(tiles[0].y, 0);
        assert_eq!(tiles.last().map(|t| t.y + t.height), Some(4000));
        for w in tiles.windows(2) {
            assert!(w[1].y < w[0].y + w[0].height, "tiles must overlap: {w:?}");
        }
        let img = RgbImage::new(500, 4000);
        let crops = crop_tiles(&img, &tiles);
        assert_eq!(crops[1].1.dimensions(), (500, 1000));
    }

    #[test]
    fn grey_uses_bt601_weights() {
        let img = RgbImage::from_raw(3, 1, vec![255, 0, 0, 0, 255, 0, 0, 0, 255]).unwrap();
        assert_eq!(to_gray(&img).into_raw(), vec![76, 150, 29]);
    }
}
