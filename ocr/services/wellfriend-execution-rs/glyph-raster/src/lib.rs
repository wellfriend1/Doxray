//! Bounded in-memory TrueType LCD glyph execution. This library does not select
//! system fonts, read files, grant readiness, or replace the installed renderer.
//! The caller must bind trusted font bytes and retain the original bitmap/path
//! dispatch, page clipping and painting order. Full PDF text fidelity is open.
#![forbid(unsafe_code)]

mod path;
pub use path::{
    DeviceTransform, PathCommand, PathLimits, PathMask, PathTile, rasterize_path,
    rasterize_path_tile, rasterize_path_tile_large_canvas,
};
mod text;
pub use text::{HorizontalTextRun, PositionFailure, text_origin};

use fontdone::{
    ffi::*,
    outline::{Outline, OutlinePoint},
};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    FontLimit,
    FontChanged,
    FontUnsupported,
    GlyphInvalid,
    TransformInvalid,
    OutlineLimit,
    RasterLimit,
    Allocation,
    Rasterization,
    Cancelled,
    CanvasInvalid,
}
pub type Result<T> = std::result::Result<T, Failure>;
fn integer<T, U: TryFrom<T>>(value: T, failure: Failure) -> Result<U> {
    U::try_from(value).map_err(|_| failure)
}

#[derive(Clone, Copy)]
pub struct Limits {
    pub max_font_bytes: usize,
    pub max_outline_points: usize,
    pub max_contours: usize,
    /// Bounds each raw/filtered LCD buffer before raster allocation.
    pub max_subpixels: usize,
}
impl Limits {
    fn validate(self) -> Result<Self> {
        if self.max_font_bytes == 0 || self.max_font_bytes > 2 * 1024 * 1024 {
            return Err(Failure::FontLimit);
        }
        if self.max_outline_points == 0
            || self.max_outline_points > 32768
            || self.max_contours == 0
            || self.max_contours > 1024
        {
            return Err(Failure::OutlineLimit);
        }
        if self.max_subpixels == 0 || self.max_subpixels > 4 * 1024 * 1024 {
            return Err(Failure::RasterLimit);
        }
        Ok(self)
    }
}

/// 16.16 transform applied at the reference 64-pixel nominal font size.
#[derive(Clone, Copy)]
pub struct FixedTransform {
    pub xx: i32,
    pub xy: i32,
    pub yx: i32,
    pub yy: i32,
}
impl FixedTransform {
    fn validate(self) -> Result<FT_Matrix> {
        if [self.xx, self.xy, self.yx, self.yy]
            .iter()
            .any(|v| i64::from(*v).abs() > 8 * 65536 * 16)
            || i64::from(self.xx) * i64::from(self.yy) == i64::from(self.xy) * i64::from(self.yx)
        {
            return Err(Failure::TransformInvalid);
        }
        Ok(FT_Matrix {
            xx: integer(self.xx, Failure::TransformInvalid)?,
            xy: integer(self.xy, Failure::TransformInvalid)?,
            yx: integer(self.yx, Failure::TransformInvalid)?,
            yy: integer(self.yy, Failure::TransformInvalid)?,
        })
    }
}

