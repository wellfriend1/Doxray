//! hOCR 1.2 (XHTML): `ocr_page` → `ocr_carea` → `ocr_par` → `ocr_line` →
//! `ocrx_word`, with `bbox` in reference-image pixels and `x_wconf` 0–100.
//! Picture-like blocks without text become `ocr_photo`. `ppageno` is
//! 0-based, as the hOCR specification allows.

use ocr_core::{BlockKind, Direction, OcrDocument, Page, PixelBox};

use crate::util::{page_px, px, unit, xml_escape};

fn bbox(b: PixelBox) -> String {
    format!("bbox {} {} {} {}", b.x0, b.y0, b.x1, b.y1)
}

fn engine(doc: &OcrDocument) -> &'static str {
    match doc.engine {
        ocr_core::EngineVersion::ReadV1 => "read-v1",
        ocr_core::EngineVersion::ExtractV1 => "extract-v1",
    }
}

/// Renders the document as one hOCR file (one `ocr_page` per page).
pub fn render(doc: &OcrDocument) -> String {
    let lang = doc
        .pages
        .iter()
        .find_map(|p| p.languages.first())
        .map_or("und", String::as_str);
    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str("<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Transitional//EN\" \"http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd\">\n");
    out.push_str(&format!(
        "<html xmlns=\"http://www.w3.org/1999/xhtml\" xml:lang=\"{0}\" lang=\"{0}\">\n",
        xml_escape(lang, true)
    ));
    out.push_str(" <head>\n  <title></title>\n  <meta http-equiv=\"Content-Type\" content=\"text/html;charset=utf-8\"/>\n");
    out.push_str(&format!(
        "  <meta name=\"ocr-system\" content=\"{}\"/>\n",
        engine(doc)
    ));
    out.push_str("  <meta name=\"ocr-capabilities\" content=\"ocr_page ocr_carea ocr_par ocr_line ocrx_word ocr_photo ocrp_wconf ocrp_lang ocrp_dir\"/>\n");
    out.push_str(&format!(
        "  <meta name=\"ocr-number-of-pages\" content=\"{}\"/>\n",
        doc.pages.len()
    ));
    out.push_str(" </head>\n <body>\n");
    for (index, page) in doc.pages.iter().enumerate() {
        page_html(page, index, &mut out);
    }
    out.push_str(" </body>\n</html>\n");
    out
}

fn image_name(page: &Page) -> String {
    let name = page
        .source
        .path_in_archive
        .as_deref()
        .unwrap_or(&page.source.file_name);
    // hOCR property values are quoted with double quotes and split on `;`.
    name.chars()
        .map(|c| {
            if c == '"' || c == ';' || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect()
}

fn page_html(page: &Page, index: usize, out: &mut String) {
    let n = page.page_no;
    let (w, h) = page_px(page);
    let title = format!(
        "image \"{}\"; bbox 0 0 {w} {h}; ppageno {index}",
        image_name(page)
    );
    out.push_str(&format!(
        "  <div class=\"ocr_page\" id=\"page_{n}\" title=\"{}\">\n",
        xml_escape(&title, true)
    ));
    let lang = page
        .languages
        .first()
        .map(|l| format!(" lang=\"{}\"", xml_escape(l, true)))
        .unwrap_or_default();
    let (mut b_id, mut p_id, mut l_id, mut w_id) = (0, 0, 0, 0);
    for block in &page.blocks {
        b_id += 1;
        let has_text = block
            .paragraphs
            .iter()
            .any(|p| p.lines.iter().any(|l| !l.words.is_empty()));
        let class = if !has_text
            && matches!(
                block.kind,
                BlockKind::Figure | BlockKind::Logo | BlockKind::Stamp | BlockKind::Signature
            ) {
            "ocr_photo"
        } else {
            "ocr_carea"
        };
        out.push_str(&format!(
            "   <div class=\"{class}\" id=\"block_{n}_{b_id}\" title=\"{}\">\n",
            bbox(px(page, &block.geometry.bbox))
        ));
        for para in &block.paragraphs {
            p_id += 1;
            let rtl = para
                .lines
                .first()
                .is_some_and(|l| l.direction == Direction::Rtl);
            let dir = if rtl { " dir=\"rtl\"" } else { "" };
            out.push_str(&format!(
                "    <p class=\"ocr_par\" id=\"par_{n}_{p_id}\"{lang}{dir} title=\"{}\">\n",
                bbox(px(page, &para.geometry.bbox))
            ));
            for line in &para.lines {
                if line.words.is_empty() {
                    continue;
                }
                l_id += 1;
                out.push_str(&format!(
                    "     <span class=\"ocr_line\" id=\"line_{n}_{l_id}\" title=\"{}\">",
                    bbox(px(page, &line.geometry.bbox))
                ));
                for (i, word) in line.words.iter().enumerate() {
                    w_id += 1;
                    if i > 0 {
                        out.push(' ');
                    }
                    let wconf = (unit(word.confidence) * 100.0).round() as u32;
                    out.push_str(&format!(
                        "<span class=\"ocrx_word\" id=\"word_{n}_{w_id}\" title=\"{}; x_wconf {wconf}\">{}</span>",
                        bbox(px(page, &word.geometry.bbox)),
                        xml_escape(&word.text, false)
                    ));
                }
                out.push_str("</span>\n");
            }
            out.push_str("    </p>\n");
        }
        out.push_str("   </div>\n");
    }
    out.push_str("  </div>\n");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture;

    #[test]
    fn parses_as_xml_with_the_hocr_hierarchy() {
        let doc = fixture::document();
        let text = render(&doc);
        let opts = roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        };
        let xml = roxmltree::Document::parse_with_options(&text, opts).expect("well-formed XHTML");
        let class = |c: &str| {
            xml.descendants()
                .filter(|n| n.attribute("class") == Some(c))
                .count()
        };
        assert_eq!(class("ocr_page"), 3);
        assert_eq!(class("ocr_photo"), 2);
        assert_eq!(class("ocr_carea"), 14);
        let words: Vec<roxmltree::Node> = xml
            .descendants()
            .filter(|n| n.attribute("class") == Some("ocrx_word"))
            .collect();
        let first = words[0];
        assert_eq!(first.text(), Some("ACME"));
        assert_eq!(
            first.attribute("title"),
            Some("bbox 50 28 150 56; x_wconf 97")
        );
        assert!(words.iter().any(|w| w.text() == Some("<supplier>")));
        let page = xml
            .descendants()
            .find(|n| n.attribute("class") == Some("ocr_page"))
            .unwrap();
        assert_eq!(
            page.attribute("title"),
            Some("image \"invoice.pdf\"; bbox 0 0 1000 1400; ppageno 0")
        );
        let rtl = xml
            .descendants()
            .find(|n| n.attribute("dir") == Some("rtl"))
            .unwrap();
        assert!(rtl.descendants().any(|n| n.text() == Some("مرحبا")));
        assert!(text.contains("<meta name=\"ocr-system\" content=\"extract-v1\"/>"));
        assert_eq!(render(&doc), text);
    }
}
