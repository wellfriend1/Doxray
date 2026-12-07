//! The streaming readers against the DOM readers they replaced
//! (`crate::office_dom`): every generated document, well-formed or not,
//! reads the same through both.

use std::io::{Cursor, Write};

use super::*;
use crate::office_dom;

#[test]
fn cell_references_parse() {
    assert_eq!(cell_ref("A1"), Some((0, 0)));
    assert_eq!(cell_ref("AB12"), Some((11, 27)));
    assert_eq!(cell_ref("1A"), None);
    assert_eq!(
        normalize_path("xl/worksheets/../media/x.png"),
        "xl/media/x.png"
    );
}

fn zip_of(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut z = zip::ZipWriter::new(&mut buf);
        let o = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in entries {
            z.start_file(*name, o).unwrap();
            z.write_all(data).unwrap();
        }
        z.finish().unwrap();
    }
    buf.into_inner()
}

fn open(bytes: &[u8]) -> SafeZip<'_> {
    SafeZip::open(bytes, &crate::Limits::default()).unwrap()
}

/// How many documents each equivalence test generates (more with
/// `WF_OFFICE_EQUIVALENCE_ROUNDS`, for a longer search).
fn rounds(default: usize) -> usize {
    std::env::var("WF_OFFICE_EQUIVALENCE_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// A small deterministic generator (xorshift).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }
}

/// Character data as Office writers and hostile files spell it: entities,
/// character references, CDATA, line ends, spaces, scripts and emoji.
fn text(rng: &mut Rng) -> String {
    let pieces = [
        "Invoice",
        "total",
        " ",
        "  ",
        "\t",
        "&amp;",
        "&lt;b&gt;",
        "&quot;q&apos;",
        "&#65;",
        "&#x1F600;",
        "&#xE9;",
        "<![CDATA[a<b & c]]>",
        "<![CDATA[]]>",
        "\r\n",
        // A lone carriage return only between other characters: the DOM
        // kept one right after a reference as `\r` (roxmltree copies the
        // byte after a reference without line-end handling), where XML
        // (and the stream) make it `\n`. Office writers never write one.
        "x\ry",
        "\n",
        "Ünïcödé",
        "مرحبا",
        "日本語",
        "e\u{301}",
        "\u{200B}",
        "42.50",
        "-",
    ];
    let n = 1 + rng.below(4);
    (0..n).map(|_| rng.pick(&pieces)).collect()
}

/// Something that is not part of the text model: a comment, a processing
/// instruction or nothing.
fn noise(rng: &mut Rng) -> &'static str {
    match rng.below(10) {
        0 => "<!-- note -->",
        1 => "<?pi data?>",
        _ => "",
    }
}

/// Ways to break a well-formed part: each makes the DOM parser refuse it.
fn break_xml(rng: &mut Rng, xml: String) -> String {
    match rng.below(9) {
        0 => xml.replacen("?>", "?><!DOCTYPE d [<!ENTITY e \"boom\">]>", 1),
        1 => {
            let cut = xml.len() * 2 / 3;
            let cut = (0..=cut).rev().find(|&i| xml.is_char_boundary(i)).unwrap();
            xml[..cut].to_string()
        }
        2 => xml.replacen("<", "<zz:", 1).replacen("</", "</zz:", 0),
        3 => format!("{xml}<second/>"),
        4 => xml.replacen("Invoice", "&undefined;", 1) + "&undefined;",
        5 => format!("{xml}trailing text"),
        6 => xml.replacen("total", "a\u{1}b", 1) + "\u{1}",
        7 => xml.replacen("><", " a=\"1\" a=\"2\"><", 1),
        _ => format!("  {xml}"),
    }
}

const W: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:v="urn:schemas-microsoft-com:vml""#;

