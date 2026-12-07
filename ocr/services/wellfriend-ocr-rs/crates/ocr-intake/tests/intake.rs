//! Intake behaviour on files generated in memory (architecture §5 and the
//! §19.1 edge cases): type sniffing, every supported format, and the limits.

use std::io::{Cursor, Write};

use image::{ImageEncoder, RgbImage};
use ocr_core::{OcrErrorCode, PageUnit};
use ocr_intake::{
    FileKind, InputFile, IntakeOptions, IntakeResult, Limits, intake, intake_file, sniff,
};
use ocr_raster::fixtures::{FixturePage, encrypt, pdf, text_page};

fn opts() -> IntakeOptions {
    IntakeOptions::default()
}

fn png(w: u32, h: u32, noisy: bool) -> Vec<u8> {
    let mut s = 12345u32;
    let img = RgbImage::from_fn(w, h, |x, y| {
        s = s.wrapping_mul(1_103_515_245).wrapping_add(12345);
        let v = if noisy {
            (s >> 16) as u8
        } else if (x / 8 + y / 8) % 2 == 0 {
            20
        } else {
            235
        };
        image::Rgb([v, v, v])
    });
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new(&mut out)
        .write_image(img.as_raw(), w, h, image::ExtendedColorType::Rgb8)
        .unwrap();
    out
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

fn codes(r: &IntakeResult) -> Vec<String> {
    r.rejected.iter().map(|x| x.code.clone()).collect()
}

fn words(u: &PageUnit) -> Vec<&str> {
    u.native_words
        .as_ref()
        .map(|w| w.iter().map(|w| w.text.as_str()).collect())
        .unwrap_or_default()
}

#[test]
fn pdf_pages_become_units_with_images_and_text_layer_words() {
    let scan: Vec<u8> = (0..100 * 100)
        .map(|i| if i % 7 == 0 { 0 } else { 255 })
        .collect();
    let bytes = pdf(&[
        text_page(&["Hello world from page one"]),
        FixturePage {
            image: Some((100, 100, scan)),
            ..FixturePage::default()
        },
    ]);
    let r = intake_file("scan.png", &bytes, &opts()).unwrap();
    assert_eq!(r.units.len(), 2);
    let u = &r.units[0];
    assert_eq!(
        (
            u.page_no,
            u.source.page_in_file,
            u.source.file_name.as_str()
        ),
        (1, 1, "scan.png")
    );
    assert_eq!(words(u), ["Hello", "world", "from", "page", "one"]);
    let img = u.image.as_ref().unwrap();
    assert_eq!(
        (img.width, img.height, img.dpi, img.pdf_points),
        (2550, 3300, Some(300.0), Some([612.0, 792.0]))
    );
    assert!(img.bytes.starts_with(b"\x89PNG"));
    assert_eq!(
        u.image_sha256.as_deref(),
        Some(ocr_core::sha256_hex(&img.bytes).as_str())
    );
    assert_eq!(
        u.text_sha256.as_deref(),
        Some(ocr_core::sha256_hex(b"Hello world from page one").as_str())
    );
    assert!(r.units[1].native_words.is_none() && r.units[1].text_sha256.is_none());
    // Without rendering, only the text layer.
    let lazy = intake_file(
        "a.pdf",
        &bytes,
        &IntakeOptions {
            render_pdf_pages: false,
            ..opts()
        },
    )
    .unwrap();
    assert!(lazy.units.iter().all(|u| u.image.is_none()));
}

#[test]
fn encrypted_pdf_needs_its_password() {
    let locked = encrypt(&pdf(&[text_page(&["secret text"])]), "pw", "owner");
    assert_eq!(
        intake_file("x.pdf", &locked, &opts()).unwrap_err().code,
        OcrErrorCode::FileEncrypted
    );
    let wrong = IntakeOptions {
        password: Some("nope".into()),
        ..opts()
    };
    assert_eq!(
        intake_file("x.pdf", &locked, &wrong).unwrap_err().code,
        OcrErrorCode::FileEncrypted
    );
    let right = IntakeOptions {
        password: Some("pw".into()),
        render_pdf_pages: false,
        ..opts()
    };
    assert_eq!(
        words(&intake_file("x.pdf", &locked, &right).unwrap().units[0]),
        ["secret", "text"]
    );
}

#[test]
fn page_limits_apply_per_file_and_per_job() {
    let four = pdf(&vec![text_page(&["p"]); 4]);
    let small = IntakeOptions {
        limits: Limits {
            max_pages: 3,
            ..Limits::default()
        },
        render_pdf_pages: false,
        ..opts()
    };
    assert_eq!(
        intake_file("big.pdf", &four, &small).unwrap_err().code,
        OcrErrorCode::FileTooLarge
    );
    let two = pdf(&vec![text_page(&["p"]); 2]);
    let files = [
        InputFile {
            name: "a.pdf".into(),
            bytes: two.clone(),
        },
        InputFile {
            name: "b.pdf".into(),
            bytes: two,
        },
    ];
    assert_eq!(
        intake(&files, &small).unwrap_err().code,
        OcrErrorCode::TooManyPages
    );
    let big = IntakeOptions {
        limits: Limits {
            max_file_bytes: 100,
            ..Limits::default()
        },
        ..opts()
    };
    assert_eq!(
        intake_file("a.pdf", &four, &big).unwrap_err().code,
        OcrErrorCode::FileTooLarge
    );
}

#[test]
fn images_are_sniffed_from_bytes_and_capped_from_headers() {
    // A PNG named .pdf is read as a PNG.
    let r = intake_file("photo.pdf", &png(40, 30, false), &opts()).unwrap();
    assert_eq!(r.units.len(), 1);
    assert_eq!(
        (
            r.units[0].image.as_ref().unwrap().width,
            r.units[0].image.as_ref().unwrap().height
        ),
        (40, 30)
    );
    // GIF and BMP.
    let img = RgbImage::from_pixel(10, 10, image::Rgb([200, 10, 10]));
    for fmt in [image::ImageFormat::Gif, image::ImageFormat::Bmp] {
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, fmt).unwrap();
        assert_eq!(
            intake_file("x", out.get_ref(), &opts())
                .unwrap()
                .units
                .len(),
            1,
            "{fmt:?}"
        );
    }
    // A 10,000 x 10,000 header with no pixel data: refused before decoding.
    let mut bomb = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    bomb.extend(10_000u32.to_be_bytes());
    bomb.extend(10_000u32.to_be_bytes());
    bomb.extend([8, 2, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(
        intake_file("bomb.png", &bomb, &opts()).unwrap_err().code,
        OcrErrorCode::ImageTooLarge
    );
}

#[test]
fn multi_page_tiff_gives_one_unit_per_frame() {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut enc = tiff::encoder::TiffEncoder::new(&mut buf).unwrap();
        for _ in 0..3 {
            enc.write_image::<tiff::encoder::colortype::Gray8>(16, 8, &[128u8; 128])
                .unwrap();
        }
    }
    let r = intake_file("fax.tif", buf.get_ref(), &opts()).unwrap();
    assert_eq!(
        r.units
            .iter()
            .map(|u| u.source.page_in_file)
            .collect::<Vec<_>>(),
        [1, 2, 3]
    );
}

#[test]
fn tiff_frames_are_read_one_at_a_time_so_a_bad_frame_loses_only_its_page() {
    // Frame 3 has a sample format intake does not read: frames are decoded
    // and encoded one at a time, so only page 3 is listed (all frames used
    // to be decoded first, and one bad frame lost the whole file).
    let mut buf = Cursor::new(Vec::new());
    {
        let mut enc = tiff::encoder::TiffEncoder::new(&mut buf).unwrap();
        for _ in 0..2 {
            enc.write_image::<tiff::encoder::colortype::Gray8>(16, 8, &[128u8; 128])
                .unwrap();
        }
        enc.write_image::<tiff::encoder::colortype::Gray32Float>(16, 8, &[0.5f32; 128])
            .unwrap();
        enc.write_image::<tiff::encoder::colortype::Gray8>(16, 8, &[128u8; 128])
            .unwrap();
    }
    let r = intake_file("fax.tif", buf.get_ref(), &opts()).unwrap();
    assert_eq!(
        r.units
            .iter()
            .map(|u| u.source.page_in_file)
            .collect::<Vec<_>>(),
        [1, 2, 4]
    );
    assert_eq!(codes(&r), vec!["unsupported_file_type"]);
    assert_eq!(r.rejected[0].page_in_file, Some(3));
}

#[test]
fn a_tiff_with_more_frames_than_the_cap_is_too_large_not_cut_short() {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut enc = tiff::encoder::TiffEncoder::new(&mut buf).unwrap();
        for _ in 0..2_001 {
            enc.write_image::<tiff::encoder::colortype::Gray8>(1, 1, &[0u8])
                .unwrap();
        }
    }
    let err = intake_file("fax.tif", buf.get_ref(), &opts()).unwrap_err();
    assert_eq!(err.code, OcrErrorCode::FileTooLarge, "{}", err.detail);
}

