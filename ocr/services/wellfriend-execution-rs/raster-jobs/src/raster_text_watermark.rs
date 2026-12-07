//! Native SVG text watermark samples. Font selection is supplied by trusted
//! server composition; this module never searches host fonts or runs a process.
//! Shaping and outline coverage are real Rust execution, not a fidelity claim.
use crate::raster_bitmap_watermark::TextSurface;
use crate::{
    Failure, PreparedWatermark, Result, TextWatermarkLayout, WatermarkPlan, prepare_text_watermark,
};
use image::RgbaImage;
use rustybuzz::{
    Direction, Face, UnicodeBuffer,
    ttf_parser::{self, OutlineBuilder},
};
use sha2::{Digest, Sha256};
use std::{
    ops::Range,
    sync::atomic::{AtomicBool, Ordering},
};
use unicode_bidi::{Level, ParagraphBidiInfo};
use unicode_script::{Script, UnicodeScript};
use unicode_segmentation::UnicodeSegmentation;
use wellfriend_glyph_raster::{
    DeviceTransform, PathCommand, PathLimits, rasterize_path_tile_large_canvas,
};

/// Actual font bytes and identities selected by the original server font policy.
/// A label is provenance, never a replacement for byte/hash/face verification.
pub struct WatermarkFontInput<'a> {
    pub bytes: &'a [u8],
    pub sha256: [u8; 32],
    pub face_index: u32,
    pub identity: &'a str,
}
pub struct WatermarkFontPack<'a> {
    fonts: Vec<WatermarkFontInput<'a>>,
    faces: Vec<Face<'a>>,
    sbix: Vec<Option<crate::raster_sbix_watermark::SbixFont<'a>>>,
    ebdt: Vec<Option<crate::raster_ebdt_watermark::EbdtFont<'a>>>,
    strike_bytes: usize,
    binding: [u8; 32],
}
#[derive(Clone, Copy)]
pub struct TextRasterLimits {
    pub max_font_bytes: usize,
    pub max_total_font_bytes: usize,
    pub max_fonts: usize,
    pub max_glyphs: usize,
    pub max_pixels: usize,
    pub max_outline_commands: usize,
    pub max_cells_per_glyph: usize,
    /// Conservative font/sample/shape/path/cell scratch budget, not a proven
    /// process RSS ceiling. The supervisor retains its aggregate process bound.
    pub max_scratch_bytes: usize,
}
impl TextRasterLimits {
    fn validate(self) -> Result<Self> {
        if self.max_font_bytes == 0
            || self.max_font_bytes > 32 << 20
            || self.max_total_font_bytes == 0
            || self.max_total_font_bytes > 32 << 20
            || self.max_fonts == 0
            || self.max_fonts > 32
            || self.max_glyphs == 0
            || self.max_glyphs > 4096
            || self.max_pixels == 0
            || self.max_pixels > 8_000_000
            || self.max_outline_commands == 0
            || self.max_outline_commands > 4096
            || self.max_cells_per_glyph == 0
            || self.max_cells_per_glyph > 1024 * 1024
            || self.max_scratch_bytes == 0
            || self.max_scratch_bytes > 128 * 1024 * 1024
        {
            return Err(Failure("TEXT_RASTER_LIMIT"));
        }
        Ok(self)
    }
}
fn cancelled(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(Failure("CANCELLED"))
    } else {
        Ok(())
    }
}
impl<'a> WatermarkFontPack<'a> {
    /// Called with a server-selected ordered Arial-bold/sans-serif fallback pack,
    /// not fonts, hashes, ordering or policy supplied in public job parameters.
    pub fn from_trusted_fonts(
        fonts: Vec<WatermarkFontInput<'a>>,
        limits: TextRasterLimits,
        cancel: &AtomicBool,
    ) -> Result<Self> {
        let limits = limits.validate()?;
        if fonts.is_empty() || fonts.len() > limits.max_fonts {
            return Err(Failure("WATERMARK_FONT_REQUIRED"));
        }
        let mut total = 0usize;
        let mut faces = Vec::new();
        let mut sbix = Vec::new();
        let mut ebdt = Vec::new();
        ebdt.try_reserve_exact(fonts.len())
            .map_err(|_| Failure("ALLOCATION_FAILED"))?;
        sbix.try_reserve_exact(fonts.len())
            .map_err(|_| Failure("ALLOCATION_FAILED"))?;
        let mut strike_bytes = sbix
            .capacity()
            .checked_mul(std::mem::size_of::<
                Option<crate::raster_sbix_watermark::SbixFont<'a>>,
            >())
            .and_then(|n| {
                n.checked_add(ebdt.capacity().checked_mul(std::mem::size_of::<
                    Option<crate::raster_ebdt_watermark::EbdtFont<'a>>,
                >())?)
            })
            .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
        faces
            .try_reserve_exact(fonts.len())
            .map_err(|_| Failure("ALLOCATION_FAILED"))?;
        let mut binding = Sha256::new();
        binding.update(b"wellfriend-watermark-font-pack-v1\0");
        binding.update((fonts.len() as u32).to_be_bytes());
        for font in &fonts {
            cancelled(cancel)?;
            total = total
                .checked_add(font.bytes.len())
                .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
            if font.bytes.is_empty()
                || font.bytes.len() > limits.max_font_bytes
                || total > limits.max_total_font_bytes
                || font.identity.is_empty()
                || font.identity.len() > 256
                || font.identity.contains('\0')
            {
                return Err(Failure("TEXT_RASTER_LIMIT"));
            }
            let actual: [u8; 32] = Sha256::digest(font.bytes).into();
            if actual != font.sha256 {
                return Err(Failure("WATERMARK_FONT_CHANGED"));
            }
            let face = Face::from_slice(font.bytes, font.face_index)
                .ok_or(Failure("WATERMARK_FONT_INVALID"))?;
            if face.units_per_em() <= 0 {
                return Err(Failure("WATERMARK_FONT_INVALID"));
            }
            let strikes = crate::raster_sbix_watermark::SbixFont::from_face(
                &face,
                limits
                    .max_scratch_bytes
                    .checked_sub(strike_bytes)
                    .ok_or(Failure("TEXT_RASTER_LIMIT"))?,
                cancel,
            )?;
            if let Some(strikes) = &strikes {
                strike_bytes = strike_bytes
                    .checked_add(strikes.scratch_bytes()?)
                    .filter(|n| *n <= limits.max_scratch_bytes)
                    .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
            }
            let embedded = if strikes.is_none() {
                crate::raster_ebdt_watermark::EbdtFont::from_face(
                    &face,
                    limits
                        .max_scratch_bytes
                        .checked_sub(strike_bytes)
                        .ok_or(Failure("TEXT_RASTER_LIMIT"))?,
                    cancel,
                )?
            } else {
                None
            };
            if let Some(embedded) = &embedded {
                strike_bytes = strike_bytes
                    .checked_add(embedded.scratch_bytes()?)
                    .filter(|n| *n <= limits.max_scratch_bytes)
                    .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
            }
            ebdt.push(embedded);
            sbix.push(strikes);
            binding.update((font.identity.len() as u32).to_be_bytes());
            binding.update(font.identity.as_bytes());
            binding.update(font.face_index.to_be_bytes());
            binding.update(actual);
            faces.push(face);
        }
        Ok(Self {
            fonts,
            faces,
            sbix,
            ebdt,
            strike_bytes,
            binding: binding.finalize().into(),
        })
    }
    pub fn binding_sha256(&self) -> [u8; 32] {
        self.binding
    }
}
#[derive(Clone)]
struct Segment {
    range: Range<usize>,
    font: usize,
    script: Script,
}
struct Glyph {
    font: usize,
    id: u16,
    x: f64,
    y: f64,
}
pub struct TextWatermarkEvidence {
    pub font_pack_sha256: [u8; 32],
    pub text_sha256: [u8; 32],
    pub selected_font_indices: Vec<usize>,
    pub glyph_count: usize,
    pub advance: f64,
    pub baseline: f64,
}
/// XML1.0 character admission and SVG1.1 default whitespace processing. This is
/// text data, not an XML parser: literal &, <, > and quotes retain their glyphs.
fn svg_text(input: &str) -> Result<String> {
    let mut out = String::new();
    out.try_reserve(input.len())
        .map_err(|_| Failure("ALLOCATION_FAILED"))?;
    let mut chars = input.chars().peekable();
    let mut space = false;
    while let Some(mut c) = chars.next() {
        if !(c == '\t'
            || c == '\n'
            || c == '\r'
            || ('\u{20}'..='\u{d7ff}').contains(&c)
            || ('\u{e000}'..='\u{fffd}').contains(&c)
            || ('\u{10000}'..='\u{10ffff}').contains(&c))
        {
            return Err(Failure("WATERMARK_TEXT_XML_INVALID"));
        }
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            c = '\n';
        }
        if c == '\n' {
            continue;
        }
        if c == '\t' {
            c = ' ';
        }
        if c == ' ' {
            space = !out.is_empty();
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        out.push(c);
    }
    Ok(out)
}
fn non_rendering(c: char) -> bool {
    matches!(c as u32, 0xad | 0x34f | 0x61c | 0x115f..=0x1160 | 0x17b4..=0x17b5
        | 0x180b..=0x180f | 0x200b..=0x200f | 0x202a..=0x202e | 0x2060..=0x206f
        | 0x3164 | 0xfe00..=0xfe0f | 0xfeff | 0xffa0 | 0x1bca0..=0x1bca3
        | 0x1d173..=0x1d17a | 0xe0000..=0xe0fff)
}
fn concrete(script: Script) -> bool {
    !matches!(script, Script::Common | Script::Inherited | Script::Unknown)
}
fn segments(text: &str, range: Range<usize>, pack: &WatermarkFontPack<'_>) -> Result<Vec<Segment>> {
    let mut clusters = Vec::new();
    for (start, cluster) in text[range.clone()].grapheme_indices(true) {
        let script = cluster
            .chars()
            .map(|c| c.script())
            .find(|s| concrete(*s))
            .unwrap_or(Script::Common);
        let font = pack
            .faces
            .iter()
            .position(|face| {
                cluster
                    .chars()
                    .all(|c| non_rendering(c) || face.glyph_index(c).is_some())
            })
            .ok_or(Failure("WATERMARK_FONT_COVERAGE_REQUIRED"))?;
        clusters.push(Segment {
            range: range.start + start..range.start + start + cluster.len(),
            font,
            script,
        });
    }
    // Common and inherited clusters stay with a neighboring strong script;
    // extended grapheme clusters cannot split combining marks or ZWJ sequences.
    for i in 0..clusters.len() {
        if !concrete(clusters[i].script) {
            clusters[i].script = clusters[..i]
                .iter()
                .rev()
                .find(|s| concrete(s.script))
                .map(|s| s.script)
                .or_else(|| {
                    clusters[i + 1..]
                        .iter()
                        .find(|s| concrete(s.script))
                        .map(|s| s.script)
                })
                .unwrap_or(Script::Common);
        }
    }
    let mut out: Vec<Segment> = Vec::new();
    for segment in clusters {
        if let Some(last) = out.last_mut() {
            if last.font == segment.font
                && last.script == segment.script
                && last.range.end == segment.range.start
            {
                last.range.end = segment.range.end;
                continue;
            }
        }
        out.push(segment);
    }
    Ok(out)
}
struct Outline {
    commands: Vec<PathCommand>,
    factor: f32,
    max: usize,
    failed: bool,
}
impl Outline {
    fn point(&mut self, x: f32, y: f32) -> [i32; 2] {
        let x = x * self.factor;
        let y = y * self.factor;
        if !x.is_finite() || !y.is_finite() || x.abs() > 16_777_216.0 || y.abs() > 16_777_216.0 {
            self.failed = true;
            return [0, 0];
        }
        [x.round() as i32, y.round() as i32]
    }
    fn push(&mut self, command: PathCommand) {
        if self.commands.len() >= self.max || self.commands.try_reserve(1).is_err() {
            self.failed = true;
            return;
        }
        self.commands.push(command);
    }
}
impl OutlineBuilder for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        let p = self.point(x, y);
        self.push(PathCommand::Move(p));
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.point(x, y);
        self.push(PathCommand::Line(p));
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let a = self.point(x1, y1);
        let b = self.point(x, y);
        self.push(PathCommand::Quadratic(a, b));
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let a = self.point(x1, y1);
        let b = self.point(x2, y2);
        let c = self.point(x, y);
        self.push(PathCommand::Cubic(a, b, c));
    }
    fn close(&mut self) {
        self.push(PathCommand::Close);
    }
}
fn shape(
    layout: &TextWatermarkLayout,
    pack: &WatermarkFontPack<'_>,
    limits: TextRasterLimits,
    cancel: &AtomicBool,
) -> Result<(Vec<Glyph>, f64, Vec<usize>)> {
    let text = svg_text(&layout.text)?;
    if text.is_empty() {
        return Ok((Vec::new(), 0.0, Vec::new()));
    }
    let bidi = ParagraphBidiInfo::new(&text, Some(Level::ltr()));
    let (levels, runs) = bidi.visual_runs(0..text.len());
    let mut glyphs = Vec::new();
    let mut selected = Vec::new();
    let mut pen = 0.0;
    for run in runs {
        cancelled(cancel)?;
        let rtl = levels[run.start].is_rtl();
        let mut parts = segments(&text, run, pack)?;
        if rtl {
            parts.reverse();
        }
        for segment in parts {
            cancelled(cancel)?;
            let face = &pack.faces[segment.font];
            let mut buffer = UnicodeBuffer::new();
            // Surrounding context retains Arabic joining across script/font
            // itemization; only this item's codepoints become output glyphs.
            buffer.set_pre_context(&text[..segment.range.start]);
            buffer.set_post_context(&text[segment.range.end..]);
            for (byte, c) in text[segment.range.clone()].char_indices() {
                buffer.add(c, (segment.range.start + byte) as u32);
            }
            buffer.set_direction(if rtl {
                Direction::RightToLeft
            } else {
                Direction::LeftToRight
            });
            if let Some(script) = rustybuzz::Script::from_iso15924_tag(ttf_parser::Tag(
                segment.script.as_iso15924_tag(),
            )) {
                buffer.set_script(script);
            }
            buffer.guess_segment_properties();
            let shaped = rustybuzz::shape(face, &[], buffer);
            if glyphs
                .len()
                .checked_add(shaped.len())
                .is_none_or(|n| n > limits.max_glyphs)
            {
                return Err(Failure("TEXT_RASTER_LIMIT"));
            }
            glyphs
                .try_reserve(shaped.len())
                .map_err(|_| Failure("ALLOCATION_FAILED"))?;
            let scale = f64::from(layout.font_size) / f64::from(face.units_per_em());
            let mut y = 0.0;
            for (info, pos) in shaped.glyph_infos().iter().zip(shaped.glyph_positions()) {
                let id =
                    u16::try_from(info.glyph_id).map_err(|_| Failure("WATERMARK_GLYPH_INVALID"))?;
                // A shaping substitution to .notdef must not masquerade as
                // successful original-font coverage.
                if id == 0 {
                    return Err(Failure("WATERMARK_FONT_COVERAGE_REQUIRED"));
                }
                glyphs.push(Glyph {
                    font: segment.font,
                    id,
                    x: pen + f64::from(pos.x_offset) * scale,
                    y: y + f64::from(pos.y_offset) * scale,
                });
                pen += f64::from(pos.x_advance) * scale;
                y += f64::from(pos.y_advance) * scale;
            }
            if !selected.contains(&segment.font) {
                selected.push(segment.font);
            }
        }
    }
    if !pen.is_finite() || pen.abs() > 32000.0 {
        return Err(Failure("TEXT_RASTER_LIMIT"));
    }
    Ok((glyphs, pen, selected))
}

