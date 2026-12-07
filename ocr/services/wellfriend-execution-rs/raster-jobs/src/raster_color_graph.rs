//! Strict finite COLR paint traversal before the dependency emits paint events.
//! ttf-parser deliberately ignores child parse failures; a partial graph must
//! never become an apparently successful native artifact in this worker.
use crate::{Failure, Result, TextRasterLimits};
use rustybuzz::ttf_parser::{Face, GlyphId, Tag};
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) struct GraphReceipt {
    pub paints: usize,
    pub version_one: bool,
    pub gradient_stops: Vec<usize>,
}
struct Graph<'a> {
    data: &'a [u8],
    face: &'a Face<'a>,
    palette_entries: u16,
    limits: TextRasterLimits,
    cancel: &'a AtomicBool,
    stack: Vec<usize>,
    steps: usize,
    paints: usize,
    gradient_stops: Vec<usize>,
}
fn invalid() -> Failure {
    Failure("WATERMARK_COLOR_GLYPH_INVALID")
}
impl Graph<'_> {
    fn bytes(&self, at: usize, len: usize) -> Result<&[u8]> {
        self.data
            .get(at..at.checked_add(len).ok_or_else(invalid)?)
            .ok_or_else(invalid)
    }
    fn u8(&self, at: usize) -> Result<u8> {
        Ok(self.bytes(at, 1)?[0])
    }
    fn u16(&self, at: usize) -> Result<u16> {
        let b = self.bytes(at, 2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }
    fn u24(&self, at: usize) -> Result<usize> {
        let b = self.bytes(at, 3)?;
        Ok(usize::from(b[0]) << 16 | usize::from(b[1]) << 8 | usize::from(b[2]))
    }
    fn u32(&self, at: usize) -> Result<usize> {
        let b = self.bytes(at, 4)?;
        usize::try_from(u32::from_be_bytes([b[0], b[1], b[2], b[3]])).map_err(|_| invalid())
    }
    fn offset(&self, base: usize, relative: usize) -> Result<usize> {
        if relative == 0 {
            return Err(invalid());
        }
        base.checked_add(relative)
            .filter(|at| *at < self.data.len())
            .ok_or_else(invalid)
    }
    fn step(&mut self) -> Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(Failure("CANCELLED"));
        }
        self.steps = self
            .steps
            .checked_add(1)
            .filter(|n| *n <= self.limits.max_glyphs.saturating_mul(16))
            .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
        Ok(())
    }
    fn palette(&self, entry: u16) -> Result<()> {
        if entry == u16::MAX || entry < self.palette_entries {
            Ok(())
        } else {
            Err(invalid())
        }
    }
    fn glyph(&self, glyph: u16) -> Result<()> {
        if glyph < self.face.number_of_glyphs() {
            Ok(())
        } else {
            Err(invalid())
        }
    }
    fn paint(&mut self) -> Result<()> {
        self.paints = self
            .paints
            .checked_add(1)
            .filter(|n| *n <= self.limits.max_glyphs)
            .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
        Ok(())
    }
    fn variable(&self) -> Result<()> {
        if self.face.is_variable() && self.u32(30)? != 0 {
            Ok(())
        } else {
            Err(invalid())
        }
    }
    fn find(
        &mut self,
        base: usize,
        count: usize,
        stride: usize,
        glyph: u16,
    ) -> Result<Option<usize>> {
        self.bytes(base, count.checked_mul(stride).ok_or_else(invalid)?)?;
        let (mut lo, mut hi) = (0usize, count);
        while lo < hi {
            self.step()?;
            let mid = lo + (hi - lo) / 2;
            let at = base + mid * stride;
            match self.u16(at)?.cmp(&glyph) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Ok(Some(at)),
            }
        }
        Ok(None)
    }
    fn clip(&mut self, glyph: u16) -> Result<bool> {
        let base = self.u32(22)?;
        if base == 0 {
            return Ok(false);
        }
        if self.u8(base)? != 1 {
            return Err(invalid());
        }
        let count = self.u32(base + 1)?;
        self.bytes(base + 5, count.checked_mul(7).ok_or_else(invalid)?)?;
        let mut previous = None;
        let mut found = false;
        for i in 0..count {
            self.step()?;
            let at = base + 5 + i * 7;
            let start = self.u16(at)?;
            let end = self.u16(at + 2)?;
            if start > end || previous.is_some_and(|last| start <= last) {
                return Err(invalid());
            }
            previous = Some(end);
            if (start..=end).contains(&glyph) {
                let cb = self.offset(base, self.u24(at + 4)?)?;
                let format = self.u8(cb)?;
                match format {
                    1 => {
                        self.bytes(cb, 9)?;
                    }
                    2 => {
                        self.variable()?;
                        self.bytes(cb, 13)?;
                    }
                    _ => return Err(invalid()),
                }
                found = true;
            }
        }
        Ok(found)
    }
    fn base_glyph(&mut self, glyph: u16) -> Result<(bool, bool)> {
        self.glyph(glyph)?;
        if self.u16(0)? == 1 {
            let base = self.offset(0, self.u32(14)?)?;
            let count = self.u32(base)?;
            if let Some(at) = self.find(base + 4, count, 6, glyph)? {
                let root = self.offset(base, self.u32(at + 2)?)?;
                let clipped = self.clip(glyph)?;
                let bounded = self.walk(root)?;
                return Ok((clipped || bounded, true));
            }
        }
        let count = usize::from(self.u16(2)?);
        let base = self.u32(4)?;
        let at = self.find(base, count, 6, glyph)?.ok_or_else(invalid)?;
        let first = usize::from(self.u16(at + 2)?);
        let count = usize::from(self.u16(at + 4)?);
        let total = usize::from(self.u16(12)?);
        if first.checked_add(count).is_none_or(|n| n > total) {
            return Err(invalid());
        }
        let layers = self.u32(8)?;
        self.bytes(layers, total.checked_mul(4).ok_or_else(invalid)?)?;
        for i in first..first + count {
            self.step()?;
            let at = layers + i * 4;
            self.glyph(self.u16(at)?)?;
            self.palette(self.u16(at + 2)?)?;
            self.paint()?;
        }
        Ok((true, false))
    }
    fn line(&mut self, at: usize, variable: bool) -> Result<()> {
        if self.u8(at)? > 2 {
            return Err(invalid());
        }
        if variable {
            self.variable()?;
        }
        let count = usize::from(self.u16(at + 1)?);
        if count > self.limits.max_glyphs {
            return Err(Failure("TEXT_RASTER_LIMIT"));
        }
        let stride = if variable { 10 } else { 6 };
        self.bytes(at + 3, count.checked_mul(stride).ok_or_else(invalid)?)?;
        for i in 0..count {
            self.step()?;
            self.palette(self.u16(at + 3 + i * stride + 2)?)?;
        }
        if self.gradient_stops.len() >= self.limits.max_glyphs {
            return Err(Failure("TEXT_RASTER_LIMIT"));
        }
        self.gradient_stops
            .try_reserve(1)
            .map_err(|_| Failure("ALLOCATION_FAILED"))?;
        self.gradient_stops.push(count);
        Ok(())
    }
    fn walk(&mut self, at: usize) -> Result<bool> {
        self.step()?;
        if self.stack.len() >= 64 || self.stack.contains(&at) {
            return Err(invalid());
        }
        self.stack
            .try_reserve(1)
            .map_err(|_| Failure("ALLOCATION_FAILED"))?;
        self.stack.push(at);
        let bounded = self.node(at)?;
        self.stack.pop();
        Ok(bounded)
    }
    fn node(&mut self, at: usize) -> Result<bool> {
        const LENGTH: [usize; 33] = [
            0, 6, 5, 9, 16, 20, 16, 20, 12, 16, 6, 3, 7, 7, 8, 12, 8, 12, 12, 16, 6, 10, 10, 14, 6,
            10, 10, 14, 8, 12, 12, 16, 8,
        ];
        let format = self.u8(at)?;
        let length = *LENGTH
            .get(usize::from(format))
            .filter(|n| **n != 0)
            .ok_or_else(invalid)?;
        self.bytes(at, length)?;
        match format {
            1 => {
                let count = usize::from(self.u8(at + 1)?);
                let first = self.u32(at + 2)?;
                let base = self.offset(0, self.u32(18)?)?;
                let total = self.u32(base)?;
                if first.checked_add(count).is_none_or(|n| n > total) {
                    return Err(invalid());
                }
                self.bytes(base + 4, total.checked_mul(4).ok_or_else(invalid)?)?;
                let mut bounded = true;
                for i in first..first + count {
                    let child = self.offset(base, self.u32(base + 4 + i * 4)?)?;
                    bounded &= self.walk(child)?;
                }
                Ok(bounded)
            }
            2 | 3 => {
                if format == 3 {
                    self.variable()?;
                }
                self.palette(self.u16(at + 1)?)?;
                self.paint()?;
                Ok(false)
            }
            4..=9 => {
                self.line(self.offset(at, self.u24(at + 1)?)?, format % 2 == 1)?;
                self.paint()?;
                Ok(false)
            }
            10 => {
                self.glyph(self.u16(at + 4)?)?;
                self.walk(self.offset(at, self.u24(at + 1)?)?)?;
                Ok(true)
            }
            11 => Ok(self.base_glyph(self.u16(at + 1)?)?.0),
            12 | 13 => {
                let transform = self.offset(at, self.u24(at + 4)?)?;
                self.bytes(transform, if format == 13 { 28 } else { 24 })?;
                if format == 13 {
                    self.variable()?;
                }
                self.walk(self.offset(at, self.u24(at + 1)?)?)
            }
            14..=31 => {
                if format % 2 == 1 {
                    self.variable()?;
                }
                self.walk(self.offset(at, self.u24(at + 1)?)?)
            }
            32 => {
                let mode = self.u8(at + 4)?;
                if mode > 27 {
                    return Err(invalid());
                }
                let backdrop = self.walk(self.offset(at, self.u24(at + 5)?)?)?;
                let source = self.walk(self.offset(at, self.u24(at + 1)?)?)?;
                Ok(match mode {
                    0 => true,
                    1 | 7 => source,
                    2 | 8 => backdrop,
                    5 | 6 => source || backdrop,
                    _ => source && backdrop,
                })
            }
            _ => Err(invalid()),
        }
    }
}
pub(super) fn validate<'a>(
    face: &'a Face<'a>,
    glyph: GlyphId,
    limits: TextRasterLimits,
    cancel: &'a AtomicBool,
) -> Result<GraphReceipt> {
    let data = face
        .raw_face()
        .table(Tag::from_bytes(b"COLR"))
        .ok_or_else(invalid)?;
    let palette = face
        .raw_face()
        .table(Tag::from_bytes(b"CPAL"))
        .ok_or_else(invalid)?;
    let entry = palette.get(2..4).ok_or_else(invalid)?;
    let mut graph = Graph {
        data,
        face,
        palette_entries: u16::from_be_bytes([entry[0], entry[1]]),
        limits,
        cancel,
        stack: Vec::new(),
        steps: 0,
        paints: 0,
        gradient_stops: Vec::new(),
    };
    match graph.u16(0)? {
        0 => {
            graph.bytes(0, 14)?;
        }
        1 => {
            graph.bytes(0, 34)?;
        }
        _ => return Err(invalid()),
    }
    let (bounded, version_one) = graph.base_glyph(glyph.0)?;
    if !bounded {
        return Err(invalid());
    }
    Ok(GraphReceipt {
        paints: graph.paints,
        version_one,
        gradient_stops: graph.gradient_stops,
    })
}
