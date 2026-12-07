//! Searchable-PDF tests, including the phase D exit check: text extracted
//! from the produced PDF (content stream + ToUnicode CMap) equals the
//! canonical text for Latin, Devanagari, Arabic (logical order) and CJK,
//! and every word's text-space box (from `Tm`, `Tf`, `Tz` and the font's
//! widths and metrics) matches its canonical box within 1 pt.

use std::collections::HashMap;

use lopdf::content::Content;
use lopdf::{Document, Object, dictionary};
use ocr_core::{BoxN, Geometry, OcrDocument, PageImage, PageKind, PointN, TextSource};

use crate::pdf::font::CidMap;
use crate::util::num;

use super::*;
use crate::fixture;
use crate::pdf::image::tests::{JPEG, png};
use crate::{RenderOptions, RtlGlyphOrder};

/// One `Tj` the extractor saw.
#[derive(Debug, Clone)]
struct Shown {
    text: String,
    x0: f64,
    x1: f64,
    bottom: f64,
    top: f64,
    baseline: f64,
}

fn number(o: &Object) -> f64 {
    match o {
        Object::Integer(i) => *i as f64,
        Object::Real(r) => f64::from(*r),
        _ => panic!("not a number: {o:?}"),
    }
}

fn hex_units(s: &str) -> Vec<u16> {
    (0..s.len())
        .step_by(4)
        .map(|i| u16::from_str_radix(&s[i..i + 4], 16).unwrap())
        .collect()
}

/// A ToUnicode CMap as CID → text (`bfchar` and `bfrange`).
fn parse_cmap(bytes: &[u8]) -> HashMap<u16, String> {
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    let mut map = HashMap::new();
    let mut mode = "";
    for line in text.lines() {
        if line.ends_with("beginbfchar") {
            mode = "char";
        } else if line.ends_with("beginbfrange") {
            mode = "range";
        } else if line.starts_with("end") {
            mode = "";
        } else if !mode.is_empty() {
            let parts: Vec<&str> = line
                .split_whitespace()
                .map(|p| p.trim_matches(['<', '>']))
                .collect();
            if mode == "char" {
                map.insert(
                    hex_units(parts[0])[0],
                    String::from_utf16(&hex_units(parts[1])).unwrap(),
                );
            } else {
                let (a, b, dst) = (
                    hex_units(parts[0])[0],
                    hex_units(parts[1])[0],
                    hex_units(parts[2])[0],
                );
                for cid in a..=b {
                    map.insert(cid, String::from_utf16(&[dst + (cid - a)]).unwrap());
                }
            }
        }
    }
    map
}

/// The text layer of every page, in drawing order.
fn extract(pdf: &[u8]) -> Vec<Vec<Shown>> {
    let doc = Document::load_mem(pdf).expect("a readable PDF");
    let mut pages = Vec::new();
    for (_, page_id) in doc.get_pages() {
        let page = doc.get_dictionary(page_id).unwrap();
        let resources = doc
            .dereference(page.get(b"Resources").unwrap())
            .unwrap()
            .1
            .as_dict()
            .unwrap();
        let layer = resources
            .get(b"XObject")
            .ok()
            .and_then(|x| doc.dereference(x).ok())
            .and_then(|(_, x)| x.as_dict().ok())
            .and_then(|x| x.get(LAYER_RESOURCE.as_bytes()).ok())
            .and_then(|r| r.as_reference().ok());
        let Some(layer) = layer else {
            pages.push(vec![]);
            continue;
        };
        let form = doc.get_object(layer).unwrap().as_stream().unwrap();
        let fonts = form
            .dict
            .get(b"Resources")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"Font")
            .unwrap()
            .as_dict()
            .unwrap();
        let font = doc
            .get_dictionary(
                fonts
                    .get(FONT_RESOURCE.as_bytes())
                    .unwrap()
                    .as_reference()
                    .unwrap(),
            )
            .unwrap();
        let descendant = font.get(b"DescendantFonts").unwrap().as_array().unwrap()[0]
            .as_reference()
            .unwrap();
        let descendant = doc.get_dictionary(descendant).unwrap();
        let dw = number(descendant.get(b"DW").unwrap()) / 1000.0;
        let descriptor = doc
            .get_dictionary(
                descendant
                    .get(b"FontDescriptor")
                    .unwrap()
                    .as_reference()
                    .unwrap(),
            )
            .unwrap();
        let (ascent, descent) = (
            number(descriptor.get(b"Ascent").unwrap()) / 1000.0,
            number(descriptor.get(b"Descent").unwrap()) / 1000.0,
        );
        let cmap_stream = doc
            .get_object(font.get(b"ToUnicode").unwrap().as_reference().unwrap())
            .unwrap()
            .as_stream()
            .unwrap();
        let cmap = parse_cmap(&cmap_stream.decompressed_content().unwrap());
        let content = Content::decode(&form.decompressed_content().unwrap()).unwrap();
        let (mut size, mut tz, mut x, mut y) = (0.0, 100.0, 0.0, 0.0);
        let mut shown = Vec::new();
        for op in content.operations {
            match op.operator.as_str() {
                "Tf" => size = number(&op.operands[1]),
                "Tz" => tz = number(&op.operands[0]),
                "Tm" => (x, y) = (number(&op.operands[4]), number(&op.operands[5])),
                "Tr" => assert_eq!(number(&op.operands[0]), 3.0, "invisible text"),
                "Tj" => {
                    let Object::String(bytes, _) = &op.operands[0] else {
                        panic!("Tj operand")
                    };
                    let cids: Vec<u16> = bytes
                        .chunks(2)
                        .map(|c| u16::from_be_bytes([c[0], c[1]]))
                        .collect();
                    let text: String = cids
                        .iter()
                        .map(|c| {
                            cmap.get(c)
                                .cloned()
                                .unwrap_or_else(|| panic!("CID {c:04X} not in ToUnicode"))
                        })
                        .collect();
                    let width = cids.len() as f64 * dw * size * tz / 100.0;
                    shown.push(Shown {
                        text,
                        x0: x,
                        x1: x + width,
                        bottom: y + descent * size,
                        top: y + ascent * size,
                        baseline: y,
                    });
                    x += width;
                }
                _ => {}
            }
        }
        pages.push(shown);
    }
    pages
}