#[test]
fn an_image_or_archive_mentioning_pdf_in_its_first_kilobyte_keeps_its_own_type() {
    // A PNG with a text chunk holding `%PDF-` and a ZIP whose first entry is
    // named `%PDF-1.7.txt`: the leading magic decides, not the substring.
    let mut png_bytes = png(40, 20, false);
    let text = b"tEXtComment\0%PDF-1.7 export";
    let mut chunk = (text.len() as u32 - 4).to_be_bytes().to_vec();
    chunk.extend(text);
    chunk.extend([0, 0, 0, 0]); // CRC (not checked by the sniffer)
    png_bytes.splice(33..33, chunk);
    assert!(matches!(sniff(&png_bytes), Some(FileKind::Image(_))));
    let zip = zip_of(&[("%PDF-1.7.txt", b"not a pdf".to_vec())]);
    assert_eq!(sniff(&zip), Some(FileKind::Zip));
    // A PDF after some junk is still a PDF.
    let mut late = b"junk before the header\n".to_vec();
    late.extend(pdf(&[text_page(&["late header"])]));
    assert_eq!(sniff(&late), Some(FileKind::Pdf));
}

#[test]
fn unsupported_empty_and_legacy_files_are_rejected_with_reasons() {
    assert_eq!(
        intake_file("a.exe", b"MZ\x90\0\x03\0\0\0\x04\0\0\0", &opts())
            .unwrap_err()
            .code,
        OcrErrorCode::UnsupportedFileType
    );
    assert_eq!(
        intake_file("empty.pdf", b"", &opts()).unwrap_err().code,
        OcrErrorCode::FileCorrupt
    );
    let mut ole = vec![0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
    ole.extend([0u8; 600]);
    assert_eq!(
        intake_file("old.doc", &ole, &opts()).unwrap_err().code,
        OcrErrorCode::UnsupportedFileType
    );
    ole.extend(
        "EncryptedPackage"
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes()),
    );
    assert_eq!(
        intake_file("locked.docx", &ole, &opts()).unwrap_err().code,
        OcrErrorCode::FileEncrypted
    );
    assert_eq!(
        intake_file("x.pdf", b"%PDF-1.7 garbage", &opts())
            .unwrap_err()
            .code,
        OcrErrorCode::FileCorrupt
    );
}

