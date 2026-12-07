//! The searchable PDF (plan §7, architecture §8.4).
//!
//! - **Scanned and photo pages:** a new page sized from the PDF page size
//!   when known, else from the reference image (`px × 72 / dpi`), showing the
//!   original image untouched (JPEG pass-through, otherwise lossless), with
//!   an invisible text layer (render mode 3) in a Form XObject drawn over it.
//! - **Each word at its own box:** font size 0.85 × the line height, the
//!   baseline 0.15 × the line height above the line's bottom, and `Tz` set so
//!   the word's advance (`/DW 500` per character) equals the box width. A
//!   space follows every word, stretched over the gap to the next word, so
//!   copy and paste keeps word breaks and selection runs continuously.
//! - **One glyph-less CID font per document** ([`font`]): Identity-H, CIDs =
//!   BMP code points, characters beyond the BMP mapped through the
//!   ToUnicode CMap.
//! - **Right-to-left words** are drawn in visual order by default, logical
//!   order on request ([`crate::RtlGlyphOrder`]); `tests.rs` reads the layer
//!   back with Poppler.
//! - **Born-digital pages** are copied from the original PDF as they are
//!   when its bytes are supplied (no extra layer).
//! - **Read pages of a source PDF** (QF-9600: scans and photos, also when the
//!   page carries a little live text such as a printed header) are copied
//!   as they are too, never redrawn from their raster, with the invisible
//!   layer drawn over them in the frame the page was read in (crop box and
//!   `/Rotate`); words the page already shows as live text are not written
//!   again (QF-9602). Every word of such a layer, and of an image drawn
//!   turned for reading, follows its own polygon, so skewed and turned words
//!   are selected where their glyphs are (QF-9601).
//! - **PDF/A-2b** (`pdfa`): XMP metadata with `pdfaid:part=2`,
//!   `conformance=B`; an sRGB OutputIntent with an embedded ICC profile
//!   ([`icc`]); a document ID; no encryption; the glyph-less font embedded;
//!   no transparency. Formal conformance is checked with veraPDF by hand
//!   (docs/ocr/outputs.md). Pages copied from a born-digital PDF keep
//!   whatever that PDF contains and are not made conformant.

pub mod font;
pub mod icc;
pub mod image;

use std::collections::{BTreeMap, HashMap};

use lopdf::xref::XrefType;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, StringFormat, dictionary};
use ocr_core::{
    Direction, OcrDocument, OcrError, OcrErrorCode, OcrResult, Page, PageImage, PageKind,
    TextSource,
};
use sha2::{Digest, Sha256};

use crate::bidi::{layer_text, visual_order};
use crate::util::{flate, num};
use crate::{RenderInputs, RtlGlyphOrder};

use font::{CidMap, DESCENT_OF_LINE, GLYPHLESS_ADVANCE, SIZE_OF_LINE};

const FONT_RESOURCE: &str = "F0";
const IMAGE_RESOURCE: &str = "Im0";
const LAYER_RESOURCE: &str = "OcrText";
const LETTER: (f64, f64) = (612.0, 792.0);

fn engine_name(doc: &OcrDocument) -> &'static str {
    match doc.engine {
        ocr_core::EngineVersion::ReadV1 => "read-v1",
        ocr_core::EngineVersion::ExtractV1 => "extract-v1",
    }
}

/// The page size in points: the PDF page size when known, else the
/// reference image at its DPI (default 72).
pub fn page_points(page: &Page, image: Option<&PageImage>, default_dpi: f32) -> (f64, f64) {
    let quarter = matches!(page.size.rotation % 360, 90 | 270);
    let from_image = image
        .and_then(|i| i.pdf_points)
        .map(|[w, h]| if quarter { [h, w] } else { [w, h] });
    if let Some([w, h]) = page.size.pdf_points.or(from_image)
        && w > 0.0
        && h > 0.0
    {
        return (f64::from(w), f64::from(h));
    }
    let dpi = page
        .size
        .dpi
        .or(image.and_then(|i| i.dpi))
        .filter(|d| d.is_finite() && *d > 0.0)
        .unwrap_or(default_dpi)
        .max(1.0);
    let scale = 72.0 / f64::from(dpi);
    (
        f64::from(page.size.width_px.max(1)) * scale,
        f64::from(page.size.height_px.max(1)) * scale,
    )
}

/// One word's placement in the text layer (PDF user space, y up).
#[derive(Clone, Debug, PartialEq)]
pub struct Placement {
    pub cids: Vec<u16>,
    pub x0: f64,
    pub x1: f64,
    pub baseline: f64,
    pub size: f64,
    pub scale: f64,
    /// The trailing space: start x and its horizontal scale.
    pub space: (f64, f64),
}