fn docx_run(rng: &mut Rng, depth: usize, out: &mut String) {
    match rng.below(16) {
        0 => out.push_str(&format!(
            "<w:del><w:r><w:delText>{}</w:delText></w:r></w:del>",
            text(rng)
        )),
        1 => out.push_str(&format!("<w:ins><w:r><w:t>{}</w:t></w:r></w:ins>", text(rng))),
        2 => out.push_str("<w:r><w:tab/></w:r>"),
        3 => out.push_str(r#"<w:r><w:br w:type="page"/></w:r>"#),
        4 => out.push_str(r#"<w:r><w:br w:type="textWrapping"/><w:cr/></w:r>"#),
        5 => out.push_str("<w:r><w:lastRenderedPageBreak/></w:r>"),
        6 => out.push_str(&format!(
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> PAGE </w:instrText></w:r><w:r><w:t>{}</w:t></w:r>"#,
            text(rng)
        )),
        7 if depth < 3 => {
            // A text box: paragraphs inside a run.
            out.push_str("<w:r><w:pict><v:shape><v:textbox><w:txbxContent>");
            docx_paragraph(rng, depth + 1, out);
            out.push_str("</w:txbxContent></v:textbox></v:shape></w:pict></w:r>");
        }
        8 => out.push_str(&format!(
            "<m:oMath><m:r><m:t>{}</m:t></m:r></m:oMath>",
            text(rng)
        )),
        9 => out.push_str(&format!(
            "<w:r><w:t>{}<w:x/>{}</w:t></w:r>",
            text(rng),
            text(rng)
        )),
        10 => out.push_str(&format!(
            "<w:r><w:t>{}{}{}</w:t></w:r>",
            text(rng),
            noise(rng),
            text(rng)
        )),
        11 => out.push_str("<w:r><w:t/></w:r><w:r><w:t></w:t></w:r>"),
        12 => out.push_str(&format!(
            "<w:r><w:rPh><w:t>{}</w:t></w:rPh><w:t>{}</w:t></w:r>",
            text(rng),
            text(rng)
        )),
        _ => out.push_str(&format!(
            r#"<w:r w:rsidR="00A1"><w:rPr><w:b/></w:rPr><w:t xml:space="preserve">{}</w:t>{}</w:r>"#,
            text(rng),
            noise(rng)
        )),
    }
}

fn docx_paragraph(rng: &mut Rng, depth: usize, out: &mut String) {
    out.push_str("<w:p>");
    if rng.chance(30) {
        out.push_str(&format!("loose {} text", text(rng)));
    }
    for _ in 0..rng.below(5) {
        docx_run(rng, depth, out);
    }
    out.push_str("</w:p>");
}

fn docx_block(rng: &mut Rng, depth: usize, out: &mut String) {
    match rng.below(8) {
        0 if depth < 3 => {
            out.push_str("<w:tbl>");
            for _ in 0..1 + rng.below(2) {
                out.push_str("<w:tr>");
                for _ in 0..1 + rng.below(3) {
                    out.push_str("<w:tc>");
                    for _ in 0..1 + rng.below(2) {
                        docx_block(rng, depth + 1, out);
                    }
                    out.push_str("</w:tc>");
                }
                out.push_str("</w:tr>");
            }
            out.push_str("</w:tbl>");
        }
        1 => out.push_str(&format!(
            "<w:sdt><w:sdtContent><w:p><w:r><w:t>{}</w:t></w:r></w:p></w:sdtContent></w:sdt>",
            text(rng)
        )),
        2 => out.push_str(&format!(
            "<w:r><w:t>{}</w:t></w:r><w:r><w:lastRenderedPageBreak/></w:r>",
            text(rng)
        )),
        3 => out.push_str(noise(rng)),
        _ => docx_paragraph(rng, depth, out),
    }
}

fn docx_xml(rng: &mut Rng) -> String {
    let mut out = format!(r#"<?xml version="1.0" encoding="UTF-8"?><w:document {W}>"#);
    if rng.chance(20) {
        out.push_str(&format!(
            "<w:background><w:t>{}</w:t></w:background>",
            text(rng)
        ));
    }
    out.push_str("<w:body>");
    for _ in 0..rng.below(12) {
        docx_block(rng, 0, &mut out);
    }
    if rng.chance(20) {
        out.push_str(&format!("<w:t>{}</w:t>", text(rng)));
    }
    out.push_str("<w:sectPr/></w:body>");
    if rng.chance(20) {
        out.push_str("<w:body><w:p><w:r><w:t>second body</w:t></w:r></w:p></w:body>");
    }
    out.push_str("</w:document>");
    if rng.chance(15) {
        out = out.replace("\n", "\r\n");
    }
    out
}

#[test]
fn docx_reads_as_the_dom_did_on_generated_documents() {
    let mut rng = Rng(0x5eed_d0c5);
    let (mut pages, mut unreadable) = (0, 0);
    for i in 0..rounds(600) {
        let mut xml = docx_xml(&mut rng);
        if i % 5 == 4 {
            xml = break_xml(&mut rng, xml);
        }
        let bytes = zip_of(&[("word/document.xml", xml.clone().into_bytes())]);
        let want = office_dom::docx_pages(&mut open(&bytes));
        let got = docx_pages(&mut open(&bytes));
        assert_eq!(got, want, "document {i}:\n{xml}");
        pages += want.len();
        unreadable += usize::from(i % 5 == 4 && want.is_empty());
        // Keeping fewer pages keeps a prefix of them.
        let keep = rng.below(4);
        assert_eq!(
            docx_pages_up_to(&mut open(&bytes), keep),
            want.iter().take(keep).cloned().collect::<Vec<_>>(),
            "document {i} up to {keep}"
        );
    }
    // The generator reaches both outcomes.
    assert!(
        pages > 600 && unreadable > 50,
        "{pages} pages, {unreadable} unreadable"
    );
}

const P: &str = r#"xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#;

fn pptx_paragraphs(rng: &mut Rng, out: &mut String) {
    for _ in 0..rng.below(4) {
        match rng.below(6) {
            0 => out.push_str("<a:p><a:endParaRPr/></a:p>"),
            1 => out.push_str(&format!(
                r#"<a:p><a:fld id="1" type="slidenum"><a:t>{}</a:t></a:fld><a:br/><a:r><a:t>{}</a:t></a:r></a:p>"#,
                text(rng),
                text(rng)
            )),
            2 => out.push_str(&format!(
                "<p:p><a:t>{}</a:t></p:p><a:p><a:r><a:t>{}</a:t>{}</a:r></a:p>",
                text(rng),
                text(rng),
                noise(rng)
            )),
            3 => out.push_str("<a:p><a:r><a:t>   </a:t></a:r></a:p>"),
            _ => out.push_str(&format!(
                "<a:p><a:r><a:t>{}</a:t></a:r><a:r><a:t>{}</a:t></a:r></a:p>",
                text(rng),
                text(rng)
            )),
        }
    }
}

fn xfrm(rng: &mut Rng) -> String {
    let n = |rng: &mut Rng| -> String {
        rng.pick(&[
            "0", "1524000", "3048000", "6096000", "-100", "1e6", "x", "9144000",
        ])
        .to_string()
    };
    match rng.below(5) {
        0 => String::new(),
        1 => format!(
            r#"<a:xfrm><a:ext cx="{}" cy="{}"/></a:xfrm>"#,
            n(rng),
            n(rng)
        ),
        _ => format!(
            r#"<a:xfrm><a:off x="{}" y="{}"/><a:ext cx="{}" cy="{}"/><a:off x="1" y="1"/></a:xfrm>"#,
            n(rng),
            n(rng),
            n(rng),
            n(rng)
        ),
    }
}

fn pptx_shape(rng: &mut Rng, depth: usize, out: &mut String) {
    match rng.below(5) {
        0 if depth < 2 => {
            out.push_str(&format!("<p:grpSp><p:grpSpPr>{}</p:grpSpPr>", xfrm(rng)));
            for _ in 0..rng.below(3) {
                pptx_shape(rng, depth + 1, out);
            }
            out.push_str("</p:grpSp>");
        }
        1 => {
            out.push_str(&format!(
                "<p:graphicFrame><p:xfrm>{}</p:xfrm><a:graphic><a:graphicData><a:tbl><a:tr><a:tc><a:txBody>",
                xfrm(rng)
            ));
            pptx_paragraphs(rng, out);
            out.push_str(
                "</a:txBody></a:tc></a:tr></a:tbl></a:graphicData></a:graphic></p:graphicFrame>",
            );
        }
        2 if depth < 2 => {
            // A shape inside a shape (not valid PresentationML, but parsed).
            out.push_str(&format!("<p:sp><p:spPr>{}</p:spPr><p:txBody>", xfrm(rng)));
            pptx_paragraphs(rng, out);
            pptx_shape(rng, depth + 1, out);
            out.push_str("</p:txBody></p:sp>");
        }
        _ => {
            out.push_str(&format!("<p:sp><p:spPr>{}</p:spPr><p:txBody>", xfrm(rng)));
            pptx_paragraphs(rng, out);
            out.push_str("</p:txBody></p:sp>");
        }
    }
}

fn pptx_package(rng: &mut Rng, broken: bool) -> Vec<u8> {
    let n_slides = 1 + rng.below(4);
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    let mut ids = String::new();
    let mut rels = String::from("<Relationships>");
    for s in 1..=n_slides {
        let mut xml = format!(r#"<?xml version="1.0"?><p:sld {P}><p:cSld><p:spTree>"#);
        for _ in 0..rng.below(5) {
            pptx_shape(rng, 0, &mut xml);
        }
        xml.push_str("</p:spTree></p:cSld></p:sld>");
        if broken && rng.chance(40) {
            xml = break_xml(rng, xml);
        }
        entries.push((format!("ppt/slides/slide{s}.xml"), xml.into_bytes()));
        rels.push_str(&format!(
            r#"<Relationship Id="rId{s}" Target="slides/slide{s}.xml"/>"#
        ));
        // Presentation order differs from file order.
        let id = format!(r#"<p:sldId id="{}" r:id="rId{s}"/>"#, 256 + s);
        if rng.chance(50) {
            ids.insert_str(0, &id);
        } else {
            ids.push_str(&id);
        }
    }
    rels.push_str("</Relationships>");
    let size = match rng.below(4) {
        0 => String::new(),
        1 => r#"<p:sldSz cx="0" cy="x"/>"#.to_string(),
        _ => r#"<p:sldSz cx="12192000" cy="6858000"/><p:sldSz cx="1" cy="1"/>"#.to_string(),
    };
    let mut pres = format!(
        r#"<?xml version="1.0"?><p:presentation {P}><p:sldIdLst>{ids}</p:sldIdLst>{size}</p:presentation>"#
    );
    if broken && rng.chance(30) {
        pres = break_xml(rng, pres);
    }
    if !rng.chance(15) {
        entries.push(("ppt/presentation.xml".into(), pres.into_bytes()));
    }
    if !rng.chance(15) {
        entries.push(("ppt/_rels/presentation.xml.rels".into(), rels.into_bytes()));
    }
    let refs: Vec<(&str, Vec<u8>)> = entries
        .iter()
        .map(|(n, b)| (n.as_str(), b.clone()))
        .collect();
    zip_of(&refs)
}

#[test]
fn pptx_reads_as_the_dom_did_on_generated_decks() {
    let mut rng = Rng(0x5eed_dec4);
    let mut pages = 0;
    for i in 0..rounds(300) {
        let bytes = pptx_package(&mut rng, i % 4 == 3);
        let want = office_dom::pptx_pages(&mut open(&bytes));
        assert_eq!(pptx_pages(&mut open(&bytes)), want, "deck {i}");
        pages += want.len();
        let keep = rng.below(3);
        assert_eq!(
            pptx_pages_up_to(&mut open(&bytes), keep),
            want.iter().take(keep).cloned().collect::<Vec<_>>(),
            "deck {i} up to {keep}"
        );
    }
    assert!(pages > 300, "{pages} pages");
}

const X: &str = r#"xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#;

fn xlsx_cell(rng: &mut Rng, row: usize, col: usize, shared: usize) -> String {
    let reference = match rng.below(10) {
        0 => String::new(),
        1 => r#" r="XFE1""#.to_string(),
        2 => r#" r="AAAA1""#.to_string(),
        _ => {
            let mut c = col + 1;
            let mut letters = String::new();
            while c > 0 {
                let r = (c - 1) % 26;
                letters.insert(0, (b'A' + r as u8) as char);
                c = (c - 1) / 26;
            }
            format!(r#" r="{letters}{}""#, row + 1)
        }
    };
    match rng.below(9) {
        0 => format!(
            r#"<c{reference} t="s"><v>{}</v></c>"#,
            rng.pick(&["0", " 1 ", "2", "99", "x", ""])
                .replace("99", &shared.to_string())
        ),
        1 => format!(
            r#"<c{reference} t="inlineStr"><is><r><t>{}</t></r><rPh><t>ふり</t></rPh><t>{}</t></is></c>"#,
            text(rng),
            text(rng)
        ),
        2 => format!(
            r#"<c{reference} t="b"><v>{}</v></c>"#,
            rng.pick(&["1", "0", " 1"])
        ),
        3 => format!(r#"<c{reference} s="3"/>"#),
        4 => format!(
            r#"<c{reference}><f>SUM(A1:B2)</f><v>{}</v><v>second</v></c>"#,
            rng.pick(&["3.5", "", "-1"])
        ),
        5 => format!(
            r#"<c{reference} t="str"><v>{}</v>{}</c>"#,
            text(rng),
            noise(rng)
        ),
        6 => format!(r#"<c{reference} t="inlineStr"/>"#),
        7 => format!(r#"<c{reference} t="e"><v>#DIV/0!</v></c>"#),
        _ => format!(r#"<c{reference}><v>{}</v></c>"#, 1 + rng.below(1000)),
    }
}

fn xlsx_package(rng: &mut Rng, broken: bool) -> Vec<u8> {
    let mut sst = String::from(r#"<?xml version="1.0"?><sst "#);
    sst.push_str(X);
    sst.push('>');
    let n_shared = rng.below(5);
    for _ in 0..n_shared {
        match rng.below(3) {
            0 => sst.push_str(&format!(
                "<si><r><t>{}</t></r><r><t>{}</t></r><rPh><t>yomi</t></rPh></si>",
                text(rng),
                text(rng)
            )),
            1 => sst.push_str("<si><t/></si>"),
            _ => sst.push_str(&format!("<si><t>{}</t></si>", text(rng))),
        }
    }
    sst.push_str("</sst>");
    if broken && rng.chance(20) {
        sst = break_xml(rng, sst);
    }
    let n_sheets = 1 + rng.below(3);
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    let mut wb_sheets = String::new();
    let mut rels = String::from("<Relationships>");
    for s in 1..=n_sheets {
        let mut xml = format!(r#"<?xml version="1.0"?><worksheet {X}><sheetData>"#);
        let mut next = 0usize;
        for _ in 0..rng.below(6) {
            let row = match rng.below(8) {
                0 => None,
                1 => Some(4_000_000_000usize),
                2 => Some(next.saturating_sub(1)),
                _ => Some(next + rng.below(3)),
            };
            if let Some(r) = row {
                next = r + 1;
            }
            let attr = row
                .map(|r| format!(r#" r="{}""#, r + 1))
                .unwrap_or_default();
            xml.push_str(&format!("<row{attr}>"));
            let base = rng.below(3);
            for k in 0..rng.below(6) {
                xml.push_str(&xlsx_cell(rng, row.unwrap_or(next), base + k, n_shared));
            }
            xml.push_str("</row>");
        }
        xml.push_str("</sheetData></worksheet>");
        if broken && rng.chance(40) {
            xml = break_xml(rng, xml);
        }
        let target = if rng.chance(30) {
            format!("/xl/worksheets/sheet{s}.xml")
        } else {
            format!("worksheets/sheet{s}.xml")
        };
        entries.push((format!("xl/worksheets/sheet{s}.xml"), xml.into_bytes()));
        rels.push_str(&format!(r#"<Relationship Id="rId{s}" Target="{target}"/>"#));
        let name = rng.pick(&["Totals", "Q&amp;A", "Notes", ""]);
        let name_attr = if name.is_empty() {
            String::new()
        } else {
            format!(r#" name="{name}""#)
        };
        wb_sheets.push_str(&format!(
            r#"<sheet{name_attr} sheetId="{s}" r:id="rId{s}"/>"#
        ));
    }
    rels.push_str("</Relationships>");
    let wb =
        format!(r#"<?xml version="1.0"?><workbook {X}><sheets>{wb_sheets}</sheets></workbook>"#);
    entries.push(("xl/workbook.xml".into(), wb.into_bytes()));
    entries.push(("xl/_rels/workbook.xml.rels".into(), rels.into_bytes()));
    if !rng.chance(10) {
        entries.push(("xl/sharedStrings.xml".into(), sst.into_bytes()));
    }
    let refs: Vec<(&str, Vec<u8>)> = entries
        .iter()
        .map(|(n, b)| (n.as_str(), b.clone()))
        .collect();
    zip_of(&refs)
}

type SheetOutcome = (String, Result<Vec<Vec<String>>, String>);

fn outcomes(sheets: Vec<Result<Sheet, SheetRejected>>) -> Vec<SheetOutcome> {
    sheets
        .into_iter()
        .map(|s| match s {
            Ok(s) => (s.name, Ok(s.cells)),
            Err(r) => (
                r.name,
                Err(format!("{:?} {}", r.error.code, r.error.detail)),
            ),
        })
        .collect()
}

#[test]
fn xlsx_reads_as_the_dom_did_on_generated_workbooks() {
    let mut rng = Rng(0x5eed_0b00c);
    let mut cells = 0;
    for i in 0..rounds(400) {
        let bytes = xlsx_package(&mut rng, i % 4 == 3);
        let want = outcomes(office_dom::xlsx_sheets(&mut open(&bytes)));
        assert_eq!(
            outcomes(xlsx_sheets(&mut open(&bytes))),
            want,
            "workbook {i}"
        );
        cells += want
            .iter()
            .filter_map(|(_, c)| c.as_ref().ok())
            .flatten()
            .flatten()
            .filter(|v| !v.is_empty())
            .count();
    }
    assert!(cells > 1000, "{cells} values");
}

/// One sheet of a workbook, from its XML.
fn workbook(sheet: &str) -> Vec<u8> {
    let wb = format!(
        r#"<workbook {X}><sheets><sheet name="S" sheetId="1" r:id="rId1"/></sheets></workbook>"#
    );
    zip_of(&[
        ("xl/workbook.xml", wb.into_bytes()),
        (
            "xl/_rels/workbook.xml.rels",
            br#"<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>"#.to_vec(),
        ),
        ("xl/worksheets/sheet1.xml", sheet.as_bytes().to_vec()),
    ])
}

#[test]
fn a_sheet_past_the_cell_cap_is_refused_as_before_and_one_that_is_not_well_formed_is_skipped() {
    // 2,000 rows each with one value at column 600: 1.2 million grid cells.
    let mut wide = format!("<worksheet {X}><sheetData>");
    for r in 1..=2000 {
        wide.push_str(&format!(
            r#"<row r="{r}"><c r="WB{r}"><v>{r}</v></c></row>"#
        ));
    }
    let complete = format!("{wide}</sheetData></worksheet>");
    let bytes = workbook(&complete);
    let want = outcomes(office_dom::xlsx_sheets(&mut open(&bytes)));
    assert_eq!(outcomes(xlsx_sheets(&mut open(&bytes))), want);
    assert!(
        want[0]
            .1
            .as_ref()
            .is_err_and(|e| e.contains("FileTooLarge"))
    );
    // Past the cap but cut short: not well-formed, so skipped by both.
    let bytes = workbook(&wide);
    assert!(office_dom::xlsx_sheets(&mut open(&bytes)).is_empty());
    assert!(xlsx_sheets(&mut open(&bytes)).is_empty());
}

#[test]
fn a_part_nested_past_the_depth_bound_gives_nothing() {
    // Nesting past the depth bound: unreadable rather than a stack per level.
    let deep = format!(
        r#"<w:document {W}><w:body>{}<w:p><w:r><w:t>deep</w:t></w:r></w:p>{}</w:body></w:document>"#,
        "<w:sdt>".repeat(crate::xml::MAX_DEPTH),
        "</w:sdt>".repeat(crate::xml::MAX_DEPTH)
    );
    let bytes = zip_of(&[("word/document.xml", deep.into_bytes())]);
    assert!(docx_pages(&mut open(&bytes)).is_empty());
    let shallow = format!(
        r#"<w:document {W}><w:body>{}<w:p><w:r><w:t>deep</w:t></w:r></w:p>{}</w:body></w:document>"#,
        "<w:sdt>".repeat(100),
        "</w:sdt>".repeat(100)
    );
    let bytes = zip_of(&[("word/document.xml", shallow.into_bytes())]);
    assert_eq!(docx_pages(&mut open(&bytes))[0].text, "deep");
    assert_eq!(
        docx_pages(&mut open(&bytes)),
        office_dom::docx_pages(&mut open(&bytes))
    );
}