const CT_DOCX: &str = r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;

#[test]
fn docx_text_follows_tracked_changes_and_page_breaks_and_images_become_units() {
    let doc = r#"<?xml version="1.0"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
      <w:p><w:r><w:t>Invoice</w:t></w:r><w:r><w:t xml:space="preserve"> 42</w:t></w:r></w:p>
      <w:p><w:r><w:t>Total</w:t></w:r><w:ins><w:r><w:t xml:space="preserve"> due</w:t></w:r></w:ins><w:del><w:r><w:delText> paid</w:delText></w:r></w:del></w:p>
      <w:tbl><w:tr><w:tc><w:p><w:r><w:t>Cell A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Cell B</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
      <w:p><w:r><w:br w:type="page"/></w:r></w:p>
      <w:p><w:r><w:t>Second page</w:t></w:r></w:p></w:body></w:document>"#;
    let bytes = zip_of(&[
        ("[Content_Types].xml", CT_DOCX.into()),
        ("word/document.xml", doc.into()),
        ("word/media/image1.png", png(80, 80, true)),
        ("word/media/tiny.png", png(4, 4, false)),
    ]);
    assert_eq!(sniff(&bytes), Some(FileKind::Docx));
    let r = intake_file("report.docx", &bytes, &opts()).unwrap();
    assert_eq!(r.units.len(), 3, "{:?}", r.rejected);
    assert_eq!(
        words(&r.units[0]),
        ["Invoice", "42", "Total", "due", "Cell", "A", "Cell", "B"]
    );
    assert_eq!(words(&r.units[1]), ["Second", "page"]);
    assert_eq!(
        r.units[2].source.path_in_archive.as_deref(),
        Some("word/media/image1.png")
    );
    assert!(r.units[2].image.is_some());
    // Estimated boxes keep reading order.
    let w = r.units[0].native_words.as_ref().unwrap();
    assert!(w[2].bbox.y0 > w[0].bbox.y1);
}