/// Shown text joined into lines (a new line when the baseline moves).
fn extracted_lines(shown: &[Shown]) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut last: Option<f64> = None;
    for s in shown {
        if last.is_none_or(|b| (b - s.baseline).abs() > 0.5) {
            lines.push(String::new());
        }
        last = Some(s.baseline);
        lines.last_mut().unwrap().push_str(&s.text);
    }
    lines.into_iter().map(|l| l.trim_end().to_owned()).collect()
}

fn canonical_lines(page: &ocr_core::Page) -> Vec<String> {
    page.blocks
        .iter()
        .flat_map(|b| &b.paragraphs)
        .flat_map(|p| &p.lines)
        .map(crate::layout::line_text)
        .filter(|l| !l.is_empty())
        .collect()
}

fn image(bytes: Vec<u8>, media_type: &str) -> PageImage {
    PageImage {
        media_type: media_type.into(),
        bytes,
        width: 0,
        height: 0,
        dpi: None,
        pdf_points: None,
    }
}

fn render_with(doc: &OcrDocument, images: &[(u32, &PageImage)], options: RenderOptions) -> Vec<u8> {
    let mut inputs = RenderInputs {
        options,
        ..RenderInputs::default()
    };
    for (no, img) in images {
        inputs.page_images.insert(*no, img);
    }
    render(doc, &inputs).unwrap()
}

#[test]
fn round_trip_text_equals_canonical_text_in_every_script() {
    let doc = fixture::document();
    let (jpeg, png) = (
        image(JPEG.to_vec(), "image/jpeg"),
        image(png(8, 10, true), "image/png"),
    );
    let pdf = render_with(&doc, &[(1, &jpeg), (2, &png)], RenderOptions::default());
    // Read like a bidi-aware viewer: right-to-left words are drawn in visual
    // order by default, so each shown word is put back into reading order.
    let mut pages = extract(&pdf);
    for shown in pages.iter_mut().flatten() {
        shown.text = visual_order(&shown.text);
    }
    assert_eq!(pages.len(), 3);
    for (page, shown) in doc.pages.iter().zip(&pages) {
        assert_eq!(
            extracted_lines(shown),
            canonical_lines(page),
            "page {}",
            page.page_no
        );
    }
    let scripts = extracted_lines(&pages[1]);
    assert_eq!(
        scripts,
        ["Hello world", "नमस्ते दुनिया", "مرحبا بالعالم", "東京 都庁 𠀋"]
    );
    // Every word is followed by exactly one space, so copy and paste keeps the breaks.
    let texts: Vec<&str> = pages[1].iter().map(|s| s.text.as_str()).collect();
    assert_eq!(texts[..4], ["Hello", " ", "world", " "]);
    assert!(pages[2].is_empty(), "the blank page has no text layer");
}