fn hex(cids: &[u16]) -> String {
    cids.iter().map(|c| format!("{c:04X}")).collect()
}

/// Places every word of the page; `cids` records the characters used.
pub fn place_words(
    page: &Page,
    width: f64,
    height: f64,
    cids: &mut CidMap,
    order: RtlGlyphOrder,
) -> Vec<Placement> {
    cids.cid(' '); // the space written after every word
    let advance = f64::from(GLYPHLESS_ADVANCE) / 1000.0;
    let mut out = Vec::new();
    for block in &page.blocks {
        for para in &block.paragraphs {
            for line in &para.lines {
                let lb = line.geometry.bbox;
                let words: Vec<(&ocr_core::Word, String)> = line
                    .words
                    .iter()
                    .map(|w| (w, layer_text(&w.text).trim().to_owned()))
                    .filter(|(_, t)| !t.is_empty())
                    .collect();
                for (i, (word, text)) in words.iter().enumerate() {
                    let wb = word.geometry.bbox;
                    let cy = wb.center().y;
                    let (top, bottom) = if lb.height() > 0.0 && cy >= lb.y0 && cy <= lb.y1 {
                        (lb.y0, lb.y1)
                    } else {
                        (wb.y0, wb.y1)
                    };
                    let line_h = (f64::from(bottom) - f64::from(top)) * height;
                    let line_h = if line_h > 0.0 { line_h } else { 1.0 };
                    let size = SIZE_OF_LINE * line_h;
                    let baseline = height - f64::from(bottom) * height + DESCENT_OF_LINE * line_h;
                    let (x0, x1) = (f64::from(wb.x0) * width, f64::from(wb.x1) * width);
                    let glyphs = if order == RtlGlyphOrder::Visual {
                        visual_order(text)
                    } else {
                        text.clone()
                    };
                    let codes: Vec<u16> = glyphs.chars().map(|c| cids.cid(c)).collect();
                    let natural = codes.len() as f64 * advance * size;
                    let scale = ((x1 - x0) / natural * 100.0).max(0.001);
                    // The space fills the gap towards the next word, on whichever side it is.
                    let rtl_line = line.direction == Direction::Rtl;
                    let (g0, g1) = match words.get(i + 1) {
                        Some((next, _)) => {
                            let nb = next.geometry.bbox;
                            if nb.center().x >= wb.center().x {
                                (x1, f64::from(nb.x0) * width)
                            } else {
                                (f64::from(nb.x1) * width, x0)
                            }
                        }
                        None if rtl_line => ((x0 - 0.25 * size).max(0.0), x0),
                        None => (x1, (x1 + 0.25 * size).min(width)),
                    };
                    let gap = (g1 - g0).max(0.01);
                    out.push(Placement {
                        cids: codes,
                        x0,
                        x1,
                        baseline,
                        size,
                        scale,
                        space: (g0.min(g1), (gap / (advance * size) * 100.0).max(0.001)),
                    });
                }
            }
        }
    }
    out
}

/// The text-layer content stream for the placed words.
pub fn layer_content(words: &[Placement]) -> Vec<u8> {
    let mut ops = String::from("BT\n3 Tr\n");
    for w in words {
        let (size, baseline) = (num(w.size, 3), num(w.baseline, 3));
        ops.push_str(&format!(
            "/{FONT_RESOURCE} {size} Tf\n{} Tz\n1 0 0 1 {} {baseline} Tm\n<{}> Tj\n{} Tz\n1 0 0 1 {} {baseline} Tm\n<0020> Tj\n",
            num(w.scale, 3),
            num(w.x0, 3),
            hex(&w.cids),
            num(w.space.1, 3),
            num(w.space.0, 3),
        ));
    }
    ops.push_str("ET\n");
    ops.into_bytes()
}

/// One word of the text layer drawn along its own baseline (QF-9601): a
/// skewed or turned word is selected where its glyphs are, not over the
/// upright box around them. Every value is in the layer's frame (y up).
#[derive(Clone, Debug, PartialEq)]
pub struct OrientedPlacement {
    pub cids: Vec<u16>,
    /// The baseline's start.
    pub origin: (f64, f64),
    /// The baseline's unit direction.
    pub dir: (f64, f64),
    pub size: f64,
    /// Horizontal scale (`Tz`) so the word spans its box.
    pub scale: f64,
    /// The trailing space: its start and its horizontal scale.
    pub space: ((f64, f64), f64),
}

