//! DOCX: real Word headings, paragraphs, bulleted and numbered lists and
//! tables (merged cells as `gridSpan`/`vMerge`, header rows repeated), one
//! Word page per OCR page, right-to-left paragraphs marked `bidi`. Extract
//! jobs end with a fields table and a line-items table per document.
//!
//! The WordprocessingML writers (`w_paragraph`, `w_table`, styles,
//! numbering and the package parts) are moved from
//! `wellfriend-execution-rs/tools-worker/src/ai/document_ir.rs` and adapted
//! to the canonical model.

use ocr_core::{BlockKind, Direction, OcrDocument, Page};

use crate::RenderOptions;
use crate::layout::{
    Item, Marks, field_text, grid, line_item_columns, line_text, list_items, marks, page_items,
    with_marks,
};
use crate::util::{xml_escape, zip};

const W_NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const ON: &str = "\u{2612}";
const OFF: &str = "\u{2610}";
const RTL_LANGUAGES: [&str; 10] = ["ar", "he", "fa", "ur", "yi", "ps", "sd", "ug", "dv", "ckb"];

#[derive(Default, Clone, Copy)]
struct ParagraphProps<'a> {
    style: Option<&'a str>,
    /// `(numId, ilvl)`.
    numbering: Option<(usize, usize)>,
    italic: bool,
    rtl: bool,
    lang: Option<&'a str>,
}

fn w_paragraph(text: &str, props: &ParagraphProps<'_>) -> String {
    let mut ppr = String::new();
    if let Some(style) = props.style {
        ppr.push_str(&format!("<w:pStyle w:val=\"{style}\"/>"));
    }
    if let Some((num_id, level)) = props.numbering {
        ppr.push_str(&format!(
            "<w:numPr><w:ilvl w:val=\"{level}\"/><w:numId w:val=\"{num_id}\"/></w:numPr>"
        ));
    }
    if props.rtl {
        ppr.push_str("<w:bidi/>");
    }
    let mut rpr = String::new();
    if props.italic {
        rpr.push_str("<w:i/>");
    }
    if props.rtl {
        rpr.push_str("<w:rtl/>");
    }
    if let Some(lang) = props.lang {
        let lang = xml_escape(lang, true);
        if props.rtl {
            rpr.push_str(&format!("<w:lang w:bidi=\"{lang}\"/>"));
        } else {
            rpr.push_str(&format!("<w:lang w:val=\"{lang}\"/>"));
        }
    }
    let ppr = if ppr.is_empty() {
        ppr
    } else {
        format!("<w:pPr>{ppr}</w:pPr>")
    };
    let rpr = if rpr.is_empty() {
        rpr
    } else {
        format!("<w:rPr>{rpr}</w:rPr>")
    };
    // A newline in the text is a line break inside the paragraph.
    let runs: Vec<String> = text
        .split('\n')
        .map(|part| {
            format!(
                "<w:t xml:space=\"preserve\">{}</w:t>",
                xml_escape(part, false)
            )
        })
        .collect();
    format!("<w:p>{ppr}<w:r>{rpr}{}</w:r></w:p>", runs.join("<w:br/>"))
}

