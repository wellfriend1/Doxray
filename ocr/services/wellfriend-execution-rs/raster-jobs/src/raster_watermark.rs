//! In-memory native watermark execution. Trusted callers supply owned source
//! bytes and an actual native text raster; this API cannot admit jobs or READY.
use crate::{Failure, Result, codec, options, raster_geometry, raster_samples, resize};
use image::{Rgba, RgbaImage};
use serde_json::{Map, Value, json};

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum WatermarkMode {
    Image,
    Text,
}
#[derive(Clone, Copy)]
pub enum WatermarkArithmetic {
    RgbaFloat,
    ScalarDouble,
}
pub struct TextWatermarkLayout {
    pub text: String,
    pub width: u32,
    pub height: u32,
    pub font_size: u32,
    pub color: [u8; 3],
    pub opacity: f64,
}
pub struct WatermarkPlan {
    pub mode: WatermarkMode,
    pub width: u32,
    pub height: u32,
    pub format: String,
    pub quality: u8,
    pub background: [u8; 3],
    pub text: Option<TextWatermarkLayout>,
    position: String,
    position_mode: String,
    x_percent: f64,
    y_percent: f64,
    opacity: u32,
    margin: u32,
    scale: u32,
    tiled: bool,
    tile_spacing: u32,
    rotation: i32,
}
fn rounded(value: f64) -> f64 {
    (value + 0.5).floor()
}
fn integer(params: &Map<String, Value>, key: &str, fallback: f64, min: f64, max: f64) -> f64 {
    options::integer(params.get(key), fallback).clamp(min, max)
}
pub fn watermark_plan(
    params: &Map<String, Value>,
    width: u32,
    height: u32,
    input_format: &str,
) -> Result<WatermarkPlan> {
    if width == 0
        || height == 0
        || width > 20000
        || height > 20000
        || u64::from(width) * u64::from(height) > 100_000_000
    {
        return Err(Failure("IMAGE_TOO_LARGE"));
    }
    let mode = match options::string(params.get("mode"), "text").as_str() {
        "image" => WatermarkMode::Image,
        "text" => WatermarkMode::Text,
        _ => return Err(Failure("INVALID_WATERMARK_MODE")),
    };
    let opacity = integer(params, "opacity", 45.0, 1.0, 100.0) as u32;
    let margin = integer(params, "margin", 24.0, 0.0, 2000.0) as u32;
    let scale = integer(params, "scale", 18.0, 5.0, 100.0) as u32;
    let format = options::output_format(params, input_format);
    let text = if mode == WatermarkMode::Text {
        let text = options::string(params.get("text"), "");
        // JavaScript length counts UTF16 code units, including surrogate pairs.
        let length = text.encode_utf16().count();
        if length == 0 || length > 160 {
            return Err(Failure("WATERMARK_TEXT_REQUIRED"));
        }
        let font_size = integer(
            params,
            "fontSize",
            rounded(f64::from(width) * f64::from(scale) / 420.0).max(18.0),
            10.0,
            240.0,
        );
        let padding_x = rounded(font_size * 0.65);
        let padding_y = rounded(font_size * 0.5);
        let w = rounded(length as f64 * font_size * 0.62 + padding_x * 2.0)
            .clamp(1.0, (f64::from(width) - f64::from(margin) * 2.0).max(1.0));
        let h = rounded(font_size * 1.55 + padding_y * 2.0)
            .clamp(1.0, (f64::from(height) - f64::from(margin) * 2.0).max(1.0));
        let mut color = Map::new();
        color.insert(
            "background".into(),
            params
                .get("color")
                .filter(|v| !v.is_null())
                .cloned()
                .unwrap_or(json!("#101511")),
        );
        Some(TextWatermarkLayout {
            text,
            width: w as u32,
            height: h as u32,
            font_size: font_size as u32,
            color: options::background(&color),
            opacity: f64::from(opacity) / 100.0,
        })
    } else {
        None
    };
    Ok(WatermarkPlan {
        mode,
        width,
        height,
        quality: options::quality(params, &format, if format == "avif" { 55 } else { 85 }),
        format,
        background: options::background(params),
        text,
        position: options::string(params.get("position"), "bottom-right"),
        position_mode: options::string(params.get("positionMode"), ""),
        x_percent: options::float(params.get("xPercent"), f64::NAN),
        y_percent: options::float(params.get("yPercent"), f64::NAN),
        opacity,
        margin,
        scale,
        tiled: options::string(params.get("pattern"), "single") == "tile"
            || options::string(params.get("tile"), "false").to_lowercase() == "true",
        tile_spacing: integer(params, "tileSpacing", 180.0, 40.0, 1000.0) as u32,
        rotation: integer(params, "rotation", 0.0, -180.0, 180.0) as i32,
    })
}
pub struct PreparedWatermark {
    pixels: RgbaImage,
    scaled: bool,
    /// QF-3681: the unturned mark (length along it, height across it) in the
    /// prepared overlay's pixels, which the tile lattice steps by.
    mark: (f64, f64),
}
impl PreparedWatermark {
    // Worker evidence is produced from the actual prepared samples. Callers do
    // not get mutable access or authority to substitute a claimed overlay.
    pub(crate) fn pixels(&self) -> &RgbaImage {
        &self.pixels
    }
    pub(crate) fn scaled(&self) -> bool {
        self.scaled
    }
    /// The unturned mark size (length, height) the tiles step by.
    pub fn mark(&self) -> (f64, f64) {
        self.mark
    }
}
fn width_plan(width: u32, height: u32, target: u32) -> Result<resize::Plan> {
    let h = rounded(f64::from(height) * f64::from(target) / f64::from(width)).max(1.0);
    if h > 20000.0 || f64::from(target) * h > 100_000_000.0 {
        return Err(Failure("IMAGE_TOO_LARGE"));
    }
    Ok(resize::Plan {
        width: target,
        height: h as u32,
        mode: "pixels".into(),
        fit: "fill".into(),
        kernel: "lanczos3".into(),
        warnings: Vec::new(),
    })
}
/// `inner`: the mark before it was turned; `pixels`: the turned mark.
fn fit(mut pixels: RgbaImage, inner: (u32, u32), plan: &WatermarkPlan) -> Result<PreparedWatermark> {
    let turned = pixels.dimensions();
    let scaled = pixels.width() > plan.width || pixels.height() > plan.height;
    if scaled {
        let params =
            json!({"width":plan.width,"height":plan.height,"fit":"inside","noEnlarge":false});
        let resize = resize::plan(params.as_object().unwrap(), pixels.width(), pixels.height())?;
        pixels = resize::execute(&pixels, &resize)?;
    }
    let mark = mark_size(inner, turned, pixels.dimensions(), plan.rotation);
    Ok(PreparedWatermark { pixels, scaled, mark })
}
/// QF-3681: the unturned mark in the prepared overlay's pixels. A quarter
/// turn is the overlay itself (sides swapped for 90 and 270 degrees, so tiles
/// there are the old grid exactly); any other turn is the unturned mark
/// scaled as the turned box was scaled to fit. tools-go
/// `rasterWatermarkMarkSize` and the preview's `rasterMarkSize` mirror it.
pub fn mark_size(inner: (u32, u32), turned: (u32, u32), fitted: (u32, u32), rotation: i32) -> (f64, f64) {
    if rotation.rem_euclid(90) == 0 {
        let (w, h) = (f64::from(fitted.0), f64::from(fitted.1));
        return if rotation.rem_euclid(180) == 0 { (w, h) } else { (h, w) };
    }
    let k = (f64::from(fitted.0) / f64::from(turned.0)).min(f64::from(fitted.1) / f64::from(turned.1));
    (f64::from(inner.0) * k, f64::from(inner.1) * k)
}
fn opacity(pixels: &mut RgbaImage, percent: u32) {
    if percent == 100 {
        return;
    }
    // The original uniform-alpha create input is a double matrix. Keep that
    // precision through dest-in and unpremultiply before the PNG unsigned cast.
    let mask = f64::from(percent) / 100.0;
    for pixel in pixels.pixels_mut() {
        let alpha = f64::from(pixel[3]) / 255.0;
        let result_alpha = mask * alpha;
        for channel in 0..3 {
            let mut color = f64::from(pixel[channel]) / 255.0 * alpha;
            if alpha != 0.0 {
                color *= result_alpha / alpha;
            }
            color = if result_alpha == 0.0 {
                0.0
            } else {
                color / result_alpha
            };
            pixel[channel] = (color * 255.0).clamp(0.0, 255.0) as u8;
        }
        pixel[3] = (result_alpha * 255.0).clamp(0.0, 255.0) as u8;
    }
}
pub fn prepare_image_watermark(bytes: &[u8], plan: &WatermarkPlan) -> Result<PreparedWatermark> {
    if plan.mode != WatermarkMode::Image {
        return Err(Failure("INVALID_WATERMARK_MODE"));
    }
    if bytes.is_empty() {
        return Err(Failure("INVALID_IMAGE"));
    }
    if bytes.len() as u64 > crate::MAX_INPUT {
        return Err(Failure("IMAGE_TOO_LARGE"));
    }
    let decoded = codec::decode(bytes, true)?;
    let target = rounded(f64::from(plan.width) * f64::from(plan.scale) / 100.0)
        .clamp(1.0, f64::from(plan.width)) as u32;
    let resize = width_plan(decoded.width, decoded.height, target)?;
    let inner = (resize.width, resize.height);
    let mut pixels = if let Some(wide) = decoded.wide_pixels {
        let wide = resize::execute16(&wide, &resize, decoded.has_alpha)?;
        let wide = if plan.rotation != 0 {
            raster_geometry::rotate_overlay16(&wide, f64::from(plan.rotation))?
        } else {
            wide
        };
        raster_samples::narrow(&wide)
    } else {
        let pixels = resize::execute(&decoded.pixels, &resize)?;
        if plan.rotation != 0 {
            raster_geometry::rotate_overlay8(&pixels, f64::from(plan.rotation))?
        } else {
            pixels
        }
    };
    opacity(&mut pixels, plan.opacity);
    fit(pixels, inner, plan)
}
// A native text engine must rasterize the original Arial/sans-serif bold700,
// middle anchor/baseline layout with trusted font bytes and baked SVG opacity.
// This is an explicit unfinished receiving boundary, with no system/CLI proxy.
pub fn prepare_text_watermark(
    pixels: RgbaImage,
    plan: &WatermarkPlan,
) -> Result<PreparedWatermark> {
    let text = plan
        .text
        .as_ref()
        .ok_or(Failure("INVALID_WATERMARK_MODE"))?;
    if pixels.dimensions() != (text.width, text.height) {
        return Err(Failure("INVALID_NATIVE_OUTPUT"));
    }
    let pixels = if plan.rotation != 0 {
        raster_geometry::rotate_overlay8(&pixels, f64::from(plan.rotation))?
    } else {
        pixels
    };
    fit(pixels, (text.width, text.height), plan)
}
struct Placement {
    left: u32,
    top: u32,
    x_percent: f64,
    y_percent: f64,
}
fn placement(plan: &WatermarkPlan, width: u32, height: u32) -> Placement {
    let w = f64::from(plan.width);
    let h = f64::from(plan.height);
    let ow = f64::from(width);
    let oh = f64::from(height);
    let m = f64::from(plan.margin);
    let max_x = (w - ow).max(0.0);
    let max_y = (h - oh).max(0.0);
    let custom = plan.x_percent.is_finite()
        && plan.y_percent.is_finite()
        && (plan.position_mode == "custom" || plan.position_mode != "preset");
    if custom {
        let x = plan.x_percent.clamp(0.0, 100.0);
        let y = plan.y_percent.clamp(0.0, 100.0);
        return Placement {
            left: rounded(x / 100.0 * w - ow / 2.0).clamp(0.0, max_x) as u32,
            top: rounded(y / 100.0 * h - oh / 2.0).clamp(0.0, max_y) as u32,
            x_percent: rounded(x * 10.0) / 10.0,
            y_percent: rounded(y * 10.0) / 10.0,
        };
    }
    let cx = rounded((w - ow) / 2.0);
    let cy = rounded((h - oh) / 2.0);
    let r = w - ow - m;
    let b = h - oh - m;
    let (x, y) = match plan.position.as_str() {
        "top-left" => (m, m),
        "top-center" => (cx, m),
        "top-right" => (r, m),
        "center-left" => (m, cy),
        "center" => (cx, cy),
        "center-right" => (r, cy),
        "bottom-left" => (m, b),
        "bottom-center" => (cx, b),
        _ => (r, b),
    };
    let left = x.clamp(0.0, max_x);
    let top = y.clamp(0.0, max_y);
    Placement {
        left: left as u32,
        top: top as u32,
        x_percent: rounded((left + ow / 2.0) / w.max(1.0) * 1000.0) / 10.0,
        y_percent: rounded((top + oh / 2.0) / h.max(1.0) * 1000.0) / 10.0,
    }
}
fn positions(
    plan: &WatermarkPlan,
    overlay: &PreparedWatermark,
    placement: &Placement,
) -> Result<Vec<(i64, i64)>> {
    if !plan.tiled {
        return Ok(vec![(i64::from(placement.left), i64::from(placement.top))]);
    }
    let (mark_w, mark_h) = overlay.mark;
    let out = tile_positions(
        (plan.width, plan.height),
        overlay.pixels.dimensions(),
        (mark_w, mark_h),
        plan.rotation,
        f64::from(plan.tile_spacing),
        MAX_TILES,
    )?;
    if out.is_empty() {
        return Ok(vec![(i64::from(placement.left), i64::from(placement.top))]);
    }
    Ok(out)
}
/// The most tiles one image takes (`TILE_TOO_DENSE` beyond).
pub const MAX_TILES: usize = 400;
/// How far (px) a mark must reach into the image to be drawn and counted.
const REACH: f64 = 1e-6;
/// sin and cos of a clockwise turn in degrees, exact right angles snapped
/// (document-jobs `overlay_geometry::turn`).
pub fn turn(rotation: f64) -> (f64, f64) {
    let radians = rotation * std::f64::consts::PI / 180.0;
    let snap = |value: f64| {
        if value.abs() < 1e-9 {
            0.0
        } else if (1.0 - value.abs()).abs() < 1e-9 {
            value.signum()
        } else {
            value
        }
    };
    (snap(radians.sin()), snap(radians.cos()))
}
/// QF-3681: the centres (image pixels from the top-left) of a tiled mark
/// `mark` (unturned length, height) turned `rotation` degrees clockwise, its
/// turned overlay `boxed` (w, h) on an `image` (w, h). The lattice runs along
/// the mark's own axes, u = (cos, sin) along it and v = (-sin, cos) across it
/// (y down), through the first box's centre: one mark length plus `spacing`
/// along it, one mark height plus `spacing` across it, so neighbours are
/// exactly `spacing` apart at every angle and no two marks overlap. At a
/// quarter turn it is the old box grid. Only marks whose turned rectangle
/// reaches into the image are listed, row by row (across), then along;
/// more than `max` is `TILE_TOO_DENSE`. tools-go `rasterTileCentres` and the
/// preview's `rasterTileCentres` mirror it operation for operation.
pub fn tile_centres(
    image: (u32, u32),
    boxed: (u32, u32),
    mark: (f64, f64),
    rotation: i32,
    spacing: f64,
    max: usize,
) -> Result<Vec<(f64, f64)>> {
    let (w, h) = (f64::from(image.0), f64::from(image.1));
    let (mw, mh) = mark;
    if image.0 == 0
        || image.1 == 0
        || boxed.0 == 0
        || boxed.1 == 0
        || !(mw.is_finite() && mh.is_finite() && mw > 0.0 && mh > 0.0)
        || !(spacing.is_finite() && spacing >= 0.0)
    {
        return Err(Failure("INVALID_NATIVE_OUTPUT"));
    }
    let (sin, cos) = turn(f64::from(rotation));
    let along = mw + spacing;
    let across = mh + spacing;
    let (ox, oy) = (f64::from(boxed.0) / 2.0, f64::from(boxed.1) / 2.0);
    // Half the turned rectangle's extent on the image's axes.
    let hx = (mw * cos.abs() + mh * sin.abs()) / 2.0;
    let hy = (mw * sin.abs() + mh * cos.abs()) / 2.0;
    let corners = [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h)];
    let (mut p0, mut p1, mut q0, mut q1) = (f64::MAX, f64::MIN, f64::MAX, f64::MIN);
    for (x, y) in corners {
        let p = (x - ox) * cos + (y - oy) * sin;
        let q = -(x - ox) * sin + (y - oy) * cos;
        p0 = p0.min(p);
        p1 = p1.max(p);
        q0 = q0.min(q);
        q1 = q1.max(q);
    }
    let i0 = ((p0 - mw / 2.0) / along).floor() - 1.0;
    let i1 = ((p1 + mw / 2.0) / along).ceil() + 1.0;
    let j0 = ((q0 - mh / 2.0) / across).floor() as i64 - 1;
    let j1 = ((q1 + mh / 2.0) / across).ceil() as i64 + 1;
    // Separating axes: the image's two and the mark's two.
    let reaches = |cx: f64, cy: f64| {
        if !(cx - hx < w - REACH && cx + hx > REACH && cy - hy < h - REACH && cy + hy > REACH) {
            return false;
        }
        let (mut a0, mut a1, mut b0, mut b1) = (f64::MAX, f64::MIN, f64::MAX, f64::MIN);
        for (x, y) in corners {
            let a = (x - cx) * cos + (y - cy) * sin;
            let b = -(x - cx) * sin + (y - cy) * cos;
            a0 = a0.min(a);
            a1 = a1.max(a);
            b0 = b0.min(b);
            b1 = b1.max(b);
        }
        a0 < mw / 2.0 - REACH && a1 > -mw / 2.0 + REACH && b0 < mh / 2.0 - REACH && b1 > -mh / 2.0 + REACH
    };
    // Narrows the steps along a row to where its centre's coordinate
    // `base + i * along * direction` lies within (`min`, `max`).
    let narrow = |range: &mut (f64, f64), base: f64, direction: f64, min: f64, max: f64| {
        if direction != 0.0 {
            let a = (min - base) / (direction * along);
            let b = (max - base) / (direction * along);
            range.0 = range.0.max(a.min(b).floor() - 1.0);
            range.1 = range.1.min(a.max(b).ceil() + 1.0);
        }
    };
    let mut out = Vec::new();
    for j in j0..=j1 {
        let fj = j as f64;
        let bx = ox - fj * across * sin;
        let by = oy + fj * across * cos;
        let mut range = (i0, i1);
        narrow(&mut range, bx, cos, -hx, w + hx);
        narrow(&mut range, by, sin, -hy, h + hy);
        if range.0 > range.1 {
            continue;
        }
        for i in range.0 as i64..=range.1 as i64 {
            let fi = i as f64;
            let cx = bx + fi * along * cos;
            let cy = by + fi * along * sin;
            if !reaches(cx, cy) {
                continue;
            }
            if out.len() >= max {
                return Err(Failure("TILE_TOO_DENSE"));
            }
            out.try_reserve(1).map_err(|_| Failure("IMAGE_TOO_LARGE"))?;
            out.push((cx, cy));
        }
    }
    Ok(out)
}
/// The top-left pixel of each tile's turned overlay box: its centre less
/// half the box, rounded half up (may lie left of or above the image).
pub fn tile_positions(
    image: (u32, u32),
    boxed: (u32, u32),
    mark: (f64, f64),
    rotation: i32,
    spacing: f64,
    max: usize,
) -> Result<Vec<(i64, i64)>> {
    let (bw, bh) = (f64::from(boxed.0), f64::from(boxed.1));
    Ok(tile_centres(image, boxed, mark, rotation, spacing, max)?
        .into_iter()
        .map(|(cx, cy)| ((cx - bw / 2.0 + 0.5).floor() as i64, (cy - bh / 2.0 + 0.5).floor() as i64))
        .collect())
}
// Shared float arithmetic for multi-overlay strips. Keep the accumulator
// premultiplied until the last overlay, rather than quantizing between overlays.
pub(super) fn premultiplied_rgba(pixel: Rgba<u8>) -> [f32; 4] {
    let alpha = f32::from(pixel[3]) / 255.0;
    [f32::from(pixel[0]) / 255.0 * alpha,
     f32::from(pixel[1]) / 255.0 * alpha,
     f32::from(pixel[2]) / 255.0 * alpha, alpha]
}
pub(super) fn over_premultiplied(base: [f32; 4], overlay: Rgba<u8>) -> [f32; 4] {
    let foreground = premultiplied_rgba(overlay);
    let mut mixed = [0.0; 4];
    for channel in 0..4 { mixed[channel] = foreground[channel] + (1.0 - foreground[3]) * base[channel]; }
    mixed
}
pub(super) fn finish_premultiplied(pixel: [f32; 4]) -> Rgba<u8> {
    let mut output = [0; 4];
    for channel in 0..3 {
        output[channel] = (if pixel[3] == 0.0 { 0.0 } else { pixel[channel] / pixel[3] } * 255.0).clamp(0.0, 255.0) as u8;
    }
    output[3] = (pixel[3] * 255.0).clamp(0.0, 255.0) as u8;
    Rgba(output)
}
fn over(base: Rgba<u8>, overlay: Rgba<u8>, arithmetic: WatermarkArithmetic) -> Rgba<u8> {
    let mut out = [0u8; 4];
    match arithmetic {
        WatermarkArithmetic::RgbaFloat => {
            let a = f32::from(overlay[3]) / 255.0;
            let b = f32::from(base[3]) / 255.0;
            let alpha = a + b * (1.0 - a);
            for channel in 0..3 {
                let foreground = f32::from(overlay[channel]) / 255.0 * a;
                let background = f32::from(base[channel]) / 255.0 * b;
                let mixed = foreground + (1.0 - a) * background;
                out[channel] = (if alpha == 0.0 { 0.0 } else { mixed / alpha } * 255.0)
                    .clamp(0.0, 255.0) as u8;
            }
            out[3] = (alpha * 255.0).clamp(0.0, 255.0) as u8;
        }
        WatermarkArithmetic::ScalarDouble => {
            let a = f64::from(overlay[3]) / 255.0;
            let b = f64::from(base[3]) / 255.0;
            let alpha = a + b * (1.0 - a);
            for channel in 0..3 {
                let foreground = f64::from(overlay[channel]) / 255.0 * a;
                let background = f64::from(base[channel]) / 255.0 * b;
                let mixed = foreground + (1.0 - a) * background;
                out[channel] = (if alpha == 0.0 { 0.0 } else { mixed / alpha } * 255.0)
                    .clamp(0.0, 255.0) as u8;
            }
            out[3] = (alpha * 255.0).clamp(0.0, 255.0) as u8;
        }
    }
    Rgba(out)
}
pub struct WatermarkRaster {
    pub pixels: RgbaImage,
    pub metadata: Value,
}
pub fn execute_watermark(
    mut base: RgbaImage,
    overlay: PreparedWatermark,
    plan: &WatermarkPlan,
    arithmetic: WatermarkArithmetic,
) -> Result<WatermarkRaster> {
    if base.dimensions() != (plan.width, plan.height)
        || overlay.pixels.width() == 0
        || overlay.pixels.height() == 0
        || overlay.pixels.width() > plan.width
        || overlay.pixels.height() > plan.height
    {
        return Err(Failure("INVALID_NATIVE_OUTPUT"));
    }
    let placement = placement(plan, overlay.pixels.width(), overlay.pixels.height());
    let positions = positions(plan, &overlay, &placement)?;
    let (ow, oh) = (i64::from(overlay.pixels.width()), i64::from(overlay.pixels.height()));
    let (iw, ih) = (i64::from(plan.width), i64::from(plan.height));
    for &(left, top) in &positions {
        // A tile may start left of or above the image (QF-3681): only the
        // part inside it is drawn.
        for y in top.max(0)..(top + oh).min(ih) {
            for x in left.max(0)..(left + ow).min(iw) {
                let (bx, by) = (x as u32, y as u32);
                let original = *base.get_pixel(bx, by);
                let mark = *overlay.pixels.get_pixel((x - left) as u32, (y - top) as u32);
                base.put_pixel(bx, by, over(original, mark, arithmetic));
            }
        }
    }
    let warnings: Vec<&str> = if overlay.scaled {
        vec!["The watermark was scaled to fit inside the image."]
    } else {
        Vec::new()
    };
    let mut metadata = json!({"watermarkType":if plan.mode == WatermarkMode::Image {"Image"} else {"Text"},
        "watermarkPattern":if plan.tiled {"Mosaic"} else {"Single"},"position":plan.position,
        "xPercent":placement.x_percent,"yPercent":placement.y_percent,"rotation":plan.rotation,
        "opacity":plan.opacity,"scale":plan.scale,"margin":plan.margin,"quality":plan.quality,"warnings":warnings});
    if plan.tiled {
        metadata["tileSpacing"] = json!(plan.tile_spacing);
        metadata["tileCount"] = json!(positions.len());
    }
    Ok(WatermarkRaster {
        pixels: base,
        metadata,
    })
}

