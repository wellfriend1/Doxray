//! Page images as PDF image XObjects: JPEG passes through untouched
//! (`DCTDecode`); anything else is decoded and stored losslessly as 8-bit
//! RGB or grey (`FlateDecode`), with transparency flattened onto white so
//! the page needs no soft mask (PDF/A-2b forbids none, but it keeps the page
//! free of transparency groups).

use lopdf::{Document, Object, ObjectId, Stream, dictionary};
use ocr_core::{OcrError, OcrErrorCode, OcrResult, PageImage};

use crate::util::flate;

/// What a JPEG's frame header says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JpegInfo {
    pub width: u32,
    pub height: u32,
    pub components: u8,
    pub precision: u8,
    /// An Adobe APP14 marker (CMYK from Adobe software is stored inverted).
    pub adobe: bool,
    /// The frame is one PDF's `DCTDecode` can hold (baseline, extended or
    /// progressive Huffman; not lossless or arithmetic).
    pub dct_compatible: bool,
}

/// Reads a JPEG's frame header; `None` when the bytes are not a JPEG.
pub fn jpeg_info(bytes: &[u8]) -> Option<JpegInfo> {
    if !bytes.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut pos = 2;
    let mut adobe = false;
    while pos + 4 <= bytes.len() {
        if bytes[pos] != 0xFF {
            return None;
        }
        let marker = bytes[pos + 1];
        if marker == 0xFF {
            pos += 1; // fill byte
            continue;
        }
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            pos += 2;
            continue;
        }
        if marker == 0xD9 || marker == 0xDA {
            return None; // end of image or scan data before any frame header
        }
        let len = u16::from_be_bytes([bytes[pos + 2], bytes[pos + 3]]) as usize;
        let data = bytes.get(pos + 4..pos + 2 + len)?;
        if marker == 0xEE && data.starts_with(b"Adobe") {
            adobe = true;
        }
        let is_sof = matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
        if is_sof {
            if data.len() < 6 {
                return None;
            }
            return Some(JpegInfo {
                precision: data[0],
                height: u16::from_be_bytes([data[1], data[2]]) as u32,
                width: u16::from_be_bytes([data[3], data[4]]) as u32,
                components: data[5],
                adobe,
                dct_compatible: matches!(marker, 0xC0..=0xC2),
            });
        }
        pos += 2 + len;
    }
    None
}

/// An embedded image and its pixel size.
#[derive(Clone, Copy, Debug)]
pub struct Embedded {
    pub id: ObjectId,
    pub width: u32,
    pub height: u32,
}

fn corrupt(detail: impl Into<String>) -> OcrError {
    OcrError::new(OcrErrorCode::FileCorrupt, detail)
}