/// A word's corners in a `w × h` frame (y up), in reading order: top-left,
/// top-right, bottom-right, bottom-left. The polygon when it has four
/// points (the measured, possibly turned box), else the bounding box.
fn word_corners(word: &ocr_core::Word, w: f64, h: f64) -> [(f64, f64); 4] {
    let at = |x: f32, y: f32| (f64::from(x) * w, h - f64::from(y) * h);
    match word.geometry.polygon.as_slice() {
        [a, b, c, d] => [at(a.x, a.y), at(b.x, b.y), at(c.x, c.y), at(d.x, d.y)],
        _ => {
            let b = word.geometry.bbox;
            [
                at(b.x0, b.y0),
                at(b.x1, b.y0),
                at(b.x1, b.y1),
                at(b.x0, b.y1),
            ]
        }
    }
}

fn sub(a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    (a.0 - b.0, a.1 - b.1)
}

fn dot(a: (f64, f64), b: (f64, f64)) -> f64 {
    a.0 * b.0 + a.1 * b.1
}

/// Places every word of `page` along its polygon in a `w × h` frame whose
/// page-relative coordinates are the page's canonical ones (the image as it
/// was read from, y down). `skip_live` leaves out the words the source page
/// already shows as live text (`TextSource::TextLayer`, QF-9602), so copying
/// never yields them twice.
pub fn place_words_oriented(
    page: &Page,
    w: f64,
    h: f64,
    cids: &mut CidMap,
    order: RtlGlyphOrder,
    skip_live: bool,
) -> Vec<OrientedPlacement> {
    cids.cid(' ');
    let advance = f64::from(GLYPHLESS_ADVANCE) / 1000.0;
    let mut out = Vec::new();
    for block in &page.blocks {
        for para in &block.paragraphs {
            for line in &para.lines {
                let words: Vec<([(f64, f64); 4], String)> = line
                    .words
                    .iter()
                    .filter(|word| !(skip_live && word.provenance.source == TextSource::TextLayer))
                    .map(|word| {
                        (
                            word_corners(word, w, h),
                            layer_text(&word.text).trim().to_owned(),
                        )
                    })
                    .filter(|(_, t)| !t.is_empty())
                    .collect();
                for (i, (corners, text)) in words.iter().enumerate() {
                    let [tl, tr, br, bl] = *corners;
                    let base = sub(br, bl);
                    let base_len = dot(base, base).sqrt();
                    let top = sub(tr, tl);
                    let dir = if base_len > 1e-6 {
                        (base.0 / base_len, base.1 / base_len)
                    } else {
                        (1.0, 0.0)
                    };
                    let len = ((base_len + dot(top, top).sqrt()) / 2.0).max(0.01);
                    // The normal points up the glyphs (y up: (0, 1) for an upright word).
                    let normal = (-dir.1, dir.0);
                    let height = ((dot(sub(tl, bl), normal) + dot(sub(tr, br), normal)) / 2.0)
                        .abs()
                        .max(0.5);
                    let size = SIZE_OF_LINE * height;
                    let origin = (
                        bl.0 + normal.0 * DESCENT_OF_LINE * height,
                        bl.1 + normal.1 * DESCENT_OF_LINE * height,
                    );
                    let glyphs = if order == RtlGlyphOrder::Visual {
                        visual_order(text)
                    } else {
                        text.clone()
                    };
                    let codes: Vec<u16> = glyphs.chars().map(|c| cids.cid(c)).collect();
                    let natural = codes.len() as f64 * advance * size;
                    let scale = (len / natural * 100.0).max(0.001);
                    let end = (origin.0 + dir.0 * len, origin.1 + dir.1 * len);
                    // The space runs to the next word along the baseline, else a quarter em.
                    let gap = words
                        .get(i + 1)
                        .map(|(next, _)| {
                            dot(sub(next[3], (bl.0 + dir.0 * len, bl.1 + dir.1 * len)), dir)
                        })
                        .filter(|gap| *gap > 0.01)
                        .unwrap_or(0.25 * size);
                    out.push(OrientedPlacement {
                        cids: codes,
                        origin,
                        dir,
                        size,
                        scale,
                        space: (end, (gap / (advance * size) * 100.0).max(0.001)),
                    });
                }
            }
        }
    }
    out
}

/// The text-layer content stream for words placed along their baselines.
pub fn layer_content_oriented(words: &[OrientedPlacement]) -> Vec<u8> {
    let mut ops = String::from("BT\n3 Tr\n");
    for w in words {
        let (a, b) = (num(w.dir.0, 5), num(w.dir.1, 5));
        let (c, d) = (num(-w.dir.1, 5), num(w.dir.0, 5));
        ops.push_str(&format!(
            "/{FONT_RESOURCE} {} Tf\n{} Tz\n{a} {b} {c} {d} {} {} Tm\n<{}> Tj\n{} Tz\n{a} {b} {c} {d} {} {} Tm\n<0020> Tj\n",
            num(w.size, 3),
            num(w.scale, 3),
            num(w.origin.0, 3),
            num(w.origin.1, 3),
            hex(&w.cids),
            num(w.space.1, 3),
            num(w.space.0.0, 3),
            num(w.space.0.1, 3),
        ));
    }
    ops.push_str("ET\n");
    ops.into_bytes()
}