#[test]
fn pptx_places_shape_text_inside_its_box() {
    let ct = r#"<Types><Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/></Types>"#;
    let pres = r#"<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldIdLst><p:sldId id="257" r:id="rId3"/><p:sldId id="256" r:id="rId2"/></p:sldIdLst><p:sldSz cx="12192000" cy="6858000"/></p:presentation>"#;
    let rels = r#"<Relationships><Relationship Id="rId2" Target="slides/slide1.xml"/><Relationship Id="rId3" Target="slides/slide2.xml"/></Relationships>"#;
    let slide = |text: &str, x: u64| {
        format!(
            r#"<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:spPr><a:xfrm><a:off x="{x}" y="3429000"/><a:ext cx="3048000" cy="1714500"/></a:xfrm></p:spPr><p:txBody><a:p><a:r><a:t>{text}</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#
        )
    };
    let bytes = zip_of(&[
        ("[Content_Types].xml", ct.into()),
        ("ppt/presentation.xml", pres.into()),
        ("ppt/_rels/presentation.xml.rels", rels.into()),
        ("ppt/slides/slide1.xml", slide("First slide", 0).into()),
        (
            "ppt/slides/slide2.xml",
            slide("Opening slide", 6096000).into(),
        ),
    ]);
    let r = intake_file("deck.pptx", &bytes, &opts()).unwrap();
    // Presentation order puts slide2.xml first.
    assert_eq!(words(&r.units[0]), ["Opening", "slide"]);
    assert_eq!(words(&r.units[1]), ["First", "slide"]);
    let b = r.units[0].native_words.as_ref().unwrap()[0].bbox;
    assert!(
        b.x0 >= 0.5 && b.x1 <= 0.75 && b.y0 >= 0.5 && b.y1 <= 0.75,
        "{b:?}"
    );
}

#[test]
fn xlsx_sheets_give_cached_cells() {
    let ct = r#"<Types><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/></Types>"#;
    let wb = r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Totals" sheetId="1" r:id="rId1"/><sheet name="Notes" sheetId="2" r:id="rId2"/></sheets></workbook>"#;
    let rels = r#"<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Target="/xl/worksheets/sheet2.xml"/></Relationships>"#;
    let ss = r#"<sst><si><t>Item</t></si><si><r><t>Am</t></r><r><t>ount</t></r></si></sst>"#;
    let s1 = r#"<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c></row><row r="3"><c r="A3" t="inlineStr"><is><t>Pen</t></is></c><c r="B3"><f>1+1</f><v>2</v></c><c r="D3" t="b"><v>1</v></c></row></sheetData></worksheet>"#;
    let s2 = r#"<worksheet><sheetData><row r="1"><c r="A1" t="str"><v>hello</v></c></row></sheetData></worksheet>"#;
    let bytes = zip_of(&[
        ("[Content_Types].xml", ct.into()),
        ("xl/workbook.xml", wb.into()),
        ("xl/_rels/workbook.xml.rels", rels.into()),
        ("xl/sharedStrings.xml", ss.into()),
        ("xl/worksheets/sheet1.xml", s1.into()),
        ("xl/worksheets/sheet2.xml", s2.into()),
    ]);
    let r = intake_file("book.xlsx", &bytes, &opts()).unwrap();
    assert_eq!(r.units.len(), 2);
    assert_eq!(
        r.units[0].cells.as_ref().unwrap(),
        &vec![
            vec!["Item".to_string(), "Amount".into()],
            vec![],
            vec!["Pen".into(), "2".into(), "".into(), "TRUE".into()]
        ]
    );
    assert_eq!(r.units[1].cells.as_ref().unwrap()[0][0], "hello");
}

