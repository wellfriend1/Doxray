//! A printable HTML page: one `<section>` per OCR page with real headings,
//! paragraphs, lists and tables, each page starting on a new printed page.
//! With `html_overlay` and the page image supplied, the page image is shown
//! with an absolutely positioned box over every word, carrying its text,
//! confidence, type and position as `data-*` attributes. A page whose image
//! is not supplied shows `missing_page_image`, when set, as a note
//! (`data-page-image="not-kept"`) in its place, followed by its text.

use ocr_core::{BlockKind, Direction, OcrDocument, Page};

use crate::layout::{
    Item, Marks, field_text, grid, line_item_columns, line_text, list_items, marks, page_items,
    with_marks,
};
use crate::util::{base64, num, unit, xml_escape};
use crate::{RenderInputs, RenderOptions};

const ON: &str = "\u{2612}";
const OFF: &str = "\u{2610}";

const STYLE: &str = "\
:root{color-scheme:light;--ink:#1d1d1f;--muted:#5f6368;--rule:#d0d4d9;--box:rgba(26,115,232,.18);--box-edge:rgba(26,115,232,.75)}
*{box-sizing:border-box}
body{margin:0;padding:24px 16px;background:#fff;color:var(--ink);font:15px/1.5 system-ui,-apple-system,\"Segoe UI\",Roboto,\"Noto Sans\",sans-serif}
main{max-width:860px;margin:0 auto}
section.page{padding:8px 0 32px;border-bottom:1px solid var(--rule)}
section.page>header{color:var(--muted);font-size:12px;margin-bottom:12px}
table{border-collapse:collapse;margin:12px 0;max-width:100%;display:block;overflow-x:auto}
th,td{border:1px solid var(--rule);padding:4px 8px;text-align:start;vertical-align:top}
th{background:#f3f4f6}
.mark{color:var(--muted);font-style:italic}
.overlay{position:relative;margin:12px 0;max-width:100%}
.overlay img{display:block;width:100%;height:auto}
.overlay .w{position:absolute;border:1px solid var(--box-edge);background:var(--box)}
.page-image-note{margin:12px 0;padding:8px 12px;border:1px dashed var(--rule);color:var(--muted);font-size:13px}
@media print{body{padding:0}section.page{break-after:page;border:0}.overlay .w{border-width:.5px}}
";

fn esc(text: &str) -> String {
    xml_escape(text, false)
}

fn table_html(page: &Page, t: usize, marks: &Marks) -> String {
    let table = &page.tables[t];
    let g = grid(table);
    let mut out = String::from("<table>");
    for r in 0..g.rows {
        out.push_str("<tr>");
        for c in 0..g.cols {
            let Some(i) = g.owner[r][c] else {
                out.push_str("<td></td>");
                continue;
            };
            let cell = &table.cells[i];
            if (cell.row as usize, cell.col as usize) != (r, c) {
                continue;
            }
            let tag = if cell.header { "th" } else { "td" };
            let spans = g
                .merges
                .iter()
                .find(|m| (m.0, m.1) == (r, c))
                .map_or(String::new(), |m| {
                    let mut s = String::new();
                    if m.2 > m.0 {
                        s.push_str(&format!(" rowspan=\"{}\"", m.2 - m.0 + 1));
                    }
                    if m.3 > m.1 {
                        s.push_str(&format!(" colspan=\"{}\"", m.3 - m.1 + 1));
                    }
                    s
                });
            out.push_str(&format!(
                "<{tag}{spans}>{}</{tag}>",
                esc(&with_marks(&cell.text, marks.cells.get(&(t, i)), ON, OFF))
            ));
        }
        out.push_str("</tr>");
    }
    out.push_str("</table>\n");
    out
}

fn overlay(page: &Page, inputs: &RenderInputs<'_>) -> String {
    let Some(image) = inputs.page_images.get(&page.page_no) else {
        // No image for this page: the text below is the page, and the note
        // (when the caller gives one) says that is intended.
        return match &inputs.options.missing_page_image {
            Some(note) => format!(
                "<p class=\"page-image-note\" role=\"note\" data-page=\"{}\" data-page-image=\"not-kept\">{}</p>\n",
                page.page_no,
                esc(note)
            ),
            None => String::new(),
        };
    };
    let pct = |v: f32| num(f64::from(v) * 100.0, 4);
    let mut out = format!(
        "<div class=\"overlay\" data-page=\"{}\"><img src=\"data:{};base64,{}\" alt=\"Page {}\">",
        page.page_no,
        xml_escape(&image.media_type, true),
        base64(&image.bytes),
        page.page_no
    );
    for (r, w) in page.words() {
        let b = w.geometry.bbox;
        out.push_str(&format!(
            "<span class=\"w\" style=\"left:{}%;top:{}%;width:{}%;height:{}%\" data-text=\"{}\" data-confidence=\"{}\" data-text-type=\"{}\" data-block=\"{}\" data-line=\"{}\" data-word=\"{}\" data-bbox=\"{} {} {} {}\" title=\"{}\"></span>",
            pct(b.x0),
            pct(b.y0),
            pct(b.width()),
            pct(b.height()),
            xml_escape(&w.text, true),
            num(unit(w.confidence), 3),
            match w.text_type {
                ocr_core::TextType::Printed => "printed",
                ocr_core::TextType::Handwriting => "handwriting",
            },
            xml_escape(&page.blocks[r.block as usize].id, true),
            r.line,
            r.word,
            num(f64::from(b.x0), 4),
            num(f64::from(b.y0), 4),
            num(f64::from(b.x1), 4),
            num(f64::from(b.y1), 4),
            xml_escape(&w.text, true)
        ));
    }
    out.push_str("</div>\n");
    out
}

fn page_html(page: &Page, options: &RenderOptions, inputs: &RenderInputs<'_>) -> String {
    let marks = marks(page);
    let lang = page
        .languages
        .first()
        .map(|l| format!(" lang=\"{}\"", xml_escape(l, true)))
        .unwrap_or_default();
    let mut out = format!(
        "<section class=\"page\" id=\"page-{0}\" data-page=\"{0}\"{lang}>\n<header>Page {0}</header>\n",
        page.page_no
    );
    if options.html_overlay {
        out.push_str(&overlay(page, inputs));
    }
    for item in page_items(page, options.include_headers_footers) {
        let (bi, table) = match item {
            Item::Table(t) => (None, Some(t)),
            Item::Block { index, table } => (Some(index), table),
        };
        if let Some(t) = table {
            out.push_str(&table_html(page, t, &marks));
            continue;
        }
        let bi = bi.expect("a block");
        let block = &page.blocks[bi];
        let id = xml_escape(&block.id, true);
        let line = |pi: usize, li: usize, text: &str| {
            esc(&with_marks(text, marks.lines.get(&(bi, pi, li)), ON, OFF))
        };
        let paras: Vec<(bool, Vec<String>)> = block
            .paragraphs
            .iter()
            .enumerate()
            .map(|(pi, p)| {
                let rtl = p.lines.iter().any(|l| l.direction == Direction::Rtl);
                let lines = p
                    .lines
                    .iter()
                    .enumerate()
                    .map(|(li, l)| (li, line_text(l)))
                    .filter(|(_, t)| !t.is_empty())
                    .map(|(li, t)| line(pi, li, &t))
                    .collect();
                (rtl, lines)
            })
            .filter(|(_, l): &(bool, Vec<String>)| !l.is_empty())
            .collect();
        if paras.is_empty() {
            let label = block
                .label
                .as_deref()
                .map(|l| format!(": {}", esc(l)))
                .unwrap_or_default();
            let name = match block.kind {
                BlockKind::Signature => "signature",
                BlockKind::Stamp => "stamp",
                BlockKind::Logo => "logo",
                BlockKind::Figure => "image",
                _ => continue,
            };
            out.push_str(&format!(
                "<p class=\"mark\" data-block=\"{id}\">[{name}{label}]</p>\n"
            ));
            continue;
        }
        let dir = |rtl: bool| if rtl { " dir=\"rtl\"" } else { "" };
        match block.kind {
            BlockKind::Title | BlockKind::SectionHeader => {
                let tag = if block.kind == BlockKind::Title {
                    "h1"
                } else {
                    "h2"
                };
                let text: Vec<String> = paras.iter().flat_map(|(_, l)| l.clone()).collect();
                out.push_str(&format!(
                    "<{tag} data-block=\"{id}\"{}>{}</{tag}>\n",
                    dir(paras[0].0),
                    text.join(" ")
                ));
            }
            BlockKind::List => {
                let items = list_items(block, |pi, li, t| line(pi, li, t));
                let ordered = items.first().is_some_and(|i| i.ordered);
                let tag = if ordered { "ol" } else { "ul" };
                let start = items
                    .first()
                    .and_then(|i| i.number)
                    .filter(|n| ordered && *n != 1)
                    .map(|n| format!(" start=\"{n}\""))
                    .unwrap_or_default();
                out.push_str(&format!("<{tag}{start} data-block=\"{id}\">"));
                for item in items {
                    out.push_str(&format!("<li>{}</li>", item.text));
                }
                out.push_str(&format!("</{tag}>\n"));
            }
            _ => {
                let class = match block.kind {
                    BlockKind::Header | BlockKind::Footer | BlockKind::PageNumber => {
                        " class=\"mark\""
                    }
                    _ => "",
                };
                for (rtl, lines) in paras {
                    out.push_str(&format!(
                        "<p data-block=\"{id}\"{class}{}>{}</p>\n",
                        dir(rtl),
                        lines.join("<br>")
                    ));
                }
            }
        }
    }
    for &s in &marks.loose {
        out.push_str(&format!("<p>{}</p>\n", if s { ON } else { OFF }));
    }
    out.push_str("</section>\n");
    out
}

fn documents_html(doc: &OcrDocument) -> String {
    let mut out = String::new();
    for (i, d) in doc.documents.iter().enumerate() {
        out.push_str(&format!(
            "<section class=\"page document\" data-document=\"{}\">\n<h2>Document {}: {}</h2>\n",
            i + 1,
            i + 1,
            esc(&d.doc_type)
        ));
        if !d.fields.is_empty() {
            out.push_str("<table><tr><th>Field</th><th>Value</th></tr>");
            for (k, v) in &d.fields {
                out.push_str(&format!(
                    "<tr><td>{}</td><td>{}</td></tr>",
                    esc(k),
                    esc(&field_text(v))
                ));
            }
            out.push_str("</table>\n");
        }
        let cols = line_item_columns(&d.line_items);
        if !cols.is_empty() {
            out.push_str("<table><tr>");
            for c in &cols {
                out.push_str(&format!("<th>{}</th>", esc(c)));
            }
            out.push_str("</tr>");
            for item in &d.line_items {
                out.push_str("<tr>");
                for c in &cols {
                    out.push_str(&format!(
                        "<td>{}</td>",
                        esc(&item.get(c).map(field_text).unwrap_or_default())
                    ));
                }
                out.push_str("</tr>");
            }
            out.push_str("</table>\n");
        }
        out.push_str("</section>\n");
    }
    out
}

/// Renders the HTML page.
pub fn render(doc: &OcrDocument, inputs: &RenderInputs<'_>) -> String {
    let lang = doc
        .pages
        .iter()
        .find_map(|p| p.languages.first())
        .map_or("und", String::as_str);
    let mut out = format!(
        "<!DOCTYPE html>\n<html lang=\"{}\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<meta name=\"generator\" content=\"{}\">\n<title>{}</title>\n<style>\n{STYLE}</style>\n</head>\n<body>\n<main>\n",
        xml_escape(lang, true),
        match doc.engine {
            ocr_core::EngineVersion::ReadV1 => "read-v1",
            ocr_core::EngineVersion::ExtractV1 => "extract-v1",
        },
        esc(&inputs.options.base_name)
    );
    out.push_str(&documents_html(doc));
    for page in &doc.pages {
        out.push_str(&page_html(page, &inputs.options, inputs));
    }
    out.push_str("</main>\n</body>\n</html>\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture;
    use ocr_core::PageImage;

    #[test]
    fn printable_page_with_semantic_elements() {
        let doc = fixture::document();
        let html = render(&doc, &RenderInputs::default());
        assert!(html.starts_with("<!DOCTYPE html>\n<html lang=\"en\">"));
        assert!(html.contains("<h1 data-block=\"p1-b1\">TAX INVOICE</h1>"));
        assert!(html.contains("<h2 data-block=\"p1-b2\">Bill to</h2>"));
        assert!(html.contains("<ul data-block=\"p1-b5\"><li>Brackets</li><li>Bolts</li></ul>"));
        assert!(html.contains("<td colspan=\"2\">Subtotal</td>"));
        assert!(html.contains("<th>Item</th>"));
        assert!(html.contains("Steel &amp; bolts &lt;supplier&gt;"));
        assert!(html.contains("\u{2612} Paid"));
        assert!(html.contains(" dir=\"rtl\">مرحبا بالعالم</p>"));
        assert!(html.contains("break-after:page"));
        assert_eq!(html.matches("<section class=\"page\"").count(), 3);
        assert!(!html.contains("class=\"overlay\""));
        // XHTML-compatible apart from the void elements HTML allows.
        let xml = html.replace("<!DOCTYPE html>", "").replace("<br>", "<br/>").replace("<meta charset=\"utf-8\">", "").replace(
            "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<meta name=\"generator\" content=\"extract-v1\">",
            "",
        );
        roxmltree::Document::parse(&xml).expect("balanced markup");
    }

    #[test]
    fn overlay_places_word_boxes_with_data_attributes() {
        let doc = fixture::document();
        let image = PageImage {
            media_type: "image/png".into(),
            bytes: vec![1, 2, 3],
            width: 10,
            height: 14,
            dpi: None,
            pdf_points: None,
        };
        let mut inputs = RenderInputs::default();
        inputs.page_images.insert(1, &image);
        inputs.options.html_overlay = true;
        let html = render(&doc, &inputs);
        assert!(html.contains("<img src=\"data:image/png;base64,AQID\" alt=\"Page 1\">"));
        assert!(html.contains("<span class=\"w\" style=\"left:5%;top:2%;width:10%;height:2%\" data-text=\"ACME\" data-confidence=\"0.97\" data-text-type=\"printed\" data-block=\"p1-b0\" data-line=\"0\" data-word=\"0\""));
        assert!(html.contains("data-text-type=\"handwriting\""));
        assert_eq!(
            html.matches("class=\"overlay\"").count(),
            1,
            "only pages with an image get an overlay"
        );
        assert!(
            !html.contains("page-image-note\" role"),
            "no note unless the caller gives one"
        );
    }

    #[test]
    fn pages_without_their_image_say_the_text_only_copy_is_intended() {
        let doc = fixture::document();
        let image = PageImage {
            media_type: "image/png".into(),
            bytes: vec![1, 2, 3],
            width: 10,
            height: 14,
            dpi: None,
            pdf_points: None,
        };
        let mut inputs = RenderInputs::default();
        inputs.page_images.insert(1, &image);
        inputs.options.html_overlay = true;
        inputs.options.missing_page_image =
            Some("Page images are kept for 24 hours <only>.".into());
        let html = render(&doc, &inputs);
        // Page 1 keeps its image; every other page gets the note, escaped,
        // and still all of its text.
        assert_eq!(html.matches("class=\"overlay\"").count(), 1);
        let notes = html.matches("data-page-image=\"not-kept\"").count();
        assert_eq!(notes, doc.pages.len() - 1);
        assert!(html.contains(
            "<p class=\"page-image-note\" role=\"note\" data-page=\"2\" data-page-image=\"not-kept\">Page images are kept for 24 hours &lt;only&gt;.</p>"
        ));
        assert!(
            html.contains(" dir=\"rtl\">مرحبا بالعالم</p>"),
            "the text is all there"
        );
        // Without the overlay, no images and no notes: the plain printable page.
        inputs.options.html_overlay = false;
        let plain = render(&doc, &inputs);
        assert!(!plain.contains("data-page-image") && !plain.contains("class=\"overlay\""));
    }
}