#[cfg(test)]
mod tile_tests {
    //! QF-3681: tiles of a turned watermark lie on a lattice along the mark's
    //! own axes, exactly the spacing apart at every angle.
    use super::*;

    const ANGLES: [i32; 17] = [-180, -179, -137, -135, -90, -45, -30, -1, 0, 1, 30, 45, 60, 89, 90, 137, 180];

    /// The turned overlay box of an unturned `w` x `h` mark: the real rotation.
    fn turned(w: u32, h: u32, rotation: i32) -> (u32, u32) {
        if rotation == 0 {
            return (w, h);
        }
        raster_geometry::rotate_overlay8(&RgbaImage::new(w, h), f64::from(rotation)).unwrap().dimensions()
    }

    /// Lattice coordinates (along, across) of `b` seen from `a`.
    fn apart(a: (f64, f64), b: (f64, f64), rotation: i32) -> (f64, f64) {
        let (sin, cos) = turn(f64::from(rotation));
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        (dx * cos + dy * sin, -dx * sin + dy * cos)
    }

    /// The area of the turned mark centred at `c` that lies inside the image
    /// (Sutherland-Hodgman clipping of its four corners): an independent check
    /// of which marks reach the image.
    fn visible_area(c: (f64, f64), mark: (f64, f64), rotation: i32, image: (f64, f64)) -> f64 {
        let (sin, cos) = turn(f64::from(rotation));
        let (hw, hh) = (mark.0 / 2.0, mark.1 / 2.0);
        let mut polygon: Vec<(f64, f64)> = [(-hw, -hh), (hw, -hh), (hw, hh), (-hw, hh)]
            .iter()
            .map(|&(p, q)| (c.0 + p * cos - q * sin, c.1 + p * sin + q * cos))
            .collect();
        let edges: [(usize, f64, bool); 4] = [(0, 0.0, true), (0, image.0, false), (1, 0.0, true), (1, image.1, false)];
        for (axis, limit, keep_above) in edges {
            let coord = |p: (f64, f64)| if axis == 0 { p.0 } else { p.1 };
            let inside = |p: (f64, f64)| if keep_above { coord(p) >= limit } else { coord(p) <= limit };
            let mut clipped = Vec::new();
            for k in 0..polygon.len() {
                let (a, b) = (polygon[k], polygon[(k + 1) % polygon.len()]);
                if inside(a) {
                    clipped.push(a);
                }
                if inside(a) != inside(b) {
                    let t = (limit - coord(a)) / (coord(b) - coord(a));
                    clipped.push((a.0 + t * (b.0 - a.0), a.1 + t * (b.1 - a.1)));
                }
            }
            polygon = clipped;
            if polygon.is_empty() {
                return 0.0;
            }
        }
        let mut area = 0.0;
        for k in 0..polygon.len() {
            let (a, b) = (polygon[k], polygon[(k + 1) % polygon.len()]);
            area += a.0 * b.1 - b.0 * a.1;
        }
        area.abs() / 2.0
    }