#[test]
fn xlsx_cells_far_apart_are_bounded_not_expanded_into_a_huge_grid() {
    let ct = r#"<Types><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/></Types>"#;
    let wb = r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Odd" sheetId="1" r:id="rId1"/><sheet name="Wide" sheetId="2" r:id="rId2"/><sheet name="Fine" sheetId="3" r:id="rId3"/></sheets></workbook>"#;
    let rels = r#"<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Target="worksheets/sheet2.xml"/><Relationship Id="rId3" Target="worksheets/sheet3.xml"/></Relationships>"#;
    // A row number past Excel's last row (4 billion empty rows if trusted),
    // a column reference past XFD and one long enough to overflow.
    let odd = r#"<worksheet><sheetData><row r="1"><c r="A1"><v>ok</v></c></row><row r="4000000000"><c><v>1</v></c></row><row r="2"><c r="XFE2"><v>2</v></c><c r="AAAAAAAAAAAAAAAA2"><v>3</v></c></row></sheetData></worksheet>"#;
    // One value at XFD in each of 400 rows: 6.5 million grid cells.
    let mut wide = String::from("<worksheet><sheetData>");
    for r in 1..=400 {
        wide.push_str(&format!(
            r#"<row r="{r}"><c r="XFD{r}"><v>{r}</v></c></row>"#
        ));
    }
    wide.push_str("</sheetData></worksheet>");
    let fine =
        r#"<worksheet><sheetData><row r="1"><c r="B1"><v>7</v></c></row></sheetData></worksheet>"#;
    let bytes = zip_of(&[
        ("[Content_Types].xml", ct.into()),
        ("xl/workbook.xml", wb.into()),
        ("xl/_rels/workbook.xml.rels", rels.into()),
        ("xl/worksheets/sheet1.xml", odd.into()),
        ("xl/worksheets/sheet2.xml", wide.into_bytes()),
        ("xl/worksheets/sheet3.xml", fine.into()),
    ]);
    let r = intake_file("book.xlsx", &bytes, &opts()).unwrap();
    assert_eq!(r.units.len(), 2);
    assert_eq!(
        r.units[0].cells.as_ref().unwrap(),
        &vec![vec!["ok".to_string()]]
    );
    assert_eq!(r.units[0].source.page_in_file, 1);
    assert_eq!(
        r.units[1].cells.as_ref().unwrap(),
        &vec![vec![String::new(), "7".into()]]
    );
    assert_eq!(r.units[1].source.page_in_file, 3);
    assert_eq!(codes(&r), vec!["file_too_large"]);
    assert_eq!(r.rejected[0].page_in_file, Some(2));
}

#[test]
fn csv_in_utf16_with_semicolons() {
    let mut bytes = vec![0xFF, 0xFE];
    bytes.extend(
        "name;amount\r\n\"Doe; J\";1.234,56\r\n"
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes()),
    );
    let r = intake_file("export.txt", &bytes, &opts()).unwrap();
    assert_eq!(
        r.units[0].cells.as_ref().unwrap(),
        &vec![
            vec!["name".to_string(), "amount".into()],
            vec!["Doe; J".into(), "1.234,56".into()]
        ]
    );
}

#[test]
fn a_csv_of_mostly_empty_fields_past_the_cell_cap_is_refused_while_parsing() {
    // 1.1 million fields from 1.1 MB: each would cost about 1 KB downstream.
    let mut text = String::new();
    for _ in 0..1_100 {
        text.push_str("a,b,");
        text.push_str(&",".repeat(996));
        text.push('\n');
    }
    let r = intake(
        &[InputFile {
            name: "wide.csv".into(),
            bytes: text.into_bytes(),
        }],
        &opts(),
    )
    .unwrap();
    assert!(r.units.is_empty());
    assert_eq!(codes(&r), vec!["file_too_large"]);
    // A CSV under the cap is read.
    let r = intake_file("ok.csv", b"a,b\n1,2\n", &opts()).unwrap();
    assert_eq!(r.units[0].cells.as_ref().unwrap().len(), 2);
}

