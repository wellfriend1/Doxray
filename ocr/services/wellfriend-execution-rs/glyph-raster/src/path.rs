//! Native large-glyph path execution. Inputs are nominal-64 26.6 coordinates.
//! AGG 2.3 curve/clipping arithmetic follows PDFium chromium/7891 exactly.
// Copyright (C) 2002-2005 Maxim Shemanarev (http://www.antigrain.com).
// Permission to copy, use, modify, sell and distribute this software is
// granted provided this copyright notice appears in all copies.
// This software is provided "as is" without express or implied warranty,
// and with no claim as to its suitability for any purpose.
use crate::{Failure, Result, check_cancelled};
use agg_rust::{
    rasterizer_scanline_aa::{RasterizerScanlineAa, Scanline},
    scanline_u::ScanlineU8,
};
use std::sync::atomic::AtomicBool;

#[derive(Clone, Copy, Debug)]
pub enum PathCommand {
    Move([i32; 2]),
    Line([i32; 2]),
    Quadratic([i32; 2], [i32; 2]),
    Cubic([i32; 2], [i32; 2], [i32; 2]),
    Close,
}
/// Em-to-device transform, evaluated with the original float32 arithmetic.
#[derive(Clone, Copy)]
pub struct DeviceTransform(pub [f32; 6]);
#[derive(Clone, Copy)]
pub struct PathLimits {
    pub max_pixels: usize,
    /// Both flattened and clipped vertices; at most 4096 to bound winding sums.
    pub max_vertices: usize,
    /// Conservative sum of edge Manhattan lengths plus endpoint cells.
    pub max_cells: usize,
}
pub struct PathMask {
    pub width: usize,
    pub height: usize,
    pub samples: Vec<u8>,
}
/// A bounded glyph mask located within the original page clipping bounds.
pub struct PathTile {
    pub left: usize,
    pub top: usize,
    pub mask: PathMask,
}
#[derive(Clone, Copy)]
enum Vertex {
    Move([i32; 2]),
    Line([i32; 2]),
    Close,
}
fn push(out: &mut Vec<Vertex>, value: Vertex, limits: PathLimits) -> Result<()> {
    if out.len() >= limits.max_vertices {
        return Err(Failure::RasterLimit);
    }
    out.try_reserve(1).map_err(|_| Failure::Allocation)?;
    out.push(value);
    Ok(())
}
fn point(p: [i32; 2], t: DeviceTransform) -> Result<[f32; 2]> {
    if p.iter().any(|v| i64::from(*v).abs() > 16 * 1024 * 1024) {
        return Err(Failure::OutlineLimit);
    }
    let [x, y] = p.map(|v| v as f32 / 4096.0);
    let [a, b, c, d, e, f] = t.0;
    Ok([
        (x * a + y * c + e).clamp(-32000.0, 32000.0),
        (x * b + y * d + f).clamp(-32000.0, 32000.0),
    ])
}
fn quant(p: [f32; 2]) -> [i32; 2] {
    p.map(|v| (v * 256.0) as i32)
}
fn mid(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
    [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0]
}
fn curve(
    p: [[f32; 2]; 4],
    level: u32,
    out: &mut Vec<Vertex>,
    limits: PathLimits,
    cancel: &AtomicBool,
) -> Result<()> {
    check_cancelled(cancel)?;
    if level > 16 {
        return Ok(());
    }
    let [a, b, c, d] = p;
    let ab = mid(a, b);
    let bc = mid(b, c);
    let cd = mid(c, d);
    let abc = mid(ab, bc);
    let bcd = mid(bc, cd);
    let all = mid(abc, bcd);
    let dx = d[0] - a[0];
    let dy = d[1] - a[1];
    let d2 = ((b[0] - d[0]) * dy - (b[1] - d[1]) * dx).abs();
    let d3 = ((c[0] - d[0]) * dy - (c[1] - d[1]) * dx).abs();
    let tolerance = 0.25 * (dx * dx + dy * dy);
    let accepted = match u8::from(d2 > 1e-30) * 2 + u8::from(d3 > 1e-30) {
        0 => {
            if (a[0] + c[0] - b[0] - b[0]).abs()
                + (a[1] + c[1] - b[1] - b[1]).abs()
                + (b[0] + d[0] - c[0] - c[0]).abs()
                + (b[1] + d[1] - c[1] - c[1]).abs()
                <= 4.0
            {
                Some(all)
            } else {
                None
            }
        }
        1 => {
            if d3 * d3 <= tolerance {
                Some(bc)
            } else {
                None
            }
        }
        2 => {
            if d2 * d2 <= tolerance {
                Some(bc)
            } else {
                None
            }
        }
        _ => {
            if (d2 + d3) * (d2 + d3) <= tolerance {
                Some(bc)
            } else {
                None
            }
        }
    };
    if let Some(p) = accepted {
        return push(out, Vertex::Line(quant(p)), limits);
    }
    curve([a, ab, abc, all], level + 1, out, limits, cancel)?;
    curve([all, bcd, cd, d], level + 1, out, limits, cancel)
}
fn flatten(
    commands: &[PathCommand],
    t: DeviceTransform,
    limits: PathLimits,
    cancel: &AtomicBool,
) -> Result<Vec<Vertex>> {
    let mut out = Vec::new();
    let mut current = None;
    if commands.len() > limits.max_vertices {
        return Err(Failure::OutlineLimit);
    }
    for cmd in commands {
        check_cancelled(cancel)?;
        match *cmd {
            PathCommand::Move(p) => {
                if current.is_some() {
                    push(&mut out, Vertex::Close, limits)?;
                }
                push(&mut out, Vertex::Move(quant(point(p, t)?)), limits)?;
                current = Some(p);
            }
            PathCommand::Line(p) => {
                if current.is_none() {
                    return Err(Failure::GlyphInvalid);
                }
                push(&mut out, Vertex::Line(quant(point(p, t)?)), limits)?;
                current = Some(p);
            }
            PathCommand::Close => {
                if current.take().is_some() {
                    push(&mut out, Vertex::Close, limits)?;
                }
            }
            PathCommand::Quadratic(control, to) => {
                let from = current.ok_or(Failure::GlyphInvalid)?;
                let a = std::array::from_fn(|i| {
                    (i64::from(from[i]) + (i64::from(control[i]) - i64::from(from[i])) * 2 / 3)
                        as i32
                });
                let b = std::array::from_fn(|i| {
                    (i64::from(control[i]) + (i64::from(to[i]) - i64::from(control[i])) / 3) as i32
                });
                let p = [point(from, t)?, point(a, t)?, point(b, t)?, point(to, t)?];
                push(&mut out, Vertex::Line(quant(p[0])), limits)?;
                curve(p, 0, &mut out, limits, cancel)?;
                push(&mut out, Vertex::Line(quant(p[3])), limits)?;
                current = Some(to);
            }
            PathCommand::Cubic(a, b, to) => {
                let from = current.ok_or(Failure::GlyphInvalid)?;
                let p = [point(from, t)?, point(a, t)?, point(b, t)?, point(to, t)?];
                push(&mut out, Vertex::Line(quant(p[0])), limits)?;
                curve(p, 0, &mut out, limits, cancel)?;
                push(&mut out, Vertex::Line(quant(p[3])), limits)?;
                current = Some(to);
            }
        }
    }
    if current.is_some() {
        push(&mut out, Vertex::Close, limits)?;
    }
    Ok(out)
}
fn flags(p: [i32; 2], b: [i32; 2]) -> u8 {
    u8::from(p[0] > b[0])
        + u8::from(p[1] > b[1]) * 2
        + u8::from(p[0] < 0) * 4
        + u8::from(p[1] < 0) * 8
}
fn liang(from: [i32; 2], to: [i32; 2], b: [i32; 2]) -> Vec<[i32; 2]> {
    let [x1, y1] = from.map(|v| v as f32);
    let [x2, y2] = to.map(|v| v as f32);
    let mut dx = x2 - x1;
    let mut dy = y2 - y1;
    let mut out = Vec::new();
    if dx == 0.0 {
        dx = if x1 > 0.0 { -1e-30 } else { 1e-30 };
    }
    let (xin, xout) = if dx > 0.0 {
        (0.0, b[0] as f32)
    } else {
        (b[0] as f32, 0.0)
    };
    let tinx = (xin - x1) / dx;
    if dy == 0.0 {
        dy = if y1 > 0.0 { -1e-30 } else { 1e-30 };
    }
    let (yin, yout) = if dy > 0.0 {
        (0.0, b[1] as f32)
    } else {
        (b[1] as f32, 0.0)
    };
    let tiny = (yin - y1) / dy;
    let (tin1, tin2) = if tinx < tiny {
        (tinx, tiny)
    } else {
        (tiny, tinx)
    };
    if tin1 <= 1.0 {
        if tin1 > 0.0 {
            out.push([xin as i32, yin as i32]);
        }
        if tin2 <= 1.0 {
            let toutx = (xout - x1) / dx;
            let touty = (yout - y1) / dy;
            let tout1 = if toutx < touty { toutx } else { touty };
            if tin2 > 0.0 || tout1 > 0.0 {
                if tin2 <= tout1 {
                    if tin2 > 0.0 {
                        out.push(if tinx > tiny {
                            [xin as i32, (y1 + dy * tinx) as i32]
                        } else {
                            [(x1 + dx * tiny) as i32, yin as i32]
                        });
                    }
                    out.push(if tout1 < 1.0 {
                        if toutx < touty {
                            [xout as i32, (y1 + dy * toutx) as i32]
                        } else {
                            [(x1 + dx * touty) as i32, yout as i32]
                        }
                    } else {
                        to
                    });
                } else {
                    out.push(if tinx > tiny {
                        [xin as i32, yout as i32]
                    } else {
                        [xout as i32, yin as i32]
                    });
                }
            }
        }
    }
    out
}
struct Clipper {
    out: Vec<Vertex>,
    prev: [i32; 2],
    start: [i32; 2],
    active: bool,
    bounds: [i32; 2],
    limits: PathLimits,
}
impl Clipper {
    fn segment(&mut self, to: [i32; 2]) -> Result<()> {
        let f1 = flags(self.prev, self.bounds);
        let f2 = flags(to, self.bounds);
        let points = if f1 == f2 {
            if f2 == 0 { vec![to] } else { Vec::new() }
        } else {
            liang(self.prev, to, self.bounds)
        };
        for p in points {
            push(
                &mut self.out,
                if self.active {
                    Vertex::Line(p)
                } else {
                    Vertex::Move(p)
                },
                self.limits,
            )?;
            self.active = true;
        }
        self.prev = to;
        Ok(())
    }
    fn close(&mut self) -> Result<()> {
        if self.active {
            self.segment(self.start)?;
            push(&mut self.out, Vertex::Close, self.limits)?;
            self.active = false;
        }
        Ok(())
    }
}
fn clip(
    vertices: Vec<Vertex>,
    bounds: [i32; 2],
    limits: PathLimits,
    cancel: &AtomicBool,
) -> Result<Vec<Vertex>> {
    let mut c = Clipper {
        out: Vec::new(),
        prev: [0, 0],
        start: [0, 0],
        active: false,
        bounds,
        limits,
    };
    for v in vertices {
        check_cancelled(cancel)?;
        match v {
            Vertex::Move(p) => {
                c.close()?;
                c.prev = p;
                c.start = p;
                if flags(p, bounds) == 0 {
                    push(&mut c.out, Vertex::Move(p), limits)?;
                    c.active = true;
                }
            }
            Vertex::Line(p) => c.segment(p)?,
            Vertex::Close => c.close()?,
        }
    }
    c.close()?;
    Ok(c.out)
}
fn cell_budget(vertices: &[Vertex], limits: PathLimits) -> Result<()> {
    let mut prev = [0, 0];
    let mut start = [0, 0];
    let mut total = 0usize;
    for v in vertices {
        let to = match *v {
            Vertex::Move(p) => {
                prev = p;
                start = p;
                continue;
            }
            Vertex::Line(p) => p,
            Vertex::Close => start,
        };
        let length = prev
            .into_iter()
            .zip(to)
            .map(|(a, b)| i64::from(a).abs_diff(i64::from(b)).div_ceil(256))
            .sum::<u64>();
        total = total
            .checked_add(usize::try_from(length + 2).map_err(|_| Failure::RasterLimit)?)
            .ok_or(Failure::RasterLimit)?;
        if total > limits.max_cells {
            return Err(Failure::RasterLimit);
        }
        prev = to;
    }
    Ok(())
}
/// Raw non-zero-winding path coverage, without bitmap gamma or font fallback.
pub fn rasterize_path(
    commands: &[PathCommand],
    transform: DeviceTransform,
    width: usize,
    height: usize,
    limits: PathLimits,
    cancel: &AtomicBool,
) -> Result<PathMask> {
    check_cancelled(cancel)?;
    if width == 0
        || height == 0
        || width > 16384
        || height > 16384
        || limits.max_pixels == 0
        || limits.max_pixels > 4 * 1024 * 1024 / 3
        || limits.max_vertices == 0
        || limits.max_vertices > 4096
        || limits.max_cells == 0
        || limits.max_cells > 1024 * 1024
    {
        return Err(Failure::RasterLimit);
    }
    if transform.0.iter().any(|v| !v.is_finite())
        || transform.0[..4].iter().any(|v| v.abs() > 4096.0)
        || transform.0[4..].iter().any(|v| v.abs() > 32000.0)
        || transform.0[0] * transform.0[3] == transform.0[1] * transform.0[2]
    {
        return Err(Failure::TransformInvalid);
    }
    let pixels = width
        .checked_mul(height)
        .filter(|v| *v <= limits.max_pixels)
        .ok_or(Failure::RasterLimit)?;
    let path = clip(
        flatten(commands, transform, limits, cancel)?,
        [width as i32 * 256, height as i32 * 256],
        limits,
        cancel,
    )?;
    cell_budget(&path, limits)?;
    check_cancelled(cancel)?;
    let mut samples = Vec::new();
    samples
        .try_reserve_exact(pixels)
        .map_err(|_| Failure::Allocation)?;
    samples.resize(pixels, 0);
    let mut ras = RasterizerScanlineAa::new();
    for v in path {
        check_cancelled(cancel)?;
        match v {
            Vertex::Move([x, y]) => ras.move_to(x, y),
            Vertex::Line([x, y]) => ras.line_to(x, y),
            Vertex::Close => ras.close_polygon(),
        }
    }
    if ras.rewind_scanlines() {
        let mut line = ScanlineU8::new();
        line.reset(ras.min_x(), ras.max_x());
        while ras.sweep_scanline(&mut line) {
            check_cancelled(cancel)?;
            let y = line.y();
            if y < 0 || y >= height as i32 {
                continue;
            }
            for span in line.begin() {
                for i in 0..span.len as usize {
                    let x = span.x + i as i32;
                    if x >= 0 && x < width as i32 {
                        samples[y as usize * width + x as usize] =
                            line.covers()[span.cover_offset + i];
                    }
                }
            }
        }
    }
    Ok(PathMask {
        width,
        height,
        samples,
    })
}

