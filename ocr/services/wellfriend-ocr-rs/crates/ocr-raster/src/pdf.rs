//! PDF pages: rendering with hayro (the vendored pure-Rust rasterizer the
//! tools worker uses), page text with word boxes from the text layer, and a
//! text-only render for born-digital triage (architecture §6.1).
//!
//! Encrypted files are decrypted in memory with lopdf (the vendored
//! `lopdf-unlock`, as the tools worker does) using the supplied password or
//! the empty user password; owner-password-only files therefore open
//! freely. A wrong or missing password is `file_encrypted`.

use std::sync::Arc;

use hayro::hayro_interpret::font::Glyph;
use hayro::hayro_interpret::hayro_cmap::BfString;
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_interpret::{
    BlendMode, ClipPath, Context, Device, GlyphDrawMode, Image, InterpreterCache, Paint,
    PathDrawMode, SoftMask, interpret_page,
};
use hayro::hayro_syntax::Pdf;
use hayro::{RenderCache, RenderSettings};
use image::{GrayImage, RgbImage};
use kurbo::{Affine, BezPath, Point, Rect, Shape};
use ocr_core::{BoxN, NativeWord, OcrError, OcrErrorCode, OcrResult};

use crate::fonts::interpreter_settings;

/// Reference resolution for PDF pages (plan §6.1).
pub const REFERENCE_DPI: f32 = 300.0;
/// hayro takes 16-bit bitmap dimensions; the tools worker caps a side at 16,384.
const MAX_SIDE: f64 = 16_384.0;
/// Per-stream decode ceiling while loading an encrypted file with lopdf: the
/// same cap the renderer applies to every stream.
const LOAD_MAX_DECOMPRESSED: usize = hayro::hayro_syntax::MAX_DECODED_BYTES;

/// An open PDF.
pub struct PdfDocument {
    pdf: Pdf,
    /// Whether the file was encrypted on disk.
    pub was_encrypted: bool,
}

/// The text layer of one page.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PageText {
    /// Words in content-stream order with page-relative boxes.
    pub words: Vec<NativeWord>,
    /// Words joined by spaces, lines by newlines.
    pub text: String,
    /// Glyphs drawn (visible or not).
    pub glyphs: usize,
    /// Glyphs without a Unicode mapping.
    pub unmapped_glyphs: usize,
    /// Glyphs drawn invisibly (text render mode 3, typical of OCR layers).
    pub invisible_glyphs: usize,
}

fn encrypted_marker(bytes: &[u8]) -> bool {
    bytes.windows(8).any(|w| w == b"/Encrypt")
}

fn decrypt(bytes: &[u8], password: Option<&str>) -> OcrResult<Vec<u8>> {
    let options = lopdf::LoadOptions {
        password: password.filter(|p| !p.is_empty()).map(str::to_owned),
        filter: None,
        strict: false,
        max_decompressed_size: Some(LOAD_MAX_DECOMPRESSED),
    };
    let locked = || OcrError::new(OcrErrorCode::FileEncrypted, "password missing or wrong");
    let mut doc = match lopdf::Document::load_mem_with_options(bytes, options) {
        Ok(d) => d,
        Err(lopdf::Error::InvalidPassword) | Err(lopdf::Error::Decryption(_)) => {
            return Err(locked());
        }
        Err(e) => {
            return Err(OcrError::new(
                OcrErrorCode::FileCorrupt,
                format!("pdf: {e}"),
            ));
        }
    };
    let encrypted = doc.trailer.get(b"Encrypt").is_ok();
    if encrypted && doc.encryption_state.is_none() {
        return Err(locked());
    }
    if encrypted {
        if let Ok(id) = doc
            .trailer
            .get(b"Encrypt")
            .and_then(lopdf::Object::as_reference)
        {
            doc.objects.remove(&id);
        }
        doc.trailer.remove(b"Encrypt");
        doc.encryption_state = None;
    }
    let mut out = Vec::new();
    doc.save_to(&mut out)
        .map_err(|e| OcrError::new(OcrErrorCode::FileCorrupt, format!("pdf: {e}")))?;
    Ok(out)
}