pub struct FontFace {
    face: FT_Face,
    limits: Limits,
}
impl FontFace {
    /// Load an unhinted nominal-64 outline for the original large-text branch.
    /// Font selection, bitmap/path dispatch and paint authority stay with callers.
    pub fn path_commands(
        &mut self,
        glyph: u32,
        cancelled: &AtomicBool,
    ) -> Result<Vec<PathCommand>> {
        check_cancelled(cancelled)?;
        // Tricky faces need the original separate hinted path profile.
        // FT_FACE_FLAG_TRICKY is bit 13 in the pinned original FreeType header.
        if self.face.face_flags & (1 << 13) != 0 {
            return Err(Failure::FontUnsupported);
        }
        if i64::from(glyph) >= i64::from(self.face.num_glyphs) {
            return Err(Failure::GlyphInvalid);
        }
        FT_Set_Transform(Some(&mut self.face), None, None);
        let slot = FT_Load_Glyph(&self.face, glyph, FT_LOAD_NO_BITMAP | FT_LOAD_NO_HINTING)
            .map_err(|_| Failure::GlyphInvalid)?;
        check_cancelled(cancelled)?;
        let outline = slot.outline.ok_or(Failure::FontUnsupported)?;
        if outline.points.len() > self.limits.max_outline_points
            || outline.contours.len() > self.limits.max_contours
            || outline.points.len() != outline.tags.len()
        {
            return Err(Failure::OutlineLimit);
        }
        if FT_Outline_Check(Some(&outline)) != 0 {
            return Err(Failure::GlyphInvalid);
        }
        let mut runs = FT_Outline_Decompose_Trace(Some(&outline), &[(0, 0)])
            .map_err(|_| Failure::GlyphInvalid)?;
        let run = runs.pop().ok_or(Failure::GlyphInvalid)?;
        let mut commands = Vec::new();
        commands
            .try_reserve_exact(
                run.events
                    .len()
                    .checked_add(outline.contours.len())
                    .ok_or(Failure::OutlineLimit)?,
            )
            .map_err(|_| Failure::Allocation)?;
        let mut open = false;
        for event in run.events {
            check_cancelled(cancelled)?;
            let points: Vec<[i32; 2]> = event
                .points
                .into_iter()
                .map(|p| {
                    Ok([
                        integer(p.x, Failure::OutlineLimit)?,
                        integer(p.y, Failure::OutlineLimit)?,
                    ])
                })
                .collect::<Result<_>>()?;
            let command = match (event.kind, points.as_slice()) {
                ("move_to", [p]) => {
                    if open {
                        commands.push(PathCommand::Close);
                    }
                    open = true;
                    PathCommand::Move(*p)
                }
                ("line_to", [p]) => PathCommand::Line(*p),
                ("conic_to", [a, b]) => PathCommand::Quadratic(*a, *b),
                ("cubic_to", [a, b, c]) => PathCommand::Cubic(*a, *b, *c),
                _ => return Err(Failure::GlyphInvalid),
            };
            commands.push(command);
        }
        if open {
            commands.push(PathCommand::Close);
        }
        Ok(commands)
    }

    /// Caller supplies the immutable expected digest; no file or font fallback.
    pub fn from_trusted_bytes(
        data: &[u8],
        expected_sha256: [u8; 32],
        limits: Limits,
    ) -> Result<Self> {
        let limits = limits.validate()?;
        if data.is_empty() || data.len() > limits.max_font_bytes {
            return Err(Failure::FontLimit);
        }
        let actual: [u8; 32] = Sha256::digest(data).into();
        if actual != expected_sha256 {
            return Err(Failure::FontChanged);
        }
        if !matches!(data.get(..4), Some(b"\x00\x01\x00\x00" | b"true")) {
            return Err(Failure::FontUnsupported);
        }
        let library = FT_Init_FreeType();
        let mut face =
            FT_New_Memory_Face(&library, data, 0, 64.0).map_err(|_| Failure::FontUnsupported)?;
        if face.num_glyphs <= 0
            || face.num_glyphs > 65535
            || FT_Set_Pixel_Sizes(&mut face, 0, 64) != 0
        {
            return Err(Failure::FontUnsupported);
        }
        Ok(Self { face, limits })
    }

