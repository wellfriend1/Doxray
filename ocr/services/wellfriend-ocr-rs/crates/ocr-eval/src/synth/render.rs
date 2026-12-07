//! Text and mark rendering onto coverage layers: rustybuzz shapes each
//! word, glyph outlines come from the font (ttf-parser, through rustybuzz),
//! and glyph-raster's anti-aliased path rasterizer draws them. Every glyph's
//! ink box is measured from the coverage it actually produced, so
//! ground-truth boxes are exact.

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;

use wellfriend_glyph_raster::{
    DeviceTransform, PathCommand, PathLimits, rasterize_path_tile_large_canvas,
};

use super::fonts::{FontLibrary, SynthFont};

/// `[x0, y0, x1, y1]` in pixels.
pub type Rect = [f64; 4];

pub fn union(a: Option<Rect>, b: Rect) -> Rect {
    match a {
        None => b,
        Some(a) => [
            a[0].min(b[0]),
            a[1].min(b[1]),
            a[2].max(b[2]),
            a[3].max(b[3]),
        ],
    }
}

/// Coverage at or above which a pixel counts as ground-truth ink: at least
/// half covered by a glyph (fainter anti-aliasing fringe is not ink).
pub const INK_COVERAGE: u8 = 128;

/// Two coverage layers (0 = paper, 255 = full ink): text, and marks
/// (ruling lines, checkbox frames and ticks).
pub struct Canvas {
    pub width: u32,
    pub height: u32,
    pub text: Vec<u8>,
    pub marks: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Layer {
    Text,
    Marks,
}

impl Canvas {
    pub fn new(width: u32, height: u32) -> Canvas {
        let n = width as usize * height as usize;
        Canvas {
            width,
            height,
            text: vec![0; n],
            marks: vec![0; n],
        }
    }

    fn layer(&mut self, l: Layer) -> &mut Vec<u8> {
        match l {
            Layer::Text => &mut self.text,
            Layer::Marks => &mut self.marks,
        }
    }

    /// A solid axis-aligned rectangle (pixel-aligned).
    pub fn fill_rect(&mut self, l: Layer, r: Rect) {
        let (w, h) = (self.width as i64, self.height as i64);
        let x0 = (r[0].round() as i64).clamp(0, w);
        let x1 = (r[2].round() as i64).clamp(0, w);
        let y0 = (r[1].round() as i64).clamp(0, h);
        let y1 = (r[3].round() as i64).clamp(0, h);
        let width = self.width as usize;
        let layer = self.layer(l);
        for y in y0..y1 {
            layer[y as usize * width + x0 as usize..y as usize * width + x1 as usize].fill(255);
        }
    }

    /// A thick straight stroke between two points.
    pub fn stroke(&mut self, l: Layer, a: (f64, f64), b: (f64, f64), width: f64) {
        let half = width / 2.0;
        let (minx, maxx) = (a.0.min(b.0) - half, a.0.max(b.0) + half);
        let (miny, maxy) = (a.1.min(b.1) - half, a.1.max(b.1) + half);
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len2 = (dx * dx + dy * dy).max(1e-9);
        let cw = self.width as usize;
        let (w, h) = (self.width as i64, self.height as i64);
        let layer = self.layer(l);
        for y in (miny.floor() as i64).max(0)..(maxy.ceil() as i64).min(h) {
            for x in (minx.floor() as i64).max(0)..(maxx.ceil() as i64).min(w) {
                let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
                let t = (((px - a.0) * dx + (py - a.1) * dy) / len2).clamp(0.0, 1.0);
                let d = (px - a.0 - t * dx).hypot(py - a.1 - t * dy);
                if d <= half {
                    layer[y as usize * cw + x as usize] = 255;
                }
            }
        }
    }

    /// The combined clean page: 255 - max(text, marks).
    pub fn gray(&self) -> Vec<u8> {
        self.text
            .iter()
            .zip(&self.marks)
            .map(|(&t, &m)| 255 - t.max(m))
            .collect()
    }
}

/// A glyph placed relative to the pen origin of its word.
#[derive(Clone, Copy, Debug)]
pub struct ShapedGlyph {
    pub glyph: u16,
    pub x: f64,
    pub y: f64,
    /// Byte offset of the cluster in the word.
    pub cluster: u32,
}

#[derive(Clone, Debug)]
pub struct Shaped {
    pub font: usize,
    pub size: f64,
    pub glyphs: Vec<ShapedGlyph>,
    pub advance: f64,
}

struct Collector {
    scale: f64,
    out: Vec<PathCommand>,
}

impl Collector {
    fn p(&self, x: f32, y: f32) -> [i32; 2] {
        [
            (x as f64 * self.scale).round() as i32,
            (y as f64 * self.scale).round() as i32,
        ]
    }
}

impl rustybuzz::ttf_parser::OutlineBuilder for Collector {
    fn move_to(&mut self, x: f32, y: f32) {
        let p = self.p(x, y);
        self.out.push(PathCommand::Move(p));
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.p(x, y);
        self.out.push(PathCommand::Line(p));
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let (a, b) = (self.p(x1, y1), self.p(x, y));
        self.out.push(PathCommand::Quadratic(a, b));
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let (a, b, c) = (self.p(x1, y1), self.p(x2, y2), self.p(x, y));
        self.out.push(PathCommand::Cubic(a, b, c));
    }
    fn close(&mut self) {
        self.out.push(PathCommand::Close);
    }
}

/// Shapes and draws text with the fonts of a library, caching outlines.
pub struct TextPainter<'a> {
    faces: Vec<rustybuzz::Face<'a>>,
    outlines: HashMap<(usize, u16), Vec<PathCommand>>,
}