#[test]
fn each_word_box_matches_its_canonical_box_within_one_point() {
    let doc = fixture::document();
    let pdf = render_with(&doc, &[], RenderOptions::default());
    let pages = extract(&pdf);
    let mut checked = 0;
    for (page, shown) in doc.pages.iter().zip(&pages) {
        let (w, h) = page_points(page, None, 72.0);
        let words: Vec<&Shown> = shown.iter().filter(|s| s.text != " ").collect();
        let canonical: Vec<BoxN> = page.words().map(|(_, w)| w.geometry.bbox).collect();
        assert_eq!(words.len(), canonical.len(), "page {}", page.page_no);
        for (s, b) in words.iter().zip(&canonical) {
            let expect = [
                f64::from(b.x0) * w,
                h - f64::from(b.y1) * h,
                f64::from(b.x1) * w,
                h - f64::from(b.y0) * h,
            ];
            let got = [s.x0, s.bottom, s.x1, s.top];
            for (e, g) in expect.iter().zip(got) {
                assert!(
                    (e - g).abs() <= 1.0,
                    "{:?}: expected {expect:?}, got {got:?}",
                    s.text
                );
            }
            checked += 1;
        }
        // Spaces sit in the gaps and never inside another word's box.
        for space in shown.iter().filter(|s| s.text == " ") {
            for word in &words {
                let overlap = space.x1.min(word.x1) - space.x0.max(word.x0);
                let same_line = (space.baseline - word.baseline).abs() < 0.5;
                assert!(
                    !same_line || overlap <= 0.01,
                    "space overlaps {:?}",
                    word.text
                );
            }
        }
    }
    assert!(checked > 30);
}

#[test]
fn rtl_words_are_visual_by_default_and_logical_on_request() {
    let doc = fixture::document();
    let logical = extract(&render_with(
        &doc,
        &[],
        RenderOptions {
            rtl_glyph_order: RtlGlyphOrder::Logical,
            ..RenderOptions::default()
        },
    ));
    let words: Vec<&str> = logical[1]
        .iter()
        .map(|s| s.text.as_str())
        .filter(|t| *t != " ")
        .collect();
    assert_eq!(words[4..6], ["مرحبا", "بالعالم"]);
    // The first logical word is the rightmost one.
    let arabic: Vec<&Shown> = logical[1]
        .iter()
        .filter(|s| s.text == "مرحبا" || s.text == "بالعالم")
        .collect();
    assert!(arabic[0].x0 > arabic[1].x1);
    // The default draws each right-to-left word's letters in visual order, as
    // Poppler, pypdf, browser viewers and the existing ocr-pdf text layer expect.
    let visual = extract(&render_with(&doc, &[], RenderOptions::default()));
    let words: Vec<String> = visual[1]
        .iter()
        .map(|s| s.text.clone())
        .filter(|t| t != " ")
        .collect();
    assert_eq!(words[4], "مرحبا".chars().rev().collect::<String>());
    assert_eq!(words[0], "Hello", "left-to-right words are unchanged");
    assert_eq!(
        visual_order(&words[4]),
        "مرحبا",
        "a bidi-aware viewer reads it back in logical order"
    );
}

#[test]
fn images_are_embedded_untouched_and_pages_sized_from_dpi_or_points() {
    let mut doc = fixture::document();
    let jpeg = image(JPEG.to_vec(), "image/jpeg");
    doc.pages[1].size.pdf_points = Some([300.0, 400.0]);
    doc.pages[2].size.dpi = None;
    let pdf = render_with(&doc, &[(1, &jpeg)], RenderOptions::default());
    assert!(
        pdf.windows(JPEG.len()).any(|w| w == JPEG),
        "the JPEG bytes are passed through"
    );
    let parsed = Document::load_mem(&pdf).unwrap();
    let boxes: Vec<Vec<f64>> = parsed
        .get_pages()
        .values()
        .map(|id| {
            parsed
                .get_dictionary(*id)
                .unwrap()
                .get(b"MediaBox")
                .unwrap()
                .as_array()
                .unwrap()
                .iter()
                .map(number)
                .collect()
        })
        .collect();
    assert_eq!(
        boxes[0],
        [0.0, 0.0, 500.0, 700.0],
        "1000 x 1400 px at 144 dpi"
    );
    assert_eq!(
        boxes[1],
        [0.0, 0.0, 300.0, 400.0],
        "the known PDF size wins"
    );
    assert_eq!(
        boxes[2],
        [0.0, 0.0, 800.0, 1000.0],
        "unknown DPI defaults to 72"
    );
}

#[test]
fn rotated_uploads_are_drawn_upright() {
    assert_eq!(
        image_matrix(0, 10.0, 20.0),
        [10.0, 0.0, 0.0, 20.0, 0.0, 0.0]
    );
    // Turned 90° clockwise: the upload's top-left corner lands top-right.
    let m = image_matrix(90, 10.0, 20.0);
    let at = |u: f64, v: f64| (m[0] * u + m[2] * v + m[4], m[1] * u + m[3] * v + m[5]);
    assert_eq!(at(0.0, 1.0), (10.0, 20.0));
    assert_eq!(at(1.0, 1.0), (10.0, 0.0));
    let m = image_matrix(270, 10.0, 20.0);
    let at = |u: f64, v: f64| (m[0] * u + m[2] * v + m[4], m[1] * u + m[3] * v + m[5]);
    assert_eq!(at(0.0, 1.0), (0.0, 0.0));
    assert_eq!(at(1.0, 0.0), (10.0, 20.0));
    let mut doc = fixture::document();
    doc.pages[0].size.rotation = 90;
    let jpeg = image(JPEG.to_vec(), "image/jpeg");
    let pdf =
        Document::load_mem(&render_with(&doc, &[(1, &jpeg)], RenderOptions::default())).unwrap();
    let first = *pdf.get_pages().values().next().unwrap();
    let content = String::from_utf8(pdf.get_page_content(first)).unwrap();
    assert!(
        content.starts_with("q\n0 -700 500 0 0 700 cm\n/Im0 Do\nQ\n"),
        "{content}"
    );
}