    pub fn rasterize(
        &mut self,
        glyph: u32,
        transform: FixedTransform,
        cancelled: &AtomicBool,
    ) -> Result<GlyphBitmap> {
        check_cancelled(cancelled)?;
        if i64::from(glyph) >= i64::from(self.face.num_glyphs) {
            return Err(Failure::GlyphInvalid);
        }
        let transform = transform.validate()?;
        FT_Set_Transform(Some(&mut self.face), Some(&transform), None);
        let slot = FT_Load_Glyph(&self.face, glyph, FT_LOAD_NO_BITMAP | FT_LOAD_PEDANTIC)
            .map_err(|_| Failure::GlyphInvalid)?;
        check_cancelled(cancelled)?;
        let snapshot = slot.outline.ok_or(Failure::FontUnsupported)?;
        if snapshot.points.len() > self.limits.max_outline_points
            || snapshot.contours.len() > self.limits.max_contours
            || snapshot.points.len() != snapshot.tags.len()
        {
            return Err(Failure::OutlineLimit);
        }
        if snapshot.points.is_empty() {
            return Ok(GlyphBitmap::empty());
        }
        let mut bbox = FT_BBox::default();
        FT_Outline_Get_CBox(Some(&snapshot), Some(&mut bbox));
        let left = (bbox.xMin.checked_sub(43).ok_or(Failure::RasterLimit)?) >> 6;
        let right = (bbox.xMax.checked_add(106).ok_or(Failure::RasterLimit)?) >> 6;
        let bottom = bbox.yMin >> 6;
        let top = (bbox.yMax.checked_add(63).ok_or(Failure::RasterLimit)?) >> 6;
        let (left, right, bottom, top) = (
            integer::<_, i32>(left, Failure::RasterLimit),
            integer::<_, i32>(right, Failure::RasterLimit),
            integer::<_, i32>(bottom, Failure::RasterLimit),
            integer::<_, i32>(top, Failure::RasterLimit),
        );
        let (left, right, bottom, top) = (
            left.map_err(|_| Failure::RasterLimit)?,
            right.map_err(|_| Failure::RasterLimit)?,
            bottom.map_err(|_| Failure::RasterLimit)?,
            top.map_err(|_| Failure::RasterLimit)?,
        );
        let width = usize::try_from(i64::from(right) - i64::from(left))
            .map_err(|_| Failure::RasterLimit)?;
        let height = usize::try_from(i64::from(top) - i64::from(bottom))
            .map_err(|_| Failure::RasterLimit)?;
        if width == 0 || height == 0 {
            return Ok(GlyphBitmap::empty());
        }
        let pitch = width.checked_mul(3).ok_or(Failure::RasterLimit)?;
        let count = pitch.checked_mul(height).ok_or(Failure::RasterLimit)?;
        if width > 16384 || height > 16384 || count > self.limits.max_subpixels {
            return Err(Failure::RasterLimit);
        }
        let mut points = Vec::new();
        points
            .try_reserve_exact(snapshot.points.len())
            .map_err(|_| Failure::Allocation)?;
        for (point, &tag) in snapshot.points.iter().zip(&snapshot.tags) {
            let x = i32::try_from((i64::from(point.x) - i64::from(left) * 64) * 3)
                .map_err(|_| Failure::RasterLimit)?;
            let y = i32::try_from(i64::from(point.y) - i64::from(bottom) * 64)
                .map_err(|_| Failure::RasterLimit)?;
            points.push(OutlinePoint {
                x,
                y,
                on_curve: tag & 3 == 1,
            });
        }
        let contours = snapshot
            .contours
            .iter()
            .map(|&c| i16::try_from(c).map_err(|_| Failure::OutlineLimit))
            .collect::<Result<Vec<_>>>()?;
        let outline = Outline {
            n_contours: contours.len() as i32,
            contours,
            points,
            tags: snapshot.tags,
            flags: snapshot.flags as u32,
            ..Default::default()
        };
        check_cancelled(cancelled)?;
        let raw = fontdone::grays::rasterize_in_box(outline, pitch, height)
            .map_err(|_| Failure::Rasterization)?;
        if raw.pixels.len() != count {
            return Err(Failure::Rasterization);
        }
        let subpixels = instant_filter(&raw.pixels, pitch, height, cancelled)?;
        Ok(GlyphBitmap {
            width,
            height,
            left,
            top,
            subpixels,
        })
    }
}