/// QF-9601: the frame of an image drawn turned for reading (the upload as it
/// was, in points) and the matrix that draws it where `image_matrix` draws
/// the image, so the words stay on their glyphs.
pub fn image_frame(rotation: u16, w: f64, h: f64) -> ((f64, f64), [f64; 6]) {
    let m = image_matrix(rotation, w, h);
    let (fw, fh) = if matches!(rotation % 360, 90 | 270) {
        (h, w)
    } else {
        (w, h)
    };
    (
        (fw, fh),
        [m[0] / fw, m[1] / fw, m[2] / fh, m[3] / fh, m[4], m[5]],
    )
}

fn number_of(doc: &Document, obj: &Object) -> Option<f64> {
    match doc.dereference(obj).ok()?.1 {
        Object::Integer(i) => Some(*i as f64),
        Object::Real(r) => Some(f64::from(*r)),
        _ => None,
    }
}

/// QF-9600: the frame a source page was read in (its crop box as shown,
/// `/Rotate` applied, in points) and the matrix from that frame (y up) to
/// the page's own user space, so a layer drawn over the untouched page sits
/// on the glyphs the read saw.
pub fn page_frame(doc: &Document, page_id: ObjectId) -> ((f64, f64), [f64; 6]) {
    let mut area = [0.0, 0.0, LETTER.0, LETTER.1];
    for key in [b"CropBox".as_slice(), b"MediaBox".as_slice()] {
        let found = inherited(doc, page_id, key)
            .and_then(|obj| doc.dereference(obj).ok())
            .and_then(|(_, obj)| obj.as_array().ok())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| number_of(doc, item))
                    .collect::<Vec<f64>>()
            });
        if let Some([a, b, c, d]) = found.as_deref()
            && (a - c).abs() > 0.0
            && (b - d).abs() > 0.0
        {
            area = [a.min(*c), b.min(*d), a.max(*c), b.max(*d)];
            break;
        }
    }
    let rotate = inherited(doc, page_id, b"Rotate")
        .and_then(|obj| number_of(doc, obj))
        .map_or(0, |r| (r as i64).rem_euclid(360));
    let [x0, y0, x1, y1] = area;
    let (cw, ch) = (x1 - x0, y1 - y0);
    match rotate {
        90 => ((ch, cw), [0.0, 1.0, -1.0, 0.0, x1, y0]),
        180 => ((cw, ch), [-1.0, 0.0, 0.0, -1.0, x1, y1]),
        270 => ((ch, cw), [0.0, -1.0, 1.0, 0.0, x0, y1]),
        _ => ((cw, ch), [1.0, 0.0, 0.0, 1.0, x0, y0]),
    }
}

fn source_frame(source: &Source, page_in_file: u32) -> ((f64, f64), [f64; 6]) {
    match source.pages.get(&page_in_file) {
        Some(id) => page_frame(&source.doc, *id),
        None => ((LETTER.0, LETTER.1), [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]),
    }
}

fn flate_stream(dict: Dictionary, content: &[u8]) -> Stream {
    let mut dict = dict;
    dict.set("Filter", "FlateDecode");
    Stream::new(dict, flate(content)).with_compression(false)
}

fn real(v: f64) -> Object {
    Object::Real(v as f32)
}

/// The image's placement matrix for the page's reading rotation.
fn image_matrix(rotation: u16, w: f64, h: f64) -> [f64; 6] {
    match rotation % 360 {
        90 => [0.0, -h, w, 0.0, 0.0, h],
        180 => [-w, 0.0, 0.0, -h, w, h],
        270 => [0.0, h, -w, 0.0, w, 0.0],
        _ => [w, 0.0, 0.0, h, 0.0, 0.0],
    }
}

// -- Copying born-digital pages ------------------------------------------

struct Source {
    doc: Document,
    map: HashMap<ObjectId, ObjectId>,
    pages: BTreeMap<u32, ObjectId>,
}

/// QF-4701 (security assessment 2026-11-10 WF-56): the customer's PDF is
/// loaded with the per-stream decode cap (and so the whole-load budget of the
/// vendored lopdf), never unbounded.
pub const SOURCE_MAX_DECOMPRESSED: usize = 256 << 20;
/// The most objects copied out of one source PDF.
pub const MAX_COPIED_OBJECTS: usize = 500_000;