fn all_objects_text(pdf: &[u8]) -> String {
    let doc = Document::load_mem(pdf).unwrap();
    let mut text = String::new();
    for obj in doc.objects.values() {
        text.push_str(&format!("{obj:?}"));
        if let Object::Stream(s) = obj
            && let Ok(data) = s.decompressed_content()
        {
            text.push_str(&String::from_utf8_lossy(&data));
        }
    }
    text
}

#[test]
fn pdfa_has_metadata_output_intent_id_and_no_transparency() {
    let doc = fixture::document();
    let png_img = image(png(3, 2, false), "image/png");
    let pdf = render_with(
        &doc,
        &[(2, &png_img)],
        RenderOptions {
            pdfa: true,
            ..RenderOptions::default()
        },
    );
    assert!(pdf.starts_with(b"%PDF-1.7\n%"));
    let parsed = Document::load_mem(&pdf).unwrap();
    assert!(!parsed.is_encrypted());
    let id = parsed.trailer.get(b"ID").unwrap().as_array().unwrap();
    assert_eq!(id.len(), 2);
    assert_eq!(id[0].as_str().unwrap().len(), 16);
    assert_eq!(id[0], id[1]);
    let catalog = parsed.catalog().unwrap();
    let meta = parsed
        .get_object(catalog.get(b"Metadata").unwrap().as_reference().unwrap())
        .unwrap()
        .as_stream()
        .unwrap();
    assert_eq!(
        meta.dict.get(b"Subtype").unwrap().as_name().unwrap(),
        b"XML"
    );
    assert!(!meta.dict.has(b"Filter"), "metadata stays uncompressed");
    let xmp = String::from_utf8(meta.content.clone()).unwrap();
    let xml = roxmltree::Document::parse(&xmp).expect("well-formed XMP");
    let pdfaid = "http://www.aiim.org/pdfa/ns/id/";
    let value = |name: &str| {
        xml.descendants()
            .find(|n| n.tag_name().namespace() == Some(pdfaid) && n.tag_name().name() == name)
            .and_then(|n| n.text())
    };
    assert_eq!(
        (value("part"), value("conformance")),
        (Some("2"), Some("B"))
    );
    let intents = catalog.get(b"OutputIntents").unwrap().as_array().unwrap();
    let intent = intents[0].as_dict().unwrap();
    assert_eq!(intent.get(b"S").unwrap().as_name().unwrap(), b"GTS_PDFA1");
    let profile = parsed
        .get_object(
            intent
                .get(b"DestOutputProfile")
                .unwrap()
                .as_reference()
                .unwrap(),
        )
        .unwrap()
        .as_stream()
        .unwrap();
    assert_eq!(profile.dict.get(b"N").unwrap().as_i64().unwrap(), 3);
    assert_eq!(profile.decompressed_content().unwrap(), icc::srgb_profile());
    let everything = all_objects_text(&pdf);
    assert!(
        everything.contains("FontFile2"),
        "the glyph-less font is embedded"
    );
    for banned in ["\"Group\"", "\"SMask\"", "\"Encrypt\"", "\"Interpolate\""] {
        assert!(!everything.contains(banned), "{banned} present");
    }
    // The producer is the engine, in the Info dictionary and the XMP alike.
    let info = parsed
        .get_dictionary(parsed.trailer.get(b"Info").unwrap().as_reference().unwrap())
        .unwrap();
    assert_eq!(
        info.get(b"Producer").unwrap().as_str().unwrap(),
        b"extract-v1"
    );
    assert!(xmp.contains("<pdf:Producer>extract-v1</pdf:Producer>"));
}

#[test]
fn output_is_deterministic_and_names_no_vendor() {
    let doc = fixture::document();
    let jpeg = image(JPEG.to_vec(), "image/jpeg");
    let a = render_with(
        &doc,
        &[(1, &jpeg)],
        RenderOptions {
            pdfa: true,
            ..RenderOptions::default()
        },
    );
    let b = render_with(
        &doc,
        &[(1, &jpeg)],
        RenderOptions {
            pdfa: true,
            ..RenderOptions::default()
        },
    );
    assert_eq!(a, b);
    let plain = render_with(&doc, &[(1, &jpeg)], RenderOptions::default());
    assert_ne!(a, plain);
    let text = all_objects_text(&a).to_lowercase();
    for vendor in [
        "amazon",
        "textract",
        "google",
        "anthropic",
        "claude",
        "openai",
        "gemini",
    ] {
        assert!(!text.contains(vendor), "{vendor}");
    }
}