    #[test]
    fn turned_tiles_are_exactly_the_spacing_apart_and_cover_the_image_at_every_angle() {
        let image = (1200_u32, 800_u32);
        for (iw, ih) in [(180_u32, 90_u32), (412, 136), (61, 240)] {
            for spacing in [40.0, 60.0, 180.0] {
                for rotation in ANGLES {
                    let boxed = turned(iw, ih, rotation);
                    let mark = mark_size((iw, ih), boxed, boxed, rotation);
                    if rotation.rem_euclid(90) != 0 {
                        assert_eq!(mark, (f64::from(iw), f64::from(ih)), "unfitted marks keep their size");
                    }
                    let Ok(centres) = tile_centres(image, boxed, mark, rotation, spacing, 4000) else {
                        panic!("{iw}x{ih} {rotation} {spacing}: refused");
                    };
                    let case = format!("{iw}x{ih} at {rotation} deg, spacing {spacing}");
                    // Nearest neighbours: exactly the spacing apart along the mark and across it; never closer.
                    let (mut along, mut across) = (f64::MAX, f64::MAX);
                    for (a, &ca) in centres.iter().enumerate() {
                        for &cb in &centres[a + 1..] {
                            let (p, q) = apart(ca, cb, rotation);
                            let (gp, gq) = (p.abs() - mark.0, q.abs() - mark.1);
                            assert!(gp >= spacing - 1e-6 || gq >= spacing - 1e-6, "{case}: marks overlap or crowd ({gp}, {gq})");
                            if q.abs() < 1e-6 {
                                along = along.min(gp);
                            }
                            if p.abs() < 1e-6 {
                                across = across.min(gq);
                            }
                        }
                    }
                    assert!((along - spacing).abs() < 1e-6, "{case}: gap along {along}");
                    assert!((across - spacing).abs() < 1e-6, "{case}: gap across {across}");
                    // No hole: every lattice mark that reaches the image is drawn, and none that does not.
                    let origin = (f64::from(boxed.0) / 2.0, f64::from(boxed.1) / 2.0);
                    let (sin, cos) = turn(f64::from(rotation));
                    let (step_a, step_b) = (mark.0 + spacing, mark.1 + spacing);
                    let mut expected = 0;
                    for j in -60..=60 {
                        for i in -60..=60 {
                            let (fi, fj) = (f64::from(i) * step_a, f64::from(j) * step_b);
                            let c = (origin.0 + fi * cos - fj * sin, origin.1 + fi * sin + fj * cos);
                            let area = visible_area(c, mark, rotation, (f64::from(image.0), f64::from(image.1)));
                            let listed = centres.iter().any(|&d| (d.0 - c.0).abs() < 1e-6 && (d.1 - c.1).abs() < 1e-6);
                            if area > 1e-3 {
                                expected += 1;
                                assert!(listed, "{case}: the mark at {c:?} reaches the image ({area} px) but is not drawn");
                            } else if area == 0.0 {
                                assert!(!listed, "{case}: the mark at {c:?} is drawn but lies outside the image");
                            }
                        }
                    }
                    assert!(centres.len() >= expected, "{case}");
                }
            }
        }
    }