/// Adds the page image to `doc`.
pub fn embed(doc: &mut Document, image: &PageImage) -> OcrResult<Embedded> {
    if let Some(info) = jpeg_info(&image.bytes)
        && info.dct_compatible
        && info.precision == 8
        && info.width > 0
        && info.height > 0
        && matches!(info.components, 1 | 3 | 4)
    {
        let mut dict = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => i64::from(info.width),
            "Height" => i64::from(info.height),
            "BitsPerComponent" => 8,
            "ColorSpace" => match info.components { 1 => "DeviceGray", 3 => "DeviceRGB", _ => "DeviceCMYK" },
            "Filter" => "DCTDecode",
        };
        if info.components == 4 && info.adobe {
            dict.set(
                "Decode",
                [1, 0, 1, 0, 1, 0, 1, 0].map(Object::Integer).to_vec(),
            );
        }
        let id = doc.add_object(Stream::new(dict, image.bytes.clone()).with_compression(false));
        return Ok(Embedded {
            id,
            width: info.width,
            height: info.height,
        });
    }
    if image.bytes.starts_with(&[0xFF, 0xD8]) {
        return Err(corrupt(
            "a JPEG that PDF cannot hold as DCTDecode (lossless, arithmetic or 12-bit)",
        ));
    }
    let decoded =
        image::load_from_memory(&image.bytes).map_err(|e| corrupt(format!("page image: {e}")))?;
    let (width, height) = (decoded.width(), decoded.height());
    if width == 0 || height == 0 {
        return Err(corrupt("empty page image"));
    }
    let color = decoded.color();
    let over_white = |v: u8, a: u8| {
        ((u16::from(v) * u16::from(a) + 255 * (255 - u16::from(a)) + 127) / 255) as u8
    };
    let (space, samples): (&str, Vec<u8>) = match (color.has_color(), color.has_alpha()) {
        (true, true) => (
            "DeviceRGB",
            decoded
                .to_rgba8()
                .pixels()
                .flat_map(|p| {
                    [
                        over_white(p[0], p[3]),
                        over_white(p[1], p[3]),
                        over_white(p[2], p[3]),
                    ]
                })
                .collect(),
        ),
        (true, false) => ("DeviceRGB", decoded.to_rgb8().into_raw()),
        (false, true) => (
            "DeviceGray",
            decoded
                .to_luma_alpha8()
                .pixels()
                .map(|p| over_white(p[0], p[1]))
                .collect(),
        ),
        (false, false) => ("DeviceGray", decoded.to_luma8().into_raw()),
    };
    let dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Image",
        "Width" => i64::from(width),
        "Height" => i64::from(height),
        "BitsPerComponent" => 8,
        "ColorSpace" => space,
        "Filter" => "FlateDecode",
    };
    let id = doc.add_object(Stream::new(dict, flate(&samples)).with_compression(false));
    Ok(Embedded { id, width, height })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub const JPEG: &[u8] = include_bytes!("../../tests/fixtures/rgb-10x6-baseline.jpg");

    /// A small PNG encoded in the test (grey with alpha, or RGB).
    pub fn png(width: u32, height: u32, rgb: bool) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        if rgb {
            let img = image::RgbImage::from_fn(width, height, |x, y| {
                image::Rgb([(x * 20) as u8, (y * 20) as u8, 128])
            });
            img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        } else {
            let img = image::GrayAlphaImage::from_fn(width, height, |x, _| {
                image::LumaA([0, if x == 0 { 0 } else { 255 }])
            });
            img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        }
        out.into_inner()
    }

    fn page_image(bytes: Vec<u8>, media_type: &str) -> PageImage {
        PageImage {
            media_type: media_type.into(),
            bytes,
            width: 0,
            height: 0,
            dpi: None,
            pdf_points: None,
        }
    }

    #[test]
    fn jpeg_passes_through_untouched() {
        let info = jpeg_info(JPEG).unwrap();
        assert_eq!(
            (info.width, info.height, info.components, info.precision),
            (10, 6, 3, 8)
        );
        let mut doc = Document::with_version("1.7");
        let e = embed(&mut doc, &page_image(JPEG.to_vec(), "image/jpeg")).unwrap();
        let stream = doc.get_object(e.id).unwrap().as_stream().unwrap();
        assert_eq!(stream.content, JPEG, "bytes untouched");
        assert_eq!(
            stream.dict.get(b"Filter").unwrap().as_name().unwrap(),
            b"DCTDecode"
        );
        assert_eq!(
            stream.dict.get(b"ColorSpace").unwrap().as_name().unwrap(),
            b"DeviceRGB"
        );
    }

    #[test]
    fn png_is_stored_losslessly_and_alpha_is_flattened() {
        let mut doc = Document::with_version("1.7");
        let rgb = png(4, 3, true);
        let e = embed(&mut doc, &page_image(rgb, "image/png")).unwrap();
        let stream = doc.get_object(e.id).unwrap().as_stream().unwrap();
        let raw = stream.decompressed_content().unwrap();
        assert_eq!(raw.len(), 4 * 3 * 3);
        assert_eq!(&raw[3..6], &[20, 0, 128]);
        let grey = png(2, 1, false);
        let e = embed(&mut doc, &page_image(grey, "image/png")).unwrap();
        let stream = doc.get_object(e.id).unwrap().as_stream().unwrap();
        assert_eq!(
            stream.dict.get(b"ColorSpace").unwrap().as_name().unwrap(),
            b"DeviceGray"
        );
        assert_eq!(
            stream.decompressed_content().unwrap(),
            [255, 0],
            "transparent pixels become white"
        );
        assert!(!stream.dict.has(b"SMask"));
    }

    #[test]
    fn garbage_is_reported_as_corrupt() {
        let mut doc = Document::with_version("1.7");
        let err = embed(&mut doc, &page_image(b"not an image".to_vec(), "image/png")).unwrap_err();
        assert_eq!(err.code, OcrErrorCode::FileCorrupt);
        assert!(jpeg_info(&[0xFF, 0xD8, 0xFF, 0xD9]).is_none());
    }
}