/// A two-page born-digital PDF; page 2 links to page 1 and inherits its
/// MediaBox from the page tree.
fn born_digital_pdf() -> Vec<u8> {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let font = doc.add_object(
        dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" },
    );
    let mut kids = Vec::new();
    let mut first = None;
    for (i, text) in ["First page", "Born digital"].iter().enumerate() {
        let content = format!("BT /F1 24 Tf 72 700 Td ({text}) Tj ET");
        let contents = doc.add_object(lopdf::Stream::new(dictionary! {}, content.into_bytes()));
        let mut page = dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => contents,
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
        };
        if let Some(first) = first {
            let link = dictionary! { "Type" => "Annot", "Subtype" => "Link", "Rect" => vec![0.into(), 0.into(), 10.into(), 10.into()], "Dest" => vec![Object::Reference(first), "Fit".into()] };
            page.set("Annots", vec![Object::Dictionary(link)]);
        }
        let id = doc.add_object(page);
        first.get_or_insert(id);
        kids.push(Object::Reference(id));
        let _ = i;
    }
    doc.objects.insert(pages_id, Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => 2, "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()] }));
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog);
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

#[test]
fn born_digital_pages_are_copied_as_they_are() {
    let source = born_digital_pdf();
    let mut doc = fixture::document();
    doc.pages.truncate(2);
    doc.pages[0].kind = PageKind::BornDigital;
    doc.pages[0].source.page_in_file = 2;
    let mut inputs = RenderInputs::default();
    inputs.source_pdfs.insert(0, &source);
    let pdf = render(&doc, &inputs).unwrap();
    let out = Document::load_mem(&pdf).unwrap();
    let ids: Vec<_> = out.get_pages().values().copied().collect();
    assert_eq!(ids.len(), 2);
    let copied = out.get_dictionary(ids[0]).unwrap();
    assert_eq!(
        String::from_utf8(out.get_page_content(ids[0]))
            .unwrap()
            .trim_end(),
        "BT /F1 24 Tf 72 700 Td (Born digital) Tj ET"
    );
    let media: Vec<f64> = copied
        .get(b"MediaBox")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(number)
        .collect();
    assert_eq!(
        media,
        [0.0, 0.0, 595.0, 842.0],
        "inherited attributes move onto the page"
    );
    let annots = copied.get(b"Annots").unwrap().as_array().unwrap();
    let dest = annots[0]
        .as_dict()
        .unwrap()
        .get(b"Dest")
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(
        dest[0],
        Object::Null,
        "links to pages not in the output are cut"
    );
    let text = all_objects_text(&pdf);
    assert!(
        !text.contains("First page"),
        "the other source page is not pulled in"
    );
    assert!(
        extract(&pdf)[0].is_empty(),
        "no extra text layer on a born-digital page"
    );
    assert_eq!(extracted_lines(&extract(&pdf)[1])[0], "Hello world");
    // Without the original bytes the page falls back to a drawn page with a layer.
    let fallback = extract(&render(&doc, &RenderInputs::default()).unwrap());
    assert!(!fallback[0].is_empty());
}

#[test]
fn a_bad_source_pdf_or_image_is_an_error() {
    let mut doc = fixture::document();
    doc.pages[0].kind = PageKind::BornDigital;
    let mut inputs = RenderInputs::default();
    let junk: &[u8] = b"%PDF-1.4 garbage";
    inputs.source_pdfs.insert(0, junk);
    assert_eq!(
        render(&doc, &inputs).unwrap_err().code,
        OcrErrorCode::FileCorrupt
    );
    let bad = image(b"nope".to_vec(), "image/png");
    let doc = fixture::document();
    let mut inputs = RenderInputs::default();
    inputs.page_images.insert(1, &bad);
    assert_eq!(
        render(&doc, &inputs).unwrap_err().code,
        OcrErrorCode::FileCorrupt
    );
}

#[test]
fn words_outside_their_line_use_their_own_box_and_empty_documents_still_render() {
    let mut doc = fixture::document();
    let word = &mut doc.pages[1].blocks[0].paragraphs[0].lines[0].words[1];
    word.geometry = Geometry::from_box(BoxN::new(0.33, 0.50, 0.55, 0.60));
    let shown = extract(&render_with(&doc, &[], RenderOptions::default()));
    let (w, h) = page_points(&doc.pages[1], None, 72.0);
    let world = shown[1].iter().find(|s| s.text == "world").unwrap();
    assert!(
        (world.top - (h - 0.50 * h)).abs() < 1.0 && (world.bottom - (h - 0.60 * h)).abs() < 1.0
    );
    assert!((world.x1 - 0.55 * w).abs() < 1.0);
    let empty = OcrDocument {
        pages: vec![],
        documents: vec![],
        ..fixture::document()
    };
    let pdf = render(&empty, &RenderInputs::default()).unwrap();
    assert_eq!(Document::load_mem(&pdf).unwrap().get_pages().len(), 1);
}