/// Clip in original page coordinates, then allocate only the occupied glyph
/// rectangle. Raster coordinates remain global, preserving coverage at edges.
pub fn rasterize_path_tile(
    commands: &[PathCommand],
    transform: DeviceTransform,
    width: usize,
    height: usize,
    limits: PathLimits,
    cancel: &AtomicBool,
) -> Result<PathTile> {
    check_cancelled(cancel)?;
    if width > 16384 || height > 16384 {
        return Err(Failure::RasterLimit);
    }
    rasterize_path_tile_large_canvas(commands, transform, width, height, limits, cancel)
}

/// The original image watermark admits a 20000-pixel text canvas. Allocate
/// only the occupied tile with the same finite sample/edge/curve/matrix caps;
/// this does not enlarge the existing PDF tile API or full mask allocation.
pub fn rasterize_path_tile_large_canvas(
    commands: &[PathCommand],
    transform: DeviceTransform,
    width: usize,
    height: usize,
    limits: PathLimits,
    cancel: &AtomicBool,
) -> Result<PathTile> {
    check_cancelled(cancel)?;
    if width == 0
        || height == 0
        || width > 20000
        || height > 20000
        || limits.max_pixels == 0
        || limits.max_pixels > 4 * 1024 * 1024 / 3
        || limits.max_vertices == 0
        || limits.max_vertices > 4096
        || limits.max_cells == 0
        || limits.max_cells > 1024 * 1024
    {
        return Err(Failure::RasterLimit);
    }
    if transform.0.iter().any(|v| !v.is_finite())
        || transform.0[..4].iter().any(|v| v.abs() > 4096.0)
        || transform.0[4..].iter().any(|v| v.abs() > 32000.0)
        || transform.0[0] * transform.0[3] == transform.0[1] * transform.0[2]
    {
        return Err(Failure::TransformInvalid);
    }
    let path = clip(
        flatten(commands, transform, limits, cancel)?,
        [width as i32 * 256, height as i32 * 256],
        limits,
        cancel,
    )?;
    cell_budget(&path, limits)?;
    let mut min = [i32::MAX; 2];
    let mut max = [i32::MIN; 2];
    for v in &path {
        if let Vertex::Move(p) | Vertex::Line(p) = v {
            for i in 0..2 {
                min[i] = min[i].min(p[i]);
                max[i] = max[i].max(p[i]);
            }
        }
    }
    let left = (min[0] >> 8).clamp(0, width as i32) as usize;
    let top = (min[1] >> 8).clamp(0, height as i32) as usize;
    let right = ((i64::from(max[0]) + 255) >> 8).clamp(0, width as i64) as usize;
    let bottom = ((i64::from(max[1]) + 255) >> 8).clamp(0, height as i64) as usize;
    let (tile_width, tile_height) = (right.saturating_sub(left), bottom.saturating_sub(top));
    let pixels = tile_width
        .checked_mul(tile_height)
        .filter(|n| *n <= limits.max_pixels)
        .ok_or(Failure::RasterLimit)?;
    let mut samples = Vec::new();
    samples
        .try_reserve_exact(pixels)
        .map_err(|_| Failure::Allocation)?;
    samples.resize(pixels, 0);
    if pixels > 0 {
        let mut raster = RasterizerScanlineAa::new();
        for v in path {
            check_cancelled(cancel)?;
            match v {
                Vertex::Move([x, y]) => raster.move_to(x, y),
                Vertex::Line([x, y]) => raster.line_to(x, y),
                Vertex::Close => raster.close_polygon(),
            }
        }
        if raster.rewind_scanlines() {
            let mut line = ScanlineU8::new();
            line.reset(raster.min_x(), raster.max_x());
            while raster.sweep_scanline(&mut line) {
                check_cancelled(cancel)?;
                let y = line.y();
                if y < top as i32 || y >= bottom as i32 {
                    continue;
                }
                for span in line.begin() {
                    for i in 0..span.len as usize {
                        let x = span.x + i as i32;
                        if x >= left as i32 && x < right as i32 {
                            samples[(y as usize - top) * tile_width + x as usize - left] =
                                line.covers()[span.cover_offset + i];
                        }
                    }
                }
            }
        }
    }
    Ok(PathTile {
        left,
        top,
        mask: PathMask {
            width: tile_width,
            height: tile_height,
            samples,
        },
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    fn limits() -> PathLimits {
        PathLimits {
            max_pixels: 256,
            max_vertices: 4096,
            max_cells: 65536,
        }
    }
    fn rectangle() -> [PathCommand; 5] {
        [
            PathCommand::Move([0, 0]),
            PathCommand::Line([8192, 0]),
            PathCommand::Line([8192, 8192]),
            PathCommand::Line([0, 8192]),
            PathCommand::Close,
        ]
    }
    #[test]
    fn path_coverage_clipping_and_winding() {
        let mask = rasterize_path(
            &rectangle(),
            DeviceTransform([1.0, 0.0, 0.0, 1.0, -1.0, -1.0]),
            4,
            4,
            limits(),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(
            mask.samples,
            vec![255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        let mut hole = rectangle().to_vec();
        hole.extend([
            PathCommand::Move([0, 0]),
            PathCommand::Line([0, 8192]),
            PathCommand::Line([8192, 8192]),
            PathCommand::Line([8192, 0]),
            PathCommand::Close,
        ]);
        assert_eq!(
            rasterize_path(
                &hole,
                DeviceTransform([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]),
                4,
                4,
                limits(),
                &AtomicBool::new(false)
            )
            .unwrap()
            .samples,
            vec![0; 16]
        );
    }
    #[test]
    fn path_refuses_invalid_input_and_budgets() {
        let t = DeviceTransform([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        let cancel = AtomicBool::new(false);
        assert!(matches!(
            rasterize_path(
                &rectangle(),
                t,
                4,
                4,
                PathLimits {
                    max_cells: 1,
                    ..limits()
                },
                &cancel
            ),
            Err(Failure::RasterLimit)
        ));
        assert!(matches!(
            rasterize_path(
                &rectangle(),
                t,
                4,
                4,
                PathLimits {
                    max_pixels: 1,
                    ..limits()
                },
                &cancel
            ),
            Err(Failure::RasterLimit)
        ));
        assert!(matches!(
            rasterize_path(
                &rectangle(),
                t,
                4,
                4,
                PathLimits {
                    max_vertices: 1,
                    ..limits()
                },
                &cancel
            ),
            Err(Failure::OutlineLimit)
        ));
        assert!(matches!(
            rasterize_path(
                &rectangle(),
                DeviceTransform([f32::NAN, 0.0, 0.0, 1.0, 0.0, 0.0]),
                4,
                4,
                limits(),
                &cancel
            ),
            Err(Failure::TransformInvalid)
        ));
        assert!(matches!(
            rasterize_path(&[PathCommand::Line([0, 0])], t, 4, 4, limits(), &cancel),
            Err(Failure::GlyphInvalid)
        ));
        assert!(matches!(
            rasterize_path(&rectangle(), t, 4, 4, limits(), &AtomicBool::new(true)),
            Err(Failure::Cancelled)
        ));
    }
}
