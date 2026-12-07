//! The DOM (roxmltree) Office readers the streaming readers replaced, kept
//! unchanged as the oracle of the equivalence tests in `office::tests`.

use std::collections::BTreeMap;

use ocr_core::{BoxN, OcrError, OcrErrorCode};
use roxmltree::{Document, Node};

use crate::office::{
    MAX_COLS, MAX_ROWS, MAX_SHEET_CELLS, Sheet, SheetRejected, TEXT_AREA, TextPage, cell_ref,
    normalize_path,
};
use crate::safezip::SafeZip;
use crate::text::flow_words;

fn parse(xml: &str) -> Option<Document<'_>> {
    Document::parse(xml).ok()
}

fn local<'a>(n: &Node<'a, '_>) -> &'a str {
    n.tag_name().name()
}

fn attr<'a>(n: &Node<'a, '_>, name: &str) -> Option<&'a str> {
    n.attributes().find(|a| a.name() == name).map(|a| a.value())
}

/// Relationship id to target, resolved against `base` (the part's folder).
fn relationships(zip: &mut SafeZip<'_>, rels_path: &str, base: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(xml) = zip.read_text(rels_path) else {
        return out;
    };
    let Some(doc) = parse(&xml) else { return out };
    for r in doc.descendants().filter(|n| local(n) == "Relationship") {
        if let (Some(id), Some(target)) = (attr(&r, "Id"), attr(&r, "Target")) {
            let path = match target.strip_prefix('/') {
                Some(abs) => abs.to_string(),
                None => normalize_path(&format!("{base}/{target}")),
            };
            out.insert(id.to_string(), path);
        }
    }
    out
}

fn page(paragraphs: &[String]) -> TextPage {
    let text = paragraphs.join("\n");
    let words = flow_words(&text, TEXT_AREA);
    TextPage { text, words }
}

/// DOCX pages of text.
pub fn docx_pages(zip: &mut SafeZip<'_>) -> Vec<TextPage> {
    let Some(xml) = zip.read_text("word/document.xml") else {
        return Vec::new();
    };
    let Some(doc) = parse(&xml) else {
        return Vec::new();
    };
    let mut pages: Vec<Vec<String>> = vec![Vec::new()];
    let mut para = String::new();
    // Depth-first walk that skips deleted text and field instructions.
    fn walk(n: Node<'_, '_>, pages: &mut Vec<Vec<String>>, para: &mut String) {
        for c in n.children() {
            match local(&c) {
                "del" | "delText" | "instrText" | "rPh" => continue,
                "t" => para.push_str(c.text().unwrap_or("")),
                "tab" => para.push('\t'),
                "br" if attr(&c, "type") == Some("page") => {
                    flush(pages, para);
                    pages.push(Vec::new());
                }
                "br" | "cr" => para.push('\n'),
                "lastRenderedPageBreak" => {
                    // Text before the marker stays on the previous page.
                    let pending = std::mem::take(para);
                    if !pending.trim().is_empty()
                        && let Some(last) = pages.last_mut()
                    {
                        last.push(pending);
                    }
                    if pages.last().is_some_and(|p| !p.is_empty()) {
                        pages.push(Vec::new());
                    }
                }
                "p" => {
                    walk(c, pages, para);
                    flush(pages, para);
                }
                _ => walk(c, pages, para),
            }
        }
    }
    fn flush(pages: &mut [Vec<String>], para: &mut String) {
        let p = std::mem::take(para);
        if let Some(last) = pages.last_mut() {
            last.push(p.trim_end().to_string());
        }
    }
    if let Some(body) = doc.descendants().find(|n| local(n) == "body") {
        walk(body, &mut pages, &mut para);
    }
    pages
        .into_iter()
        .map(|p| {
            p.into_iter()
                .filter(|l| !l.trim().is_empty())
                .collect::<Vec<_>>()
        })
        .filter(|p| !p.is_empty())
        .map(|p| page(&p))
        .collect()
}