/// The text `pdftotext` (Poppler, an extractor independent of this crate)
/// reads from page `page` of `pdf`, without its bidi embedding marks, one
/// trimmed line per text line. `None` when Poppler is not installed.
fn poppler_lines(pdf: &[u8], page: u32) -> Option<Vec<String>> {
    let path = std::env::temp_dir().join(format!(
        "ocr-render-poppler-{}-{page}.pdf",
        std::process::id()
    ));
    std::fs::write(&path, pdf).unwrap();
    let output = std::process::Command::new("pdftotext")
        .args([
            "-enc",
            "UTF-8",
            "-f",
            &page.to_string(),
            "-l",
            &page.to_string(),
        ])
        .arg(&path)
        .arg("-")
        .output();
    let _ = std::fs::remove_file(&path);
    let output = output.ok().filter(|o| o.status.success())?;
    let text = String::from_utf8(output.stdout).unwrap();
    Some(
        text.lines()
            .map(|l| {
                l.chars()
                    .filter(|c| !('\u{202A}'..='\u{202E}').contains(c))
                    .collect::<String>()
                    .trim()
                    .to_owned()
            })
            .filter(|l| !l.is_empty() && l != "\u{c}")
            .collect(),
    )
}

#[test]
fn poppler_extracts_the_text_layer_exactly_and_in_reading_order() {
    use ocr_core::Direction;
    let mut doc = fixture::document();
    doc.pages.truncate(2);
    let page = &mut doc.pages[1];
    let line = |words: &[(&str, f32, f32)], y0: f32, dir| fixture::line(words, y0, y0 + 0.04, dir);
    page.blocks[0].paragraphs[0].lines = vec![
        line(
            &[("Hello", 0.10, 0.30), ("world.", 0.31, 0.55)],
            0.10,
            Direction::Ltr,
        ),
        line(
            &[("नमस्ते", 0.10, 0.35), ("दुनिया", 0.36, 0.60)],
            0.18,
            Direction::Ltr,
        ),
        // Right to left, each word tight to the next. (A number inside a
        // right-to-left line comes out first: Poppler orders a mixed line
        // on a left-to-right page by position, whatever the layer does.)
        line(
            &[("שלום", 0.70, 0.90), ("עולם", 0.45, 0.68)],
            0.26,
            Direction::Rtl,
        ),
        line(
            &[("مرحبا", 0.62, 0.90), ("بالعالم", 0.30, 0.60)],
            0.34,
            Direction::Rtl,
        ),
        // Combining marks stay as they were read; a word with no width is kept.
        line(
            &[
                ("e\u{301}te\u{301}", 0.10, 0.30),
                ("x", 0.31, 0.31),
                ("end", 0.33, 0.50),
            ],
            0.42,
            Direction::Ltr,
        ),
        line(
            &[
                ("東京", 0.10, 0.20),
                ("都庁", 0.21, 0.31),
                ("𠀋", 0.32, 0.37),
            ],
            0.50,
            Direction::Ltr,
        ),
    ];
    for block in page.blocks.iter_mut().skip(1) {
        block.paragraphs.clear();
    }
    let expected: Vec<String> = page
        .blocks
        .iter()
        .flat_map(|b| &b.paragraphs)
        .flat_map(|p| &p.lines)
        .map(crate::layout::line_text)
        .collect();
    let pdf = render_with(&doc, &[], RenderOptions::default());
    let Some(lines) = poppler_lines(&pdf, 2) else {
        eprintln!("skipping: pdftotext is not installed");
        return;
    };
    assert_eq!(lines, expected);
}

/// QF-4701 (security assessment 2026-11-10 WF-56): a born-digital page whose
/// dictionary starts a chain of 60,000 objects is copied on a 2 MiB stack
/// (the old recursive copy overflowed it and aborted the worker).
#[test]
fn a_long_reference_chain_is_copied_without_recursion() {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let mut next = doc.add_object(Object::Array(vec![]));
    for _ in 0..60_000 {
        next = doc.add_object(Object::Array(vec![Object::Reference(next)]));
    }
    let contents = doc.add_object(lopdf::Stream::new(dictionary! {}, b"BT ET".to_vec()));
    let page = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => contents,
        "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
        "X" => next,
    });
    doc.objects.insert(pages_id, Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(page)], "Count" => 1 }));
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog);
    let mut source = Vec::new();
    doc.save_to(&mut source).unwrap();

    let handle = std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || {
            let mut ocr = fixture::document();
            ocr.pages.truncate(1);
            ocr.pages[0].kind = PageKind::BornDigital;
            ocr.pages[0].source.page_in_file = 1;
            let mut inputs = RenderInputs::default();
            inputs.source_pdfs.insert(0, &source);
            render(&ocr, &inputs).map(|pdf| pdf.len())
        })
        .unwrap();
    let size = handle.join().expect("no stack overflow").expect("rendered");
    assert!(size > 0);
}

