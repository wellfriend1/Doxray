//! Native held-font SVG/SVGZ glyph samples. No CLI, host font, filesystem or
//! network resolver. OpenType glyph selection, y-down design coordinates,
//! currentColor/CPAL, static presentation and text-group opacity stay explicit.
use crate::raster_bitmap_watermark::TextSurface;
use crate::{Failure, Result, TextRasterLimits};
use flate2::bufread::MultiGzDecoder;
use image::{ImageFormat, ImageReader, Limits};
use resvg::{tiny_skia, usvg};
use roxmltree::{Document, Node, ParsingOptions};
use rustybuzz::ttf_parser::{Face, GlyphId, Tag, svg::SvgDocument};
use std::{
    collections::HashSet,
    io::{Cursor, Read},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

const SVG_NS: &str = "http://www.w3.org/2000/svg";
const XLINK_NS: &str = "http://www.w3.org/1999/xlink";
const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
const MAX_XML: usize = 2 * 1024 * 1024;
const MAX_NODES: u32 = 16384;
fn invalid() -> Failure {
    Failure("WATERMARK_SVG_GLYPH_INVALID")
}
fn limit() -> Failure {
    Failure("TEXT_RASTER_LIMIT")
}
fn cancelled(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(Failure("CANCELLED"))
    } else {
        Ok(())
    }
}
fn xml_options<'a>() -> ParsingOptions<'a> {
    ParsingOptions {
        allow_dtd: false,
        nodes_limit: MAX_NODES,
        entity_resolver: None,
    }
}
/// Distinguish a genuinely absent SVG glyph from a malformed selected table.
/// A dependency's optional-table parse failure cannot silently select ordinary
/// outlines for a glyph whose actual font record requests SVG execution.
pub(super) fn font_svg_document<'a>(
    face: &Face<'a>,
    glyph: GlyphId,
    cancel: &AtomicBool,
) -> Result<Option<SvgDocument<'a>>> {
    let Some(data) = face.raw_face().table(Tag::from_bytes(b"SVG ")) else {
        return Ok(None);
    };
    let word = |at: usize| -> Result<u16> {
        let b = data
            .get(at..at.checked_add(2).ok_or_else(invalid)?)
            .ok_or_else(invalid)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    };
    let long = |at: usize| -> Result<usize> {
        let b = data
            .get(at..at.checked_add(4).ok_or_else(invalid)?)
            .ok_or_else(invalid)?;
        usize::try_from(u32::from_be_bytes([b[0], b[1], b[2], b[3]])).map_err(|_| invalid())
    };
    if word(0)? != 0 || long(6)? != 0 || glyph.0 >= face.number_of_glyphs() {
        return Err(invalid());
    }
    let list = long(2)?;
    if list < 10 {
        return Err(invalid());
    }
    let count = usize::from(word(list)?);
    if count == 0 || count > MAX_NODES as usize {
        return Err(limit());
    }
    let records = list.checked_add(2).ok_or_else(invalid)?;
    let end = records
        .checked_add(count.checked_mul(12).ok_or_else(invalid)?)
        .ok_or_else(invalid)?;
    data.get(records..end).ok_or_else(invalid)?;
    let mut selected = None;
    let mut previous = None;
    for i in 0..count {
        cancelled(cancel)?;
        let at = records + i * 12;
        let start = word(at)?;
        let last = word(at + 2)?;
        if start > last
            || last >= face.number_of_glyphs()
            || previous.is_some_and(|old| start <= old)
        {
            return Err(invalid());
        }
        previous = Some(last);
        let offset = long(at + 4)?;
        let length = long(at + 8)?;
        if offset == 0 || length == 0 {
            return Err(invalid());
        }
        let begin = list.checked_add(offset).ok_or_else(invalid)?;
        let finish = begin.checked_add(length).ok_or_else(invalid)?;
        if begin < end {
            return Err(invalid());
        }
        let bytes = data.get(begin..finish).ok_or_else(invalid)?;
        if (start..=last).contains(&glyph.0) {
            selected = Some(SvgDocument {
                data: bytes,
                start_glyph_id: GlyphId(start),
                end_glyph_id: GlyphId(last),
            });
        }
    }
    Ok(selected)
}
fn unpack(data: &[u8], cancel: &AtomicBool) -> Result<Vec<u8>> {
    if data.is_empty() || data.len() > MAX_XML {
        return Err(limit());
    }
    let mut out = Vec::new();
    if data.starts_with(&[0x1f, 0x8b]) {
        if data.get(2) != Some(&8) {
            return Err(invalid());
        }
        let mut decoder = MultiGzDecoder::new(data);
        let mut block = [0; 8192];
        loop {
            cancelled(cancel)?;
            let n = decoder.read(&mut block).map_err(|_| invalid())?;
            if n == 0 {
                break;
            }
            if out.len().checked_add(n).is_none_or(|size| size > MAX_XML) {
                return Err(limit());
            }
            out.try_reserve(n)
                .map_err(|_| Failure("ALLOCATION_FAILED"))?;
            out.extend_from_slice(&block[..n]);
        }
        if !decoder.into_inner().is_empty() {
            return Err(invalid());
        }
    } else {
        out.try_reserve_exact(data.len())
            .map_err(|_| Failure("ALLOCATION_FAILED"))?;
        out.extend_from_slice(data);
    }
    if out.is_empty() {
        return Err(invalid());
    }
    Ok(out)
}
fn emit(out: &mut String, text: &str) -> Result<()> {
    if out
        .len()
        .checked_add(text.len())
        .is_none_or(|n| n > MAX_XML * 4)
    {
        return Err(limit());
    }
    out.try_reserve(text.len())
        .map_err(|_| Failure("ALLOCATION_FAILED"))?;
    out.push_str(text);
    Ok(())
}
fn escape(out: &mut String, text: &str, attribute: bool) -> Result<()> {
    for c in text.chars() {
        match c {
            '&' => emit(out, "&amp;")?,
            '<' => emit(out, "&lt;")?,
            '>' => emit(out, "&gt;")?,
            '"' if attribute => emit(out, "&quot;")?,
            _ => {
                let mut b = [0; 4];
                emit(out, c.encode_utf8(&mut b))?;
            }
        }
    }
    Ok(())
}
fn restricted(name: &str) -> bool {
    matches!(
        name,
        "text"
            | "tspan"
            | "tref"
            | "textPath"
            | "altGlyph"
            | "altGlyphDef"
            | "altGlyphItem"
            | "glyphRef"
            | "font"
            | "font-face"
            | "glyph"
            | "missing-glyph"
            | "hkern"
            | "vkern"
            | "foreignObject"
            | "switch"
            | "script"
            | "a"
            | "view"
            | "desc"
            | "metadata"
            | "title"
            | "animate"
            | "animateMotion"
            | "animateTransform"
            | "set"
            | "mpath"
            | "color-profile"
    )
}
fn variable(value: &str, face: &Face<'_>, depth: usize) -> Result<String> {
    if !value.contains("var(") {
        return Ok(value.to_owned());
    }
    if depth > 8 || value.len() > 16384 {
        return Err(limit());
    }
    let mut out = String::new();
    let mut rest = value;
    while let Some(begin) = rest.find("var(") {
        emit(&mut out, &rest[..begin])?;
        let suffix = &rest[begin + 4..];
        let (mut nesting, mut end, mut comma) = (1usize, None, None);
        for (i, c) in suffix.char_indices() {
            match c {
                '(' => nesting += 1,
                ')' => {
                    nesting -= 1;
                    if nesting == 0 {
                        end = Some(i);
                        break;
                    }
                }
                ',' if nesting == 1 && comma.is_none() => comma = Some(i),
                _ => {}
            }
        }
        let end = end.ok_or_else(invalid)?;
        let body = &suffix[..end];
        let name = body[..comma.unwrap_or(body.len())].trim();
        let index = name
            .strip_prefix("--color")
            .filter(|v| {
                !v.is_empty()
                    && v.bytes().all(|b| b.is_ascii_digit())
                    && (*v == "0" || !v.starts_with('0'))
            })
            .and_then(|v| v.parse::<u16>().ok());
        let palette = index.and_then(|i| face.raw_face().table(Tag::from_bytes(b"CPAL")).and_then(rustybuzz::ttf_parser::cpal::Table::parse).and_then(|p| p.get(0, i)));
        if let Some(color) = palette {
            // Internal rgba carries inherited palette alpha with its color,
            // independently from the inherited opacity property. usvg multiplies
            // this alpha into fill/stroke/stop opacity at the actual paint stage.
            emit(
                &mut out,
                &format!(
                    "rgba({},{},{},{})",
                    color.red,
                    color.green,
                    color.blue,
                    f64::from(color.alpha) / 255.0
                ),
            )?;
        } else if let Some(comma) = comma {
            emit(
                &mut out,
                &variable(body[comma + 1..].trim(), face, depth + 1)?,
            )?;
        } else {
            return Err(Failure("WATERMARK_SVG_COLOR_INVALID"));
        }
        rest = &suffix[end + 1..];
    }
    emit(&mut out, rest)?;
    Ok(out)
}
fn root_style(value: &str) -> String {
    // Static presentation ignores root clip/overflow overrides in font SVG.
    value
        .split(';')
        .filter(|part| {
            part.split_once(':')
                .is_none_or(|(name, _)| !matches!(name.trim(), "clip" | "overflow"))
        })
        .collect::<Vec<_>>()
        .join(";")
}
fn attributes(out: &mut String, node: Node<'_, '_>, face: &Face<'_>, root: bool) -> Result<()> {
    for attr in node.attributes() {
        let name = attr.name();
        if name.starts_with("on")
            || name == "contentStyleType"
            || (root && matches!(name, "clip" | "overflow"))
        {
            continue;
        }
        let prefix = match attr.namespace() {
            None => "",
            Some(XLINK_NS) if name == "href" => "xlink:",
            Some(XML_NS) if matches!(name, "lang" | "space") => "xml:",
            _ => continue,
        };
        let value = if root && name == "style" {
            format!(
                "{};clip:auto!important;overflow:visible!important",
                root_style(attr.value())
            )
        } else {
            attr.value().to_owned()
        };
        if name == "href"
            && !(value.starts_with('#')
                || (node.tag_name().name() == "image" && value.starts_with("data:")))
        {
            return Err(Failure("WATERMARK_SVG_EXTERNAL_RESOURCE"));
        }
        // Fragment-only references in use/paint/filter elements. The data-image
        // resolver below never delegates a local path, SVG or external URL.
        emit(out, " ")?;
        emit(out, prefix)?;
        emit(out, name)?;
        emit(out, "=\"")?;
        escape(out, &variable(&value, face, 0)?, true)?;
        emit(out, "\"")?;
    }
    Ok(())
}
fn serialize(
    out: &mut String,
    node: Node<'_, '_>,
    face: &Face<'_>,
    depth: usize,
    cancel: &AtomicBool,
) -> Result<()> {
    cancelled(cancel)?;
    if depth > 64 {
        return Err(limit());
    }
    if node.is_text() {
        let text = node.text().unwrap_or("");
        if node.parent_element().is_some_and(|parent| {
            parent.tag_name().namespace() == Some(SVG_NS) && parent.tag_name().name() == "style"
        }) {
            return escape(out, &variable(text, face, 0)?, false);
        }
        return escape(out, text, false);
    }
    if !node.is_element() {
        return Ok(());
    }
    let tag = node.tag_name();
    if tag.namespace() != Some(SVG_NS) || restricted(tag.name()) {
        return Ok(());
    }
    emit(out, "<")?;
    emit(out, tag.name())?;
    attributes(out, node, face, false)?;
    emit(out, ">")?;
    for child in node.children() {
        serialize(out, child, face, depth + 1, cancel)?;
    }
    emit(out, "</")?;
    emit(out, tag.name())?;
    emit(out, ">")?;
    Ok(())
}
fn selected_xml(
    text: &str,
    face: &Face<'_>,
    glyph: GlyphId,
    foreground: [u8; 3],
    cancel: &AtomicBool,
) -> Result<(String, usize)> {
    let doc = Document::parse_with_options(text, xml_options()).map_err(|_| invalid())?;
    let root = doc.root_element();
    if root.tag_name().namespace() != Some(SVG_NS) || root.tag_name().name() != "svg" {
        return Err(invalid());
    }
    let wanted = format!("glyph{}", glyph.0);
    let mut ids = HashSet::new();
    let mut found = false;
    let mut count = 0usize;
    for node in doc.descendants() {
        cancelled(cancel)?;
        count += 1;
        if let Some(id) = node.attribute("id") {
            if id.len() > 256 || !ids.insert(id) {
                return Err(invalid());
            }
            if id == wanted {
                found = true;
            }
        }
    }
    if !found {
        return Err(Failure("WATERMARK_SVG_GLYPH_REQUIRED"));
    }
    let mut out = String::new();
    emit(
        &mut out,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\"",
    )?;
    attributes(&mut out, root, face, true)?;
    if root.attribute("width").is_none() {
        emit(&mut out, &format!(" width=\"{}\"", face.units_per_em()))?;
    }
    if root.attribute("height").is_none() {
        emit(&mut out, &format!(" height=\"{}\"", face.units_per_em()))?;
    }
    if root.attribute("color").is_none() {
        emit(
            &mut out,
            &format!(
                " color=\"#{:02x}{:02x}{:02x}\"",
                foreground[0], foreground[1], foreground[2]
            ),
        )?;
    }
    if root.attribute("style").is_none() {
        emit(
            &mut out,
            " style=\"clip:auto!important;overflow:visible!important\"",
        )?;
    }
    emit(&mut out, ">")?;
    if root.attribute("id") == Some(wanted.as_str()) {
        for child in root.children() {
            serialize(&mut out, child, face, 0, cancel)?;
        }
    } else {
        // Exact font SVG use semantics: the selected glyph retains its own
        // subtree, references and inherited root properties. Other glyphs only
        // serve as definitions, not additional artwork in the output.
        emit(&mut out, "<defs>")?;
        for child in root.children() {
            serialize(&mut out, child, face, 0, cancel)?;
        }
        emit(&mut out, "</defs><use xlink:href=\"#")?;
        escape(&mut out, &wanted, true)?;
        emit(&mut out, "\"/>")?;
    }
    emit(&mut out, "</svg>")?;
    Ok((out, count))
}
struct ImageState {
    bytes: usize,
    pixels: usize,
    error: Option<Failure>,
}
fn embedded_png(
    mime: &str,
    data: &[u8],
    limits: TextRasterLimits,
    maximum: usize,
    state: &mut ImageState,
    cancel: &AtomicBool,
) -> Result<Vec<u8>> {
    cancelled(cancel)?;
    if data.is_empty() || data.len() > MAX_XML {
        return Err(limit());
    }
    let format = image::guess_format(data).map_err(|_| invalid())?;
    if !matches!(format, ImageFormat::Png | ImageFormat::Jpeg)
        || !matches!(
            mime,
            "image/png" | "image/jpeg" | "image/jpg" | "text/plain" | "application/octet-stream"
        )
    {
        return Err(Failure("WATERMARK_SVG_IMAGE_INVALID"));
    }
    let (width, height) = ImageReader::with_format(Cursor::new(data), format)
        .into_dimensions()
        .map_err(|_| invalid())?;
    let pixels = (width as usize)
        .checked_mul(height as usize)
        .filter(|n| *n > 0 && *n <= limits.max_pixels)
        .ok_or_else(limit)?;
    let scratch = pixels
        .checked_mul(64)
        .and_then(|n| n.checked_add(data.len()))
        .ok_or_else(limit)?;
    if state.bytes.checked_add(scratch).is_none_or(|n| n > maximum) {
        return Err(limit());
    }
    state.pixels = state
        .pixels
        .checked_add(pixels)
        .filter(|n| *n <= limits.max_pixels)
        .ok_or_else(limit)?;
    let mut reader = ImageReader::with_format(Cursor::new(data), format);
    let mut allocation = Limits::default();
    allocation.max_image_width = Some(20000);
    allocation.max_image_height = Some(20000);
    allocation.max_alloc = Some(scratch as u64);
    reader.limits(allocation);
    let image = reader
        .decode()
        .map_err(|_| Failure("WATERMARK_SVG_IMAGE_INVALID"))?;
    cancelled(cancel)?;
    let mut encoded = Cursor::new(Vec::new());
    image
        .write_to(&mut encoded, ImageFormat::Png)
        .map_err(|_| Failure("WATERMARK_SVG_IMAGE_INVALID"))?;
    let encoded = encoded.into_inner();
    state.bytes = state
        .bytes
        .checked_add(scratch)
        .filter(|n| *n <= maximum)
        .ok_or_else(limit)?;
    if encoded.len() > scratch {
        return Err(limit());
    }
    Ok(encoded)
}
struct Budget<'a> {
    bytes: usize,
    maximum: usize,
    pixels: usize,
    maximum_pixels: usize,
    vertices: usize,
    nodes: usize,
    stack: Vec<(u8, usize)>,
    largest_layer: usize,
    limits: TextRasterLimits,
    cancel: &'a AtomicBool,
}
impl Budget<'_> {
    fn add(&mut self, bytes: usize, pixels: usize) -> Result<()> {
        self.bytes = self
            .bytes
            .checked_add(bytes)
            .filter(|n| *n <= self.maximum)
            .ok_or_else(limit)?;
        self.pixels = self
            .pixels
            .checked_add(pixels)
            .filter(|n| *n <= self.maximum_pixels)
            .ok_or_else(limit)?;
        Ok(())
    }
    fn area(
        &self,
        rect: usvg::NonZeroRect,
        transform: tiny_skia::Transform,
        padding: f32,
    ) -> Result<usize> {
        let Some(rect) = rect.transform(transform) else {
            return Err(invalid());
        };
        let width = (rect.width() + padding * 2.0).ceil();
        let height = (rect.height() + padding * 2.0).ceil();
        if !width.is_finite() || !height.is_finite() || width > 20000.0 || height > 20000.0 {
            return Err(limit());
        }
        (width.max(0.0) as usize)
            .checked_mul(height.max(0.0) as usize)
            .ok_or_else(limit)
    }
    fn paint(
        &mut self,
        paint: &usvg::Paint,
        transform: tiny_skia::Transform,
        depth: usize,
    ) -> Result<()> {
        if let usvg::Paint::Pattern(pattern) = paint {
            let (sx, sy) = transform.pre_concat(pattern.transform()).get_scale();
            let w = (pattern.rect().width() * sx).round();
            let h = (pattern.rect().height() * sy).round();
            if !w.is_finite() || !h.is_finite() || w > 20000.0 || h > 20000.0 {
                return Err(limit());
            }
            let count = (w.max(0.0) as usize)
                .checked_mul(h.max(0.0) as usize)
                .ok_or_else(limit)?;
            self.add(count.checked_mul(4).ok_or_else(limit)?, count)?;
            self.largest_layer = self.largest_layer.max(count);
            self.group(
                pattern.root(),
                tiny_skia::Transform::from_scale(sx, sy),
                depth + 1,
            )?;
        }
        Ok(())
    }
    fn group(
        &mut self,
        group: &usvg::Group,
        transform: tiny_skia::Transform,
        depth: usize,
    ) -> Result<()> {
        cancelled(self.cancel)?;
        let identity = (0, std::ptr::from_ref(group) as usize);
        if depth > 64 || self.stack.contains(&identity) {
            return Err(limit());
        }
        self.stack
            .try_reserve(1)
            .map_err(|_| Failure("ALLOCATION_FAILED"))?;
        self.stack.push(identity);
        let transform = transform.pre_concat(group.transform());
        if group.should_isolate() {
            let area = self.area(group.layer_bounding_box(), transform, 2.0)?;
            self.largest_layer = self.largest_layer.max(area);
            let primitives = group
                .filters()
                .iter()
                .try_fold(0usize, |n, f| n.checked_add(f.primitives().len()))
                .ok_or_else(limit)?;
            // Conservative per-filter sample/intermediate buffers. The engine's
            // remaining internal scratch/RSS behavior still needs later proof.
            let factor = 4usize
                .checked_add(primitives.checked_mul(128).ok_or_else(limit)?)
                .ok_or_else(limit)?;
            self.add(
                area.checked_mul(factor).ok_or_else(limit)?,
                area.checked_mul(primitives + 1).ok_or_else(limit)?,
            )?;
        }
        if let Some(clip) = group.clip_path() {
            self.clip(clip, transform, depth + 1)?;
        }
        if let Some(mask) = group.mask() {
            self.mask(mask, transform, depth + 1)?;
        }
        for filter in group.filters() {
            for primitive in filter.primitives() {
                if let usvg::filter::Kind::Image(image) = primitive.kind() {
                    self.group(image.root(), transform, depth + 1)?;
                }
            }
        }
        for node in group.children() {
            cancelled(self.cancel)?;
            self.nodes += 1;
            if self.nodes > MAX_NODES as usize {
                return Err(limit());
            }
            match node {
                usvg::Node::Group(g) => self.group(g, transform, depth + 1)?,
                usvg::Node::Path(path) => {
                    self.vertices = self
                        .vertices
                        .checked_add(path.data().segments().count())
                        .filter(|n| *n <= self.limits.max_outline_commands.saturating_mul(16))
                        .ok_or_else(limit)?;
                    if let Some(rect) = path.stroke_bounding_box().to_non_zero_rect() {
                        let count = self.area(rect, transform, 2.0)?;
                        self.add(0, count)?;
                    }
                    if let Some(fill) = path.fill() {
                        self.paint(fill.paint(), transform, depth)?;
                    }
                    if let Some(stroke) = path.stroke() {
                        self.paint(stroke.paint(), transform, depth)?;
                    }
                }
                usvg::Node::Image(image) => {
                    if matches!(image.kind(), usvg::ImageKind::SVG(_)) {
                        return Err(Failure("WATERMARK_SVG_IMAGE_INVALID"));
                    }
                }
                usvg::Node::Text(_) => return Err(invalid()),
            }
        }
        self.stack.pop();
        Ok(())
    }
    fn clip(
        &mut self,
        clip: &usvg::ClipPath,
        transform: tiny_skia::Transform,
        depth: usize,
    ) -> Result<()> {
        cancelled(self.cancel)?;
        let identity = (1, std::ptr::from_ref(clip) as usize);
        if depth > 64 || self.stack.contains(&identity) {
            return Err(limit());
        }
        self.stack
            .try_reserve(1)
            .map_err(|_| Failure("ALLOCATION_FAILED"))?;
        self.stack.push(identity);
        self.add(
            self.largest_layer.checked_mul(8).ok_or_else(limit)?,
            self.largest_layer,
        )?;
        self.group(
            clip.root(),
            transform.pre_concat(clip.transform()),
            depth + 1,
        )?;
        if let Some(parent) = clip.clip_path() {
            self.clip(parent, transform, depth + 1)?;
        }
        self.stack.pop();
        Ok(())
    }
    fn mask(
        &mut self,
        mask: &usvg::Mask,
        transform: tiny_skia::Transform,
        depth: usize,
    ) -> Result<()> {
        cancelled(self.cancel)?;
        let identity = (2, std::ptr::from_ref(mask) as usize);
        if depth > 64 || self.stack.contains(&identity) {
            return Err(limit());
        }
        self.stack
            .try_reserve(1)
            .map_err(|_| Failure("ALLOCATION_FAILED"))?;
        self.stack.push(identity);
        self.add(
            self.largest_layer.checked_mul(8).ok_or_else(limit)?,
            self.largest_layer,
        )?;
        self.group(mask.root(), transform, depth + 1)?;
        if let Some(parent) = mask.mask() {
            self.mask(parent, transform, depth + 1)?;
        }
        self.stack.pop();
        Ok(())
    }
}
/// SVG design y is already down. Shaping supplies pixel-space y-up offsets;
/// callers pass baseline-glyph.y exactly once, preserving original advances.
pub(super) fn paint_svg_glyph(
    surface: &mut TextSurface,
    face: &Face<'_>,
    glyph: GlyphId,
    document: SvgDocument<'_>,
    foreground: [u8; 3],
    font_size: u32,
    left: f64,
    baseline: f64,
    width: u32,
    height: u32,
    limits: TextRasterLimits,
    remaining_scratch: usize,
    remaining_work: &mut usize,
    cancel: &AtomicBool,
) -> Result<()> {
    cancelled(cancel)?;
    if !document.glyphs_range().contains(&glyph) || glyph.0 >= face.number_of_glyphs() {
        return Err(invalid());
    }
    let data = unpack(document.data, cancel)?;
    let text = std::str::from_utf8(&data).map_err(|_| invalid())?;
    let (selected, nodes) = selected_xml(text, face, glyph, foreground, cancel)?;
    let initial = data
        .capacity()
        .checked_add(selected.capacity().checked_mul(4).ok_or_else(limit)?)
        .and_then(|n| n.checked_add(nodes.checked_mul(768)?))
        .filter(|n| *n <= remaining_scratch)
        .ok_or_else(limit)?;
    let state = Mutex::new(ImageState {
        bytes: 0,
        pixels: 0,
        error: None,
    });
    let mut options = usvg::Options::default();
    options.default_size = usvg::Size::from_wh(
        f32::from(face.units_per_em()),
        f32::from(face.units_per_em()),
    )
    .ok_or_else(invalid)?;
    options.image_href_resolver = usvg::ImageHrefResolver {
        resolve_string: Box::new(|_, _| None),
        resolve_data: Box::new(|mime, data, _| {
            let Ok(mut state) = state.lock() else {
                return None;
            };
            if state.error.is_some() {
                return None;
            }
            match embedded_png(
                mime,
                &data,
                limits,
                remaining_scratch - initial,
                &mut state,
                cancel,
            ) {
                Ok(data) => Some(usvg::ImageKind::PNG(Arc::new(data))),
                Err(failure) => {
                    state.error = Some(failure);
                    None
                }
            }
        }),
    };
    // Parse our finite, DTD-disabled canonical document directly. The library's
    // general from_data/from_str SVGZ/DTD/resource defaults are never selected.
    let parsed = Document::parse_with_options(&selected, xml_options()).map_err(|_| invalid())?;
    let tree = usvg::Tree::from_xmltree(&parsed, &options).map_err(|_| invalid())?;
    cancelled(cancel)?;
    let image_bytes = {
        let mut state = state.lock().map_err(|_| invalid())?;
        if let Some(failure) = state.error.take() {
            return Err(failure);
        }
        state.bytes
    };
    let scale = font_size as f32 / f32::from(face.units_per_em());
    if !scale.is_finite()
        || scale <= 0.0
        || !left.is_finite()
        || !baseline.is_finite()
        || left.abs() > 32000.0
        || baseline.abs() > 32000.0
    {
        return Err(invalid());
    }
    let global =
        tiny_skia::Transform::from_row(scale, 0.0, 0.0, scale, left as f32, baseline as f32);
    let bbox = tree
        .root()
        .abs_layer_bounding_box()
        .transform(global)
        .ok_or_else(invalid)?;
    let x0 = (bbox.x() - 2.0).floor().clamp(0.0, width as f32) as u32;
    let y0 = (bbox.y() - 2.0).floor().clamp(0.0, height as f32) as u32;
    let x1 = (bbox.right() + 2.0).ceil().clamp(0.0, width as f32) as u32;
    let y1 = (bbox.bottom() + 2.0).ceil().clamp(0.0, height as f32) as u32;
    if x1 <= x0 || y1 <= y0 {
        return Ok(());
    }
    let pixels = ((x1 - x0) as usize)
        .checked_mul((y1 - y0) as usize)
        .filter(|n| *n <= limits.max_pixels)
        .ok_or_else(limit)?;
    let bytes = pixels.checked_mul(4).ok_or_else(limit)?;
    let mut budget = Budget {
        bytes: initial.checked_add(image_bytes).ok_or_else(limit)?,
        maximum: remaining_scratch,
        pixels: 0,
        maximum_pixels: *remaining_work,
        vertices: 0,
        nodes: 0,
        stack: Vec::new(),
        largest_layer: pixels,
        limits,
        cancel,
    };
    budget.add(bytes, pixels)?;
    let transform = tiny_skia::Transform::from_row(
        scale,
        0.0,
        0.0,
        scale,
        left as f32 - x0 as f32,
        baseline as f32 - y0 as f32,
    );
    budget.group(tree.root(), transform, 0)?;
    let mut samples = Vec::new();
    samples
        .try_reserve_exact(bytes)
        .map_err(|_| Failure("ALLOCATION_FAILED"))?;
    samples.resize(bytes, 0);
    let size = tiny_skia::IntSize::from_wh(x1 - x0, y1 - y0).ok_or_else(invalid)?;
    let mut pixmap = tiny_skia::Pixmap::from_vec(samples, size).ok_or_else(invalid)?;
    cancelled(cancel)?;
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    cancelled(cancel)?;
    for row in 0..(y1 - y0) as usize {
        cancelled(cancel)?;
        for col in 0..(x1 - x0) as usize {
            let at = (row * (x1 - x0) as usize + col) * 4;
            let p = &pixmap.data()[at..at + 4];
            surface.over(
                x0 as usize + col,
                y0 as usize + row,
                [
                    f64::from(p[0]) / 255.0,
                    f64::from(p[1]) / 255.0,
                    f64::from(p[2]) / 255.0,
                    f64::from(p[3]) / 255.0,
                ],
            );
        }
    }
    *remaining_work = (*remaining_work)
        .checked_sub(budget.pixels)
        .ok_or_else(limit)?;
    Ok(())
}
