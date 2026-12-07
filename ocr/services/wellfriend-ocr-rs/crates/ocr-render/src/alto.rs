//! ALTO XML v4 (`alto-4-2.xsd`): one `Page` per page, measured in pixels of
//! the reference image; `TextBlock` per block, `TextLine`, `String` with
//! `CONTENT`, position and `WC` (0–1), and `SP` between words. Picture-like
//! blocks without text become `Illustration`.

use ocr_core::{BlockKind, OcrDocument, Page, PixelBox};

use crate::util::{num, page_px, px, unit, xml_escape};

fn pos(b: PixelBox) -> String {
    format!(
        "HPOS=\"{}\" VPOS=\"{}\" WIDTH=\"{}\" HEIGHT=\"{}\"",
        b.x0,
        b.y0,
        b.width(),
        b.height()
    )
}

/// Renders the whole document as one ALTO file.
pub fn render(doc: &OcrDocument) -> String {
    let engine = match doc.engine {
        ocr_core::EngineVersion::ReadV1 => "read-v1",
        ocr_core::EngineVersion::ExtractV1 => "extract-v1",
    };
    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str("<alto xmlns=\"http://www.loc.gov/standards/alto/ns-v4#\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xsi:schemaLocation=\"http://www.loc.gov/standards/alto/ns-v4# http://www.loc.gov/standards/alto/v4/alto-4-2.xsd\">\n");
    out.push_str(" <Description>\n  <MeasurementUnit>pixel</MeasurementUnit>\n");
    if let Some(page) = doc.pages.first() {
        let name = page
            .source
            .path_in_archive
            .as_deref()
            .unwrap_or(&page.source.file_name);
        out.push_str(&format!(
            "  <sourceImageInformation>\n   <fileName>{}</fileName>\n  </sourceImageInformation>\n",
            xml_escape(name, false)
        ));
    }
    out.push_str(&format!(
        "  <OCRProcessing ID=\"OCR_0\">\n   <ocrProcessingStep>\n    <processingSoftware>\n     <softwareName>{engine}</softwareName>\n    </processingSoftware>\n   </ocrProcessingStep>\n  </OCRProcessing>\n"
    ));
    out.push_str(" </Description>\n <Layout>\n");
    for (index, page) in doc.pages.iter().enumerate() {
        page_xml(page, index, &mut out);
    }
    out.push_str(" </Layout>\n</alto>\n");
    out
}

fn page_xml(page: &Page, index: usize, out: &mut String) {
    let n = page.page_no;
    let (w, h) = page_px(page);
    out.push_str(&format!(
        "  <Page ID=\"page_{n}\" PHYSICAL_IMG_NR=\"{}\" WIDTH=\"{w}\" HEIGHT=\"{h}\">\n",
        index + 1
    ));
    out.push_str(&format!(
        "   <PrintSpace ID=\"ps_{n}\" HPOS=\"0\" VPOS=\"0\" WIDTH=\"{w}\" HEIGHT=\"{h}\">\n"
    ));
    let lang = page
        .languages
        .first()
        .map(|l| format!(" LANG=\"{}\"", xml_escape(l, true)))
        .unwrap_or_default();
    let (mut l_id, mut s_id, mut sp_id) = (0, 0, 0);
    for (bi, block) in page.blocks.iter().enumerate() {
        let lines: Vec<_> = block
            .paragraphs
            .iter()
            .flat_map(|p| &p.lines)
            .filter(|l| !l.words.is_empty())
            .collect();
        let bpos = pos(px(page, &block.geometry.bbox));
        if lines.is_empty() {
            if matches!(
                block.kind,
                BlockKind::Figure | BlockKind::Logo | BlockKind::Stamp | BlockKind::Signature
            ) {
                out.push_str(&format!(
                    "    <Illustration ID=\"block_{n}_{}\" {bpos}/>\n",
                    bi + 1
                ));
            }
            continue;
        }
        out.push_str(&format!(
            "    <TextBlock ID=\"block_{n}_{}\" {bpos}{lang}>\n",
            bi + 1
        ));
        for line in lines {
            l_id += 1;
            out.push_str(&format!(
                "     <TextLine ID=\"line_{n}_{l_id}\" {}>\n",
                pos(px(page, &line.geometry.bbox))
            ));
            for (i, word) in line.words.iter().enumerate() {
                let b = px(page, &word.geometry.bbox);
                if i > 0 {
                    let prev = px(page, &line.words[i - 1].geometry.bbox);
                    // The gap between the two words, whichever side the next word is on.
                    let (x0, x1) = if b.x0 >= prev.x0 {
                        (prev.x1, b.x0)
                    } else {
                        (b.x1, prev.x0)
                    };
                    sp_id += 1;
                    out.push_str(&format!(
                        "      <SP ID=\"sp_{n}_{sp_id}\" WIDTH=\"{}\" HPOS=\"{}\" VPOS=\"{}\"/>\n",
                        x1.saturating_sub(x0),
                        x0.min(x1),
                        b.y0.min(prev.y0)
                    ));
                }
                s_id += 1;
                out.push_str(&format!(
                    "      <String ID=\"string_{n}_{s_id}\" {} WC=\"{}\" CONTENT=\"{}\"/>\n",
                    pos(b),
                    num(unit(word.confidence), 3),
                    xml_escape(&word.text, true)
                ));
            }
            out.push_str("     </TextLine>\n");
        }
        out.push_str("    </TextBlock>\n");
    }
    out.push_str("   </PrintSpace>\n  </Page>\n");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture;

    #[test]
    fn parses_as_alto_v4() {
        let doc = fixture::document();
        let text = render(&doc);
        let xml = roxmltree::Document::parse(&text).expect("well-formed ALTO");
        let root = xml.root_element();
        assert_eq!(root.tag_name().name(), "alto");
        assert_eq!(
            root.tag_name().namespace(),
            Some("http://www.loc.gov/standards/alto/ns-v4#")
        );
        let named = |n: &'static str| xml.descendants().filter(move |e| e.tag_name().name() == n);
        assert_eq!(
            named("MeasurementUnit").next().unwrap().text(),
            Some("pixel")
        );
        assert_eq!(named("Page").count(), 3);
        assert_eq!(named("Illustration").count(), 2);
        let strings: Vec<roxmltree::Node> = named("String").collect();
        assert_eq!(strings[0].attribute("CONTENT"), Some("ACME"));
        assert_eq!(strings[0].attribute("HPOS"), Some("50"));
        assert_eq!(strings[0].attribute("WC"), Some("0.97"));
        let lines = named("TextLine").count();
        assert_eq!(
            named("SP").count(),
            strings.len() - lines,
            "one SP between each pair of words"
        );
        let sp = named("SP").next().unwrap();
        assert_eq!(
            (sp.attribute("HPOS"), sp.attribute("WIDTH")),
            (Some("150"), Some("10"))
        );
        // The right-to-left gap is measured between the words, not negative.
        let arabic = strings
            .iter()
            .position(|s| s.attribute("CONTENT") == Some("بالعالم"))
            .unwrap();
        let sp = strings[arabic].prev_sibling_element().unwrap();
        assert_eq!(sp.tag_name().name(), "SP");
        assert_eq!(
            (sp.attribute("HPOS"), sp.attribute("WIDTH")),
            (Some("480"), Some("40"))
        );
        assert_eq!(render(&doc), text);
    }
}