fn emu_box(n: &Node<'_, '_>, slide: (f64, f64)) -> Option<BoxN> {
    let xfrm = n.descendants().find(|d| local(d) == "xfrm")?;
    let off = xfrm.children().find(|d| local(d) == "off")?;
    let ext = xfrm.children().find(|d| local(d) == "ext")?;
    let num = |node: &Node<'_, '_>, a: &str| attr(node, a).and_then(|v| v.parse::<f64>().ok());
    let (x, y, cx, cy) = (
        num(&off, "x")?,
        num(&off, "y")?,
        num(&ext, "cx")?,
        num(&ext, "cy")?,
    );
    Some(BoxN::new(
        (x / slide.0) as f32,
        (y / slide.1) as f32,
        ((x + cx) / slide.0) as f32,
        ((y + cy) / slide.1) as f32,
    ))
}

fn drawing_paragraphs(n: &Node<'_, '_>) -> Vec<String> {
    n.descendants()
        .filter(|d| {
            local(d) == "p"
                && d.tag_name()
                    .namespace()
                    .is_some_and(|ns| ns.contains("drawingml"))
        })
        .map(|p| {
            p.descendants()
                .filter(|d| local(d) == "t")
                .filter_map(|t| t.text())
                .collect::<String>()
        })
        .filter(|s| !s.trim().is_empty())
        .collect()
}

/// PPTX slides as pages of text, with each shape's words inside its box.
pub fn pptx_pages(zip: &mut SafeZip<'_>) -> Vec<TextPage> {
    let pres = zip.read_text("ppt/presentation.xml").unwrap_or_default();
    let rels = relationships(zip, "ppt/_rels/presentation.xml.rels", "ppt");
    let mut slide_size = (9_144_000.0, 6_858_000.0);
    let mut order: Vec<String> = Vec::new();
    if let Some(doc) = parse(&pres) {
        if let Some(sz) = doc.descendants().find(|n| local(n) == "sldSz") {
            let get = |a: &str| attr(&sz, a).and_then(|v| v.parse::<f64>().ok());
            if let (Some(cx), Some(cy)) = (get("cx"), get("cy")) {
                slide_size = (cx.max(1.0), cy.max(1.0));
            }
        }
        for id in doc.descendants().filter(|n| local(n) == "sldId") {
            if let Some(target) = id
                .attributes()
                .find(|a| a.name() == "id" && a.namespace().is_some())
                .and_then(|a| rels.get(a.value()))
            {
                order.push(target.clone());
            }
        }
    }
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
        let Some(xml) = zip.read_text(&path) else {
            continue;
        };
        let Some(doc) = parse(&xml) else { continue };
        let mut text_parts: Vec<String> = Vec::new();
        let mut words = Vec::new();
        for shape in doc
            .descendants()
            .filter(|n| matches!(local(n), "sp" | "graphicFrame"))
        {
            let paras = drawing_paragraphs(&shape);
            if paras.is_empty() {
                continue;
            }
            let area = emu_box(&shape, slide_size)
                .filter(|b| b.area() > 0.0)
                .unwrap_or(TEXT_AREA);
            let text = paras.join("\n");
            words.extend(flow_words(&text, area));
            text_parts.push(text);
        }
        if !text_parts.is_empty() {
            pages.push(TextPage {
                text: text_parts.join("\n"),
                words,
            });
        }
    }
    pages
}

fn inline_text(n: &Node<'_, '_>) -> String {
    let mut s = String::new();
    for d in n.descendants() {
        if local(&d) == "t" && !d.ancestors().any(|a| local(&a) == "rPh") {
            s.push_str(d.text().unwrap_or(""));
        }
    }
    s
}

