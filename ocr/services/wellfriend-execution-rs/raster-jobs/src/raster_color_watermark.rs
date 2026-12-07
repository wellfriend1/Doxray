//! Native bounded COLR0/COLR1 paint scenes. Real held font outlines and palettes
//! feed the existing Rust rasterizer; no host font engine or process fallback.
//! COLR1 uses linear-light premultiplied color internally, converting back to
//! the encoded text-group surface once. Original platform fidelity is unproven.
use crate::raster_bitmap_watermark::TextSurface;
use crate::raster_color_graph;
use crate::raster_text_watermark::{color_outline_tile, color_path_tile};
use crate::{Failure, Result, TextRasterLimits};
use rustybuzz::ttf_parser::{
    self, Face, GlyphId, RgbaColor, Transform,
    colr::{CompositeMode as Mode, GradientExtend as Extend, Paint, Painter},
};
use std::{
    mem,
    sync::atomic::{AtomicBool, Ordering},
};
use wellfriend_glyph_raster::{DeviceTransform, PathCommand, PathMask, PathTile};

type Sample = [f64; 4];
fn invalid() -> Failure {
    Failure("WATERMARK_COLOR_GLYPH_INVALID")
}
fn cancelled(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(Failure("CANCELLED"))
    } else {
        Ok(())
    }
}
#[derive(Clone, Copy)]
struct Matrix([f64; 6]);
impl Matrix {
    fn then(self, rhs: Self) -> Result<Self> {
        let [a, b, c, d, e, f] = self.0;
        let [g, h, i, j, k, l] = rhs.0;
        let out = Self([
            a * g + c * h,
            b * g + d * h,
            a * i + c * j,
            b * i + d * j,
            a * k + c * l + e,
            b * k + d * l + f,
        ]);
        if out.0.iter().any(|v| !v.is_finite() || v.abs() > 1.0e9) {
            Err(invalid())
        } else {
            Ok(out)
        }
    }
    fn inverse(self) -> Option<Self> {
        let [a, b, c, d, e, f] = self.0;
        let det = a * d - b * c;
        if det == 0.0 || !det.is_finite() {
            return None;
        }
        let out = Self([
            d / det,
            -b / det,
            -c / det,
            a / det,
            (c * f - d * e) / det,
            (b * e - a * f) / det,
        ]);
        out.0.iter().all(|v| v.is_finite()).then_some(out)
    }
    fn point(self, x: f64, y: f64) -> [f64; 2] {
        let [a, b, c, d, e, f] = self.0;
        [a * x + c * y + e, b * x + d * y + f]
    }
    fn device(self, upem: u16) -> Result<Option<DeviceTransform>> {
        if self.inverse().is_none() {
            return Ok(None);
        }
        let mut out = self.0.map(|v| v as f32);
        for v in &mut out[..4] {
            *v *= f32::from(upem);
        }
        if out.iter().any(|v| !v.is_finite())
            || out[..4].iter().any(|v| v.abs() > 4096.0)
            || out[4..].iter().any(|v| v.abs() > 32000.0)
        {
            return Err(Failure("TEXT_RASTER_LIMIT"));
        }
        Ok(Some(DeviceTransform(out)))
    }
}
fn decode_srgb(c: f64) -> f64 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}
fn encode_srgb(c: f64) -> f64 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}
fn color(c: RgbaColor, linear: bool) -> Sample {
    let a = f64::from(c.alpha) / 255.0;
    let rgb = [c.red, c.green, c.blue].map(|v| f64::from(v) / 255.0);
    let rgb = if linear { rgb.map(decode_srgb) } else { rgb };
    [rgb[0] * a, rgb[1] * a, rgb[2] * a, a]
}
struct Stop {
    at: f64,
    color: Sample,
}
struct Line {
    stops: Vec<Stop>,
    extend: Extend,
}
impl Line {
    fn new(
        stops: impl Iterator<Item = ttf_parser::colr::ColorStop>,
        extend: Extend,
        linear: bool,
        limits: TextRasterLimits,
        cancel: &AtomicBool,
    ) -> Result<Self> {
        let mut out = Vec::new();
        for stop in stops {
            cancelled(cancel)?;
            if out.len() >= limits.max_glyphs || !stop.stop_offset.is_finite() {
                return Err(Failure("TEXT_RASTER_LIMIT"));
            }
            out.try_reserve(1)
                .map_err(|_| Failure("ALLOCATION_FAILED"))?;
            out.push(Stop {
                at: f64::from(stop.stop_offset),
                color: color(stop.color, linear),
            });
        }
        // Offset ties retain their actual font order, including variable stops.
        out.sort_by(|a, b| a.at.total_cmp(&b.at));
        Ok(Self { stops: out, extend })
    }
    fn sample(&self, mut t: f64) -> Sample {
        let Some(first) = self.stops.first() else {
            return [0.0; 4];
        };
        let last = &self.stops[self.stops.len() - 1];
        if self.stops.len() == 1 {
            return first.color;
        }
        let length = last.at - first.at;
        if length == 0.0 {
            return if self.extend != Extend::Pad {
                [0.0; 4]
            } else if t < first.at {
                first.color
            } else {
                last.color
            };
        }
        if !t.is_finite() {
            return if self.extend != Extend::Pad {
                [0.0; 4]
            } else if t.is_sign_negative() {
                first.color
            } else {
                last.color
            };
        }
        match self.extend {
            Extend::Pad => {}
            Extend::Repeat => {
                // Keep the finite defined interval itself; wrap only outside.
                if t < first.at || t > last.at {
                    let phase = (t - first.at).rem_euclid(length);
                    t = if phase == 0.0 && t > last.at {
                        last.at
                    } else {
                        first.at + phase
                    };
                }
            }
            Extend::Reflect => {
                let phase = (t - first.at).rem_euclid(length * 2.0);
                t = first.at
                    + if phase <= length {
                        phase
                    } else {
                        length * 2.0 - phase
                    };
            }
        }
        if t < first.at {
            return first.color;
        }
        if t >= last.at {
            return last.color;
        }
        // At a duplicate stop, the last font entry is used; immediately below
        // that offset interpolation ends at the first entry for that offset.
        let upper = self.stops.partition_point(|stop| stop.at <= t);
        let lower = &self.stops[upper - 1];
        let next = &self.stops[upper];
        let weight = (t - lower.at) / (next.at - lower.at);
        std::array::from_fn(|i| lower.color[i] * (1.0 - weight) + next.color[i] * weight)
    }
}
enum Shading {
    Solid(Sample),
    Linear {
        p0: [f64; 2],
        projection: [f64; 2],
        denominator: f64,
        line: Line,
    },
    Radial {
        c0: [f64; 2],
        delta: [f64; 2],
        r0: f64,
        dr: f64,
        line: Line,
    },
    Sweep {
        center: [f64; 2],
        start: f64,
        end: f64,
        line: Line,
    },
}
impl Shading {
    fn sample(&self, p: [f64; 2]) -> Sample {
        match self {
            Self::Solid(c) => *c,
            Self::Linear {
                p0,
                projection,
                denominator,
                line,
            } => {
                if *denominator == 0.0 {
                    return [0.0; 4];
                }
                let q = [p[0] - p0[0], p[1] - p0[1]];
                line.sample((q[0] * projection[1] - q[1] * projection[0]) / denominator)
            }
            Self::Radial {
                c0,
                delta,
                r0,
                dr,
                line,
            } => {
                let q = [p[0] - c0[0], p[1] - c0[1]];
                if *dr == 0.0 && (*r0 <= 0.0 || *delta == [0.0, 0.0]) {
                    return [0.0; 4];
                }
                let a = delta[0] * delta[0] + delta[1] * delta[1] - dr * dr;
                let b = -2.0 * (q[0] * delta[0] + q[1] * delta[1] + r0 * dr);
                let c = q[0] * q[0] + q[1] * q[1] - r0 * r0;
                let roots = if a == 0.0 {
                    if b == 0.0 {
                        return [0.0; 4];
                    }
                    [-c / b, f64::NEG_INFINITY]
                } else {
                    let discriminant = b * b - 4.0 * a * c;
                    if discriminant < 0.0 || !discriminant.is_finite() {
                        return [0.0; 4];
                    }
                    let root = discriminant.sqrt();
                    let q = -0.5 * (b + root.copysign(b));
                    if q == 0.0 {
                        [-b / (2.0 * a), f64::NEG_INFINITY]
                    } else {
                        [q / a, c / q]
                    }
                };
                let t = roots
                    .into_iter()
                    .filter(|t| t.is_finite() && r0 + dr * t > 0.0)
                    .max_by(f64::total_cmp);
                t.map_or([0.0; 4], |t| line.sample(t))
            }
            Self::Sweep {
                center,
                start,
                end,
                line,
            } => {
                let angle = (p[1] - center[1])
                    .atan2(p[0] - center[0])
                    .rem_euclid(std::f64::consts::TAU);
                if start == end {
                    if line.extend != Extend::Pad {
                        return [0.0; 4];
                    }
                    line.sample(if angle < *start {
                        f64::NEG_INFINITY
                    } else {
                        f64::INFINITY
                    })
                } else {
                    line.sample((angle - start) / (end - start))
                }
            }
        }
    }
}
fn over(source: Sample, dest: Sample) -> Sample {
    std::array::from_fn(|i| source[i] + dest[i] * (1.0 - source[3]))
}
fn lum(c: [f64; 3]) -> f64 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}
fn sat(c: [f64; 3]) -> f64 {
    c.into_iter().fold(f64::NEG_INFINITY, f64::max) - c.into_iter().fold(f64::INFINITY, f64::min)
}
fn set_lum(mut c: [f64; 3], l: f64) -> [f64; 3] {
    let delta = l - lum(c);
    c = c.map(|v| v + delta);
    let low = c.into_iter().fold(f64::INFINITY, f64::min);
    let high = c.into_iter().fold(f64::NEG_INFINITY, f64::max);
    if low < 0.0 {
        c = if l == low {
            [0.0; 3]
        } else {
            c.map(|v| l + (v - l) * l / (l - low))
        };
    }
    if high > 1.0 {
        c = if high == l {
            [1.0; 3]
        } else {
            c.map(|v| l + (v - l) * (1.0 - l) / (high - l))
        };
    }
    c.map(|v| v.clamp(0.0, 1.0))
}
fn set_sat(mut c: [f64; 3], s: f64) -> [f64; 3] {
    let mut indices = [0, 1, 2];
    indices.sort_by(|a, b| c[*a].total_cmp(&c[*b]));
    let [lo, mid, hi] = indices;
    if c[hi] > c[lo] {
        c[mid] = (c[mid] - c[lo]) * s / (c[hi] - c[lo]);
        c[hi] = s;
    } else {
        c[mid] = 0.0;
        c[hi] = 0.0;
    }
    c[lo] = 0.0;
    c
}
fn hard_light(b: f64, s: f64) -> f64 {
    if s <= 0.5 {
        2.0 * b * s
    } else {
        1.0 - 2.0 * (1.0 - b) * (1.0 - s)
    }
}
fn blend(mode: Mode, b: [f64; 3], s: [f64; 3]) -> [f64; 3] {
    match mode {
        Mode::Hue => set_lum(set_sat(s, sat(b)), lum(b)),
        Mode::Saturation => set_lum(set_sat(b, sat(s)), lum(b)),
        Mode::Color => set_lum(s, lum(b)),
        Mode::Luminosity => set_lum(b, lum(s)),
        _ => std::array::from_fn(|i| {
            let (b, s) = (b[i], s[i]);
            match mode {
                Mode::Screen => b + s - b * s,
                Mode::Overlay => hard_light(s, b),
                Mode::Darken => b.min(s),
                Mode::Lighten => b.max(s),
                Mode::ColorDodge => {
                    if b == 0.0 {
                        0.0
                    } else if s == 1.0 {
                        1.0
                    } else {
                        (b / (1.0 - s)).min(1.0)
                    }
                }
                Mode::ColorBurn => {
                    if b == 1.0 {
                        1.0
                    } else if s == 0.0 {
                        0.0
                    } else {
                        1.0 - ((1.0 - b) / s).min(1.0)
                    }
                }
                Mode::HardLight => hard_light(b, s),
                Mode::SoftLight => {
                    if s <= 0.5 {
                        b - (1.0 - 2.0 * s) * b * (1.0 - b)
                    } else {
                        let d = if b <= 0.25 {
                            ((16.0 * b - 12.0) * b + 4.0) * b
                        } else {
                            b.sqrt()
                        };
                        b + (2.0 * s - 1.0) * (d - b)
                    }
                }
                Mode::Difference => (b - s).abs(),
                Mode::Exclusion => b + s - 2.0 * b * s,
                Mode::Multiply => b * s,
                _ => s,
            }
        }),
    }
}
fn composite(mode: Mode, s: Sample, d: Sample) -> Sample {
    let (sa, da) = (s[3], d[3]);
    let factors = match mode {
        Mode::Clear => Some((0.0, 0.0)),
        Mode::Source => Some((1.0, 0.0)),
        Mode::Destination => Some((0.0, 1.0)),
        Mode::SourceOver => Some((1.0, 1.0 - sa)),
        Mode::DestinationOver => Some((1.0 - da, 1.0)),
        Mode::SourceIn => Some((da, 0.0)),
        Mode::DestinationIn => Some((0.0, sa)),
        Mode::SourceOut => Some((1.0 - da, 0.0)),
        Mode::DestinationOut => Some((0.0, 1.0 - sa)),
        Mode::SourceAtop => Some((da, 1.0 - sa)),
        Mode::DestinationAtop => Some((1.0 - da, sa)),
        Mode::Xor => Some((1.0 - da, 1.0 - sa)),
        Mode::Plus => return std::array::from_fn(|i| (s[i] + d[i]).min(1.0)),
        _ => None,
    };
    if let Some((fs, fd)) = factors {
        return std::array::from_fn(|i| s[i] * fs + d[i] * fd);
    }
    let sc = std::array::from_fn(|i| if sa == 0.0 { 0.0 } else { s[i] / sa });
    let dc = std::array::from_fn(|i| if da == 0.0 { 0.0 } else { d[i] / da });
    let mixed = blend(mode, dc, sc);
    [
        s[0] * (1.0 - da) + d[0] * (1.0 - sa) + mixed[0] * sa * da,
        s[1] * (1.0 - da) + d[1] * (1.0 - sa) + mixed[1] * sa * da,
        s[2] * (1.0 - da) + d[2] * (1.0 - sa) + mixed[2] * sa * da,
        sa + da - sa * da,
    ]
}
fn empty_tile() -> PathTile {
    PathTile {
        left: 0,
        top: 0,
        mask: PathMask {
            width: 0,
            height: 0,
            samples: Vec::new(),
        },
    }
}
fn coverage(tile: &PathTile, x: usize, y: usize) -> f64 {
    if x < tile.left
        || y < tile.top
        || x - tile.left >= tile.mask.width
        || y - tile.top >= tile.mask.height
    {
        0.0
    } else {
        f64::from(tile.mask.samples[(y - tile.top) * tile.mask.width + x - tile.left]) / 255.0
    }
}
fn intersection(mut rect: [usize; 4], tile: &PathTile) -> [usize; 4] {
    rect[0] = rect[0].max(tile.left);
    rect[1] = rect[1].max(tile.top);
    rect[2] = rect[2].min(tile.left + tile.mask.width);
    rect[3] = rect[3].min(tile.top + tile.mask.height);
    rect
}
struct Layer {
    samples: Vec<Sample>,
    mode: Mode,
    clip_start: usize,
    child_clip_start: usize,
    transform_depth: usize,
}
struct Scene<'a, 'f> {
    face: &'f Face<'a>,
    width: usize,
    height: usize,
    limits: TextRasterLimits,
    cancel: &'f AtomicBool,
    linear: bool,
    current: Matrix,
    transforms: Vec<Matrix>,
    clips: Vec<PathTile>,
    pending: Option<PathTile>,
    samples: Vec<Sample>,
    layers: Vec<Layer>,
    clip_start: usize,
    bytes: usize,
    maximum_bytes: usize,
    events: usize,
    paints: usize,
    outlines: usize,
    maximum_outlines: usize,
    work: usize,
    maximum_work: usize,
    failed: Option<Failure>,
    expected_gradient_stops: &'f [usize],
    gradient_index: usize,
}
impl Scene<'_, '_> {
    fn event(&mut self) -> Result<()> {
        cancelled(self.cancel)?;
        self.events = self
            .events
            .checked_add(1)
            .filter(|n| *n <= self.limits.max_glyphs.saturating_mul(32))
            .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
        Ok(())
    }
    fn reserve(&mut self, bytes: usize) -> Result<()> {
        self.bytes = self
            .bytes
            .checked_add(bytes)
            .filter(|n| *n <= self.maximum_bytes)
            .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
        Ok(())
    }
    fn release(&mut self, bytes: usize) {
        self.bytes = self.bytes.saturating_sub(bytes);
    }
    fn work(&mut self, count: usize) -> Result<()> {
        self.work = self
            .work
            .checked_add(count)
            .filter(|n| *n <= self.maximum_work)
            .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
        Ok(())
    }
    fn buffer(&mut self) -> Result<Vec<Sample>> {
        let count = self
            .width
            .checked_mul(self.height)
            .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
        self.reserve(count.checked_mul(32).ok_or(Failure("TEXT_RASTER_LIMIT"))?)?;
        let mut samples = Vec::new();
        samples
            .try_reserve_exact(count)
            .map_err(|_| Failure("ALLOCATION_FAILED"))?;
        samples.resize(count, [0.0; 4]);
        Ok(samples)
    }
    fn set_outline(&mut self, glyph: GlyphId) -> Result<()> {
        if self.pending.is_some() {
            return Err(invalid());
        }
        self.outlines = self
            .outlines
            .checked_add(1)
            .filter(|n| *n <= self.maximum_outlines)
            .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
        let tile = if let Some(device) = self.current.device(self.face.units_per_em())? {
            color_outline_tile(
                self.face,
                glyph,
                device,
                self.width,
                self.height,
                self.limits,
                self.cancel,
            )?
        } else {
            empty_tile()
        };
        self.reserve(tile.mask.samples.len())?;
        self.pending = Some(tile);
        Ok(())
    }
    fn clip_pending(&mut self) -> Result<()> {
        if self.clips.len() >= 64 {
            return Err(Failure("TEXT_RASTER_LIMIT"));
        }
        self.clips
            .try_reserve(1)
            .map_err(|_| Failure("ALLOCATION_FAILED"))?;
        self.clips.push(self.pending.take().ok_or_else(invalid)?);
        Ok(())
    }
    fn clip_box(&mut self, b: ttf_parser::colr::ClipBox) -> Result<()> {
        if self.pending.is_some()
            || [b.x_min, b.y_min, b.x_max, b.y_max]
                .iter()
                .any(|v| !v.is_finite())
        {
            return Err(invalid());
        }
        let tile = if b.x_min >= b.x_max || b.y_min >= b.y_max {
            empty_tile()
        } else if let Some(device) = self.current.device(self.face.units_per_em())? {
            let factor = 4096.0 / f32::from(self.face.units_per_em());
            let point = |x: f32, y: f32| -> Result<[i32; 2]> {
                let p = [x * factor, y * factor];
                if p.iter().any(|v| !v.is_finite() || v.abs() > 16_777_216.0) {
                    return Err(invalid());
                }
                Ok(p.map(|v| v.round() as i32))
            };
            let commands = [
                PathCommand::Move(point(b.x_min, b.y_min)?),
                PathCommand::Line(point(b.x_max, b.y_min)?),
                PathCommand::Line(point(b.x_max, b.y_max)?),
                PathCommand::Line(point(b.x_min, b.y_max)?),
                PathCommand::Close,
            ];
            color_path_tile(
                &commands,
                device,
                self.width,
                self.height,
                self.limits,
                self.cancel,
            )?
        } else {
            empty_tile()
        };
        self.reserve(tile.mask.samples.len())?;
        self.pending = Some(tile);
        self.clip_pending()
    }
    fn shading<'s>(&'s self, paint: Paint<'s>) -> Result<Shading> {
        let finite = match &paint {
            Paint::Solid(_) => true,
            Paint::LinearGradient(g) => [g.x0, g.y0, g.x1, g.y1, g.x2, g.y2]
                .iter()
                .all(|v| v.is_finite()),
            Paint::RadialGradient(g) => [g.x0, g.y0, g.x1, g.y1, g.r0, g.r1]
                .iter()
                .all(|v| v.is_finite()),
            Paint::SweepGradient(g) => [g.center_x, g.center_y, g.start_angle, g.end_angle]
                .iter()
                .all(|v| v.is_finite()),
        };
        if !finite {
            return Err(invalid());
        }
        let coords = self.face.variation_coordinates();
        Ok(match paint {
            Paint::Solid(c) => Shading::Solid(color(c, self.linear)),
            Paint::LinearGradient(g) => {
                let p0 = [f64::from(g.x0), f64::from(g.y0)];
                let axis = [f64::from(g.x1) - p0[0], f64::from(g.y1) - p0[1]];
                let projection = [f64::from(g.x2) - p0[0], f64::from(g.y2) - p0[1]];
                Shading::Linear {
                    p0,
                    projection,
                    denominator: axis[0] * projection[1] - axis[1] * projection[0],
                    line: Line::new(
                        g.stops(0, coords),
                        g.extend,
                        self.linear,
                        self.limits,
                        self.cancel,
                    )?,
                }
            }
            Paint::RadialGradient(g) => Shading::Radial {
                c0: [f64::from(g.x0), f64::from(g.y0)],
                delta: [
                    f64::from(g.x1) - f64::from(g.x0),
                    f64::from(g.y1) - f64::from(g.y0),
                ],
                r0: f64::from(g.r0),
                dr: f64::from(g.r1) - f64::from(g.r0),
                line: Line::new(
                    g.stops(0, coords),
                    g.extend,
                    self.linear,
                    self.limits,
                    self.cancel,
                )?,
            },
            Paint::SweepGradient(g) => Shading::Sweep {
                center: [f64::from(g.center_x), f64::from(g.center_y)],
                start: (f64::from(g.start_angle) + 1.0) * std::f64::consts::PI,
                end: (f64::from(g.end_angle) + 1.0) * std::f64::consts::PI,
                line: Line::new(
                    g.stops(0, coords),
                    g.extend,
                    self.linear,
                    self.limits,
                    self.cancel,
                )?,
            },
        })
    }
    fn paint_scene(&mut self, paint: Paint<'_>) -> Result<()> {
        self.paints = self
            .paints
            .checked_add(1)
            .filter(|n| *n <= self.limits.max_glyphs)
            .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
        let pending = self.pending.take();
        let result = self.paint_masked(paint, pending.as_ref());
        if let Some(tile) = pending {
            self.release(tile.mask.samples.len());
        }
        result
    }
    fn paint_masked(&mut self, paint: Paint<'_>, pending: Option<&PathTile>) -> Result<()> {
        let stop_bytes = if matches!(&paint, Paint::Solid(_)) {
            0
        } else {
            self.limits
                .max_glyphs
                .checked_mul(80)
                .ok_or(Failure("TEXT_RASTER_LIMIT"))?
        };
        self.reserve(stop_bytes)?;
        let shading = self.shading(paint)?;
        let gradient_count = match &shading {
            Shading::Solid(_) => None,
            Shading::Linear { line, .. }
            | Shading::Radial { line, .. }
            | Shading::Sweep { line, .. } => Some(line.stops.len()),
        };
        if let Some(count) = gradient_count {
            if self.expected_gradient_stops.get(self.gradient_index) != Some(&count) {
                return Err(invalid());
            }
            self.gradient_index += 1;
        }
        let Some(inverse) = self.current.inverse() else {
            self.release(stop_bytes);
            return Ok(());
        };
        // Stop storage and stable-sort scratch are bounded alongside live masks
        // and isolated surfaces; allocation caps do not assert process RSS.
        let mut rect = [0, 0, self.width, self.height];
        for tile in &self.clips {
            rect = intersection(rect, tile);
        }
        if let Some(tile) = pending {
            rect = intersection(rect, tile);
        }
        let count = rect[2]
            .saturating_sub(rect[0])
            .checked_mul(rect[3].saturating_sub(rect[1]))
            .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
        self.work(count.saturating_mul(self.clips.len().saturating_sub(self.clip_start) + 1))?;
        for y in rect[1]..rect[3] {
            cancelled(self.cancel)?;
            for x in rect[0]..rect[2] {
                let mut mask = pending.map_or(1.0, |tile| coverage(tile, x, y));
                for tile in &self.clips[self.clip_start..] {
                    mask *= coverage(tile, x, y);
                }
                let source = shading
                    .sample(inverse.point(x as f64 + 0.5, y as f64 + 0.5))
                    .map(|v| v * mask);
                if source.iter().any(|v| !v.is_finite()) {
                    return Err(invalid());
                }
                let at = y * self.width + x;
                self.samples[at] = over(source, self.samples[at]);
            }
        }
        self.release(stop_bytes);
        Ok(())
    }
    fn layer(&mut self, mode: Mode) -> Result<()> {
        if self.pending.is_some() || self.layers.len() >= 64 {
            return Err(invalid());
        }
        self.layers
            .try_reserve(1)
            .map_err(|_| Failure("ALLOCATION_FAILED"))?;
        let next = self.buffer()?;
        self.layers.push(Layer {
            samples: mem::replace(&mut self.samples, next),
            mode,
            clip_start: self.clip_start,
            child_clip_start: self.clips.len(),
            transform_depth: self.transforms.len(),
        });
        self.clip_start = self.clips.len();
        Ok(())
    }
    fn pop_layer_scene(&mut self) -> Result<()> {
        let mut parent = self.layers.pop().ok_or_else(invalid)?;
        if self.pending.is_some()
            || self.clips.len() != parent.child_clip_start
            || self.transforms.len() != parent.transform_depth
        {
            return Err(invalid());
        }
        self.work(
            self.samples
                .len()
                .saturating_mul(parent.child_clip_start - parent.clip_start + 1),
        )?;
        for y in 0..self.height {
            cancelled(self.cancel)?;
            for x in 0..self.width {
                let at = y * self.width + x;
                let mut mask = 1.0;
                for tile in &self.clips[parent.clip_start..parent.child_clip_start] {
                    mask *= coverage(tile, x, y);
                }
                let old = parent.samples[at];
                let mixed = composite(parent.mode, self.samples[at], old);
                parent.samples[at] =
                    std::array::from_fn(|i| mixed[i] * mask + old[i] * (1.0 - mask));
            }
        }
        self.release(self.samples.len() * 32);
        self.samples = parent.samples;
        self.clip_start = parent.clip_start;
        Ok(())
    }
    fn transform(&mut self, t: Transform) -> Result<()> {
        if self.pending.is_some() || self.transforms.len() >= 64 {
            return Err(invalid());
        }
        self.transforms
            .try_reserve(1)
            .map_err(|_| Failure("ALLOCATION_FAILED"))?;
        let next = self
            .current
            .then(Matrix([t.a, t.b, t.c, t.d, t.e, t.f].map(f64::from)))?;
        self.transforms.push(self.current);
        self.current = next;
        Ok(())
    }
    fn call(&mut self, f: impl FnOnce(&mut Self) -> Result<()>) {
        if self.failed.is_some() {
            return;
        }
        if let Err(failure) = self.event().and_then(|_| f(self)) {
            self.failed = Some(failure);
        }
    }
}
impl<'a> Painter<'a> for Scene<'a, '_> {
    fn outline_glyph(&mut self, glyph: GlyphId) {
        self.call(|s| s.set_outline(glyph));
    }
    fn paint(&mut self, paint: Paint<'a>) {
        self.call(|s| s.paint_scene(paint));
    }
    fn push_clip(&mut self) {
        self.call(Self::clip_pending);
    }
    fn push_clip_box(&mut self, b: ttf_parser::colr::ClipBox) {
        self.call(|s| s.clip_box(b));
    }
    fn pop_clip(&mut self) {
        self.call(|s| {
            if s.clips.len() <= s.clip_start {
                return Err(invalid());
            }
            let tile = s.clips.pop().ok_or_else(invalid)?;
            s.release(tile.mask.samples.len());
            Ok(())
        });
    }
    fn push_layer(&mut self, mode: Mode) {
        self.call(|s| s.layer(mode));
    }
    fn pop_layer(&mut self) {
        self.call(Self::pop_layer_scene);
    }
    fn push_transform(&mut self, t: Transform) {
        self.call(|s| s.transform(t));
    }
    fn pop_transform(&mut self) {
        self.call(|s| {
            s.current = s.transforms.pop().ok_or_else(invalid)?;
            Ok(())
        });
    }
}
/// Paints one real color glyph into the text element group. Reported work is
/// charged against the complete text invocation, not reset for each glyph.
pub(super) fn paint_color_glyph(
    surface: &mut TextSurface,
    face: &Face<'_>,
    glyph: GlyphId,
    foreground: [u8; 3],
    font_size: u32,
    left: f64,
    baseline: f64,
    width: u32,
    height: u32,
    limits: TextRasterLimits,
    remaining_scratch: usize,
    remaining_outlines: usize,
    remaining_work: &mut usize,
    cancel: &AtomicBool,
) -> Result<usize> {
    cancelled(cancel)?;
    let graph = raster_color_graph::validate(face, glyph, limits, cancel)?;
    let scale = f64::from(font_size) / f64::from(face.units_per_em());
    if [left, baseline, scale].iter().any(|v| !v.is_finite()) || scale <= 0.0 {
        return Err(invalid());
    }
    let mut scene = Scene {
        face,
        width: width as usize,
        height: height as usize,
        limits,
        cancel,
        linear: graph.version_one,
        current: Matrix([scale, 0.0, 0.0, -scale, left, baseline]),
        transforms: Vec::new(),
        clips: Vec::new(),
        pending: None,
        samples: Vec::new(),
        layers: Vec::new(),
        clip_start: 0,
        bytes: 0,
        maximum_bytes: remaining_scratch,
        events: 0,
        paints: 0,
        outlines: 0,
        maximum_outlines: remaining_outlines,
        work: 0,
        maximum_work: *remaining_work,
        failed: None,
        expected_gradient_stops: &graph.gradient_stops,
        gradient_index: 0,
    };
    scene.samples = scene.buffer()?;
    let result = face.paint_color_glyph(
        glyph,
        0,
        RgbaColor::new(foreground[0], foreground[1], foreground[2], 255),
        &mut scene,
    );
    if let Some(failure) = scene.failed {
        return Err(failure);
    }
    if result.is_none()
        || scene.pending.is_some()
        || !scene.layers.is_empty()
        || !scene.clips.is_empty()
        || !scene.transforms.is_empty()
        || scene.paints != graph.paints
        || scene.gradient_index != graph.gradient_stops.len()
    {
        return Err(invalid());
    }
    if scene.outlines > remaining_outlines {
        return Err(Failure("TEXT_RASTER_LIMIT"));
    }
    scene.work(scene.samples.len())?;
    for y in 0..scene.height {
        cancelled(cancel)?;
        for x in 0..scene.width {
            let mut sample = scene.samples[y * scene.width + x];
            let alpha = sample[3].clamp(0.0, 1.0);
            if scene.linear && alpha > 0.0 {
                for c in &mut sample[..3] {
                    *c = encode_srgb(*c / alpha) * alpha;
                }
            }
            sample[3] = alpha;
            surface.over(x, y, sample);
        }
    }
    *remaining_work -= scene.work;
    Ok(scene.outlines)
}
