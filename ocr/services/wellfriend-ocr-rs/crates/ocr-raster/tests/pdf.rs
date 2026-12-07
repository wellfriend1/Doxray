//! PDF rendering, text-layer words, text-only renders and passwords, on
//! PDFs generated in memory.

use ocr_core::OcrErrorCode;
use ocr_raster::fixtures::{FixturePage, encrypt, pdf, text_page};
use ocr_raster::{PdfDocument, to_gray};

const LINES: &[&str] = &[
    "Invoice number 12345 dated 2026-10-30",
    "Total due: 1,234.56 EUR",
    "Thank you for your business.",
];

fn dark_rows(gray: &image::GrayImage) -> Vec<u32> {
    (0..gray.height())
        .filter(|&y| (0..gray.width()).any(|x| gray.get_pixel(x, y).0[0] < 128))
        .collect()
}

#[test]
fn renders_text_with_substituted_standard_fonts() {
    let doc = PdfDocument::open(&pdf(&[text_page(LINES)]), None).unwrap();
    assert_eq!(doc.page_count(), 1);
    assert_eq!(doc.page_size_points(0).unwrap(), (612.0, 792.0));
    let img = doc.render(0, 72.0).unwrap();
    assert_eq!(img.dimensions(), (612, 792));
    let rows = dark_rows(&to_gray(&img));
    // Three lines starting 72 pt from the top (baseline at 72 pt).
    assert!(
        !rows.is_empty() && rows[0] > 55 && rows[0] < 75,
        "{:?}",
        rows.first()
    );
    assert!(*rows.last().unwrap() < 120);
}

#[test]
fn text_layer_words_have_page_relative_boxes() {
    let doc = PdfDocument::open(&pdf(&[text_page(LINES)]), None).unwrap();
    let t = doc.page_text(0).unwrap();
    let words: Vec<&str> = t.words.iter().map(|w| w.text.as_str()).collect();
    assert_eq!(words[..4], ["Invoice", "number", "12345", "dated"]);
    assert_eq!(t.text.lines().count(), 3, "{}", t.text);
    assert!(
        t.text
            .starts_with("Invoice number 12345 dated 2026-10-30\nTotal due: 1,234.56 EUR")
    );
    let first = t.words[0].bbox;
    // 72 pt from the left of a 612-pt page, baseline 72 pt from the top.
    assert!((first.x0 - 72.0 / 612.0).abs() < 0.005, "{first:?}");
    assert!(
        first.y1 > 66.0 / 792.0 && first.y1 < 76.0 / 792.0,
        "{first:?}"
    );
    assert!(first.y0 > 55.0 / 792.0, "{first:?}");
    assert_eq!(t.unmapped_glyphs, 0);
    // The rendered ink of the first word lies inside its box.
    let img = to_gray(&doc.render(0, 144.0).unwrap());
    let px = first.to_pixels(img.width(), img.height());
    let inside = (px.y0..px.y1)
        .flat_map(|y| (px.x0..px.x1).map(move |x| (x, y)))
        .filter(|&(x, y)| img.get_pixel(x, y).0[0] < 128)
        .count();
    assert!(inside > 50, "{inside}");
}

#[test]
fn text_only_render_skips_images_and_invisible_text() {
    let scan: Vec<u8> = (0..200 * 200)
        .map(|i| if (i / 200) % 20 < 3 { 0 } else { 255 })
        .collect();
    let pages = [
        text_page(LINES),
        FixturePage {
            lines: LINES.iter().map(|s| s.to_string()).collect(),
            invisible_text: true,
            image: Some((200, 200, scan)),
            rotate: 0,
        },
    ];
    let doc = PdfDocument::open(&pdf(&pages), None).unwrap();
    for (page, expect_text_ink) in [(0usize, true), (1, false)] {
        let full = to_gray(&doc.render(page, 72.0).unwrap());
        let text = doc
            .render_text_only(page, full.width(), full.height())
            .unwrap();
        let ink = text.pixels().filter(|p| p.0[0] < 128).count();
        assert_eq!(ink > 100, expect_text_ink, "page {page}: {ink}");
        let full_ink = full.pixels().filter(|p| p.0[0] < 128).count();
        assert!(full_ink > 100);
    }
    let t = doc.page_text(1).unwrap();
    assert_eq!(t.invisible_glyphs, t.glyphs);
}

#[test]
fn rotated_pages_report_displayed_size() {
    let page = FixturePage {
        rotate: 90,
        ..text_page(LINES)
    };
    let doc = PdfDocument::open(&pdf(&[page]), None).unwrap();
    assert_eq!(doc.page_size_points(0).unwrap(), (792.0, 612.0));
    let t = doc.page_text(0).unwrap();
    // Turned clockwise: the text now runs top to bottom near the right edge.
    let b = t.words[0].bbox;
    assert!(b.height() > b.width(), "{b:?}");
    assert!(b.x0 > 0.85, "{b:?}");
}

#[test]
fn passwords_open_encrypted_files_and_refuse_wrong_ones() {
    let plain = pdf(&[text_page(LINES)]);
    let locked = encrypt(&plain, "user-secret", "owner-secret");
    assert_eq!(
        PdfDocument::open(&locked, None).err().map(|e| e.code),
        Some(OcrErrorCode::FileEncrypted)
    );
    assert_eq!(
        PdfDocument::open(&locked, Some("wrong"))
            .err()
            .map(|e| e.code),
        Some(OcrErrorCode::FileEncrypted)
    );
    let doc = PdfDocument::open(&locked, Some("user-secret")).unwrap();
    assert!(doc.was_encrypted);
    assert!(doc.page_text(0).unwrap().text.starts_with("Invoice number"));
    // Owner-password-only (empty user password) opens without a password.
    let restricted = encrypt(&plain, "", "owner-secret");
    let doc = PdfDocument::open(&restricted, None).unwrap();
    assert!(doc.page_text(0).unwrap().text.contains("Total due"));
}

#[test]
fn render_dpi_respects_the_pixel_cap() {
    let doc = PdfDocument::open(&pdf(&[text_page(LINES)]), None).unwrap();
    assert_eq!(doc.render_dpi(0, 300.0, 60_000_000).unwrap(), 300.0);
    let capped = doc.render_dpi(0, 300.0, 1_000_000).unwrap();
    let (w, h) = (612.0 * capped / 72.0, 792.0 * capped / 72.0);
    assert!(w * h <= 1_000_001.0 && w * h > 990_000.0, "{capped}");
}

#[test]
fn garbage_is_corrupt() {
    assert_eq!(
        PdfDocument::open(b"%PDF-1.7\nnot really", None)
            .err()
            .map(|e| e.code),
        Some(OcrErrorCode::FileCorrupt)
    );
}