fn load_source(bytes: &[u8]) -> OcrResult<Source> {
    let doc = Document::load_mem_with_options(
        bytes,
        lopdf::LoadOptions::with_max_decompressed_size(SOURCE_MAX_DECOMPRESSED),
    )
    .map_err(|e| OcrError::new(OcrErrorCode::FileCorrupt, format!("source PDF: {e}")))?;
    if doc.is_encrypted() {
        return Err(OcrError::new(
            OcrErrorCode::FileEncrypted,
            "source PDF is encrypted",
        ));
    }
    let pages = doc.get_pages();
    Ok(Source {
        doc,
        map: HashMap::new(),
        pages,
    })
}

fn is_page_node(obj: &Object) -> bool {
    let dict = match obj {
        Object::Dictionary(d) => d,
        Object::Stream(s) => &s.dict,
        _ => return false,
    };
    matches!(dict.get(b"Type"), Ok(Object::Name(n)) if n == b"Page" || n == b"Pages")
}

/// Deep-copies `obj` into `out`. References to other pages (link targets,
/// annotation owners, the page tree) become null so no other page is pulled in.
///
/// QF-4701 (WF-56): referenced objects are copied from a worklist, not by
/// recursion, so a chain of thousands of objects (`10 0 R` -> `11 0 R` -> ...)
/// costs no stack; direct nesting inside one object is bounded by the parser.
/// At most [`MAX_COPIED_OBJECTS`] objects are copied per source; references
/// past that become null.
fn copy_object(
    out: &mut Document,
    src: &Document,
    map: &mut HashMap<ObjectId, ObjectId>,
    obj: &Object,
) -> Object {
    let mut pending: Vec<(ObjectId, ObjectId)> = Vec::new();
    let copied = translate(out, src, map, obj, &mut pending);
    while let Some((old, new)) = pending.pop() {
        let Ok(target) = src.get_object(old) else {
            out.objects.insert(new, Object::Null);
            continue;
        };
        let body = translate(out, src, map, target, &mut pending);
        out.objects.insert(new, body);
    }
    copied
}

/// Copies one object's direct structure; references are mapped to new ids
/// and queued on `pending` for their bodies.
fn translate(
    out: &mut Document,
    src: &Document,
    map: &mut HashMap<ObjectId, ObjectId>,
    obj: &Object,
    pending: &mut Vec<(ObjectId, ObjectId)>,
) -> Object {
    match obj {
        Object::Reference(id) => {
            if let Some(new) = map.get(id) {
                return Object::Reference(*new);
            }
            let Ok(target) = src.get_object(*id) else {
                return Object::Null;
            };
            if is_page_node(target) || map.len() >= MAX_COPIED_OBJECTS {
                return Object::Null;
            }
            let new = out.new_object_id();
            map.insert(*id, new);
            pending.push((*id, new));
            Object::Reference(new)
        }
        Object::Array(items) => Object::Array(
            items
                .iter()
                .map(|i| translate(out, src, map, i, pending))
                .collect(),
        ),
        Object::Dictionary(d) => Object::Dictionary(translate_dict(out, src, map, d, pending)),
        Object::Stream(s) => {
            let dict = translate_dict(out, src, map, &s.dict, pending);
            let mut stream = Stream::new(dict, s.content.clone()).with_compression(false);
            stream.dict.set("Length", s.content.len() as i64);
            Object::Stream(stream)
        }
        other => other.clone(),
    }
}

fn translate_dict(
    out: &mut Document,
    src: &Document,
    map: &mut HashMap<ObjectId, ObjectId>,
    d: &Dictionary,
    pending: &mut Vec<(ObjectId, ObjectId)>,
) -> Dictionary {
    let mut copy = Dictionary::new();
    for (k, v) in d.iter() {
        copy.set(k.clone(), translate(out, src, map, v, pending));
    }
    copy
}

fn inherited<'a>(doc: &'a Document, mut id: ObjectId, key: &[u8]) -> Option<&'a Object> {
    for _ in 0..64 {
        let dict = doc.get_dictionary(id).ok()?;
        if let Ok(v) = dict.get(key) {
            return Some(v);
        }
        id = dict.get(b"Parent").ok()?.as_reference().ok()?;
    }
    None
}

/// Copies page `page_in_file` of `src` as a child of `parent`.
fn import_page(
    out: &mut Document,
    src: &mut Source,
    page_in_file: u32,
    parent: ObjectId,
) -> Option<ObjectId> {
    let page_id = *src.pages.get(&page_in_file)?;
    let page = src.doc.get_dictionary(page_id).ok()?.clone();
    let new_id = out.new_object_id();
    src.map.insert(page_id, new_id);
    let mut dict = Dictionary::new();
    for (k, v) in page.iter() {
        if k.as_slice() != b"Parent" {
            dict.set(k.clone(), copy_object(out, &src.doc, &mut src.map, v));
        }
    }
    for key in ["Resources", "MediaBox", "CropBox", "Rotate"] {
        if !dict.has(key.as_bytes())
            && let Some(v) = inherited(&src.doc, page_id, key.as_bytes()).cloned()
        {
            dict.set(key, copy_object(out, &src.doc, &mut src.map, &v));
        }
    }
    if !dict.has(b"MediaBox") {
        dict.set(
            "MediaBox",
            vec![0.into(), 0.into(), real(LETTER.0), real(LETTER.1)],
        );
    }
    dict.set("Parent", parent);
    out.objects.insert(new_id, Object::Dictionary(dict));
    Some(new_id)
}