/// A table from a text grid, its merges `(r0, c0, r1, c1)` and header row count.
fn w_table(
    text: &[Vec<String>],
    merges: &[(usize, usize, usize, usize)],
    header_rows: usize,
) -> String {
    let Some(width) = text.first().map(Vec::len).filter(|w| *w > 0) else {
        return String::new();
    };
    let start = |r: usize, c: usize| merges.iter().find(|m| (m.0, m.1) == (r, c));
    let covering = |r: usize, c: usize| {
        merges
            .iter()
            .find(|m| (m.0, m.1) != (r, c) && r >= m.0 && r <= m.2 && c >= m.1 && c <= m.3)
    };
    let cell_width = "<w:tcW w:w=\"0\" w:type=\"auto\"/>";
    let mut rows_xml = String::new();
    for (r, row) in text.iter().enumerate() {
        let mut cells_xml = String::new();
        let mut c = 0;
        while c < width {
            let mut props = vec![cell_width.to_owned()];
            let mut col_span = 1;
            let mut cell_text = row[c].as_str();
            if let Some(m) = covering(r, c) {
                if m.0 == r {
                    c += 1; // horizontally merged into the origin cell
                    continue;
                }
                // A vertically merged continuation spans the origin's columns.
                col_span = m.3 - m.1 + 1;
                if col_span > 1 {
                    props.push(format!("<w:gridSpan w:val=\"{col_span}\"/>"));
                }
                props.push("<w:vMerge/>".into());
                cell_text = "";
            } else if let Some(m) = start(r, c) {
                col_span = m.3 - m.1 + 1;
                if col_span > 1 {
                    props.push(format!("<w:gridSpan w:val=\"{col_span}\"/>"));
                }
                if m.2 > r {
                    props.push("<w:vMerge w:val=\"restart\"/>".into());
                }
            }
            let bold = if r < header_rows {
                "<w:rPr><w:b/></w:rPr>"
            } else {
                ""
            };
            cells_xml.push_str(&format!(
                "<w:tc><w:tcPr>{}</w:tcPr><w:p><w:r>{bold}<w:t xml:space=\"preserve\">{}</w:t></w:r></w:p></w:tc>",
                props.concat(),
                xml_escape(cell_text, false)
            ));
            c += col_span;
        }
        let header_flag = if r < header_rows {
            "<w:trPr><w:tblHeader/></w:trPr>"
        } else {
            ""
        };
        rows_xml.push_str(&format!("<w:tr>{header_flag}{cells_xml}</w:tr>"));
    }
    let grid_cols = "<w:gridCol w:w=\"1800\"/>".repeat(width);
    let borders: String = ["top", "left", "bottom", "right", "insideH", "insideV"]
        .iter()
        .map(|side| {
            format!("<w:{side} w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"999999\"/>")
        })
        .collect();
    format!(
        "<w:tbl><w:tblPr><w:tblStyle w:val=\"TableGrid\"/><w:tblW w:w=\"0\" w:type=\"auto\"/><w:tblBorders>{borders}</w:tblBorders></w:tblPr><w:tblGrid>{grid_cols}</w:tblGrid>{rows_xml}</w:tbl><w:p/>"
    )
}

fn docx_styles() -> String {
    let headings: String = (1..=6)
        .map(|level: i64| {
            format!(
                "<w:style w:type=\"paragraph\" w:styleId=\"Heading{level}\"><w:name w:val=\"heading {level}\"/><w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/><w:qFormat/><w:pPr><w:keepNext/><w:spacing w:before=\"240\" w:after=\"80\"/><w:outlineLvl w:val=\"{}\"/></w:pPr><w:rPr><w:b/><w:sz w:val=\"{}\"/></w:rPr></w:style>",
                level - 1,
                (36 - level * 3).max(22)
            )
        })
        .collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><w:styles xmlns:w=\"{W_NS}\"><w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii=\"Calibri\" w:hAnsi=\"Calibri\" w:cs=\"Calibri\"/><w:sz w:val=\"22\"/></w:rPr></w:rPrDefault><w:pPrDefault><w:pPr><w:spacing w:after=\"120\"/></w:pPr></w:pPrDefault></w:docDefaults><w:style w:type=\"paragraph\" w:default=\"1\" w:styleId=\"Normal\"><w:name w:val=\"Normal\"/><w:qFormat/></w:style>{headings}<w:style w:type=\"paragraph\" w:styleId=\"ListParagraph\"><w:name w:val=\"List Paragraph\"/><w:basedOn w:val=\"Normal\"/><w:pPr><w:ind w:left=\"720\"/></w:pPr></w:style><w:style w:type=\"paragraph\" w:styleId=\"Caption\"><w:name w:val=\"caption\"/><w:basedOn w:val=\"Normal\"/><w:rPr><w:i/><w:sz w:val=\"18\"/></w:rPr></w:style><w:style w:type=\"table\" w:styleId=\"TableGrid\"><w:name w:val=\"Table Grid\"/></w:style></w:styles>"
    )
}

