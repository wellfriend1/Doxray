//! Office Open XML: DOCX and PPTX text, XLSX cells from the cached values
//! (formulas are never evaluated), and every embedded image of at least
//! 10 KB as its own page.
//!
//! Every XML part is streamed ([`crate::xml`]): read event by event from
//! its ZIP entry, never held whole or built into a tree, so a part up to
//! the archive limit costs what it yields, not several times its size. DTDs
//! are refused (no entity can expand), and a part that is not well-formed
//! gives nothing, as before.
//!
//! * DOCX: the main document's paragraphs (tables included, in order). The
//!   final text is read: insertions count, deletions (`w:delText`) and field
//!   codes do not. Pages split at explicit page breaks and at Word's
//!   `lastRenderedPageBreak` markers.
//! * PPTX: one page per slide, in presentation order. Each shape's text is
//!   placed inside the shape's box on the slide.
//! * XLSX: one page per sheet with its cells, row-major. The cell cap
//!   ([`MAX_SHEET_CELLS`]) applies while a sheet streams: past it, nothing
//!   more of the sheet is kept.
//!
//! Page limits apply while reading too: the `_up_to` readers keep at most
//! the pages the job can still take plus one (the one intake refuses), and
//! stop reading slides and sheets past that.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io::BufRead;

use ocr_core::{BoxN, NativeWord, OcrError, OcrErrorCode};

use crate::safezip::SafeZip;
use crate::text::flow_words;
use crate::xml::{Pull, Step, XmlResult};

/// The area of a page that estimated text fills.
pub const TEXT_AREA: BoxN = BoxN {
    x0: 0.1,
    y0: 0.08,
    x1: 0.9,
    y1: 0.92,
};

/// Embedded media under this size (icons, bullets, logos) are not pages.
pub const MIN_EMBEDDED_IMAGE: usize = 10 * 1024;

/// A page of native text.
#[derive(Clone, Debug, PartialEq)]
pub struct TextPage {
    pub text: String,
    pub words: Vec<NativeWord>,
}

type PartPull<'a> = Pull<&'a mut dyn BufRead>;