// Shared native outline coverage used by ordinary and color font paints.
pub(super) fn color_path_tile(
    commands: &[PathCommand],
    device: DeviceTransform,
    width: usize,
    height: usize,
    limits: TextRasterLimits,
    cancel: &AtomicBool,
) -> Result<wellfriend_glyph_raster::PathTile> {
    rasterize_path_tile_large_canvas(
        commands,
        device,
        width,
        height,
        PathLimits {
            max_pixels: limits.max_pixels.min(4 * 1024 * 1024 / 3),
            max_vertices: limits.max_outline_commands,
            max_cells: limits.max_cells_per_glyph,
        },
        cancel,
    )
    .map_err(|failure| match failure {
        wellfriend_glyph_raster::Failure::Cancelled => Failure("CANCELLED"),
        _ => Failure("WATERMARK_GLYPH_RASTER_FAILED"),
    })
}
pub(super) fn color_outline_tile(
    face: &ttf_parser::Face<'_>,
    glyph: ttf_parser::GlyphId,
    device: DeviceTransform,
    width: usize,
    height: usize,
    limits: TextRasterLimits,
    cancel: &AtomicBool,
) -> Result<wellfriend_glyph_raster::PathTile> {
    let mut outline = Outline {
        commands: Vec::new(),
        factor: 4096.0 / f32::from(face.units_per_em()),
        max: limits.max_outline_commands,
        failed: false,
    };
    let _bbox = face.outline_glyph(glyph, &mut outline);
    if outline.failed {
        return Err(Failure("WATERMARK_GLYPH_OUTLINE_LIMIT"));
    }
    color_path_tile(&outline.commands, device, width, height, limits, cancel)
}
/// Rasterizes real shaped outlines and embedded bitmap strikes and applies the
/// original text element opacity once to the complete painted text group.
/// Cairo hinting/gamma/color-font/native-platform parity remains unqualified.
pub fn rasterize_text_watermark(
    layout: &TextWatermarkLayout,
    pack: &WatermarkFontPack<'_>,
    limits: TextRasterLimits,
    cancel: &AtomicBool,
) -> Result<(RgbaImage, TextWatermarkEvidence)> {
    let limits = limits.validate()?;
    cancelled(cancel)?;
    let pixels = (layout.width as usize)
        .checked_mul(layout.height as usize)
        .filter(|n| *n <= limits.max_pixels)
        .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
    if layout.width == 0
        || layout.height == 0
        || layout.width > 20000
        || layout.height > 20000
        || !(10..=240).contains(&layout.font_size)
        || !layout.opacity.is_finite()
        || !(0.0..=1.0).contains(&layout.opacity)
        || layout.text.encode_utf16().count() > 160
        || pack.faces.is_empty()
    {
        return Err(Failure("INVALID_WATERMARK_TEXT_LAYOUT"));
    }
    let font_bytes = pack
        .fonts
        .iter()
        .try_fold(0usize, |sum, font| sum.checked_add(font.bytes.len()))
        .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
    // Budget premultiplied RGBA f64 plus byte output and conservative shaping,
    // outline/edge-cell/decoded strike and tile storage before allocations. Library internals
    // still require deferred whole-process resource proof.
    let scratch = pixels
        .checked_mul(36)
        .and_then(|n| n.checked_add(font_bytes))
        .and_then(|n| n.checked_add(pack.strike_bytes))
        .and_then(|n| n.checked_add(limits.max_glyphs.checked_mul(128)?))
        .and_then(|n| n.checked_add(limits.max_outline_commands.checked_mul(128)?))
        .and_then(|n| n.checked_add(limits.max_cells_per_glyph.checked_mul(64)?))
        .and_then(|n| n.checked_add(limits.max_pixels.min(4 * 1024 * 1024 / 3)))
        .filter(|n| *n <= limits.max_scratch_bytes)
        .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
    let remaining_scratch = limits.max_scratch_bytes - scratch;
    let (glyphs, advance, selected) = shape(layout, pack, limits, cancel)?;
    let primary = &pack.faces[0];
    let x_height = primary
        .x_height()
        .filter(|n| *n > 0)
        .map(f64::from)
        .or_else(|| {
            primary
                .glyph_index('x')
                .and_then(|id| primary.glyph_bounding_box(id))
                .map(|bounds| f64::from(bounds.y_max - bounds.y_min))
        })
        .ok_or(Failure("WATERMARK_FONT_BASELINE_REQUIRED"))?;
    let baseline = f64::from(layout.height) / 2.0
        + x_height * f64::from(layout.font_size) / f64::from(primary.units_per_em()) / 2.0;
    let left = (f64::from(layout.width) - advance) / 2.0;
    let mut surface = TextSurface::new(layout.width, layout.height, limits)?;
    let mut painted_outlines = 0usize;
    let mut remaining_color_work = 256 * 1024 * 1024usize;
    for glyph in &glyphs {
        cancelled(cancel)?;
        let face = &pack.faces[glyph.font];
        let glyph_id = ttf_parser::GlyphId(glyph.id);
        if face.is_color_glyph(glyph_id) {
            let count = crate::raster_color_watermark::paint_color_glyph(
                &mut surface,
                face,
                glyph_id,
                layout.color,
                layout.font_size,
                left + glyph.x,
                baseline - glyph.y,
                layout.width,
                layout.height,
                limits,
                remaining_scratch,
                limits.max_glyphs - painted_outlines,
                &mut remaining_color_work,
                cancel,
            )?;
            painted_outlines = painted_outlines
                .checked_add(count)
                .filter(|n| *n <= limits.max_glyphs)
                .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
            continue;
        }
        let layers = {
            if let Some(document) =
                crate::raster_svg_watermark::font_svg_document(face, glyph_id, cancel)?
            {
                crate::raster_svg_watermark::paint_svg_glyph(
                    &mut surface,
                    face,
                    glyph_id,
                    document,
                    layout.color,
                    layout.font_size,
                    left + glyph.x,
                    baseline - glyph.y,
                    layout.width,
                    layout.height,
                    limits,
                    remaining_scratch,
                    &mut remaining_color_work,
                    cancel,
                )?;
                continue;
            }
            let bitmap = if let Some(strikes) = &pack.sbix[glyph.font] {
                if strikes.overlay {
                    return Err(Failure("WATERMARK_SBIX_OUTLINE_OVERLAY_PENDING"));
                }
                strikes
                    .glyph(glyph_id, layout.font_size as u16, cancel)?
                    .map(crate::raster_ebdt_watermark::BitmapGlyph::Borrowed)
            } else if let Some(embedded) = &pack.ebdt[glyph.font] {
                embedded.glyph(
                    glyph_id,
                    layout.font_size as u16,
                    limits,
                    &mut remaining_color_work,
                    cancel,
                )?
            } else {
                None
            };
            if let Some(bitmap) = bitmap {
                if let Some(image) = bitmap.image() {
                    surface.bitmap(
                        image,
                        left + glyph.x,
                        baseline - glyph.y,
                        layout.font_size,
                        layout.color,
                        limits,
                        &mut remaining_color_work,
                        cancel,
                    )?;
                }
                continue;
            }
            vec![(
                glyph_id,
                ttf_parser::RgbaColor::new(layout.color[0], layout.color[1], layout.color[2], 255),
            )]
        };
        for (glyph_id, color) in layers {
            cancelled(cancel)?;
            painted_outlines = painted_outlines
                .checked_add(1)
                .filter(|n| *n <= limits.max_glyphs)
                .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
            let mut outline = Outline {
                commands: Vec::new(),
                factor: 4096.0 / face.units_per_em() as f32,
                max: limits.max_outline_commands,
                failed: false,
            };
            let bbox = face.outline_glyph(glyph_id, &mut outline);
            if outline.failed {
                return Err(Failure("WATERMARK_GLYPH_OUTLINE_LIMIT"));
            }
            if bbox.is_none() {
                // Empty outline glyphs (including spaces) paint no samples;
                // color-layer outlines and embedded strikes use their real paths.
                continue;
            }
            let em = layout.font_size as f32;
            let tile = rasterize_path_tile_large_canvas(
                &outline.commands,
                DeviceTransform([
                    em,
                    0.0,
                    0.0,
                    -em,
                    (left + glyph.x) as f32,
                    (baseline - glyph.y) as f32,
                ]),
                layout.width as usize,
                layout.height as usize,
                PathLimits {
                    max_pixels: limits.max_pixels.min(4 * 1024 * 1024 / 3),
                    max_vertices: limits.max_outline_commands,
                    max_cells: limits.max_cells_per_glyph,
                },
                cancel,
            )
            .map_err(|failure| match failure {
                wellfriend_glyph_raster::Failure::Cancelled => Failure("CANCELLED"),
                _ => Failure("WATERMARK_GLYPH_RASTER_FAILED"),
            })?;
            for row in 0..tile.mask.height {
                cancelled(cancel)?;
                for col in 0..tile.mask.width {
                    surface.mask(
                        tile.left + col,
                        tile.top + row,
                        tile.mask.samples[row * tile.mask.width + col],
                        [color.red, color.green, color.blue, color.alpha],
                    );
                }
            }
        }
    }
    cancelled(cancel)?;
    let image = surface.finish(layout.opacity, cancel)?;
    Ok((
        image,
        TextWatermarkEvidence {
            font_pack_sha256: pack.binding,
            text_sha256: Sha256::digest(layout.text.as_bytes()).into(),
            selected_font_indices: selected,
            glyph_count: glyphs.len(),
            advance,
            baseline,
        },
    ))
}
/// Complete text sample path: shape, rasterize, rotate transparently and fit via
/// the existing watermark geometry. Admission/publication remain Go-owned.
pub fn prepare_native_text_watermark(
    plan: &WatermarkPlan,
    pack: &WatermarkFontPack<'_>,
    limits: TextRasterLimits,
    cancel: &AtomicBool,
) -> Result<(PreparedWatermark, TextWatermarkEvidence)> {
    let layout = plan
        .text
        .as_ref()
        .ok_or(Failure("INVALID_WATERMARK_MODE"))?;
    let (pixels, evidence) = rasterize_text_watermark(layout, pack, limits, cancel)?;
    cancelled(cancel)?;
    let prepared = prepare_text_watermark(pixels, plan)?;
    cancelled(cancel)?;
    Ok((prepared, evidence))
}