impl PdfDocument {
    /// Opens a PDF from memory, decrypting it first when it is encrypted.
    pub fn open(bytes: &[u8], password: Option<&str>) -> OcrResult<PdfDocument> {
        let (data, was_encrypted) = if encrypted_marker(bytes) {
            let plain = decrypt(bytes, password)?;
            let changed = plain.len() != bytes.len() || plain != bytes;
            (plain, changed)
        } else {
            (bytes.to_vec(), false)
        };
        let pdf = Pdf::new(Arc::new(data)).map_err(|e| match e {
            hayro::hayro_syntax::LoadPdfError::Decryption(_) => {
                OcrError::new(OcrErrorCode::FileEncrypted, "password missing or wrong")
            }
            hayro::hayro_syntax::LoadPdfError::Invalid => {
                OcrError::new(OcrErrorCode::FileCorrupt, "pdf could not be parsed")
            }
        })?;
        if pdf.pages().is_empty() {
            return Err(OcrError::new(
                OcrErrorCode::FileCorrupt,
                "pdf has no readable pages",
            ));
        }
        Ok(PdfDocument { pdf, was_encrypted })
    }

    /// Pages that parsed (the real count, not the page tree's claim).
    pub fn page_count(&self) -> usize {
        self.pdf.pages().len()
    }