/// XLSX sheets with their cached cell values, in workbook order; a sheet
/// whose grid would pass [`MAX_SHEET_CELLS`] is rejected, not expanded.
pub fn xlsx_sheets(zip: &mut SafeZip<'_>) -> Vec<Result<Sheet, SheetRejected>> {
    let shared: Vec<String> = zip
        .read_text("xl/sharedStrings.xml")
        .and_then(|xml| {
            parse(&xml).map(|d| {
                d.descendants()
                    .filter(|n| local(n) == "si")
                    .map(|si| inline_text(&si))
                    .collect()
            })
        })
        .unwrap_or_default();
    let rels = relationships(zip, "xl/_rels/workbook.xml.rels", "xl");
    let wb = zip.read_text("xl/workbook.xml").unwrap_or_default();
    let mut sheets_meta: Vec<(String, String)> = Vec::new();
    if let Some(doc) = parse(&wb) {
        for s in doc.descendants().filter(|n| local(n) == "sheet") {
            let name = attr(&s, "name").unwrap_or("Sheet").to_string();
            if let Some(target) = s
                .attributes()
                .find(|a| a.name() == "id" && a.namespace().is_some())
                .and_then(|a| rels.get(a.value()))
            {
                sheets_meta.push((name, target.clone()));
            }
        }
    }
    let mut out = Vec::new();
    for (name, path) in sheets_meta {
        let Some(xml) = zip.read_text(&path) else {
            continue;
        };
        let Some(doc) = parse(&xml) else { continue };
        let mut rows: BTreeMap<usize, BTreeMap<usize, String>> = BTreeMap::new();
        let mut next_row = 0usize;
        for row in doc.descendants().filter(|n| local(n) == "row") {
            let r_index = attr(&row, "r")
                .and_then(|v| v.parse::<usize>().ok())
                .map(|v| v.saturating_sub(1))
                .unwrap_or(next_row);
            if r_index >= MAX_ROWS {
                continue;
            }
            next_row = r_index + 1;
            let mut next_col = 0usize;
            for c in row.children().filter(|n| local(n) == "c") {
                // A reference that is not a valid cell (past XFD or the last
                // row) is skipped; a cell without one follows the last.
                let (r, col) = match attr(&c, "r") {
                    Some(reference) => match cell_ref(reference) {
                        Some(rc) => rc,
                        None => continue,
                    },
                    None => (r_index, next_col),
                };
                next_col = col + 1;
                if col >= MAX_COLS {
                    continue;
                }
                let v = c
                    .children()
                    .find(|n| local(n) == "v")
                    .and_then(|v| v.text())
                    .unwrap_or("");
                let value = match attr(&c, "t") {
                    Some("s") => v
                        .trim()
                        .parse::<usize>()
                        .ok()
                        .and_then(|i| shared.get(i).cloned())
                        .unwrap_or_default(),
                    Some("inlineStr") => c
                        .children()
                        .find(|n| local(n) == "is")
                        .map(|is| inline_text(&is))
                        .unwrap_or_default(),
                    Some("b") => {
                        if v.trim() == "1" {
                            "TRUE".into()
                        } else {
                            "FALSE".into()
                        }
                    }
                    _ => v.to_string(),
                };
                if !value.is_empty() {
                    rows.entry(r).or_default().insert(col, value);
                }
            }
        }
        let n_rows = rows.keys().next_back().map(|r| r + 1).unwrap_or(0);
        // Checked before the dense grid is allocated.
        let grid: usize = n_rows
            + rows
                .values()
                .map(|cols| cols.keys().next_back().map_or(0, |c| c + 1))
                .sum::<usize>();
        if grid > MAX_SHEET_CELLS {
            out.push(Err(SheetRejected {
                error: OcrError::new(
                    OcrErrorCode::FileTooLarge,
                    format!("sheet {name:?} spans more than {MAX_SHEET_CELLS} cells"),
                ),
                name,
            }));
            continue;
        }
        let mut cells = vec![Vec::new(); n_rows];
        for (r, cols) in rows {
            let width = cols.keys().next_back().map(|c| c + 1).unwrap_or(0);
            let mut line = vec![String::new(); width];
            for (c, v) in cols {
                line[c] = v;
            }
            cells[r] = line;
        }
        out.push(Ok(Sheet { name, cells }));
    }
    out
}