#[test]
fn email_body_is_a_unit_and_attachments_re_enter_intake() {
    let csv = "a,b\n1,2\n";
    let b64 = |b: &[u8]| -> String {
        const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        b.chunks(3)
            .flat_map(|c| {
                let n = (c[0] as u32) << 16
                    | (*c.get(1).unwrap_or(&0) as u32) << 8
                    | *c.get(2).unwrap_or(&0) as u32;
                (0..4).map(move |i| {
                    if i <= c.len() {
                        A[(n >> (18 - 6 * i) & 63) as usize] as char
                    } else {
                        '='
                    }
                })
            })
            .collect()
    };
    let inner_zip = zip_of(&[("data.csv", csv.as_bytes().to_vec())]);
    let eml = format!(
        "From: billing@example.com\r\nTo: you@example.com\r\nSubject: Statement\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=b1\r\n\r\n--b1\r\nContent-Type: text/plain\r\n\r\nYour statement is attached.\r\n--b1\r\nContent-Type: application/zip\r\nContent-Disposition: attachment; filename=\"bundle.zip\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n--b1--\r\n",
        b64(&inner_zip)
    );
    let r = intake_file("mail.eml", eml.as_bytes(), &opts()).unwrap();
    assert_eq!(r.units.len(), 2, "{:?}", r.rejected);
    assert!(words(&r.units[0]).contains(&"statement"));
    assert_eq!(
        r.units[1].source.path_in_archive.as_deref(),
        Some("bundle.zip/data.csv")
    );
    assert_eq!(
        r.units[1].cells.as_ref().unwrap()[1],
        vec!["1".to_string(), "2".into()]
    );
}

/// An Outlook message built with the compound-file writer: a body, the
/// given attachments by value, and the given attached messages.
fn msg_of(subject: &str, body: &str, files: &[(&str, &[u8])], messages: &[Vec<u8>]) -> Vec<u8> {
    fn utf16(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(|u| u.to_le_bytes()).collect()
    }
    fn props(header: usize, method: Option<u32>) -> Vec<u8> {
        let mut out = vec![0u8; header];
        if let Some(m) = method {
            out.extend(0x3705_0003u32.to_le_bytes());
            out.extend(6u32.to_le_bytes());
            out.extend(u64::from(m).to_le_bytes());
        }
        out
    }
    fn put(cf: &mut cfb::CompoundFile<Cursor<Vec<u8>>>, path: &str, data: &[u8]) {
        cf.create_stream(path).unwrap().write_all(data).unwrap();
    }
    /// Writes a message's streams under `root` ("" or an embedded storage).
    fn message(
        cf: &mut cfb::CompoundFile<Cursor<Vec<u8>>>,
        root: &str,
        subject: &str,
        body: &str,
        files: &[(&str, &[u8])],
    ) {
        put(
            cf,
            &format!("{root}/__properties_version1.0"),
            &props(if root.is_empty() { 32 } else { 24 }, None),
        );
        put(cf, &format!("{root}/__substg1.0_0037001F"), &utf16(subject));
        put(cf, &format!("{root}/__substg1.0_1000001F"), &utf16(body));
        for (i, (name, data)) in files.iter().enumerate() {
            let a = format!("{root}/__attach_version1.0_#{i:08X}");
            cf.create_storage(&a).unwrap();
            put(
                cf,
                &format!("{a}/__properties_version1.0"),
                &props(8, Some(1)),
            );
            put(cf, &format!("{a}/__substg1.0_3707001F"), &utf16(name));
            put(cf, &format!("{a}/__substg1.0_37010102"), data);
        }
    }
    let mut cf = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    message(&mut cf, "", subject, body, files);
    for (k, inner) in messages.iter().enumerate() {
        // Copy the inner message's streams under an embedded storage.
        let a = format!("/__attach_version1.0_#{:08X}", files.len() + k);
        cf.create_storage(&a).unwrap();
        put(
            &mut cf,
            &format!("{a}/__properties_version1.0"),
            &props(8, Some(5)),
        );
        put(
            &mut cf,
            &format!("{a}/__substg1.0_3001001F"),
            &utf16(&format!("note-{k}")),
        );
        let root = format!("{a}/__substg1.0_3701000D");
        cf.create_storage(&root).unwrap();
        let mut src = cfb::CompoundFile::open(Cursor::new(inner.as_slice())).unwrap();
        let entries: Vec<(String, bool)> = src
            .walk()
            .filter(|e| !e.is_root())
            .map(|e| (e.path().to_string_lossy().into_owned(), e.is_storage()))
            .collect();
        for (path, storage) in entries {
            let to = format!("{root}{path}");
            if storage {
                cf.create_storage(&to).unwrap();
            } else {
                let mut data = Vec::new();
                std::io::Read::read_to_end(&mut src.open_stream(&path).unwrap(), &mut data)
                    .unwrap();
                let data = if path == "/__properties_version1.0" {
                    data[8..].to_vec()
                } else {
                    data
                };
                put(&mut cf, &to, &data);
            }
        }
    }
    cf.flush().unwrap();
    cf.into_inner().into_inner()
}