    fn page(&self, index: usize) -> OcrResult<&hayro::hayro_syntax::page::Page<'_>> {
        self.pdf
            .pages()
            .get(index)
            .ok_or_else(|| OcrError::new(OcrErrorCode::InternalError, format!("no page {index}")))
    }

    /// Displayed page size in points, after /Rotate and the crop box (0-based index).
    pub fn page_size_points(&self, index: usize) -> OcrResult<(f32, f32)> {
        Ok(self.page(index)?.render_dimensions())
    }

    /// The resolution to render a page at: `target_dpi`, lowered so the
    /// bitmap stays within `max_pixels` and 16,384 px a side.
    pub fn render_dpi(&self, index: usize, target_dpi: f32, max_pixels: u64) -> OcrResult<f32> {
        let (w, h) = self.page_size_points(index)?;
        let (w, h) = (w.max(1.0) as f64, h.max(1.0) as f64);
        let mut dpi = target_dpi as f64;
        let px = |d: f64| (w * d / 72.0) * (h * d / 72.0);
        if px(dpi) > max_pixels as f64 {
            dpi = 72.0 * (max_pixels as f64 / (w * h)).sqrt();
        }
        dpi = dpi.min(72.0 * MAX_SIDE / w.max(h));
        Ok(dpi as f32)
    }

    /// Renders a page (0-based) at `dpi` on white.
    pub fn render(&self, index: usize, dpi: f32) -> OcrResult<RgbImage> {
        let page = self.page(index)?;
        let (wp, hp) = page.render_dimensions();
        let scale = dpi as f64 / 72.0;
        // Ceil, ignoring float noise (792 pt at 300 dpi is exactly 3300 px).
        let (w, h) = (
            ((wp as f64 * scale - 1e-3).ceil()).max(1.0),
            ((hp as f64 * scale - 1e-3).ceil()).max(1.0),
        );
        if w > MAX_SIDE || h > MAX_SIDE {
            return Err(OcrError::new(
                OcrErrorCode::ImageTooLarge,
                format!("page renders to {w}x{h}"),
            ));
        }
        let settings = RenderSettings {
            x_scale: scale as f32,
            y_scale: scale as f32,
            width: Some(w as u16),
            height: Some(h as u16),
            bg_color: hayro::vello_cpu::color::palette::css::WHITE,
        };
        let cache = RenderCache::new();
        let pixmap = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            hayro::render(page, &cache, &interpreter_settings(), &settings)
        }))
        .map_err(|_| {
            OcrError::new(
                OcrErrorCode::FileCorrupt,
                format!("page {} could not be rendered", index + 1),
            )
        })?;
        let mut rgb = Vec::with_capacity(pixmap.width() as usize * pixmap.height() as usize * 3);
        for p in pixmap.data_as_u8_slice().chunks_exact(4) {
            // Premultiplied over white.
            let white = 255 - p[3];
            rgb.extend(p[..3].iter().map(|c| c.saturating_add(white)));
        }
        RgbImage::from_raw(pixmap.width() as u32, pixmap.height() as u32, rgb)
            .ok_or_else(|| OcrError::new(OcrErrorCode::InternalError, "bitmap size"))
    }

    /// Only the page's visible glyphs, black on white, at `width` x `height`
    /// (the size of a full render to compare with). Paths, images and
    /// invisible text are not drawn; clipping is ignored.
    pub fn render_text_only(&self, index: usize, width: u32, height: u32) -> OcrResult<GrayImage> {
        let page = self.page(index)?;
        let (wp, hp) = page.render_dimensions();
        let (w16, h16) = (
            u16::try_from(width)
                .map_err(|_| OcrError::new(OcrErrorCode::ImageTooLarge, "too wide"))?,
            u16::try_from(height)
                .map_err(|_| OcrError::new(OcrErrorCode::ImageTooLarge, "too tall"))?,
        );
        let initial = Affine::scale_non_uniform(
            width as f64 / wp.max(1.0) as f64,
            height as f64 / hp.max(1.0) as f64,
        ) * page.initial_transform(true).to_kurbo();
        let settings = interpreter_settings();
        let cache = InterpreterCache::new();
        let mut ctx = Context::new(
            initial,
            Rect::new(0.0, 0.0, width as f64, height as f64),
            &cache,
            page.xref(),
            settings,
        );
        let mut device = GlyphPainter {
            ctx: hayro::vello_cpu::RenderContext::new(w16, h16),
        };
        device
            .ctx
            .set_paint(hayro::vello_cpu::color::palette::css::BLACK);
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            interpret_page(page, &mut ctx, &mut device)
        }))
        .map_err(|_| {
            OcrError::new(
                OcrErrorCode::FileCorrupt,
                format!("page {} could not be interpreted", index + 1),
            )
        })?;
        let mut pixmap = hayro::vello_cpu::Pixmap::new(w16, h16);
        let mut resources = hayro::vello_cpu::Resources::default();
        device.ctx.render_to_pixmap(&mut resources, &mut pixmap);
        let data = pixmap
            .data_as_u8_slice()
            .chunks_exact(4)
            .map(|p| 255 - p[3])
            .collect();
        GrayImage::from_raw(width, height, data)
            .ok_or_else(|| OcrError::new(OcrErrorCode::InternalError, "bitmap size"))
    }

    /// The text layer of a page (0-based) with page-relative word boxes.
    pub fn page_text(&self, index: usize) -> OcrResult<PageText> {
        let page = self.page(index)?;
        let (wp, hp) = page.render_dimensions();
        let initial = page.initial_transform(true).to_kurbo();
        let settings = interpreter_settings();
        let cache = InterpreterCache::new();
        let mut ctx = Context::new(
            initial,
            Rect::new(0.0, 0.0, wp as f64, hp as f64),
            &cache,
            page.xref(),
            settings,
        );
        let mut collector = GlyphCollector::default();
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            interpret_page(page, &mut ctx, &mut collector)
        }))
        .map_err(|_| {
            OcrError::new(
                OcrErrorCode::FileCorrupt,
                format!("page {} could not be interpreted", index + 1),
            )
        })?;
        Ok(collector.into_page_text(wp as f64, hp as f64))
    }
}

/// Fills visible glyph outlines into a coverage canvas.
struct GlyphPainter {
    ctx: hayro::vello_cpu::RenderContext,
}