    /// The tiles before QF-3681: the turned box stepped across the image.
    fn box_grid(image: (u32, u32), boxed: (u32, u32), spacing: u32) -> Vec<(i64, i64)> {
        let mut out = Vec::new();
        let mut top = 0;
        while top < image.1 {
            let mut left = 0;
            while left < image.0 {
                out.push((i64::from(left), i64::from(top)));
                left += boxed.0 + spacing;
            }
            top += boxed.1 + spacing;
        }
        out
    }

    #[test]
    fn quarter_turns_are_the_old_grid_and_other_angles_are_not() {
        for image in [(1200_u32, 800_u32), (333, 1001), (97, 61)] {
            for (iw, ih) in [(180_u32, 90_u32), (40, 70), (97, 61)] {
                if iw > image.0 || ih > image.1 || ih > image.0 || iw > image.1 {
                    continue;
                }
                for spacing in [40_u32, 60, 180, 1000] {
                    for rotation in [0, 90, -90, 180, -180] {
                        let boxed = turned(iw, ih, rotation);
                        let mark = mark_size((iw, ih), boxed, boxed, rotation);
                        let mut tiles = tile_positions(image, boxed, mark, rotation, f64::from(spacing), MAX_TILES).unwrap();
                        let old = box_grid(image, boxed, spacing);
                        if rotation == 0 {
                            assert_eq!(tiles, old, "0 deg keeps the old grid and its order");
                        }
                        tiles.sort();
                        let mut old = old;
                        old.sort();
                        assert_eq!(tiles, old, "{image:?} {iw}x{ih} {rotation} {spacing}");
                    }
                }
            }
        }
        // At 45 degrees the old grid stepped by the upright box: wider than the spacing.
        let boxed = turned(180, 90, 45);
        let tiles = tile_positions((1200, 800), boxed, mark_size((180, 90), boxed, boxed, 45), 45, 60.0, MAX_TILES).unwrap();
        assert_ne!(tiles, box_grid((1200, 800), boxed, 60));
        assert!(tiles.iter().any(|&(left, top)| left < 0 || top < 0), "marks cut by the left or top edge are drawn");
    }