fn check_cancelled(cancelled: &AtomicBool) -> Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        Err(Failure::Cancelled)
    } else {
        Ok(())
    }
}
fn zeroed(count: usize) -> Result<Vec<u8>> {
    let mut result = Vec::new();
    result
        .try_reserve_exact(count)
        .map_err(|_| Failure::Allocation)?;
    result.resize(count, 0);
    Ok(result)
}

// Native adaptation of the pinned FreeType instant LCD span filter. It rounds
// each contribution before adding; rounding the final convolution is different.
fn instant_filter(
    raw: &[u8],
    pitch: usize,
    rows: usize,
    cancelled: &AtomicBool,
) -> Result<Vec<u8>> {
    let mut out = zeroed(raw.len())?;
    let weights = [8u32, 77, 86, 77, 8];
    for row in 0..rows {
        check_cancelled(cancelled)?;
        for column in 0..pitch {
            let mut sum = 0u32;
            for (index, weight) in weights.iter().enumerate() {
                let source = column as isize + index as isize - 2;
                if source >= 0 && (source as usize) < pitch {
                    sum += (u32::from(raw[row * pitch + source as usize]) * weight + 85) >> 8;
                }
            }
            out[row * pitch + column] = u8::try_from(sum).map_err(|_| Failure::Rasterization)?;
        }
    }
    Ok(out)
}

pub struct GlyphBitmap {
    pub width: usize,
    pub height: usize,
    pub left: i32,
    pub top: i32,
    /// Three horizontally filtered LCD samples per pixel, tightly packed.
    pub subpixels: Vec<u8>,
}
impl GlyphBitmap {
    fn empty() -> Self {
        Self {
            width: 0,
            height: 0,
            left: 0,
            top: 0,
            subpixels: Vec::new(),
        }
    }
    /// Reference grayscale normalization and gamma, including signed origin
    /// truncation/modulo semantics. The bitmap is still positioned at floor(x).
    pub fn coverage(&self, device_origin_x: f64) -> Result<Vec<u8>> {
        if !device_origin_x.is_finite() || device_origin_x.abs() > 16384.0 {
            return Err(Failure::TransformInvalid);
        }
        let count = self
            .width
            .checked_mul(self.height)
            .ok_or(Failure::RasterLimit)?;
        if self.width > 16384 || self.height > 16384 || count > 4 * 1024 * 1024 / 3 {
            return Err(Failure::RasterLimit);
        }
        let pitch = self.width.checked_mul(3).ok_or(Failure::RasterLimit)?;
        if self.subpixels.len() != count.checked_mul(3).ok_or(Failure::RasterLimit)? {
            return Err(Failure::Rasterization);
        }
        let shift = match (device_origin_x * 3.0) as i64 % 3 {
            0 => 0,
            1 => 1,
            _ => 2,
        };
        let mut coverage = zeroed(count)?;
        for row in 0..self.height {
            for column in 0..self.width {
                let mut sum = 0u32;
                for channel in 0..3 {
                    let source = column as i64 * 3 + channel - shift;
                    if source >= 0 && source < pitch as i64 {
                        sum += u32::from(self.subpixels[row * pitch + source as usize]);
                    }
                }
                coverage[row * self.width + column] = TEXT_GAMMA[(sum / 3) as usize];
            }
        }
        Ok(coverage)
    }
}