// -- PDF/A ------------------------------------------------------------------

fn xmp(engine: &str) -> Vec<u8> {
    format!(
        "<?xpacket begin=\"\u{FEFF}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n\
 <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
  <rdf:Description rdf:about=\"\" xmlns:pdfaid=\"http://www.aiim.org/pdfa/ns/id/\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:pdf=\"http://ns.adobe.com/pdf/1.3/\" xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\">\n\
   <pdfaid:part>2</pdfaid:part>\n\
   <pdfaid:conformance>B</pdfaid:conformance>\n\
   <dc:format>application/pdf</dc:format>\n\
   <pdf:Producer>{engine}</pdf:Producer>\n\
   <xmp:CreatorTool>{engine}</xmp:CreatorTool>\n\
  </rdf:Description>\n\
 </rdf:RDF>\n\
</x:xmpmeta>\n\
<?xpacket end=\"w\"?>"
    )
    .into_bytes()
}

/// A document ID from everything that shapes the output, so the same
/// inputs always give the same ID.
fn document_id(doc: &OcrDocument, inputs: &RenderInputs<'_>) -> Vec<u8> {
    let mut h = Sha256::new();
    h.update(crate::canonical::render(doc));
    for (no, img) in &inputs.page_images {
        h.update(no.to_be_bytes());
        h.update(Sha256::digest(&img.bytes));
    }
    for (no, pdf) in &inputs.source_pdfs {
        h.update(no.to_be_bytes());
        h.update(Sha256::digest(pdf));
    }
    h.update([
        u8::from(inputs.options.pdfa),
        inputs.options.rtl_glyph_order as u8,
    ]);
    h.finalize()[..16].to_vec()
}

// -- The writer -------------------------------------------------------------

enum Plan<'a> {
    Copy {
        file: u32,
        page_in_file: u32,
    },
    /// QF-9600: a read page of a source PDF (a scan or a photo, with or
    /// without a little live text) is the original page, untouched, with the
    /// invisible text layer drawn over it.
    Overlay {
        file: u32,
        page_in_file: u32,
    },
    Draw {
        image: Option<&'a PageImage>,
    },
}

/// A page's text layer: words placed straight in the page box (an upright
/// drawn page), or along each word's own baseline in a frame that `matrix`
/// maps onto the page (an original page under its `/Rotate`, an image drawn
/// turned for reading).
enum Layer {
    Flat(f64, f64, Vec<Placement>),
    Oriented {
        frame: (f64, f64),
        matrix: [f64; 6],
        words: Vec<OrientedPlacement>,
    },
}

impl Layer {
    fn is_empty(&self) -> bool {
        match self {
            Layer::Flat(_, _, words) => words.is_empty(),
            Layer::Oriented { words, .. } => words.is_empty(),
        }
    }

    /// The layer Form XObject's BBox and content stream.
    fn form(&self) -> ((f64, f64), Vec<u8>) {
        match self {
            Layer::Flat(w, h, words) => ((*w, *h), layer_content(words)),
            Layer::Oriented { frame, words, .. } => (*frame, layer_content_oriented(words)),
        }
    }

    /// The operators that draw the layer Form named `name`.
    fn draw(&self, name: &str) -> String {
        match self {
            Layer::Flat(..) => format!("/{name} Do\n"),
            Layer::Oriented { matrix, .. } => format!(
                "q\n{} cm\n/{name} Do\nQ\n",
                matrix.map(|v| num(v, 4)).join(" ")
            ),
        }
    }
}

fn layer_form(out: &mut Document, font: ObjectId, layer: &Layer) -> ObjectId {
    let ((w, h), content) = layer.form();
    let mut form = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Form",
        "BBox" => vec![0.into(), 0.into(), real(w), real(h)],
        "Resources" => dictionary! { "Font" => dictionary! { FONT_RESOURCE => font } },
    };
    form.set("FormType", 1);
    out.add_object(flate_stream(form, &content))
}