    #[test]
    fn a_fitted_mark_steps_by_its_fitted_size() {
        // 412 x 136 turned 30 deg is 425 x 324: fitted into 300 x 200 it shrinks by min(300/425, 200/324).
        let turned_box = turned(412, 136, 30);
        let fitted = (300_u32, (f64::from(turned_box.1) * 300.0 / f64::from(turned_box.0) + 0.5).floor() as u32);
        let k = (300.0 / f64::from(turned_box.0)).min(f64::from(fitted.1) / f64::from(turned_box.1));
        assert_eq!(mark_size((412, 136), turned_box, fitted, 30), (412.0 * k, 136.0 * k));
        // A quarter turn is the fitted box itself, sides swapped at 90 degrees.
        assert_eq!(mark_size((500, 100), (100, 500), (40, 200), 90), (200.0, 40.0));
        assert_eq!(mark_size((500, 100), (500, 100), (300, 60), -180), (300.0, 60.0));
    }

    #[test]
    fn more_than_four_hundred_tiles_are_refused_and_four_hundred_are_not() {
        let boxed = turned(20, 10, 45);
        let mark = mark_size((20, 10), boxed, boxed, 45);
        assert!(matches!(tile_centres((4000, 4000), boxed, mark, 45, 40.0, MAX_TILES), Err(Failure("TILE_TOO_DENSE"))));
        // 0 deg: 20 columns x 20 rows of a 20 x 10 mark at spacing 40 on 1200 x 1000 is exactly 400.
        assert_eq!(tile_centres((1200, 1000), (20, 10), (20.0, 10.0), 0, 40.0, MAX_TILES).unwrap().len(), 400);
        assert!(tile_centres((1201, 1000), (20, 10), (20.0, 10.0), 0, 40.0, MAX_TILES).is_err());
        // A long thin image at an angle lists only the marks that reach it, without walking the whole lattice.
        let boxed = turned(60, 20, 45);
        let tiles = tile_centres((20000, 50), boxed, mark_size((60, 20), boxed, boxed, 45), 45, 1000.0, MAX_TILES).unwrap();
        assert!(!tiles.is_empty() && tiles.len() < 40, "{}", tiles.len());
    }