// -- QF-9600..9602: read pages of a source PDF keep their original page -------

/// A one-page PDF like the owner's exam papers: a full-page picture drawn by
/// the page's own content and a small live header, `rotate` and `media` as
/// given.
fn photo_pdf(rotate: Option<i64>, media: [i64; 4]) -> Vec<u8> {
    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();
    let font = doc.add_object(
        dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" },
    );
    let content =
        "q 446 0 0 794 74 24 cm /Photo Do Q BT /F1 9 Tf 20 828 Td (2024 | Electronics Major) Tj ET";
    let contents = doc.add_object(lopdf::Stream::new(
        dictionary! {},
        content.as_bytes().to_vec(),
    ));
    let resources = doc.add_object(dictionary! { "Font" => dictionary! { "F1" => font }, "XObject" => dictionary! { "OcrText" => Object::Null } });
    let mut page = dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => contents,
        "Resources" => resources,
        "MediaBox" => media.iter().map(|v| Object::Integer(*v)).collect::<Vec<_>>(),
    };
    if let Some(r) = rotate {
        page.set("Rotate", r);
    }
    let page = doc.add_object(page);
    doc.objects.insert(pages_id, Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => vec![Object::Reference(page)], "Count" => 1 }));
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog);
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

fn words_text(shown: &[Shown]) -> String {
    shown
        .iter()
        .map(|s| s.text.trim())
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn a_read_pdf_page_keeps_its_original_content_under_the_text_layer() {
    let source = photo_pdf(None, [0, 0, 595, 842]);
    let mut doc = fixture::document();
    doc.pages.truncate(1);
    assert_ne!(
        doc.pages[0].kind,
        PageKind::BornDigital,
        "a read (scanned) page"
    );
    doc.pages[0].source.page_in_file = 1;
    // A page image is supplied (the worker always has one); it is not drawn.
    let jpeg = image(JPEG.to_vec(), "image/jpeg");
    let mut inputs = RenderInputs::default();
    inputs.source_pdfs.insert(0, &source);
    inputs.page_images.insert(1, &jpeg);
    let pdf = render(&doc, &inputs).unwrap();
    let out = Document::load_mem(&pdf).unwrap();
    let id = *out.get_pages().values().next().unwrap();
    let content = String::from_utf8(out.get_page_content(id)).unwrap();
    assert!(content.contains("q 446 0 0 794 74 24 cm /Photo Do Q BT /F1 9 Tf 20 828 Td (2024 | Electronics Major) Tj ET"), "the original content is kept: {content}");
    assert!(
        content.starts_with("q\n"),
        "the original content is wrapped: {content}"
    );
    assert!(
        !content.contains("/Im0"),
        "the page is not redrawn from its raster"
    );
    // The page already had an `OcrText` resource: the layer takes another name.
    assert!(
        content
            .trim_end()
            .ends_with("Q\nq\n1 0 0 1 0 0 cm\n/OcrText1 Do\nQ"),
        "{content}"
    );
    let page = out.get_dictionary(id).unwrap();
    let resources = page
        .get(b"Resources")
        .unwrap()
        .as_dict()
        .expect("a page-local copy of the resources");
    let xobjects = resources.get(b"XObject").unwrap().as_dict().unwrap();
    assert!(xobjects.has(b"OcrText") && xobjects.has(b"OcrText1"));
    assert!(
        resources
            .get(b"Font")
            .unwrap()
            .as_dict()
            .unwrap()
            .has(b"F1"),
        "the page's own font stays"
    );
    let form = out
        .get_object(xobjects.get(b"OcrText1").unwrap().as_reference().unwrap())
        .unwrap()
        .as_stream()
        .unwrap();
    let layer = String::from_utf8(form.decompressed_content().unwrap()).unwrap();
    assert!(layer.starts_with("BT\n3 Tr\n"), "the layer is invisible");
    let expected: Vec<String> = doc.pages[0].words().map(|(_, w)| w.text.clone()).collect();
    assert_eq!(
        layer.matches("Tj").count(),
        expected.len() * 2,
        "every word and its space"
    );
}

#[test]
fn the_overlay_frame_follows_the_crop_box_and_rotate() {
    let at = |m: [f64; 6], x: f64, y: f64| (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]);
    for (rotate, frame, top_left) in [
        (None, (600.0, 800.0), (10.0, 820.0)),
        // Rotate 90: what is shown top-left is the page's bottom-left.
        (Some(90), (800.0, 600.0), (10.0, 20.0)),
        (Some(180), (600.0, 800.0), (610.0, 20.0)),
        (Some(270), (800.0, 600.0), (610.0, 820.0)),
    ] {
        let source = photo_pdf(rotate, [10, 20, 610, 820]);
        let doc = Document::load_mem(&source).unwrap();
        let id = *doc.get_pages().values().next().unwrap();
        let (f, m) = page_frame(&doc, id);
        assert_eq!(f, frame, "rotate {rotate:?}");
        assert_eq!(
            at(m, 0.0, f.1),
            top_left,
            "rotate {rotate:?}: the shown top-left"
        );
    }
}

