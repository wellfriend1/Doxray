//! Native held-font sbix strike selection and physical PNG glyph receiving.
//! Absent bitmap data is distinct from a corrupt or unsupported selected glyph.
use crate::{Failure, Result};
use rustybuzz::ttf_parser::{Face, GlyphId, RasterGlyphImage, RasterImageFormat, Tag};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy)]
struct Strike<'a> {
    data: &'a [u8],
    ppem: u16,
    glyphs: usize,
    header_end: usize,
}
pub(super) struct SbixFont<'a> {
    strikes: Vec<Strike<'a>>,
    // Overlay requires original consumer/font-engine receiving; retaining this
    // flag never invents an outline overlay in the native worker.
    pub(super) overlay: bool,
}
fn bytes(data: &[u8], at: usize, length: usize) -> Result<&[u8]> {
    data.get(
        at..at
            .checked_add(length)
            .ok_or(Failure("WATERMARK_GLYPH_INVALID"))?,
    )
    .ok_or(Failure("WATERMARK_GLYPH_INVALID"))
}
fn u16_at(data: &[u8], at: usize) -> Result<u16> {
    Ok(u16::from_be_bytes(bytes(data, at, 2)?.try_into().unwrap()))
}
fn u32_at(data: &[u8], at: usize) -> Result<usize> {
    usize::try_from(u32::from_be_bytes(bytes(data, at, 4)?.try_into().unwrap()))
        .map_err(|_| Failure("WATERMARK_GLYPH_INVALID"))
}
fn cancelled(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(Failure("CANCELLED"))
    } else {
        Ok(())
    }
}
impl<'a> SbixFont<'a> {
    pub(super) fn scratch_bytes(&self) -> Result<usize> {
        self.strikes
            .capacity()
            .checked_mul(std::mem::size_of::<Strike<'a>>())
            .ok_or(Failure("TEXT_RASTER_LIMIT"))
    }
    pub(super) fn from_face(
        face: &Face<'a>,
        max_scratch_bytes: usize,
        cancel: &AtomicBool,
    ) -> Result<Option<Self>> {
        let Some(data) = face.raw_face().table(Tag::from_bytes(b"sbix")) else {
            return Ok(None);
        };
        let flags = u16_at(data, 2)?;
        let count = u32_at(data, 4)?;
        if u16_at(data, 0)? != 1 || !matches!(flags, 1 | 3) || count == 0 || count >= 65536 {
            return Err(Failure("WATERMARK_GLYPH_INVALID"));
        }
        let table_header = 8usize
            .checked_add(count.checked_mul(4).ok_or(Failure("TEXT_RASTER_LIMIT"))?)
            .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
        bytes(data, 0, table_header)?;
        let glyphs = usize::from(face.number_of_glyphs());
        let header_end = 4usize
            .checked_add(
                (glyphs + 1)
                    .checked_mul(4)
                    .ok_or(Failure("TEXT_RASTER_LIMIT"))?,
            )
            .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
        let mut strikes = Vec::new();
        count
            .checked_mul(std::mem::size_of::<Strike<'a>>())
            .filter(|n| *n <= max_scratch_bytes)
            .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
        strikes
            .try_reserve_exact(count)
            .map_err(|_| Failure("ALLOCATION_FAILED"))?;
        if strikes
            .capacity()
            .checked_mul(std::mem::size_of::<Strike<'a>>())
            .is_none_or(|n| n > max_scratch_bytes)
        {
            return Err(Failure("TEXT_RASTER_LIMIT"));
        }
        for index in 0..count {
            cancelled(cancel)?;
            let start = u32_at(data, 8 + index * 4)?;
            let end = if index + 1 < count {
                u32_at(data, 8 + (index + 1) * 4)?
            } else {
                data.len()
            };
            if start < table_header || end <= start {
                return Err(Failure("WATERMARK_GLYPH_INVALID"));
            }
            let strike_data = data
                .get(start..end)
                .ok_or(Failure("WATERMARK_GLYPH_INVALID"))?;
            bytes(strike_data, 0, header_end)?;
            let ppem = u16_at(strike_data, 0)?;
            if ppem == 0 {
                return Err(Failure("WATERMARK_GLYPH_INVALID"));
            }
            // Validate complete offset arrays once per held face, not once per
            // shaped glyph. Empty records are legitimate non-printing glyphs.
            let mut previous = header_end;
            for glyph in 0..=glyphs {
                if glyph % 1024 == 0 {
                    cancelled(cancel)?;
                }
                let offset = u32_at(strike_data, 4 + glyph * 4)?;
                if offset < previous || offset > strike_data.len() {
                    return Err(Failure("WATERMARK_GLYPH_INVALID"));
                }
                previous = offset;
            }
            strikes.push(Strike {
                data: strike_data,
                ppem,
                glyphs,
                header_end,
            });
        }
        Ok(Some(Self {
            strikes,
            overlay: flags == 3,
        }))
    }
    pub(super) fn glyph(
        &self,
        glyph: GlyphId,
        ppem: u16,
        cancel: &AtomicBool,
    ) -> Result<Option<RasterGlyphImage<'a>>> {
        cancelled(cancel)?;
        // Preserve the existing native selection rule: the smallest strike at
        // or above the requested size, otherwise the largest available strike.
        // Original platform strike/priority equivalence remains deferred.
        let mut selected = 0;
        let mut best = 0;
        for (index, strike) in self.strikes.iter().enumerate() {
            if index % 1024 == 0 {
                cancelled(cancel)?;
            }
            if (ppem <= strike.ppem && strike.ppem < best) || (ppem > best && strike.ppem > best) {
                selected = index;
                best = strike.ppem;
            }
        }
        let strike = self.strikes[selected];
        let mut id = usize::from(glyph.0);
        let mut visited = [usize::MAX; 5];
        for depth in 0..=4 {
            cancelled(cancel)?;
            if id >= strike.glyphs || visited[..depth].contains(&id) {
                return Err(Failure("WATERMARK_GLYPH_INVALID"));
            }
            visited[depth] = id;
            let start = u32_at(strike.data, 4 + id * 4)?;
            let end = u32_at(strike.data, 8 + id * 4)?;
            if start == end {
                return if depth == 0 {
                    Ok(None)
                } else {
                    Err(Failure("WATERMARK_GLYPH_INVALID"))
                };
            }
            if start < strike.header_end || end < start {
                return Err(Failure("WATERMARK_GLYPH_INVALID"));
            }
            let record = strike
                .data
                .get(start..end)
                .ok_or(Failure("WATERMARK_GLYPH_INVALID"))?;
            let header = bytes(record, 0, 8)?;
            let image = &record[8..];
            match &header[4..8] {
                b"dupe" => {
                    if depth == 4 || image.len() != 2 {
                        return Err(Failure("WATERMARK_GLYPH_INVALID"));
                    }
                    // The referenced record's actual bearings accompany its
                    // pixels, matching the original duplicate traversal stage.
                    id = usize::from(u16_at(image, 0)?);
                }
                b"png " => {
                    if !image.starts_with(b"\x89PNG\r\n\x1a\n")
                        || bytes(image, 8, 8)? != b"\0\0\0\rIHDR"
                    {
                        return Err(Failure("WATERMARK_GLYPH_INVALID"));
                    }
                    let width = u32_at(image, 16)?;
                    let height = u32_at(image, 20)?;
                    if width == 0 || height == 0 || width > 32767 || height > 32767 {
                        return Err(Failure("TEXT_RASTER_LIMIT"));
                    }
                    return Ok(Some(RasterGlyphImage {
                        x: i16::from_be_bytes(header[0..2].try_into().unwrap()),
                        y: i16::from_be_bytes(header[2..4].try_into().unwrap()),
                        width: width as u16,
                        height: height as u16,
                        pixels_per_em: strike.ppem,
                        format: RasterImageFormat::PNG,
                        data: image,
                    }));
                }
                // Original FreeType rejects these; the OpenType table allows
                // them. Keep the unresolved original error/fallback contract
                // explicit instead of claiming a JPEG/TIFF glyph conversion.
                _ => return Err(Failure("WATERMARK_GLYPH_FORMAT_PENDING")),
            }
        }
        Err(Failure("WATERMARK_GLYPH_INVALID"))
    }
}