impl<'a> Device<'a> for GlyphPainter {
    fn set_soft_mask(&mut self, _: Option<SoftMask<'a>>) {}
    fn set_blend_mode(&mut self, _: BlendMode) {}
    fn draw_path(&mut self, _: &BezPath, _: Affine, _: &Paint<'a>, _: &PathDrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn draw_glyph(
        &mut self,
        glyph: &Glyph<'a>,
        transform: Affine,
        glyph_transform: Affine,
        paint: &Paint<'a>,
        mode: &GlyphDrawMode,
    ) {
        if matches!(mode, GlyphDrawMode::Invisible) {
            return;
        }
        match glyph {
            Glyph::Outline(g) => {
                self.ctx.set_transform(transform * glyph_transform);
                self.ctx.fill_path(&g.outline());
            }
            Glyph::Type3(g) => {
                // Type 3 glyphs are drawn by content streams; paint what they draw.
                let mut inner = Type3Painter { ctx: &mut self.ctx };
                g.interpret(&mut inner, transform, glyph_transform, paint);
            }
        }
    }
    fn draw_image(&mut self, _: Image<'a, '_>, _: Affine) {}
    fn pop_clip_path(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}

/// Inside a Type 3 glyph, paths are the glyph.
struct Type3Painter<'c> {
    ctx: &'c mut hayro::vello_cpu::RenderContext,
}

impl<'a> Device<'a> for Type3Painter<'_> {
    fn set_soft_mask(&mut self, _: Option<SoftMask<'a>>) {}
    fn set_blend_mode(&mut self, _: BlendMode) {}
    fn draw_path(&mut self, path: &BezPath, transform: Affine, _: &Paint<'a>, _: &PathDrawMode) {
        self.ctx.set_transform(transform);
        self.ctx.fill_path(path);
    }
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn draw_glyph(
        &mut self,
        _: &Glyph<'a>,
        _: Affine,
        _: Affine,
        _: &Paint<'a>,
        _: &GlyphDrawMode,
    ) {
    }
    fn draw_image(&mut self, _: Image<'a, '_>, _: Affine) {}
    fn pop_clip_path(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}

/// One glyph as the text layer drew it, in top-left page points.
#[derive(Clone, Debug)]
struct PlacedGlyph {
    text: String,
    /// Ink box (or the em box when the outline is empty or unknown).
    bbox: Rect,
    has_ink: bool,
    origin: Point,
    end: Point,
    /// Unit vector along the baseline and the font size in points.
    dir: (f64, f64),
    em: f64,
}

/// QF-4700 (security assessment 2026-11-10 WF-100): the most glyphs kept for
/// one page's text layer; further glyphs are counted but not placed (a dense
/// page holds tens of thousands).
pub const MAX_PAGE_GLYPHS: usize = 500_000;

#[derive(Default)]
struct GlyphCollector {
    glyphs: Vec<PlacedGlyph>,
    total: usize,
    unmapped: usize,
    invisible: usize,
}

impl<'a> Device<'a> for GlyphCollector {
    fn set_soft_mask(&mut self, _: Option<SoftMask<'a>>) {}
    fn set_blend_mode(&mut self, _: BlendMode) {}
    fn draw_path(&mut self, _: &BezPath, _: Affine, _: &Paint<'a>, _: &PathDrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn draw_glyph(
        &mut self,
        glyph: &Glyph<'a>,
        transform: Affine,
        glyph_transform: Affine,
        _: &Paint<'a>,
        mode: &GlyphDrawMode,
    ) {
        self.total += 1;
        if matches!(mode, GlyphDrawMode::Invisible) {
            self.invisible += 1;
        }
        if self.glyphs.len() >= MAX_PAGE_GLYPHS {
            return;
        }
        let text = match glyph.as_unicode() {
            Some(BfString::Char(c)) => c.to_string(),
            Some(BfString::String(s)) => s,
            None => {
                self.unmapped += 1;
                return;
            }
        };
        let t = transform * glyph_transform;
        let origin = t * Point::ORIGIN;
        let x_axis = t * Point::new(1000.0, 0.0);
        let y_axis = t * Point::new(0.0, 1000.0);
        let along = (x_axis.x - origin.x, x_axis.y - origin.y);
        let len = along.0.hypot(along.1).max(1e-9);
        let dir = (along.0 / len, along.1 / len);
        let em = (y_axis.x - origin.x).hypot(y_axis.y - origin.y).max(1e-6);
        let (bbox, has_ink, advance) = match glyph {
            Glyph::Outline(g) => {
                let outline = g.outline();
                let adv = g
                    .advance_width()
                    .map(|a| a as f64)
                    .filter(|a| *a > 0.0)
                    .unwrap_or(500.0);
                if outline.elements().is_empty() {
                    (
                        Rect::from_points(origin, t * Point::new(adv, 700.0)),
                        false,
                        adv,
                    )
                } else {
                    (t.transform_rect_bbox(outline.bounding_box()), true, adv)
                }
            }
            Glyph::Type3(_) => (
                Rect::from_points(origin, t * Point::new(600.0, 700.0)),
                true,
                600.0,
            ),
        };
        let end = t * Point::new(advance, 0.0);
        self.glyphs.push(PlacedGlyph {
            text,
            bbox,
            has_ink,
            origin,
            end,
            dir,
            em,
        });
    }
    fn draw_image(&mut self, _: Image<'a, '_>, _: Affine) {}
    fn pop_clip_path(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}

impl GlyphCollector {
    /// Groups glyphs into words: a break at whitespace, at a baseline
    /// change of more than 0.3 em, and at a gap (or a jump back) of more
    /// than 0.25 em along the baseline.
    fn into_page_text(self, page_w: f64, page_h: f64) -> PageText {
        struct Building {
            text: String,
            bbox: Option<Rect>,
            last: Option<PlacedGlyph>,
            new_line: bool,
        }
        let mut words: Vec<(NativeWord, bool)> = Vec::new();
        let mut cur = Building {
            text: String::new(),
            bbox: None,
            last: None,
            new_line: false,
        };
        let flush = |cur: &mut Building, words: &mut Vec<(NativeWord, bool)>| {
            if !cur.text.trim().is_empty() {
                let b = cur.bbox.unwrap_or_default();
                words.push((
                    NativeWord {
                        text: std::mem::take(&mut cur.text),
                        bbox: BoxN::new(
                            (b.x0 / page_w) as f32,
                            (b.y0 / page_h) as f32,
                            (b.x1 / page_w) as f32,
                            (b.y1 / page_h) as f32,
                        ),
                    },
                    cur.new_line,
                ));
            }
            cur.text.clear();
            cur.bbox = None;
            cur.new_line = false;
        };
        for g in self.glyphs {
            let mut line_break = false;
            let mut word_break = false;
            if let Some(prev) = &cur.last {
                let (dx, dy) = (g.origin.x - prev.end.x, g.origin.y - prev.end.y);
                let along = dx * prev.dir.0 + dy * prev.dir.1;
                let across = -dx * prev.dir.1 + dy * prev.dir.0;
                let em = prev.em.max(g.em);
                if across.abs() > 0.3 * em || along < -0.5 * em {
                    line_break = true;
                } else if along > 0.25 * em {
                    word_break = true;
                }
            }
            if line_break || word_break || g.text.chars().all(char::is_whitespace) {
                flush(&mut cur, &mut words);
            }
            if line_break {
                cur.new_line = true;
            }
            if !g.text.chars().all(char::is_whitespace) {
                if cur.text.is_empty() && words.is_empty() {
                    cur.new_line = false;
                }
                cur.text.push_str(&g.text);
                if g.has_ink {
                    cur.bbox = Some(cur.bbox.map_or(g.bbox, |b| b.union(g.bbox)));
                } else if cur.bbox.is_none() {
                    cur.bbox = Some(g.bbox);
                }
            }
            cur.last = Some(g);
        }
        flush(&mut cur, &mut words);
        let mut text = String::new();
        for (i, (w, new_line)) in words.iter().enumerate() {
            if i > 0 {
                text.push(if *new_line { '\n' } else { ' ' });
            }
            text.push_str(&w.text);
        }
        PageText {
            words: words.into_iter().map(|(w, _)| w).collect(),
            text,
            glyphs: self.total,
            unmapped_glyphs: self.unmapped,
            invisible_glyphs: self.invisible,
        }
    }
}