#[test]
fn outlook_messages_give_their_text_attachments_and_attached_messages() {
    let inner = msg_of(
        "Order",
        "The order list is attached.",
        &[("data.csv", b"a,b\n1,2\n")],
        &[],
    );
    let photo = png(40, 40, false);
    let mail = msg_of(
        "Invoice INV-2041",
        "Please pay the attached invoice.",
        &[("photo.png", &photo)],
        &[inner],
    );
    assert_eq!(sniff(&mail), Some(FileKind::Msg));
    let r = intake_file("mail.msg", &mail, &opts()).unwrap();
    assert!(r.rejected.is_empty(), "{:?}", r.rejected);
    let paths: Vec<Option<&str>> = r
        .units
        .iter()
        .map(|u| u.source.path_in_archive.as_deref())
        .collect();
    assert_eq!(
        paths,
        [
            None,
            Some("photo.png"),
            Some("note-0"),
            Some("note-0/data.csv")
        ]
    );
    assert!(
        words(&r.units[0]).contains(&"Invoice"),
        "{:?}",
        words(&r.units[0])
    );
    assert!(words(&r.units[0]).contains(&"invoice."));
    assert!(r.units[1].image.is_some());
    assert!(words(&r.units[2]).contains(&"order"));
    assert_eq!(
        r.units[3].cells.as_ref().unwrap()[1],
        vec!["1".to_string(), "2".into()]
    );
    // Inside a ZIP the message sits at depth 1, so its attached message
    // (depth 2) is too deep; its file attachments are still read.
    let zipped = zip_of(&[("mail.msg", mail)]);
    let r = intake_file("mails.zip", &zipped, &opts()).unwrap();
    assert_eq!(r.units.len(), 2, "{:?}", r.rejected);
    assert_eq!(codes(&r), ["nesting_too_deep"]);
    assert_eq!(
        r.rejected[0].path_in_archive.as_deref(),
        Some("mail.msg/note-0")
    );
    // A broken message is file_corrupt, never a panic.
    let mut broken = sniff_ole_header();
    broken.extend([0xFFu8; 700]);
    assert!(intake_file("bad.msg", &broken, &opts()).is_err());
}

fn sniff_ole_header() -> Vec<u8> {
    vec![0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]
}

#[test]
fn zip_nesting_stops_at_depth_two() {
    let leaf = png(20, 20, false);
    let level2 = zip_of(&[("img.png", leaf.clone())]);
    let level1 = zip_of(&[
        ("inner.zip", level2.clone()),
        ("top.png", png(21, 21, false)),
    ]);
    let r = intake_file("outer.zip", &level1, &opts()).unwrap();
    assert_eq!(r.units.len(), 2, "{:?}", r.rejected);
    assert_eq!(
        r.units[0].source.path_in_archive.as_deref(),
        Some("inner.zip/img.png")
    );
    let level0 = zip_of(&[("middle.zip", level1)]);
    let r = intake_file("outer.zip", &level0, &opts()).unwrap();
    assert_eq!(r.units.len(), 1);
    assert_eq!(codes(&r), ["nesting_too_deep"]);
    assert_eq!(
        r.rejected[0].path_in_archive.as_deref(),
        Some("middle.zip/inner.zip")
    );
}