#[test]
fn words_already_live_on_the_page_are_not_written_twice() {
    let source = photo_pdf(None, [0, 0, 595, 842]);
    let mut doc = fixture::document();
    doc.pages.truncate(1);
    doc.pages[0].source.page_in_file = 1;
    let first = doc.pages[0]
        .blocks
        .iter_mut()
        .flat_map(|b| b.paragraphs.iter_mut())
        .flat_map(|p| p.lines.iter_mut())
        .flat_map(|l| l.words.iter_mut())
        .next()
        .expect("a word");
    first.provenance.source = TextSource::TextLayer;
    let live = first.text.clone();
    let mut inputs = RenderInputs::default();
    inputs.source_pdfs.insert(0, &source);
    let pdf = render(&doc, &inputs).unwrap();
    let out = Document::load_mem(&pdf).unwrap();
    let id = *out.get_pages().values().next().unwrap();
    let resources = out
        .get_dictionary(id)
        .unwrap()
        .get(b"Resources")
        .unwrap()
        .as_dict()
        .unwrap();
    let form = resources
        .get(b"XObject")
        .unwrap()
        .as_dict()
        .unwrap()
        .get(b"OcrText1")
        .unwrap()
        .as_reference()
        .unwrap();
    let layer = out
        .get_object(form)
        .unwrap()
        .as_stream()
        .unwrap()
        .decompressed_content()
        .unwrap();
    let total = doc.pages[0].words().count();
    assert_eq!(
        String::from_utf8(layer).unwrap().matches("Tj").count(),
        (total - 1) * 2,
        "{live:?} is live already"
    );
    // A drawn page (no source PDF) keeps every word: the raster has no live text.
    let drawn = extract(&render(&doc, &RenderInputs::default()).unwrap());
    assert!(words_text(&drawn[0]).contains(live.trim()));
}

#[test]
fn turned_and_skewed_words_are_drawn_along_their_baseline() {
    let mut doc = fixture::document();
    doc.pages.truncate(1);
    // The first word turned 10° counter-clockwise on the page (y down: up the page is -y).
    let word = doc.pages[0]
        .blocks
        .iter_mut()
        .flat_map(|b| b.paragraphs.iter_mut())
        .flat_map(|p| p.lines.iter_mut())
        .flat_map(|l| l.words.iter_mut())
        .next()
        .expect("a word");
    let (angle, len, height) = (10f32.to_radians(), 0.2f32, 0.02f32);
    let (bx, by) = (0.1f32, 0.3f32);
    let (dx, dy) = (angle.cos(), -angle.sin());
    let (nx, ny) = (-angle.sin(), -angle.cos());
    let bl = PointN { x: bx, y: by };
    let br = PointN {
        x: bx + dx * len,
        y: by + dy * len,
    };
    let tr = PointN {
        x: br.x + nx * height,
        y: br.y + ny * height,
    };
    let tl = PointN {
        x: bx + nx * height,
        y: by + ny * height,
    };
    word.geometry.polygon = vec![tl, tr, br, bl].into();
    let mut cids = CidMap::default();
    let placed = place_words_oriented(
        &doc.pages[0],
        1000.0,
        1000.0,
        &mut cids,
        RtlGlyphOrder::Visual,
        false,
    );
    let first = &placed[0];
    assert!(
        (first.dir.1.atan2(first.dir.0).to_degrees() - 10.0).abs() < 0.01,
        "{:?}",
        first.dir
    );
    assert!(
        (first.origin.0 - 100.0).abs() < 3.0 && (first.origin.1 - 700.0).abs() < 4.0,
        "{:?}",
        first.origin
    );
    let content = String::from_utf8(layer_content_oriented(&placed)).unwrap();
    assert!(
        content.contains(&format!("{} {} ", num(first.dir.0, 5), num(first.dir.1, 5))),
        "a turned text matrix"
    );
    // An image drawn turned for reading carries its words: the upload's top-left is where the image's is.
    for rotation in [90u16, 180, 270] {
        let (frame, m) = image_frame(rotation, 500.0, 700.0);
        let i = image_matrix(rotation, 500.0, 700.0);
        let via_frame = (
            m[0] * 0.0 + m[2] * frame.1 + m[4],
            m[1] * 0.0 + m[3] * frame.1 + m[5],
        );
        let via_image = (
            i[0] * 0.0 + i[2] * 1.0 + i[4],
            i[1] * 0.0 + i[3] * 1.0 + i[5],
        );
        assert!(
            (via_frame.0 - via_image.0).abs() < 1e-9 && (via_frame.1 - via_image.1).abs() < 1e-9,
            "rotation {rotation}"
        );
    }
}
