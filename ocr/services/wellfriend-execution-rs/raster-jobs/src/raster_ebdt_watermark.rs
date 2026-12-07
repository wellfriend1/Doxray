//! Native embedded grayscale compound glyphs and physical bitmap locations.
//! The actual held font supplies every component; no host font or outline
//! substitute is used to complete a selected compound bitmap.
use crate::{Failure, Result, TextRasterLimits};
use rustybuzz::ttf_parser::{Face, GlyphId, RasterGlyphImage, RasterImageFormat, Tag};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy)]
pub(super) struct Metrics {
    width: u16,
    height: u16,
    x: i16,
    top: i16,
}
#[derive(Clone, Copy)]
struct Strike {
    first: u16,
    last: u16,
    ppem: u16,
    depth: u8,
    ranges: usize,
    begin: usize,
    end: usize,
}
#[derive(Clone, Copy)]
struct Location<'a> {
    bytes: &'a [u8],
    format: u16,
    metrics: Option<Metrics>,
}
pub(super) struct EbdtFont<'a> {
    locations: &'a [u8],
    data: &'a [u8],
    strikes: Vec<Strike>,
    glyphs: u16,
}
pub(super) enum BitmapGlyph<'a> {
    Borrowed(RasterGlyphImage<'a>),
    Composite {
        metrics: Metrics,
        ppem: u16,
        pixels: Vec<u8>,
    },
    Empty,
}
impl BitmapGlyph<'_> {
    pub(super) fn image(&self) -> Option<RasterGlyphImage<'_>> {
        match self {
            Self::Borrowed(image) => Some(*image),
            Self::Composite {
                metrics,
                ppem,
                pixels,
            } => Some(RasterGlyphImage {
                x: metrics.x,
                y: metrics.top - metrics.height as i16,
                width: metrics.width,
                height: metrics.height,
                pixels_per_em: *ppem,
                format: RasterImageFormat::BitmapGray8,
                data: pixels,
            }),
            Self::Empty => None,
        }
    }
}
fn invalid<T>() -> Result<T> {
    Err(Failure("WATERMARK_GLYPH_INVALID"))
}
fn slice(data: &[u8], at: usize, length: usize) -> Result<&[u8]> {
    data.get(
        at..at
            .checked_add(length)
            .ok_or(Failure("WATERMARK_GLYPH_INVALID"))?,
    )
    .ok_or(Failure("WATERMARK_GLYPH_INVALID"))
}
fn u16_at(data: &[u8], at: usize) -> Result<u16> {
    let value = slice(data, at, 2)?;
    Ok(u16::from_be_bytes([value[0], value[1]]))
}
fn u32_at(data: &[u8], at: usize) -> Result<usize> {
    let value = slice(data, at, 4)?;
    usize::try_from(u32::from_be_bytes([value[0], value[1], value[2], value[3]]))
        .map_err(|_| Failure("WATERMARK_GLYPH_INVALID"))
}
fn cancelled(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(Failure("CANCELLED"))
    } else {
        Ok(())
    }
}
fn work(remaining: &mut usize, amount: usize) -> Result<()> {
    *remaining = remaining
        .checked_sub(amount)
        .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
    Ok(())
}
fn metrics(data: &[u8], big: bool) -> Result<Metrics> {
    let data = slice(data, 0, if big { 8 } else { 5 })?;
    Ok(Metrics {
        height: data[0].into(),
        width: data[1].into(),
        x: i16::from(data[2] as i8),
        top: i16::from(data[3] as i8),
    })
}
fn packed(format: u16, metrics: Metrics, payload_length: usize) -> bool {
    if matches!(format, 1 | 6) {
        return false;
    }
    if matches!(format, 2 | 7) {
        // The original loader detects mislabeled bit-aligned strikes using
        // these exact mono-sized byte counts, even for a declared gray depth.
        let bit_size = (usize::from(metrics.width) * usize::from(metrics.height)).div_ceil(8);
        let byte_size = usize::from(metrics.height) * usize::from(metrics.width).div_ceil(8);
        if bit_size < byte_size && payload_length == byte_size {
            return false;
        }
    }
    true
}
impl<'a> EbdtFont<'a> {
    pub(super) fn from_face(
        face: &Face<'a>,
        max_scratch: usize,
        cancel: &AtomicBool,
    ) -> Result<Option<Self>> {
        let raw = face.raw_face();
        // Keep the existing native table-family order explicit. Original
        // platform family/strike precedence remains an independent contract.
        let mut selected = None;
        for (image_tag, location_tag) in
            [(b"bdat", b"bloc"), (b"EBDT", b"EBLC"), (b"CBDT", b"CBLC")]
        {
            let images = raw.table(Tag::from_bytes(image_tag));
            let locations = raw.table(Tag::from_bytes(location_tag));
            if images.is_some() || locations.is_some() {
                selected = Some((
                    images.ok_or(Failure("WATERMARK_GLYPH_INVALID"))?,
                    locations.ok_or(Failure("WATERMARK_GLYPH_INVALID"))?,
                ));
                break;
            }
        }
        let Some((data, locations)) = selected else {
            return Ok(None);
        };
        if !matches!(
            u32_at(locations, 0)?,
            0x0002_0000 | 0x0003_0000 | 0x0000_0200 | 0x0000_0300
        ) || !matches!(u32_at(data, 0)?, 0x0002_0000 | 0x0003_0000)
        {
            return invalid();
        }
        let count = u32_at(locations, 4)?;
        if count >= 65536 {
            return invalid();
        }
        let header_end = 8usize
            .checked_add(count.checked_mul(48).ok_or(Failure("TEXT_RASTER_LIMIT"))?)
            .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
        slice(locations, 0, header_end)?;
        count
            .checked_mul(std::mem::size_of::<Strike>())
            .filter(|n| *n <= max_scratch)
            .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
        let mut strikes = Vec::new();
        strikes
            .try_reserve_exact(count)
            .map_err(|_| Failure("ALLOCATION_FAILED"))?;
        if strikes
            .capacity()
            .checked_mul(std::mem::size_of::<Strike>())
            .is_none_or(|n| n > max_scratch)
        {
            return Err(Failure("TEXT_RASTER_LIMIT"));
        }
        let glyphs = face.number_of_glyphs();
        for index in 0..count {
            cancelled(cancel)?;
            let record = slice(locations, 8 + index * 48, 48)?;
            let begin = u32_at(record, 0)?;
            let size = u32_at(record, 4)?;
            let ranges = u32_at(record, 8)?;
            let first = u16_at(record, 40)?;
            let last = u16_at(record, 42)?;
            let ppem = u16::from(record[44]);
            let depth = record[46];
            if first > last
                || last >= glyphs
                || ppem == 0
                || record[45] == 0
                || !matches!(depth, 1 | 2 | 4 | 8 | 32)
                || ranges >= 65536
                || begin < header_end
            {
                return invalid();
            }
            let end = begin
                .checked_add(size)
                .ok_or(Failure("WATERMARK_GLYPH_INVALID"))?;
            let region = locations
                .get(begin..end)
                .ok_or(Failure("WATERMARK_GLYPH_INVALID"))?;
            let range_bytes = ranges.checked_mul(8).ok_or(Failure("TEXT_RASTER_LIMIT"))?;
            slice(region, 0, range_bytes)?;
            let mut previous = None;
            for range in 0..ranges {
                if range % 1024 == 0 {
                    cancelled(cancel)?;
                }
                let row = slice(region, range * 8, 8)?;
                let start = u16_at(row, 0)?;
                let stop = u16_at(row, 2)?;
                let offset = u32_at(row, 4)?;
                if start > stop
                    || start < first
                    || stop > last
                    || previous.is_some_and(|last| start <= last)
                    || offset < range_bytes
                {
                    return invalid();
                }
                slice(region, offset, 8)?;
                previous = Some(stop);
            }
            strikes.push(Strike {
                first,
                last,
                ppem,
                depth,
                ranges,
                begin,
                end,
            });
        }
        Ok(Some(Self {
            locations,
            data,
            strikes,
            glyphs,
        }))
    }
    pub(super) fn scratch_bytes(&self) -> Result<usize> {
        self.strikes
            .capacity()
            .checked_mul(std::mem::size_of::<Strike>())
            .ok_or(Failure("TEXT_RASTER_LIMIT"))
    }
    fn location(
        &self,
        strike: Strike,
        glyph: u16,
        remaining: &mut usize,
        cancel: &AtomicBool,
    ) -> Result<Option<Location<'a>>> {
        if glyph >= self.glyphs {
            return invalid();
        }
        let region = &self.locations[strike.begin..strike.end];
        for range in 0..strike.ranges {
            if range % 1024 == 0 {
                cancelled(cancel)?;
            }
            work(remaining, 1)?;
            let row = slice(region, range * 8, 8)?;
            let first = u16_at(row, 0)?;
            let last = u16_at(row, 2)?;
            if glyph < first || glyph > last {
                continue;
            }
            let offset = u32_at(row, 4)?;
            let table = region
                .get(offset..)
                .ok_or(Failure("WATERMARK_GLYPH_INVALID"))?;
            let index_format = u16_at(table, 0)?;
            let format = u16_at(table, 2)?;
            let base = u32_at(table, 4)?;
            let diff = usize::from(glyph - first);
            let mut shared = None;
            let (start, end) = match index_format {
                1 | 3 => {
                    let width = if index_format == 1 { 4 } else { 2 };
                    let count = usize::from(last - first) + 2;
                    slice(table, 8, count * width)?;
                    let at = 8 + diff * width;
                    if width == 4 {
                        (u32_at(table, at)?, u32_at(table, at + 4)?)
                    } else {
                        (
                            usize::from(u16_at(table, at)?),
                            usize::from(u16_at(table, at + 2)?),
                        )
                    }
                }
                2 => {
                    let size = u32_at(table, 8)?;
                    shared = Some(metrics(slice(table, 12, 8)?, true)?);
                    let start = diff
                        .checked_mul(size)
                        .ok_or(Failure("WATERMARK_GLYPH_INVALID"))?;
                    (
                        start,
                        start
                            .checked_add(size)
                            .ok_or(Failure("WATERMARK_GLYPH_INVALID"))?,
                    )
                }
                4 => {
                    let count = u32_at(table, 8)?;
                    if count > 65536 {
                        return invalid();
                    }
                    slice(table, 12, (count + 1) * 4)?;
                    let mut found = None;
                    let mut previous = None;
                    for index in 0..count {
                        if index % 1024 == 0 {
                            cancelled(cancel)?;
                        }
                        work(remaining, 1)?;
                        let at = 12 + index * 4;
                        let id = u16_at(table, at)?;
                        let start = usize::from(u16_at(table, at + 2)?);
                        let end = usize::from(u16_at(table, at + 6)?);
                        if id < first
                            || id > last
                            || previous.is_some_and(|old| id <= old)
                            || end < start
                        {
                            return invalid();
                        }
                        if id == glyph {
                            found = Some((start, end));
                        }
                        previous = Some(id);
                    }
                    let Some(found) = found else { return Ok(None) };
                    found
                }
                5 => {
                    let size = u32_at(table, 8)?;
                    shared = Some(metrics(slice(table, 12, 8)?, true)?);
                    let count = u32_at(table, 20)?;
                    if count > 65536 {
                        return invalid();
                    }
                    slice(table, 24, count * 2)?;
                    let mut found = None;
                    let mut previous = None;
                    for index in 0..count {
                        if index % 1024 == 0 {
                            cancelled(cancel)?;
                        }
                        work(remaining, 1)?;
                        let id = u16_at(table, 24 + index * 2)?;
                        if id < first || id > last || previous.is_some_and(|old| id <= old) {
                            return invalid();
                        }
                        if id == glyph {
                            found = Some(index);
                        }
                        previous = Some(id);
                    }
                    let Some(index) = found else { return Ok(None) };
                    let start = index
                        .checked_mul(size)
                        .ok_or(Failure("WATERMARK_GLYPH_INVALID"))?;
                    (
                        start,
                        start
                            .checked_add(size)
                            .ok_or(Failure("WATERMARK_GLYPH_INVALID"))?,
                    )
                }
                _ => return Err(Failure("WATERMARK_BITMAP_INDEX_PENDING")),
            };
            if end < start || base < 4 {
                return invalid();
            }
            if end == start {
                return Ok(None);
            }
            let start = base
                .checked_add(start)
                .ok_or(Failure("WATERMARK_GLYPH_INVALID"))?;
            let end = base
                .checked_add(end)
                .ok_or(Failure("WATERMARK_GLYPH_INVALID"))?;
            let bytes = self
                .data
                .get(start..end)
                .ok_or(Failure("WATERMARK_GLYPH_INVALID"))?;
            return Ok(Some(Location {
                bytes,
                format,
                metrics: shared,
            }));
        }
        Ok(None)
    }
    fn content(location: Location<'a>) -> Result<(Metrics, &'a [u8])> {
        let (metrics, skip) = match location.format {
            1 | 2 | 8 | 17 => (metrics(location.bytes, false)?, 5),
            6 | 7 | 9 | 18 => (metrics(location.bytes, true)?, 8),
            5 | 19 => (
                location.metrics.ok_or(Failure("WATERMARK_GLYPH_INVALID"))?,
                0,
            ),
            _ => return Err(Failure("WATERMARK_BITMAP_FORMAT_PENDING")),
        };
        Ok((metrics, &location.bytes[skip..]))
    }
    fn raster(location: Location<'a>, strike: Strike) -> Result<RasterGlyphImage<'a>> {
        let (metrics, content) = Self::content(location)?;
        let (format, data) = if matches!(location.format, 17 | 18 | 19) {
            if strike.depth != 32 {
                return invalid();
            }
            let length = u32_at(content, 0)?;
            (RasterImageFormat::PNG, slice(content, 4, length)?)
        } else {
            let packed = packed(location.format, metrics, content.len());
            let row_bits = usize::from(metrics.width) * usize::from(strike.depth);
            let stride = if packed {
                row_bits
            } else {
                row_bits.div_ceil(8) * 8
            };
            let length = (stride * usize::from(metrics.height)).div_ceil(8);
            let data = slice(content, 0, length)?;
            let format = match (strike.depth, packed) {
                (1, false) => RasterImageFormat::BitmapMono,
                (1, true) => RasterImageFormat::BitmapMonoPacked,
                (2, false) => RasterImageFormat::BitmapGray2,
                (2, true) => RasterImageFormat::BitmapGray2Packed,
                (4, false) => RasterImageFormat::BitmapGray4,
                (4, true) => RasterImageFormat::BitmapGray4Packed,
                (8, _) => RasterImageFormat::BitmapGray8,
                (32, _) => RasterImageFormat::BitmapPremulBgra32,
                _ => return invalid(),
            };
            (format, data)
        };
        Ok(RasterGlyphImage {
            x: metrics.x,
            y: metrics.top - metrics.height as i16,
            width: metrics.width,
            height: metrics.height,
            pixels_per_em: strike.ppem,
            format,
            data,
        })
    }
    pub(super) fn glyph(
        &self,
        glyph: GlyphId,
        requested_ppem: u16,
        limits: TextRasterLimits,
        remaining: &mut usize,
        cancel: &AtomicBool,
    ) -> Result<Option<BitmapGlyph<'a>>> {
        let mut selected = None;
        let mut best = 0;
        for (index, strike) in self.strikes.iter().enumerate() {
            if index % 1024 == 0 {
                cancelled(cancel)?;
            }
            work(remaining, 1)?;
            if glyph.0 < strike.first || glyph.0 > strike.last {
                continue;
            }
            if (requested_ppem <= strike.ppem && strike.ppem < best)
                || (requested_ppem > best && strike.ppem > best)
            {
                selected = Some(*strike);
                best = strike.ppem;
            }
        }
        let Some(strike) = selected else {
            return Ok(None);
        };
        let Some(location) = self.location(strike, glyph.0, remaining, cancel)? else {
            return Ok(None);
        };
        let (metrics, _) = Self::content(location)?;
        if metrics.width == 0 || metrics.height == 0 {
            return Ok(Some(BitmapGlyph::Empty));
        }
        if !matches!(location.format, 8 | 9) {
            return Ok(Some(BitmapGlyph::Borrowed(Self::raster(location, strike)?)));
        }
        if strike.depth == 32 {
            return Err(Failure("WATERMARK_COLOR_COMPOUND_PENDING"));
        }
        let count = usize::from(metrics.width) * usize::from(metrics.height);
        if count > limits.max_cells_per_glyph
            || count > limits.max_pixels
            || count
                .checked_mul(2)
                .and_then(|n| n.checked_add(101 * 256))
                .is_none_or(|n| n > limits.max_scratch_bytes)
        {
            return Err(Failure("TEXT_RASTER_LIMIT"));
        }
        work(remaining, count)?;
        let mut pixels = Vec::new();
        pixels
            .try_reserve_exact(count)
            .map_err(|_| Failure("ALLOCATION_FAILED"))?;
        let pitch = (usize::from(metrics.width) * usize::from(strike.depth)).div_ceil(8);
        pixels.resize(pitch * usize::from(metrics.height), 0);
        let mut seen = [u16::MAX; 101];
        let mut nodes = 0;
        self.blit(
            strike,
            glyph.0,
            location,
            0,
            0,
            metrics,
            &mut pixels,
            &mut seen,
            0,
            &mut nodes,
            limits,
            remaining,
            cancel,
        )?;
        let maximum = (1u16 << strike.depth) - 1;
        let mut expanded = Vec::new();
        expanded
            .try_reserve_exact(count)
            .map_err(|_| Failure("ALLOCATION_FAILED"))?;
        for row in 0..usize::from(metrics.height) {
            cancelled(cancel)?;
            for col in 0..usize::from(metrics.width) {
                let bit = row * pitch * 8 + col * usize::from(strike.depth);
                let value = (u16::from(pixels[bit / 8])
                    >> (8 - usize::from(strike.depth) - bit % 8))
                    & maximum;
                expanded.push(((value * 255 + maximum / 2) / maximum) as u8);
            }
        }
        Ok(Some(BitmapGlyph::Composite {
            metrics,
            ppem: strike.ppem,
            pixels: expanded,
        }))
    }
    #[allow(clippy::too_many_arguments)]
    fn blit(
        &self,
        strike: Strike,
        glyph: u16,
        location: Location<'a>,
        x: i32,
        y: i32,
        root: Metrics,
        pixels: &mut [u8],
        seen: &mut [u16; 101],
        depth: usize,
        nodes: &mut usize,
        limits: TextRasterLimits,
        remaining: &mut usize,
        cancel: &AtomicBool,
    ) -> Result<()> {
        cancelled(cancel)?;
        if depth > 100 || seen[..depth].contains(&glyph) {
            return invalid();
        }
        *nodes = nodes
            .checked_add(1)
            .filter(|n| *n <= limits.max_glyphs)
            .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
        seen[depth] = glyph;
        work(remaining, 1)?;
        let (metrics, content) = Self::content(location)?;
        if matches!(location.format, 8 | 9) {
            let skip = usize::from(location.format == 8);
            let count = usize::from(u16_at(content, skip)?);
            let components = slice(content, skip + 2, count * 4)?;
            for component in components.chunks_exact(4) {
                cancelled(cancel)?;
                let id = u16_at(component, 0)?;
                let dx = x
                    .checked_add(i32::from(component[2] as i8))
                    .ok_or(Failure("WATERMARK_GLYPH_INVALID"))?;
                let dy = y
                    .checked_add(i32::from(component[3] as i8))
                    .ok_or(Failure("WATERMARK_GLYPH_INVALID"))?;
                let child = self
                    .location(strike, id, remaining, cancel)?
                    .ok_or(Failure("WATERMARK_GLYPH_INVALID"))?;
                self.blit(
                    strike,
                    id,
                    child,
                    dx,
                    dy,
                    root,
                    pixels,
                    seen,
                    depth + 1,
                    nodes,
                    limits,
                    remaining,
                    cancel,
                )?;
            }
            return Ok(());
        }
        if !matches!(location.format, 1 | 2 | 5 | 6 | 7) {
            return Err(Failure("WATERMARK_COMPOUND_COMPONENT_PENDING"));
        }
        if x < 0
            || y < 0
            || x + i32::from(metrics.width) > i32::from(root.width)
            || y + i32::from(metrics.height) > i32::from(root.height)
        {
            return invalid();
        }
        let count = usize::from(metrics.width) * usize::from(metrics.height);
        work(remaining, count * usize::from(strike.depth))?;
        let row_bits = usize::from(metrics.width) * usize::from(strike.depth);
        let packed = packed(location.format, metrics, content.len());
        let stride = if packed {
            row_bits
        } else {
            row_bits.div_ceil(8) * 8
        };
        let needed = (stride * usize::from(metrics.height)).div_ceil(8);
        slice(content, 0, needed)?;
        let target_stride = (usize::from(root.width) * usize::from(strike.depth)).div_ceil(8) * 8;
        for row in 0..usize::from(metrics.height) {
            cancelled(cancel)?;
            for col in 0..usize::from(metrics.width) {
                let bit = row * stride + col * usize::from(strike.depth);
                // Original embedded-bit blitters apply x as a bit offset after
                // pixel-domain bounds checks. Preserve that stage for gray
                // depths too; do not silently change it to x * bit_depth.
                for band in 0..usize::from(strike.depth) {
                    let source = bit + band;
                    if content[source / 8] & (1 << (7 - source % 8)) != 0 {
                        let target = (y as usize + row) * target_stride
                            + x as usize
                            + col * usize::from(strike.depth)
                            + band;
                        pixels[target / 8] |= 1 << (7 - target % 8);
                    }
                }
            }
        }
        Ok(())
    }
}