/// Bullets are `numId` 1; each numbered list gets its own `numId` (2, 3, …)
/// restarting at its first printed number.
fn docx_numbering(ordered_starts: &[u32]) -> String {
    let levels = |format: &str| -> String {
        (0..6)
            .map(|level| {
                let text = if format == "bullet" { "\u{2022}".to_owned() } else { format!("%{}.", level + 1) };
                format!(
                    "<w:lvl w:ilvl=\"{level}\"><w:start w:val=\"1\"/><w:numFmt w:val=\"{format}\"/><w:lvlText w:val=\"{text}\"/><w:lvlJc w:val=\"left\"/><w:pPr><w:ind w:left=\"{}\" w:hanging=\"360\"/></w:pPr></w:lvl>",
                    720 * (level + 1)
                )
            })
            .collect()
    };
    let ordered: String = ordered_starts
        .iter()
        .enumerate()
        .map(|(i, start)| {
            format!(
                "<w:num w:numId=\"{}\"><w:abstractNumId w:val=\"1\"/><w:lvlOverride w:ilvl=\"0\"><w:startOverride w:val=\"{start}\"/></w:lvlOverride></w:num>",
                i + 2
            )
        })
        .collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><w:numbering xmlns:w=\"{W_NS}\"><w:abstractNum w:abstractNumId=\"0\">{}</w:abstractNum><w:abstractNum w:abstractNumId=\"1\">{}</w:abstractNum><w:num w:numId=\"1\"><w:abstractNumId w:val=\"0\"/></w:num>{ordered}</w:numbering>",
        levels("bullet"),
        levels("decimal")
    )
}

struct Body {
    xml: String,
    ordered_starts: Vec<u32>,
}

fn table_with_marks(page: &Page, t: usize, marks: &Marks) -> String {
    let table = &page.tables[t];
    let g = grid(table);
    let mut text = g.text.clone();
    for (r, row) in text.iter_mut().enumerate() {
        for (c, cell) in row.iter_mut().enumerate() {
            if let Some(i) = g.owner[r][c]
                .filter(|&i| table.cells[i].row as usize == r && table.cells[i].col as usize == c)
            {
                *cell = with_marks(cell, marks.cells.get(&(t, i)), ON, OFF);
            }
        }
    }
    w_table(&text, &g.merges, g.header_rows)
}

fn page_body(page: &Page, options: &RenderOptions, body: &mut Body) {
    let marks = marks(page);
    let lang = page.languages.first().map(String::as_str);
    let rtl_lang = page
        .languages
        .iter()
        .map(String::as_str)
        .find(|l| RTL_LANGUAGES.contains(&l.split('-').next().unwrap_or(l)));
    for item in page_items(page, options.include_headers_footers) {
        let (bi, table) = match item {
            Item::Table(t) => (None, Some(t)),
            Item::Block { index, table } => (Some(index), table),
        };
        if let Some(t) = table {
            body.xml.push_str(&table_with_marks(page, t, &marks));
            continue;
        }
        let bi = bi.expect("a block");
        let block = &page.blocks[bi];
        let base = ParagraphProps {
            lang,
            ..ParagraphProps::default()
        };
        let has_text = block
            .paragraphs
            .iter()
            .any(|p| p.lines.iter().any(|l| !l.words.is_empty()));
        if !has_text {
            let label = block.label.as_deref().filter(|l| !l.trim().is_empty());
            let text = match (block.kind, label) {
                (BlockKind::Signature, _) => Some("[signature]".to_owned()),
                (BlockKind::Stamp, Some(l)) => Some(format!("[stamp: {l}]")),
                (BlockKind::Logo, Some(l)) => Some(format!("[logo: {l}]")),
                (BlockKind::Figure, Some(l)) => Some(format!("[image: {l}]")),
                (BlockKind::Stamp | BlockKind::Logo | BlockKind::Figure, None) => {
                    Some("[image]".to_owned())
                }
                _ => None,
            };
            if let Some(text) = text {
                body.xml.push_str(&w_paragraph(
                    &text,
                    &ParagraphProps {
                        italic: true,
                        ..base
                    },
                ));
            }
            continue;
        }
        let line = |pi: usize, li: usize, text: &str| {
            with_marks(text, marks.lines.get(&(bi, pi, li)), ON, OFF)
        };
        let para_rtl = |pi: usize| {
            block.paragraphs[pi]
                .lines
                .iter()
                .any(|l| l.direction == Direction::Rtl)
        };
        match block.kind {
            BlockKind::Title | BlockKind::SectionHeader => {
                let text: Vec<String> = block
                    .paragraphs
                    .iter()
                    .flat_map(|p| &p.lines)
                    .map(line_text)
                    .filter(|t| !t.is_empty())
                    .collect();
                let style = if block.kind == BlockKind::Title {
                    "Heading1"
                } else {
                    "Heading2"
                };
                let rtl = (0..block.paragraphs.len()).any(para_rtl);
                let props = ParagraphProps {
                    style: Some(style),
                    rtl,
                    lang: if rtl { rtl_lang } else { lang },
                    ..base
                };
                body.xml.push_str(&w_paragraph(&text.join(" "), &props));
            }
            BlockKind::List => {
                let items = list_items(block, line);
                let mut ordered_id = None;
                for item in items {
                    let num_id = if item.ordered {
                        *ordered_id.get_or_insert_with(|| {
                            body.ordered_starts.push(item.number.unwrap_or(1));
                            body.ordered_starts.len() + 1
                        })
                    } else {
                        1
                    };
                    let props = ParagraphProps {
                        style: Some("ListParagraph"),
                        numbering: Some((num_id, 0)),
                        ..base
                    };
                    body.xml.push_str(&w_paragraph(&item.text, &props));
                }
            }
            _ => {
                let italic = matches!(
                    block.kind,
                    BlockKind::Stamp | BlockKind::Logo | BlockKind::Figure
                );
                for (pi, para) in block.paragraphs.iter().enumerate() {
                    // Lines reflow as one paragraph, except that a line with a
                    // checkbox keeps its own line.
                    let lines: Vec<(bool, String)> = para
                        .lines
                        .iter()
                        .enumerate()
                        .map(|(li, l)| (li, line_text(l)))
                        .filter(|(_, t)| !t.is_empty())
                        .map(|(li, t)| (marks.lines.contains_key(&(bi, pi, li)), line(pi, li, &t)))
                        .collect();
                    if lines.is_empty() {
                        continue;
                    }
                    let mut text = String::new();
                    for (i, (marked, t)) in lines.iter().enumerate() {
                        if i > 0 {
                            text.push(if *marked || lines[i - 1].0 { '\n' } else { ' ' });
                        }
                        text.push_str(t);
                    }
                    let rtl = para_rtl(pi);
                    let props = ParagraphProps {
                        italic,
                        rtl,
                        lang: if rtl { rtl_lang } else { lang },
                        ..base
                    };
                    body.xml.push_str(&w_paragraph(&text, &props));
                }
            }
        }
    }
    for &selected in &marks.loose {
        body.xml.push_str(&w_paragraph(
            if selected { ON } else { OFF },
            &ParagraphProps::default(),
        ));
    }
}