/// Paint straight RGB onto an opaque RGB canvas. Call once per glyph in source
/// order. General PDF clipping, transparency and large path text are not granted
/// by this helper. Canvas extent/stride are validated before any byte mutation.
pub struct RgbCanvas<'a> {
    pub pixels: &'a mut [u8],
    pub width: usize,
    pub height: usize,
    pub stride: usize,
}
pub struct Coverage<'a> {
    pub samples: &'a [u8],
    pub width: usize,
    pub height: usize,
}
pub fn blend_opaque_rgb(
    canvas: RgbCanvas<'_>,
    mask: Coverage<'_>,
    origin: [i32; 2],
    color: [u8; 3],
) -> Result<()> {
    let RgbCanvas {
        pixels: canvas,
        width,
        height,
        stride,
    } = canvas;
    let Coverage {
        samples: coverage,
        width: mask_width,
        height: mask_height,
    } = mask;
    let [left, top] = origin;
    if width == 0
        || height == 0
        || width > 16384
        || height > 16384
        || mask_width > 16384
        || mask_height > 16384
        || mask_width
            .checked_mul(mask_height)
            .ok_or(Failure::CanvasInvalid)?
            > 4 * 1024 * 1024 / 3
        || stride < width.checked_mul(3).ok_or(Failure::CanvasInvalid)?
        || canvas.len() != stride.checked_mul(height).ok_or(Failure::CanvasInvalid)?
        || coverage.len()
            != mask_width
                .checked_mul(mask_height)
                .ok_or(Failure::CanvasInvalid)?
    {
        return Err(Failure::CanvasInvalid);
    }
    for y in 0..mask_height {
        let dy = i64::from(top) + y as i64;
        if dy < 0 || dy >= height as i64 {
            continue;
        }
        for x in 0..mask_width {
            let dx = i64::from(left) + x as i64;
            if dx < 0 || dx >= width as i64 {
                continue;
            }
            let alpha = u32::from(coverage[y * mask_width + x]);
            let start = dy as usize * stride + dx as usize * 3;
            for channel in 0..3 {
                canvas[start + channel] = ((u32::from(canvas[start + channel]) * (255 - alpha)
                    + u32::from(color[channel]) * alpha)
                    / 255) as u8;
            }
        }
    }
    Ok(())
}

// PDFium kTextGammaAdjust, pinned chromium/7891; see LICENSE-PDFium and notices.
const TEXT_GAMMA: [u8; 256] = [
    0, 2, 3, 4, 6, 7, 8, 10, 11, 12, 13, 15, 16, 17, 18, 19, 21, 22, 23, 24, 25, 26, 27, 29, 30,
    31, 32, 33, 34, 35, 36, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 51, 52, 53, 54, 55, 56,
    57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 69, 71, 72, 73, 74, 75, 76, 77, 78, 79, 80, 81,
    82, 83, 84, 85, 86, 87, 88, 89, 90, 91, 92, 93, 94, 95, 96, 97, 98, 99, 100, 101, 102, 103,
    104, 105, 106, 107, 108, 109, 110, 111, 112, 113, 114, 115, 116, 117, 118, 119, 120, 121, 122,
    123, 124, 125, 126, 127, 128, 129, 129, 130, 131, 132, 133, 134, 135, 136, 137, 138, 139, 140,
    141, 142, 143, 144, 145, 146, 147, 148, 149, 150, 151, 152, 153, 154, 155, 156, 156, 157, 158,
    159, 160, 161, 162, 163, 164, 165, 166, 167, 168, 169, 170, 171, 172, 173, 174, 174, 175, 176,
    177, 178, 179, 180, 181, 182, 183, 184, 185, 186, 187, 188, 189, 190, 190, 191, 192, 193, 194,
    195, 196, 197, 198, 199, 200, 201, 202, 203, 204, 204, 205, 206, 207, 208, 209, 210, 211, 212,
    213, 214, 215, 216, 217, 217, 218, 219, 220, 221, 222, 223, 224, 225, 226, 227, 228, 228, 229,
    230, 231, 232, 233, 234, 235, 236, 237, 238, 239, 239, 240, 241, 242, 243, 244, 245, 246, 247,
    248, 249, 250, 250, 251, 252, 253, 254, 255,
];

