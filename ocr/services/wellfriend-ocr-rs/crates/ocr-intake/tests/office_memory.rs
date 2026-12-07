//! Office parts are streamed: a large sheet or document part costs what it
//! yields, not its size (the DOM reader held the part's text and a tree of
//! it, several times its size; a 432 MB sheet part peaked at 4.8 GB).
//!
//! One test per file: the counting allocator sees every thread.

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::{Cursor, Write};
use std::sync::atomic::{AtomicUsize, Ordering};

use ocr_intake::{IntakeOptions, intake_file};

struct Counting;

static NOW: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            let now = NOW.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK.fetch_max(now, Ordering::Relaxed);
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        NOW.fetch_sub(layout.size(), Ordering::Relaxed);
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

/// Bytes allocated at the peak of `f` above what was live before it.
fn peak_of<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let before = NOW.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let out = f();
    (out, PEAK.load(Ordering::Relaxed) - before)
}

fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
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

fn col(mut c: usize) -> String {
    let mut s = String::new();
    c += 1;
    while c > 0 {
        s.insert(0, (b'A' + ((c - 1) % 26) as u8) as char);
        c = (c - 1) / 26;
    }
    s
}

/// A sheet formatted over a wide range (a style on every blank cell, as
/// Excel writes a formatted range) with one value per row.
fn formatted_sheet(rows: usize, cols: usize) -> Vec<u8> {
    let mut xml = String::from(
        r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>"#,
    );
    for r in 1..=rows {
        xml.push_str(&format!(
            r#"<row r="{r}" s="2" customFormat="1"><c r="A{r}"><v>{r}</v></c>"#
        ));
        for c in 1..cols {
            xml.push_str(&format!(r#"<c r="{}{r}" s="{}"/>"#, col(c), 3 + c % 2));
        }
        xml.push_str("</row>");
    }
    xml.push_str("</sheetData></worksheet>");
    xml.into_bytes()
}

/// A document of short paragraphs in heavily formatted runs, as converters
/// write them: a few words per kilobyte of XML.
fn formatted_document(paragraphs: usize) -> Vec<u8> {
    let mut xml = String::from(
        r#"<?xml version="1.0"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
    );
    for p in 0..paragraphs {
        xml.push_str(&format!(
            r#"<w:p w:rsidR="{p:08X}"><w:pPr><w:spacing w:after="0"/></w:pPr>"#
        ));
        for k in 0..6 {
            let t = if k == 0 {
                format!("w{p}")
            } else {
                String::new()
            };
            xml.push_str(&format!(
                r#"<w:r w:rsidR="00{k}{p:04X}"><w:rPr><w:rFonts w:ascii="Arial" w:hAnsi="Arial"/><w:b/><w:sz w:val="{}"/></w:rPr><w:t xml:space="preserve">{t}</w:t></w:r>"#,
                18 + k
            ));
        }
        if p % 500 == 499 {
            xml.push_str(r#"<w:r><w:br w:type="page"/></w:r>"#);
        }
        xml.push_str("</w:p>");
    }
    xml.push_str("</w:body></w:document>");
    xml.into_bytes()
}

#[test]
fn large_office_parts_are_read_in_memory_bounded_by_what_they_yield() {
    // XLSX: a 24 MB sheet part holding 2,000 values.
    let sheet = formatted_sheet(2_000, 600);
    let part = sheet.len();
    assert!(part > 20 << 20, "{part}");
    let wb = r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Formatted" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
    let rels = r#"<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>"#;
    let ct = r#"<Types><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/></Types>"#;
    let xlsx = zip_of(&[
        ("[Content_Types].xml", ct.as_bytes()),
        ("xl/workbook.xml", wb.as_bytes()),
        ("xl/_rels/workbook.xml.rels", rels.as_bytes()),
        ("xl/worksheets/sheet1.xml", &sheet),
    ]);
    drop(sheet);
    let (r, peak) = peak_of(|| intake_file("formatted.xlsx", &xlsx, &IntakeOptions::default()));
    let units = r.unwrap().units;
    let cells = units[0].cells.as_ref().unwrap();
    assert_eq!((cells.len(), cells[1999][0].as_str()), (2_000, "2000"));
    // The input is copied once into intake; past that only the read buffer
    // and the values are held (the DOM held the part's 24 MB of text plus a
    // node per element).
    let held = peak - xlsx.len();
    eprintln!("sheet part {part} bytes: {held} bytes held");
    assert!(
        held < part / 8,
        "sheet: {held} bytes held for a {part}-byte part"
    );

    // DOCX: an 18 MB document part of 20,000 paragraphs, one word each.
    let doc = formatted_document(20_000);
    let part = doc.len();
    assert!(part > 16 << 20, "{part}");
    let ct = r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;
    let docx = zip_of(&[
        ("[Content_Types].xml", ct.as_bytes()),
        ("word/document.xml", &doc),
    ]);
    drop(doc);
    let (r, peak) = peak_of(|| intake_file("formatted.docx", &docx, &IntakeOptions::default()));
    let units = r.unwrap().units;
    assert_eq!(units.len(), 40);
    assert_eq!(
        units[39]
            .native_words
            .as_ref()
            .unwrap()
            .last()
            .unwrap()
            .text,
        "w19999"
    );
    let held = peak - docx.len();
    eprintln!("document part {part} bytes: {held} bytes held");
    assert!(
        held < part / 8,
        "document: {held} bytes held for a {part}-byte part"
    );
}