/// QF-9600: draws `layer` over the imported original page `page_id`. The
/// page's own content is wrapped in `q … Q` (so a transform it leaves set
/// cannot move the layer), its resources become a page-local copy with the
/// layer under a name the page does not use, and nothing it draws changes.
fn overlay_layer(
    out: &mut Document,
    page_id: ObjectId,
    form: ObjectId,
    layer: &Layer,
) -> OcrResult<()> {
    let internal =
        |e: lopdf::Error| OcrError::new(OcrErrorCode::InternalError, format!("text layer: {e}"));
    let page = out.get_dictionary(page_id).map_err(internal)?.clone();
    let local = |out: &Document, obj: Option<&Object>| -> Dictionary {
        match obj {
            Some(Object::Reference(id)) => out
                .get_dictionary(*id)
                .cloned()
                .unwrap_or_else(|_| Dictionary::new()),
            Some(Object::Dictionary(d)) => d.clone(),
            _ => Dictionary::new(),
        }
    };
    let mut resources = local(&*out, page.get(b"Resources").ok());
    let mut xobjects = local(&*out, resources.get(b"XObject").ok());
    let mut name = LAYER_RESOURCE.to_owned();
    let mut n = 1;
    while xobjects.has(name.as_bytes()) {
        name = format!("{LAYER_RESOURCE}{n}");
        n += 1;
    }
    xobjects.set(name.as_str(), form);
    resources.set("XObject", xobjects);
    let before = out.add_object(Stream::new(Dictionary::new(), b"q\n".to_vec()));
    let after = out.add_object(flate_stream(
        Dictionary::new(),
        format!("Q\n{}", layer.draw(&name)).as_bytes(),
    ));
    let mut contents = vec![Object::Reference(before)];
    match page.get(b"Contents") {
        Ok(Object::Array(items)) => contents.extend(items.iter().cloned()),
        Ok(Object::Reference(id)) => match out.get_object(*id) {
            Ok(Object::Array(items)) => contents.extend(items.iter().cloned()),
            _ => contents.push(Object::Reference(*id)),
        },
        _ => {}
    }
    contents.push(Object::Reference(after));
    let page = out.get_dictionary_mut(page_id).map_err(internal)?;
    page.set("Resources", resources);
    page.set("Contents", contents);
    Ok(())
}