#[cfg(test)]
mod tests {
    use super::*;
    fn limits() -> Limits {
        Limits {
            max_font_bytes: 2 * 1024 * 1024,
            max_outline_points: 32768,
            max_contours: 1024,
            max_subpixels: 4 * 1024 * 1024,
        }
    }
    #[test]
    fn font_custody_and_budget_refuse_before_parse() {
        assert!(matches!(
            FontFace::from_trusted_bytes(&[], [0; 32], limits()),
            Err(Failure::FontLimit)
        ));
        assert!(matches!(
            FontFace::from_trusted_bytes(b"bad", [0; 32], limits()),
            Err(Failure::FontChanged)
        ));
        let digest = Sha256::digest(b"bad").into();
        assert!(matches!(
            FontFace::from_trusted_bytes(b"bad", digest, limits()),
            Err(Failure::FontUnsupported)
        ));
        let mut invalid = limits();
        invalid.max_subpixels = usize::MAX;
        assert!(matches!(
            FontFace::from_trusted_bytes(b"bad", digest, invalid),
            Err(Failure::RasterLimit)
        ));
    }
    #[test]
    fn filter_rounds_contributions_and_cancellation_is_preserved() {
        let cancelled = AtomicBool::new(false);
        assert_eq!(
            instant_filter(&[255; 9], 9, 1, &cancelled).unwrap(),
            [170, 247, 255, 255, 255, 255, 255, 247, 170]
        );
        cancelled.store(true, Ordering::Relaxed);
        assert_eq!(
            instant_filter(&[255; 9], 9, 1, &cancelled),
            Err(Failure::Cancelled)
        );
    }
    #[test]
    fn signed_origin_and_invalid_transform_are_not_normalized_away() {
        let glyph = GlyphBitmap {
            width: 1,
            height: 1,
            left: 0,
            top: 0,
            subpixels: vec![0, 0, 255],
        };
        assert_eq!(glyph.coverage(-1.25).unwrap(), glyph.coverage(0.0).unwrap());
        assert_eq!(glyph.coverage(f64::NAN), Err(Failure::TransformInvalid));
        assert!(
            FixedTransform {
                xx: 0,
                xy: 0,
                yx: 0,
                yy: 0
            }
            .validate()
            .is_err()
        );
        assert!(
            FixedTransform {
                xx: i32::MIN,
                xy: 0,
                yx: 0,
                yy: 65536
            }
            .validate()
            .is_err()
        );
    }
    #[test]
    fn overlap_floor_and_canvas_bounds_preserve_original_bytes() {
        let mut pixel = [255, 255, 255];
        blend_opaque_rgb(
            RgbCanvas {
                pixels: &mut pixel,
                width: 1,
                height: 1,
                stride: 3,
            },
            Coverage {
                samples: &[77],
                width: 1,
                height: 1,
            },
            [0, 0],
            [0; 3],
        )
        .unwrap();
        blend_opaque_rgb(
            RgbCanvas {
                pixels: &mut pixel,
                width: 1,
                height: 1,
                stride: 3,
            },
            Coverage {
                samples: &[86],
                width: 1,
                height: 1,
            },
            [0, 0],
            [0; 3],
        )
        .unwrap();
        assert_eq!(pixel, [117; 3]);
        let original = pixel;
        assert_eq!(
            blend_opaque_rgb(
                RgbCanvas {
                    pixels: &mut pixel,
                    width: 2,
                    height: 1,
                    stride: 3
                },
                Coverage {
                    samples: &[255],
                    width: 1,
                    height: 1
                },
                [0, 0],
                [0; 3]
            ),
            Err(Failure::CanvasInvalid)
        );
        assert_eq!(pixel, original);
        blend_opaque_rgb(
            RgbCanvas {
                pixels: &mut pixel,
                width: 1,
                height: 1,
                stride: 3,
            },
            Coverage {
                samples: &[255],
                width: 1,
                height: 1,
            },
            [-1, 0],
            [0; 3],
        )
        .unwrap();
        assert_eq!(pixel, original);
    }
}