fn documents_body(doc: &OcrDocument, body: &mut Body) {
    if doc.documents.is_empty() {
        return;
    }
    body.xml.push_str(&w_paragraph(
        "Extracted data",
        &ParagraphProps {
            style: Some("Heading1"),
            ..ParagraphProps::default()
        },
    ));
    for (i, d) in doc.documents.iter().enumerate() {
        let title = format!("Document {}: {}", i + 1, d.doc_type);
        body.xml.push_str(&w_paragraph(
            &title,
            &ParagraphProps {
                style: Some("Heading2"),
                ..ParagraphProps::default()
            },
        ));
        let mut rows = vec![vec!["Field".to_owned(), "Value".to_owned()]];
        rows.extend(d.fields.iter().map(|(k, v)| vec![k.clone(), field_text(v)]));
        if rows.len() > 1 {
            body.xml.push_str(&w_table(&rows, &[], 1));
        }
        let cols = line_item_columns(&d.line_items);
        if !cols.is_empty() {
            let mut rows = vec![cols.clone()];
            rows.extend(d.line_items.iter().map(|item| {
                cols.iter()
                    .map(|c| item.get(c).map(field_text).unwrap_or_default())
                    .collect()
            }));
            body.xml.push_str(&w_table(&rows, &[], 1));
        }
    }
}