impl<'a> TextPainter<'a> {
    pub fn new(lib: &'a FontLibrary) -> TextPainter<'a> {
        let faces = lib
            .fonts
            .iter()
            .filter_map(|f: &SynthFont| rustybuzz::Face::from_slice(&f.data, 0))
            .collect();
        TextPainter {
            faces,
            outlines: HashMap::new(),
        }
    }

    /// Shapes one run of text at `size` pixels per em.
    pub fn shape(&self, font: usize, text: &str, size: f64) -> Shaped {
        let face = &self.faces[font];
        let mut buf = rustybuzz::UnicodeBuffer::new();
        buf.push_str(text);
        buf.guess_segment_properties();
        let out = rustybuzz::shape(face, &[], buf);
        let scale = size / face.units_per_em() as f64;
        let mut pen = 0.0f64;
        let mut glyphs = Vec::with_capacity(out.len());
        for (info, pos) in out.glyph_infos().iter().zip(out.glyph_positions()) {
            glyphs.push(ShapedGlyph {
                glyph: info.glyph_id as u16,
                x: pen + pos.x_offset as f64 * scale,
                y: -(pos.y_offset as f64) * scale,
                cluster: info.cluster,
            });
            pen += pos.x_advance as f64 * scale;
        }
        Shaped {
            font,
            size,
            glyphs,
            advance: pen,
        }
    }

    fn outline(&mut self, font: usize, glyph: u16) -> &[PathCommand] {
        let faces = &self.faces;
        self.outlines.entry((font, glyph)).or_insert_with(|| {
            let face = &faces[font];
            let mut c = Collector {
                scale: 4096.0 / face.units_per_em() as f64,
                out: Vec::new(),
            };
            face.outline_glyph(rustybuzz::ttf_parser::GlyphId(glyph), &mut c);
            c.out
        })
    }

    /// Draws shaped text with its pen origin at (`x`, `baseline`) and
    /// returns each glyph's cluster with its measured ink box.
    pub fn draw(
        &mut self,
        canvas: &mut Canvas,
        shaped: &Shaped,
        x: f64,
        baseline: f64,
    ) -> Vec<(u32, Option<Rect>)> {
        let limits = PathLimits {
            max_pixels: 4 * 1024 * 1024 / 3,
            max_vertices: 4096,
            max_cells: 1 << 20,
        };
        let cancel = AtomicBool::new(false);
        let (cw, ch) = (canvas.width as usize, canvas.height as usize);
        let mut out = Vec::with_capacity(shaped.glyphs.len());
        for g in &shaped.glyphs {
            let commands = self.outline(shaped.font, g.glyph).to_vec();
            if commands.is_empty() {
                out.push((g.cluster, None));
                continue;
            }
            let s = shaped.size as f32;
            let t = DeviceTransform([s, 0.0, 0.0, -s, (x + g.x) as f32, (baseline + g.y) as f32]);
            let Ok(tile) = rasterize_path_tile_large_canvas(&commands, t, cw, ch, limits, &cancel)
            else {
                out.push((g.cluster, None));
                continue;
            };
            let mut ink: Option<Rect> = None;
            for ty in 0..tile.mask.height {
                for tx in 0..tile.mask.width {
                    let v = tile.mask.samples[ty * tile.mask.width + tx];
                    if v == 0 {
                        continue;
                    }
                    let (px, py) = (tile.left + tx, tile.top + ty);
                    let cell = &mut canvas.text[py * cw + px];
                    *cell = (*cell).max(v);
                    if v >= INK_COVERAGE {
                        ink = Some(union(
                            ink,
                            [px as f64, py as f64, px as f64 + 1.0, py as f64 + 1.0],
                        ));
                    }
                }
            }
            out.push((g.cluster, ink));
        }
        out
    }
}
