//! Born-digital triage (architecture §6.1, §19.2) on PDFs built in memory:
//! the full render is compared with a text-only render of the same page.

use ocr_raster::fixtures::{FixturePage, pdf};
use ocr_raster::{PdfDocument, to_gray};
use ocr_vision::Gray;
use ocr_vision::triage::{TriageCheck, coverage_from_renders, coverage_from_word_boxes, decide};

const BODY: &[&str] = &[
    "This agreement is made between the supplier and the customer named below.",
    "Payment is due within thirty days of the invoice date shown above.",
    "Late payments carry interest at the rate stated in section four.",
];

fn triage(page: FixturePage) -> (ocr_vision::TriageDecision, f64) {
    let doc = PdfDocument::open(&pdf(&[page]), None).expect("fixture opens");
    let full = to_gray(&doc.render(0, 100.0).expect("renders"));
    let text_only = doc
        .render_text_only(0, full.width(), full.height())
        .expect("renders text");
    let g = |i: ocr_raster::GrayImage| {
        Gray::from_raw(i.width(), i.height(), i.into_raw()).expect("size")
    };
    let (full, text_only) = (g(full), g(text_only));
    let layer = doc.page_text(0).expect("text");
    let coverage = coverage_from_renders(&full, &text_only);
    let approx = coverage_from_word_boxes(
        &full,
        &layer.words.iter().map(|w| w.bbox).collect::<Vec<_>>(),
    );
    (decide(&layer.text, layer.unmapped_glyphs, coverage), approx)
}

#[test]
fn a_text_page_is_born_digital() {
    let (d, approx) = triage(FixturePage {
        lines: BODY.iter().map(|s| s.to_string()).collect(),
        ..FixturePage::default()
    });
    println!("text page: {d:?}, word-box approximation {approx:.3}");
    assert!(d.born_digital, "{d:?}");
    assert!(d.ink_coverage > 0.95 && approx > 0.95);
}

#[test]
fn a_scan_under_an_invisible_text_layer_goes_to_the_model() {
    let scan: Vec<u8> = (0..300 * 300)
        .map(|i| {
            if (i / 300) % 12 < 3 && i % 300 > 20 {
                0
            } else {
                255
            }
        })
        .collect();
    let (d, approx) = triage(FixturePage {
        lines: BODY.iter().map(|s| s.to_string()).collect(),
        invisible_text: true,
        image: Some((300, 300, scan)),
        rotate: 0,
    });
    println!("scan with OCR layer: {d:?}, word-box approximation {approx:.3}");
    assert!(!d.born_digital);
    assert_eq!(d.failed, Some(TriageCheck::InkCoverage));
}

#[test]
fn a_page_with_little_text_is_not_born_digital() {
    let (d, _) = triage(FixturePage {
        lines: vec!["Page 3".into()],
        ..FixturePage::default()
    });
    assert_eq!(d.failed, Some(TriageCheck::TooFewChars));
}