#[test]
fn zip_bombs_are_rejected_before_extraction() {
    // 2 MB of zeros deflates to about 2 KB: over 100:1.
    let bomb = zip_of(&[("zeros.csv", vec![b'0'; 2 << 20])]);
    let r = intake(
        &[InputFile {
            name: "z.zip".into(),
            bytes: bomb,
        }],
        &opts(),
    )
    .unwrap();
    assert!(r.units.is_empty());
    assert_eq!(codes(&r), ["archive_rejected"]);
    // The total uncompressed cap.
    let many = zip_of(&[("a.png", png(64, 64, true)), ("b.png", png(65, 64, true))]);
    let tight = IntakeOptions {
        limits: Limits {
            max_archive_bytes: 20_000,
            ..Limits::default()
        },
        ..opts()
    };
    assert_eq!(
        intake_file("z.zip", &many, &tight).unwrap_err().code,
        OcrErrorCode::ArchiveRejected
    );
}

#[test]
fn zip_entries_unsafe_duplicate_and_over_the_file_limit_are_listed() {
    let mut entries: Vec<(String, Vec<u8>)> = (0..205)
        .map(|i| (format!("f{i:03}.csv"), format!("k,v\n{i},x\n").into_bytes()))
        .collect();
    entries.push(("../../etc/passwd".into(), b"a,b\n1,2\n".to_vec()));
    entries.insert(0, ("copy.csv".into(), b"k,v\n0,x\n".to_vec()));
    let refs: Vec<(&str, Vec<u8>)> = entries
        .iter()
        .map(|(n, d)| (n.as_str(), d.clone()))
        .collect();
    let r = intake_file("many.zip", &zip_of(&refs), &opts()).unwrap();
    let c = codes(&r);
    assert_eq!(c.iter().filter(|x| *x == "duplicate").count(), 1);
    assert_eq!(
        c.iter().filter(|x| *x == "zip_file_limit").count(),
        207 - 200
    );
    assert_eq!(r.units.len(), 199);
    // The traversal entry is past the limit here; on its own it is unsafe.
    let r = intake_file(
        "evil.zip",
        &zip_of(&[
            ("../../etc/passwd", b"a,b\n1,2\n".to_vec()),
            ("ok.csv", b"a,b\n1,2\n".to_vec()),
        ]),
        &opts(),
    )
    .unwrap();
    assert_eq!(codes(&r), ["unsafe_path"]);
    assert_eq!(r.units.len(), 1);
}

/// QF-9551: the OCR API admits uploads up to `max_upload_bytes` (100 MiB);
/// the job's intake must not refuse a file the API admitted as
/// `file_too_large` because of the 50 MiB default.
#[test]
fn job_limits_follow_the_admitted_upload_cap() {
    let admitted = 100usize << 20;
    let limits = Limits::for_job(admitted, 2_000);
    assert_eq!(limits.max_file_bytes, admitted as u64);
    assert_eq!(limits.max_pages, 2_000);
    assert_eq!(Limits::for_job(admitted, 0).max_pages, 1);
    // Never below the engine default, whatever the admission cap says.
    assert_eq!(
        Limits::for_job(1, 10).max_file_bytes,
        Limits::default().max_file_bytes
    );
    // A 60 MiB upload: the default refuses it by size, the job limits let it
    // through to type detection (these bytes are no known type).
    let bytes = vec![0u8; 60 << 20];
    let default_err = intake_file("scan.bin", &bytes, &opts()).unwrap_err();
    assert_eq!(default_err.code, OcrErrorCode::FileTooLarge);
    let job = IntakeOptions {
        limits: Limits::for_job(admitted, 2_000),
        ..opts()
    };
    let job_err = intake_file("scan.bin", &bytes, &job).unwrap_err();
    assert_eq!(job_err.code, OcrErrorCode::UnsupportedFileType);
}