/// Streams the part `name` through `read`; `None` when the part is missing,
/// cannot be read or is not well-formed.
fn read_part<T>(
    zip: &mut SafeZip<'_>,
    name: &str,
    read: impl FnOnce(&mut PartPull<'_>) -> XmlResult<T>,
) -> Option<T> {
    let mut source = zip.reader(name)?;
    let mut pull = Pull::new(&mut source as &mut dyn BufRead);
    read(&mut pull).ok()
}

/// Relationship id to target, resolved against `base` (the part's folder).
fn relationships(zip: &mut SafeZip<'_>, rels_path: &str, base: &str) -> BTreeMap<String, String> {
    read_part(zip, rels_path, |x| {
        let mut out = BTreeMap::new();
        loop {
            match x.next()? {
                Step::Open(t) if t.local() == "Relationship" => {
                    if let (Some(id), Some(target)) = (t.attr("Id")?, t.attr("Target")?) {
                        let path = match target.strip_prefix('/') {
                            Some(abs) => abs.to_string(),
                            None => normalize_path(&format!("{base}/{target}")),
                        };
                        out.insert(id.into_owned(), path);
                    }
                }
                Step::End => return Ok(out),
                _ => {}
            }
        }
    })
    .unwrap_or_default()
}

pub(crate) fn normalize_path(p: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

fn page(paragraphs: &[String]) -> TextPage {
    let text = paragraphs.join("\n");
    let words = flow_words(&text, TEXT_AREA);
    TextPage { text, words }
}

/// DOCX pages of text.
pub fn docx_pages(zip: &mut SafeZip<'_>) -> Vec<TextPage> {
    docx_pages_up_to(zip, usize::MAX)
}

/// [`docx_pages`], keeping at most `keep` pages. The rest of the document
/// is still read to its end (not kept), so a part that is not well-formed
/// still gives nothing.
pub fn docx_pages_up_to(zip: &mut SafeZip<'_>, keep: usize) -> Vec<TextPage> {
    read_part(zip, "word/document.xml", |x| docx_walk(x, keep)).unwrap_or_default()
}

/// The paragraphs of the page being read and the pages done.
struct DocxPages {
    keep: usize,
    done: Vec<TextPage>,
    current: Vec<String>,
    para: String,
}

impl DocxPages {
    fn full(&self) -> bool {
        self.done.len() >= self.keep
    }

    fn flush(&mut self) {
        let p = std::mem::take(&mut self.para);
        if !self.full() {
            self.current.push(p.trim_end().to_string());
        }
    }

    /// The current page is finished (a new one starts).
    fn next_page(&mut self) {
        let p: Vec<String> = std::mem::take(&mut self.current)
            .into_iter()
            .filter(|l| !l.trim().is_empty())
            .collect();
        if !p.is_empty() && !self.full() {
            self.done.push(page(&p));
        }
    }
}

/// The body's walk, as a stream: deleted text, field instructions and
/// phonetic runs are skipped with their subtrees; a `t` gives its first
/// text child; tabs, breaks and page markers act once and their subtrees
/// are not read; a paragraph's text is flushed when it closes. Only the
/// first `body` is read.
fn docx_walk(x: &mut PartPull<'_>, keep: usize) -> XmlResult<Vec<TextPage>> {
    let mut pages = DocxPages {
        keep,
        done: Vec::new(),
        current: Vec::new(),
        para: String::new(),
    };
    // `None` until the first `body` opens; then, per open element read
    // inside it (the body first), whether it is a paragraph.
    let mut walked: Option<Vec<bool>> = None;
    let mut body_done = false;
    // Open elements whose subtree is not read (the first one counted).
    let mut skipped = 0usize;
    // Inside a `t`, before its first non-text child.
    let mut first_text = false;
    loop {
        match x.next()? {
            Step::End => break,
            _ if body_done => {}
            Step::Open(tag) => {
                first_text = false;
                let Some(stack) = walked.as_mut() else {
                    if tag.local() == "body" {
                        walked = Some(vec![false]);
                    }
                    continue;
                };
                if skipped > 0 {
                    skipped += 1;
                    continue;
                }
                match tag.local() {
                    "del" | "delText" | "instrText" | "rPh" => skipped = 1,
                    "t" => {
                        first_text = true;
                        skipped = 1;
                    }
                    "tab" => {
                        pages.para.push('\t');
                        skipped = 1;
                    }
                    "br" if tag.attr("type")?.as_deref() == Some("page") => {
                        pages.flush();
                        pages.next_page();
                        skipped = 1;
                    }
                    "br" | "cr" => {
                        pages.para.push('\n');
                        skipped = 1;
                    }
                    "lastRenderedPageBreak" => {
                        // Text before the marker stays on the previous page.
                        let pending = std::mem::take(&mut pages.para);
                        if !pending.trim().is_empty() && !pages.full() {
                            pages.current.push(pending);
                        }
                        if !pages.current.is_empty() {
                            pages.next_page();
                        }
                        skipped = 1;
                    }
                    "p" => stack.push(true),
                    _ => stack.push(false),
                }
            }
            Step::Close => {
                first_text = false;
                let Some(stack) = walked.as_mut() else {
                    continue;
                };
                if skipped > 0 {
                    skipped -= 1;
                    continue;
                }
                if stack.pop() == Some(true) {
                    pages.flush();
                }
                if stack.is_empty() {
                    body_done = true;
                }
            }
            Step::Text(text) => {
                if first_text && !pages.full() {
                    pages.para.push_str(&text);
                }
            }
            Step::Other => first_text = false,
        }
    }
    pages.next_page();
    Ok(pages.done)
}

fn num(v: Option<Cow<'_, str>>) -> Option<f64> {
    v.and_then(|v| v.parse::<f64>().ok())
}

/// PPTX slides as pages of text, with each shape's words inside its box.
pub fn pptx_pages(zip: &mut SafeZip<'_>) -> Vec<TextPage> {
    pptx_pages_up_to(zip, usize::MAX)
}

/// [`pptx_pages`], stopping once `keep` pages are read.
pub fn pptx_pages_up_to(zip: &mut SafeZip<'_>, keep: usize) -> Vec<TextPage> {
    let rels = relationships(zip, "ppt/_rels/presentation.xml.rels", "ppt");
    // The first `sldSz` and the slides in presentation order; nothing of a
    // presentation part that is not well-formed.
    let presentation = read_part(zip, "ppt/presentation.xml", |x| {
        let mut size: Option<(f64, f64)> = None;
        let mut seen_size = false;
        let mut order: Vec<String> = Vec::new();
        loop {
            match x.next()? {
                Step::Open(t) if t.local() == "sldSz" && !seen_size => {
                    seen_size = true;
                    if let (Some(cx), Some(cy)) = (num(t.attr("cx")?), num(t.attr("cy")?)) {
                        size = Some((cx.max(1.0), cy.max(1.0)));
                    }
                }
                Step::Open(t) if t.local() == "sldId" => {
                    if let Some(target) = t.attr_ns("id")?.and_then(|id| rels.get(&*id)) {
                        order.push(target.clone());
                    }
                }
                Step::End => return Ok((size, order)),
                _ => {}
            }
        }
    });
    let (size, mut order) = presentation.unwrap_or_default();
    let slide_size = size.unwrap_or((9_144_000.0, 6_858_000.0));
    if order.is_empty() {
        let mut slides: Vec<(u32, String)> = zip
            .entries
            .iter()
            .filter_map(|e| {
                let n = e
                    .name
                    .strip_prefix("ppt/slides/slide")?
                    .strip_suffix(".xml")?;
                Some((n.parse().ok()?, e.name.clone()))
            })
            .collect();
        slides.sort();
        order = slides.into_iter().map(|(_, n)| n).collect();
    }
    let mut pages = Vec::new();
    for path in order {
        if pages.len() >= keep {
            break;
        }
        if let Some(Some(p)) = read_part(zip, &path, |x| slide_page(x, slide_size)) {
            pages.push(p);
        }
    }
    pages
}

/// A shape on a slide: the DrawingML paragraphs and the transforms that
/// open inside it, as ranges of the slide's lists (document order).
struct ShapeSpan {
    paragraphs: (usize, usize),
    xfrms: (usize, usize),
}

/// A transform's first `off` and first `ext` child.
#[derive(Default)]
struct Xfrm {
    off: Option<[Option<f64>; 2]>,
    ext: Option<[Option<f64>; 2]>,
}

#[derive(Clone, Copy, PartialEq)]
enum SlideOpen {
    Shape(usize),
    Paragraph,
    Xfrm(usize),
    Other,
}

/// One slide: every shape (`sp`, `graphicFrame`) with its DrawingML
/// paragraphs (the `t` texts inside each), placed in the box of the first
/// transform inside the shape.
fn slide_page(x: &mut PartPull<'_>, slide: (f64, f64)) -> XmlResult<Option<TextPage>> {
    let mut stack: Vec<SlideOpen> = Vec::new();
    let mut shapes: Vec<ShapeSpan> = Vec::new();
    let mut paragraphs: Vec<String> = Vec::new();
    let mut open_paragraphs: Vec<usize> = Vec::new();
    let mut xfrms: Vec<Xfrm> = Vec::new();
    // Inside a `t` within a paragraph, before its first non-text child.
    let mut first_text = false;
    loop {
        match x.next()? {
            Step::Open(tag) => {
                first_text = false;
                let parent = stack.last().copied();
                let local = tag.local();
                let open = match local {
                    "sp" | "graphicFrame" => {
                        shapes.push(ShapeSpan {
                            paragraphs: (paragraphs.len(), paragraphs.len()),
                            xfrms: (xfrms.len(), xfrms.len()),
                        });
                        SlideOpen::Shape(shapes.len() - 1)
                    }
                    "p" if tag.namespace.is_some_and(|ns| ns.contains("drawingml")) => {
                        open_paragraphs.push(paragraphs.len());
                        paragraphs.push(String::new());
                        SlideOpen::Paragraph
                    }
                    "xfrm" => {
                        xfrms.push(Xfrm::default());
                        SlideOpen::Xfrm(xfrms.len() - 1)
                    }
                    _ => {
                        if let Some(SlideOpen::Xfrm(i)) = parent {
                            let xf = &mut xfrms[i];
                            if local == "off" && xf.off.is_none() {
                                xf.off = Some([num(tag.attr("x")?), num(tag.attr("y")?)]);
                            } else if local == "ext" && xf.ext.is_none() {
                                xf.ext = Some([num(tag.attr("cx")?), num(tag.attr("cy")?)]);
                            }
                        }
                        first_text = local == "t" && !open_paragraphs.is_empty();
                        SlideOpen::Other
                    }
                };
                stack.push(open);
            }
            Step::Close => {
                first_text = false;
                match stack.pop() {
                    Some(SlideOpen::Shape(i)) => {
                        shapes[i].paragraphs.1 = paragraphs.len();
                        shapes[i].xfrms.1 = xfrms.len();
                    }
                    Some(SlideOpen::Paragraph) => {
                        open_paragraphs.pop();
                    }
                    _ => {}
                }
            }
            Step::Text(text) => {
                if first_text {
                    for &p in &open_paragraphs {
                        paragraphs[p].push_str(&text);
                    }
                }
            }
            Step::Other => first_text = false,
            Step::End => break,
        }
    }
    let mut text_parts: Vec<String> = Vec::new();
    let mut words = Vec::new();
    for shape in &shapes {
        let paras: Vec<&str> = paragraphs[shape.paragraphs.0..shape.paragraphs.1]
            .iter()
            .map(String::as_str)
            .filter(|s| !s.trim().is_empty())
            .collect();
        if paras.is_empty() {
            continue;
        }
        let area = xfrms[shape.xfrms.0..shape.xfrms.1]
            .first()
            .and_then(|xf| {
                let ([x, y], [cx, cy]) = (xf.off?, xf.ext?);
                let (x, y, cx, cy) = (x?, y?, cx?, cy?);
                Some(BoxN::new(
                    (x / slide.0) as f32,
                    (y / slide.1) as f32,
                    ((x + cx) / slide.0) as f32,
                    ((y + cy) / slide.1) as f32,
                ))
            })
            .filter(|b| b.area() > 0.0)
            .unwrap_or(TEXT_AREA);
        let text = paras.join("\n");
        words.extend(flow_words(&text, area));
        text_parts.push(text);
    }
    Ok((!text_parts.is_empty()).then(|| TextPage {
        text: text_parts.join("\n"),
        words,
    }))
}

/// Excel's sheet size: rows and columns past these are not valid cells.
pub(crate) const MAX_ROWS: usize = 1_048_576;
pub(crate) const MAX_COLS: usize = 16_384;
/// The most grid cells (empty ones included) a sheet or CSV file becomes.
/// The grid is dense, so one value far to the right of each row costs a
/// whole row of empty cells, and every cell, empty or not, costs about 1 KB
/// by the time the page and its outputs are built (a 5 MB CSV of 5 million
/// mostly empty fields peaked at 4.7 GB). Past this the sheet is refused
/// (`file_too_large`) instead of being expanded.
pub const MAX_SHEET_CELLS: usize = 1_000_000;

/// A0-style cell reference to zero-based (row, column).
pub(crate) fn cell_ref(r: &str) -> Option<(usize, usize)> {
    let split = r.find(|c: char| c.is_ascii_digit())?;
    let (letters, digits) = r.split_at(split);
    let mut col = 0usize;
    if letters.len() > 3 {
        return None;
    }
    for c in letters.bytes() {
        if !c.is_ascii_alphabetic() {
            return None;
        }
        col = col * 26 + (c.to_ascii_uppercase() - b'A' + 1) as usize;
    }
    let row: usize = digits.parse().ok()?;
    (col >= 1 && row >= 1 && col <= MAX_COLS && row <= MAX_ROWS).then(|| (row - 1, col - 1))
}

/// One sheet's cells.
#[derive(Clone, Debug, PartialEq)]
pub struct Sheet {
    pub name: String,
    pub cells: Vec<Vec<String>>,
}

/// A sheet that was not read: its name and why (an intake error code).
#[derive(Debug)]
pub struct SheetRejected {
    pub name: String,
    pub error: OcrError,
}

#[derive(Clone, Copy, PartialEq)]
enum SharedOpen {
    Item,
    Phonetic,
    Other,
}

/// The shared strings: each `si`'s `t` texts (phonetic `rPh` runs left
/// out), in order.
fn shared_strings(zip: &mut SafeZip<'_>) -> Vec<String> {
    read_part(zip, "xl/sharedStrings.xml", |x| {
        let mut out: Vec<String> = Vec::new();
        let mut stack: Vec<SharedOpen> = Vec::new();
        let mut open_items: Vec<usize> = Vec::new();
        let mut phonetic = 0usize;
        let mut first_text = false;
        loop {
            match x.next()? {
                Step::Open(tag) => {
                    first_text = false;
                    let open = match tag.local() {
                        "si" => {
                            open_items.push(out.len());
                            out.push(String::new());
                            SharedOpen::Item
                        }
                        "rPh" => {
                            phonetic += 1;
                            SharedOpen::Phonetic
                        }
                        local => {
                            first_text = local == "t" && phonetic == 0 && !open_items.is_empty();
                            SharedOpen::Other
                        }
                    };
                    stack.push(open);
                }
                Step::Close => {
                    first_text = false;
                    match stack.pop() {
                        Some(SharedOpen::Item) => {
                            open_items.pop();
                        }
                        Some(SharedOpen::Phonetic) => phonetic -= 1,
                        _ => {}
                    }
                }
                Step::Text(text) => {
                    if first_text {
                        for &i in &open_items {
                            out[i].push_str(&text);
                        }
                    }
                }
                Step::Other => first_text = false,
                Step::End => return Ok(out),
            }
        }
    })
    .unwrap_or_default()
}

/// XLSX sheets with their cached cell values, in workbook order; a sheet
/// whose grid would pass [`MAX_SHEET_CELLS`] is rejected, not expanded.
pub fn xlsx_sheets(zip: &mut SafeZip<'_>) -> Vec<Result<Sheet, SheetRejected>> {
    xlsx_sheets_up_to(zip, usize::MAX)
}

/// [`xlsx_sheets`], stopping once `keep` sheets are read.
pub fn xlsx_sheets_up_to(zip: &mut SafeZip<'_>, keep: usize) -> Vec<Result<Sheet, SheetRejected>> {
    let shared = shared_strings(zip);
    let rels = relationships(zip, "xl/_rels/workbook.xml.rels", "xl");
    let sheets_meta: Vec<(String, String)> = read_part(zip, "xl/workbook.xml", |x| {
        let mut meta = Vec::new();
        loop {
            match x.next()? {
                Step::Open(t) if t.local() == "sheet" => {
                    let name = t
                        .attr("name")?
                        .map_or_else(|| "Sheet".to_string(), Cow::into_owned);
                    if let Some(target) = t.attr_ns("id")?.and_then(|id| rels.get(&*id)) {
                        meta.push((name, target.clone()));
                    }
                }
                Step::End => return Ok(meta),
                _ => {}
            }
        }
    })
    .unwrap_or_default();
    let mut out = Vec::new();
    let mut read = 0usize;
    for (name, path) in sheets_meta {
        if read >= keep {
            break;
        }
        let Some(cells) = read_part(zip, &path, |x| sheet_cells(x, &shared)) else {
            continue;
        };
        match cells {
            Some(cells) => {
                read += 1;
                out.push(Ok(Sheet { name, cells }));
            }
            None => out.push(Err(SheetRejected {
                error: OcrError::new(
                    OcrErrorCode::FileTooLarge,
                    format!("sheet {name:?} spans more than {MAX_SHEET_CELLS} cells"),
                ),
                name,
            })),
        }
    }
    out
}

/// A cell's `t` attribute.
#[derive(Clone, Copy, PartialEq)]
enum CellType {
    Shared,
    Inline,
    Bool,
    Other,
}

/// A cell being read.
struct OpenCell {
    /// Its row's slot in the rows being read.
    row: usize,
    /// `None` without a reference; `Some(None)` for one that is not a cell.
    reference: Option<Option<(usize, usize)>>,
    kind: CellType,
    /// The first `v` child's first text (`Some` once a `v` opened).
    value: Option<String>,
    /// The text of the first `is` child (`Some` once an `is` opened).
    inline: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum SheetOpen {
    /// A row (its slot), or a row past the last one (its cells are skipped).
    Row(Option<usize>),
    /// A cell (its index among the open cells).
    Cell(usize),
    /// The first `v` of a cell.
    Value(usize),
    /// The first `is` of a cell.
    Inline(usize),
    Phonetic,
    Other,
}

/// A row being read: its index, the column of a cell without a reference,
/// and its non-empty values in document order.
struct OpenRow {
    index: usize,
    next_col: usize,
    values: Vec<(usize, usize, String)>,
}

/// The values so far by row and column, and the grid's extent (rows plus
/// each row's width) kept as it grows.
#[derive(Default)]
struct Grid {
    rows: BTreeMap<usize, BTreeMap<usize, String>>,
    widths: usize,
    over: bool,
}

impl Grid {
    fn insert(&mut self, r: usize, col: usize, value: String) {
        if self.over {
            return;
        }
        let row = self.rows.entry(r).or_default();
        let before = row.keys().next_back().map_or(0, |c| c + 1);
        row.insert(col, value);
        self.widths += (col + 1).saturating_sub(before);
        let n_rows = self.rows.keys().next_back().map_or(0, |r| r + 1);
        // The row count and the widths only grow, so a grid past the cap
        // stays past it: nothing more is kept, and the sheet is refused if
        // it is well-formed.
        if n_rows + self.widths > MAX_SHEET_CELLS {
            self.over = true;
            self.rows = BTreeMap::new();
        }
    }
}

/// Where a text child goes: a cell's value, or the inline text of every
/// open `is` it is inside.
enum Capture {
    None,
    Value(usize),
    Inline(Vec<usize>),
}

/// A sheet's cells, or `None` past [`MAX_SHEET_CELLS`]. A cell is a `c`
/// directly inside a `row`; rows are taken in document order (a row's
/// values once the outermost open row closes), as a walk of every `row`
/// element takes them.
fn sheet_cells(x: &mut PartPull<'_>, shared: &[String]) -> XmlResult<Option<Vec<Vec<String>>>> {
    let mut grid = Grid::default();
    let mut next_row = 0usize;
    let mut stack: Vec<SheetOpen> = Vec::new();
    // Rows in start order since the outermost open row opened.
    let mut rows: Vec<OpenRow> = Vec::new();
    let mut open_rows = 0usize;
    let mut cells: Vec<OpenCell> = Vec::new();
    let mut phonetic = 0usize;
    let mut capture = Capture::None;
    loop {
        match x.next()? {
            Step::Open(tag) => {
                capture = Capture::None;
                let parent = stack.last().copied();
                let open = match tag.local() {
                    "row" => {
                        let r_index = tag
                            .attr("r")?
                            .and_then(|v| v.parse::<usize>().ok())
                            .map(|v| v.saturating_sub(1))
                            .unwrap_or(next_row);
                        open_rows += 1;
                        if r_index >= MAX_ROWS {
                            SheetOpen::Row(None)
                        } else {
                            next_row = r_index + 1;
                            rows.push(OpenRow {
                                index: r_index,
                                next_col: 0,
                                values: Vec::new(),
                            });
                            SheetOpen::Row(Some(rows.len() - 1))
                        }
                    }
                    "c" if matches!(parent, Some(SheetOpen::Row(Some(_)))) => {
                        let Some(SheetOpen::Row(Some(row))) = parent else {
                            unreachable!()
                        };
                        let kind = match tag.attr("t")?.as_deref() {
                            Some("s") => CellType::Shared,
                            Some("inlineStr") => CellType::Inline,
                            Some("b") => CellType::Bool,
                            _ => CellType::Other,
                        };
                        cells.push(OpenCell {
                            row,
                            reference: tag.attr("r")?.map(|r| cell_ref(&r)),
                            kind,
                            value: None,
                            inline: None,
                        });
                        SheetOpen::Cell(cells.len() - 1)
                    }
                    "v" => match parent {
                        Some(SheetOpen::Cell(i)) if cells[i].value.is_none() => {
                            cells[i].value = Some(String::new());
                            capture = Capture::Value(i);
                            SheetOpen::Value(i)
                        }
                        _ => SheetOpen::Other,
                    },
                    "is" => match parent {
                        Some(SheetOpen::Cell(i)) if cells[i].inline.is_none() => {
                            cells[i].inline = Some(String::new());
                            SheetOpen::Inline(i)
                        }
                        _ => SheetOpen::Other,
                    },
                    "rPh" => {
                        phonetic += 1;
                        SheetOpen::Phonetic
                    }
                    "t" if phonetic == 0 => {
                        let inside: Vec<usize> = stack
                            .iter()
                            .filter_map(|o| match o {
                                SheetOpen::Inline(i) => Some(*i),
                                _ => None,
                            })
                            .collect();
                        if !inside.is_empty() {
                            capture = Capture::Inline(inside);
                        }
                        SheetOpen::Other
                    }
                    _ => SheetOpen::Other,
                };
                stack.push(open);
            }
            Step::Close => {
                capture = Capture::None;
                match stack.pop() {
                    Some(SheetOpen::Cell(_)) => {
                        if let Some(c) = cells.pop() {
                            close_cell(&mut rows[c.row], c, shared);
                        }
                    }
                    Some(SheetOpen::Phonetic) => phonetic -= 1,
                    Some(SheetOpen::Row(_)) => {
                        open_rows -= 1;
                        if open_rows == 0 {
                            for row in rows.drain(..) {
                                for (r, col, value) in row.values {
                                    grid.insert(r, col, value);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            Step::Text(text) => match &capture {
                Capture::Value(i) => {
                    if let Some(v) = cells[*i].value.as_mut() {
                        v.push_str(&text);
                    }
                }
                Capture::Inline(open) => {
                    for &i in open {
                        if let Some(s) = cells[i].inline.as_mut() {
                            s.push_str(&text);
                        }
                    }
                }
                Capture::None => {}
            },
            Step::Other => capture = Capture::None,
            Step::End => break,
        }
    }
    if grid.over {
        return Ok(None);
    }
    let rows = grid.rows;
    let n_rows = rows.keys().next_back().map(|r| r + 1).unwrap_or(0);
    let mut out = vec![Vec::new(); n_rows];
    for (r, cols) in rows {
        let width = cols.keys().next_back().map(|c| c + 1).unwrap_or(0);
        let mut line = vec![String::new(); width];
        for (c, v) in cols {
            line[c] = v;
        }
        out[r] = line;
    }
    Ok(Some(out))
}

/// A cell closes: its position (its reference, or after the row's last
/// cell) and its value. A reference that is not a valid cell (past XFD or
/// the last row) skips the cell.
fn close_cell(row: &mut OpenRow, c: OpenCell, shared: &[String]) {
    let (r, col) = match c.reference {
        Some(Some(rc)) => rc,
        Some(None) => return,
        None => (row.index, row.next_col),
    };
    row.next_col = col + 1;
    if col >= MAX_COLS {
        return;
    }
    let v = c.value.unwrap_or_default();
    let value = match c.kind {
        CellType::Shared => v
            .trim()
            .parse::<usize>()
            .ok()
            .and_then(|i| shared.get(i).cloned())
            .unwrap_or_default(),
        CellType::Inline => c.inline.unwrap_or_default(),
        CellType::Bool => {
            if v.trim() == "1" {
                "TRUE".into()
            } else {
                "FALSE".into()
            }
        }
        CellType::Other => v,
    };
    if !value.is_empty() {
        row.values.push((r, col, value));
    }
}

/// Embedded media files that are images of at least [`MIN_EMBEDDED_IMAGE`] bytes.
pub fn embedded_images(zip: &mut SafeZip<'_>) -> Vec<(String, Vec<u8>)> {
    let names: Vec<_> = zip
        .entries
        .iter()
        .filter(|e| {
            e.safe
                && ["word/media/", "ppt/media/", "xl/media/"]
                    .iter()
                    .any(|p| e.name.starts_with(p))
                && e.size as usize >= MIN_EMBEDDED_IMAGE
        })
        .cloned()
        .collect();
    let mut out = Vec::new();
    for e in names {
        if let Ok(bytes) = zip.read(&e)
            && ocr_raster::sniff_image(&bytes).is_some()
        {
            out.push((e.name.clone(), bytes));
        }
    }
    out
}

#[cfg(test)]
mod tests;