/// Renders the DOCX package bytes.
pub fn render(doc: &OcrDocument, options: &RenderOptions) -> Vec<u8> {
    let mut body = Body {
        xml: String::new(),
        ordered_starts: Vec::new(),
    };
    for (i, page) in doc.pages.iter().enumerate() {
        if i > 0 {
            body.xml
                .push_str("<w:p><w:r><w:br w:type=\"page\"/></w:r></w:p>");
        }
        page_body(page, options, &mut body);
    }
    if !doc.documents.is_empty() {
        if !doc.pages.is_empty() {
            body.xml
                .push_str("<w:p><w:r><w:br w:type=\"page\"/></w:r></w:p>");
        }
        documents_body(doc, &mut body);
    }
    let xml = if body.xml.is_empty() {
        "<w:p/>".to_owned()
    } else {
        body.xml
    };
    let document = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><w:document xmlns:w=\"{W_NS}\"><w:body>{xml}<w:sectPr><w:pgSz w:w=\"12240\" w:h=\"15840\"/><w:pgMar w:top=\"1440\" w:right=\"1440\" w:bottom=\"1440\" w:left=\"1440\"/></w:sectPr></w:body></w:document>"
    );
    let content_types = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/><Override PartName=\"/word/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml\"/><Override PartName=\"/word/numbering.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.numbering+xml\"/></Types>";
    let rels = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/></Relationships>";
    let document_rels = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/><Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering\" Target=\"numbering.xml\"/></Relationships>";
    let styles = docx_styles();
    let numbering = docx_numbering(&body.ordered_starts);
    zip(&[
        ("[Content_Types].xml", content_types.as_bytes()),
        ("_rels/.rels", rels.as_bytes()),
        ("word/_rels/document.xml.rels", document_rels.as_bytes()),
        ("word/document.xml", document.as_bytes()),
        ("word/styles.xml", styles.as_bytes()),
        ("word/numbering.xml", numbering.as_bytes()),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture;
    use crate::util::tests::zip_members;

    #[test]
    fn is_a_valid_package_with_real_word_elements() {
        let doc = fixture::document();
        let bytes = render(&doc, &RenderOptions::default());
        let members = zip_members(&bytes);
        let names: Vec<&str> = members.iter().map(|(n, _)| n.as_str()).collect();
        for part in [
            "[Content_Types].xml",
            "_rels/.rels",
            "word/document.xml",
            "word/_rels/document.xml.rels",
            "word/styles.xml",
            "word/numbering.xml",
        ] {
            assert!(names.contains(&part), "missing {part}");
        }
        for (name, data) in &members {
            let text = std::str::from_utf8(data).unwrap();
            roxmltree::Document::parse(text).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
        let document = String::from_utf8(
            members
                .iter()
                .find(|(n, _)| n == "word/document.xml")
                .unwrap()
                .1
                .clone(),
        )
        .unwrap();
        let xml = roxmltree::Document::parse(&document).unwrap();
        let style_of = |text: &str| -> Option<String> {
            let t = xml
                .descendants()
                .find(|n| n.tag_name().name() == "t" && n.text() == Some(text))?;
            let p = t.ancestors().find(|n| n.tag_name().name() == "p")?;
            let style = p.descendants().find(|n| n.tag_name().name() == "pStyle")?;
            style.attribute((W_NS, "val")).map(str::to_owned)
        };
        assert_eq!(style_of("TAX INVOICE").as_deref(), Some("Heading1"));
        assert_eq!(style_of("Bill to").as_deref(), Some("Heading2"));
        assert_eq!(style_of("Brackets").as_deref(), Some("ListParagraph"));
        assert_eq!(
            xml.descendants()
                .filter(|n| n.tag_name().name() == "tbl")
                .count(),
            3,
            "page table, fields, line items"
        );
        assert!(
            document.contains("<w:gridSpan w:val=\"2\"/>"),
            "the merged cell spans two columns"
        );
        assert!(document.contains("<w:tblHeader/>"));
        assert!(
            document
                .contains("\u{2612} Paid</w:t><w:br/><w:t xml:space=\"preserve\">\u{2610} Pending"),
            "checkbox lines keep their own line"
        );
        assert!(
            document.contains("<w:bidi/>"),
            "the Arabic paragraph is right to left"
        );
        assert_eq!(document.matches("w:type=\"page\"").count(), 3);
        assert_eq!(render(&doc, &RenderOptions::default()), bytes);
    }

    #[test]
    fn vertical_merges_continue_with_vmerge() {
        let text = vec![
            vec!["a".to_owned(), "b".to_owned()],
            vec![String::new(), "c".to_owned()],
        ];
        let xml = w_table(&text, &[(0, 0, 1, 0)], 0);
        assert!(xml.contains("<w:vMerge w:val=\"restart\"/>"));
        assert_eq!(xml.matches("<w:vMerge/>").count(), 1);
    }

    #[test]
    fn numbered_lists_restart() {
        let numbering = docx_numbering(&[1, 3]);
        assert!(numbering.contains("<w:num w:numId=\"3\"><w:abstractNumId w:val=\"1\"/><w:lvlOverride w:ilvl=\"0\"><w:startOverride w:val=\"3\"/>"));
        roxmltree::Document::parse(&numbering).unwrap();
    }
}