/// Renders the searchable PDF.
pub fn render(doc: &OcrDocument, inputs: &RenderInputs<'_>) -> OcrResult<Vec<u8>> {
    let opts = &inputs.options;
    let mut out = Document::with_version("1.7");
    out.reference_table.cross_reference_type = XrefType::CrossReferenceTable;
    let pages_id = out.new_object_id();

    let mut sources: BTreeMap<u32, Source> = BTreeMap::new();
    let mut plans = Vec::new();
    for page in &doc.pages {
        let file = page.source.file_index;
        // QF-9600: every page of a source PDF is kept as it is (born-digital
        // ones as they are, read ones under their text layer), never redrawn
        // from its raster.
        let in_source = match inputs.source_pdfs.get(&file) {
            Some(bytes) => {
                let source = match sources.entry(file) {
                    std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::btree_map::Entry::Vacant(e) => e.insert(load_source(bytes)?),
                };
                source.pages.contains_key(&page.source.page_in_file)
            }
            None => false,
        };
        let page_in_file = page.source.page_in_file;
        plans.push(match (in_source, page.kind == PageKind::BornDigital) {
            (true, true) => Plan::Copy { file, page_in_file },
            (true, false) => Plan::Overlay { file, page_in_file },
            (false, _) => Plan::Draw {
                image: inputs.page_images.get(&page.page_no).copied(),
            },
        });
    }

    // Place every word first, so the one font knows every character used.
    let mut cids = CidMap::default();
    let mut layers: Vec<Option<Layer>> = Vec::new();
    for (page, plan) in doc.pages.iter().zip(&plans) {
        layers.push(match plan {
            Plan::Copy { .. } => None,
            Plan::Overlay { file, page_in_file } => {
                let source = sources.get(file).expect("loaded above");
                let (frame, matrix) = source_frame(source, *page_in_file);
                Some(Layer::Oriented {
                    frame,
                    matrix,
                    // Words already live on the page are not written twice.
                    words: place_words_oriented(
                        page,
                        frame.0,
                        frame.1,
                        &mut cids,
                        opts.rtl_glyph_order,
                        true,
                    ),
                })
            }
            Plan::Draw { image } => {
                let (w, h) = page_points(page, *image, opts.default_dpi);
                if page.size.rotation % 360 == 0 {
                    Some(Layer::Flat(
                        w,
                        h,
                        place_words(page, w, h, &mut cids, opts.rtl_glyph_order),
                    ))
                } else {
                    // QF-9601: the image is drawn turned for reading; the
                    // words (on the upload as it was) turn with it.
                    let (frame, matrix) = image_frame(page.size.rotation, w, h);
                    Some(Layer::Oriented {
                        frame,
                        matrix,
                        words: place_words_oriented(
                            page,
                            frame.0,
                            frame.1,
                            &mut cids,
                            opts.rtl_glyph_order,
                            false,
                        ),
                    })
                }
            }
        });
    }
    let any_text = layers.iter().flatten().any(|layer| !layer.is_empty());
    let font = any_text.then(|| font::glyphless_font(&mut out, &cids));

    let mut kids: Vec<Object> = Vec::new();
    for ((page, plan), layer) in doc.pages.iter().zip(&plans).zip(layers) {
        let page_id = match (plan, layer) {
            (Plan::Copy { file, page_in_file }, _) => {
                let source = sources.get_mut(file).expect("loaded above");
                import_page(&mut out, source, *page_in_file, pages_id).expect("page checked above")
            }
            (Plan::Overlay { file, page_in_file }, layer) => {
                let source = sources.get_mut(file).expect("loaded above");
                let id = import_page(&mut out, source, *page_in_file, pages_id)
                    .expect("page checked above");
                if let (Some(font), Some(layer)) = (font, layer.filter(|l| !l.is_empty())) {
                    let form = layer_form(&mut out, font, &layer);
                    overlay_layer(&mut out, id, form, &layer)?;
                }
                id
            }
            (Plan::Draw { image }, Some(layer)) => {
                let (w, h) = page_points(page, *image, opts.default_dpi);
                let mut content = String::new();
                let mut xobjects = Dictionary::new();
                if let Some(image) = image {
                    let embedded = image::embed(&mut out, image)?;
                    let m = image_matrix(page.size.rotation, w, h);
                    content.push_str(&format!(
                        "q\n{} cm\n/{IMAGE_RESOURCE} Do\nQ\n",
                        m.map(|v| num(v, 4)).join(" ")
                    ));
                    xobjects.set(IMAGE_RESOURCE, embedded.id);
                }
                if let (Some(font), false) = (font, layer.is_empty()) {
                    let layer_id = layer_form(&mut out, font, &layer);
                    content.push_str(&layer.draw(LAYER_RESOURCE));
                    xobjects.set(LAYER_RESOURCE, layer_id);
                }
                let contents = out.add_object(flate_stream(Dictionary::new(), content.as_bytes()));
                let mut resources = Dictionary::new();
                if !xobjects.is_empty() {
                    resources.set("XObject", xobjects);
                }
                out.add_object(dictionary! {
                    "Type" => "Page",
                    "Parent" => pages_id,
                    "MediaBox" => vec![0.into(), 0.into(), real(w), real(h)],
                    "Resources" => resources,
                    "Contents" => contents,
                })
            }
            (Plan::Draw { .. }, None) => unreachable!("drawn pages always have a layer entry"),
        };
        kids.push(page_id.into());
    }
    if kids.is_empty() {
        let contents = out.add_object(flate_stream(Dictionary::new(), b""));
        kids.push(
            out.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), real(LETTER.0), real(LETTER.1)],
                "Resources" => Dictionary::new(),
                "Contents" => contents,
            })
            .into(),
        );
    }
    let count = kids.len() as i64;
    out.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => count }),
    );

    let engine = engine_name(doc);
    let mut catalog = dictionary! { "Type" => "Catalog", "Pages" => pages_id };
    if opts.pdfa {
        let mut meta = Stream::new(
            dictionary! { "Type" => "Metadata", "Subtype" => "XML" },
            xmp(engine),
        );
        meta.allows_compression = false;
        catalog.set("Metadata", out.add_object(meta));
        let profile = icc::srgb_profile();
        let icc_id = out.add_object(flate_stream(dictionary! { "N" => 3 }, &profile));
        let intent = dictionary! {
            "Type" => "OutputIntent",
            "S" => "GTS_PDFA1",
            "OutputConditionIdentifier" => Object::string_literal("sRGB IEC61966-2.1"),
            "Info" => Object::string_literal("sRGB IEC61966-2.1"),
            "DestOutputProfile" => icc_id,
        };
        catalog.set("OutputIntents", vec![Object::Dictionary(intent)]);
    }
    let catalog_id = out.add_object(catalog);
    let info_id = out.add_object(dictionary! { "Producer" => Object::string_literal(engine) });
    out.trailer.set("Root", catalog_id);
    out.trailer.set("Info", info_id);
    let id = Object::String(document_id(doc, inputs), StringFormat::Hexadecimal);
    out.trailer.set("ID", vec![id.clone(), id]);

    let mut bytes = Vec::new();
    out.save_to(&mut bytes)
        .map_err(|e| OcrError::new(OcrErrorCode::InternalError, format!("writing the PDF: {e}")))?;
    Ok(bytes)
}

#[cfg(test)]
mod tests;