    fn solid_png(width: u32, height: u32) -> Vec<u8> {
        let pixels = RgbaImage::from_pixel(width, height, Rgba([220, 0, 0, 255]));
        codec::encode(&pixels, "png", 100, [0, 0, 0], false, true).unwrap()
    }

    #[test]
    fn the_real_image_watermark_draws_every_tile_of_the_lattice() {
        let asset = solid_png(400, 200);
        for rotation in [0, 45, -30, 90, 137, -180] {
            let params = json!({"mode":"image","pattern":"tile","tileSpacing":60,"rotation":rotation,"opacity":100,"scale":15,"format":"png"});
            let plan = watermark_plan(params.as_object().unwrap(), 1200, 800, "png").unwrap();
            let overlay = prepare_image_watermark(&asset, &plan).unwrap();
            let boxed = overlay.pixels().dimensions();
            assert_eq!(overlay.mark(), mark_size((180, 90), turned(180, 90, rotation), boxed, rotation));
            let tiles = tile_positions((1200, 800), boxed, overlay.mark(), rotation, 60.0, MAX_TILES).unwrap();
            let centres = tile_centres((1200, 800), boxed, overlay.mark(), rotation, 60.0, MAX_TILES).unwrap();
            let base = RgbaImage::from_pixel(1200, 800, Rgba([255, 255, 255, 255]));
            let result = execute_watermark(base, overlay, &plan, WatermarkArithmetic::RgbaFloat).unwrap();
            assert_eq!(result.metadata["tileCount"], json!(tiles.len()), "{rotation}");
            // Every lattice centre inside the image is red ink; the middle of every gap is not.
            let (sin, cos) = turn(f64::from(rotation));
            for &(cx, cy) in &centres {
                if cx >= 1.0 && cy >= 1.0 && cx < 1199.0 && cy < 799.0 {
                    assert_eq!(result.pixels.get_pixel(cx as u32, cy as u32)[1], 0, "{rotation}: no ink at the tile centre {cx},{cy}");
                }
                let (gx, gy) = (cx + (90.0 + 30.0) * cos, cy + (90.0 + 30.0) * sin);
                if gx >= 0.0 && gy >= 0.0 && gx < 1200.0 && gy < 800.0 {
                    assert_eq!(*result.pixels.get_pixel(gx as u32, gy as u32), Rgba([255, 255, 255, 255]), "{rotation}: ink in the gap at {gx},{gy}");
                }
            }
        }
    }

    #[test]
    fn the_engine_tiles_where_the_preview_draws_them() {
        let raw = include_str!("../../../../shared/contracts/studio/watermark-geometry-golden.json");
        let golden: Value = serde_json::from_str(raw).unwrap();
        let image = (golden["image"]["width"].as_u64().unwrap() as u32, golden["image"]["height"].as_u64().unwrap() as u32);
        let cases = golden["image_tiles"].as_array().expect("image_tiles");
        assert!(cases.len() >= 32, "{} cases", cases.len());
        let asset = solid_png(golden["asset"]["width"].as_u64().unwrap() as u32, golden["asset"]["height"].as_u64().unwrap() as u32);
        for case in cases {
            let id = case["id"].as_str().unwrap();
            let engine = case["engine"].as_object().unwrap();
            let plan = watermark_plan(engine, image.0, image.1, "png").unwrap();
            let pair = |key: &str| (case[key][0].as_u64().unwrap() as u32, case[key][1].as_u64().unwrap() as u32);
            let (inner, rotated, boxed) = (pair("inner"), pair("turned"), pair("box"));
            if let Some(text) = &plan.text {
                assert_eq!((text.width, text.height), inner, "{id}: the text box");
            }
            // The preview's turned box is the engine's real rotation.
            assert_eq!(turned(inner.0, inner.1, plan.rotation), rotated, "{id}: the turned box");
            let mark = if plan.mode == WatermarkMode::Image {
                let overlay = prepare_image_watermark(&asset, &plan).unwrap();
                assert_eq!(overlay.pixels().dimensions(), boxed, "{id}: the overlay box");
                let mark = overlay.mark();
                // The engine itself draws exactly the preview's tiles.
                let base = RgbaImage::from_pixel(image.0, image.1, Rgba([255, 255, 255, 255]));
                let drawn = execute_watermark(base, overlay, &plan, WatermarkArithmetic::RgbaFloat).unwrap();
                assert_eq!(drawn.metadata["tileCount"], json!(case["tiles"].as_array().unwrap().len()), "{id}: the engine's tile count");
                mark
            } else {
                mark_size(inner, rotated, boxed, plan.rotation)
            };
            let golden_mark = (case["mark"][0].as_f64().unwrap(), case["mark"][1].as_f64().unwrap());
            assert!((mark.0 - golden_mark.0).abs() < 1e-9 && (mark.1 - golden_mark.1).abs() < 1e-9, "{id}: mark {mark:?}, preview {golden_mark:?}");
            let tiles: Vec<Value> = tile_positions(image, boxed, mark, plan.rotation, f64::from(plan.tile_spacing), MAX_TILES)
                .unwrap()
                .into_iter()
                .map(|(left, top)| json!([left, top]))
                .collect();
            assert_eq!(Value::from(tiles), case["tiles"], "{id}: engine tiles differ from the preview");
        }
    }
}
