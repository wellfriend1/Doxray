//! The API admits exactly the files intake reads (architecture §5.1): both
//! sniffers run over the same files, and each file the API admits carries
//! the media type of the upload type intake reads it as
//! (`ocr_core::file_types::UPLOAD_TYPES`). Formats that need a real
//! container to be told apart (an Outlook message from another compound
//! file) are pinned on each side (`wf-ocr` `upload::tests`, `ocr-intake`
//! `sniff::tests`).
#![cfg(feature = "service")]

use std::io::Write;

use ocr_core::file_types::{UPLOAD_TYPES, upload_type};

fn zip_with(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(&mut out);
    for (name, body) in entries {
        zip.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(body).unwrap();
    }
    zip.finish().unwrap();
    out.into_inner()
}

fn office(main: &str, part: &str) -> Vec<u8> {
    let types = format!(
        "<?xml version=\"1.0\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Override PartName=\"/{part}\" ContentType=\"application/vnd.openxmlformats-officedocument.{main}+xml\"/></Types>"
    );
    zip_with(&[("[Content_Types].xml", types.as_bytes()), (part, b"<x/>")])
}

fn ole(extra: &[u8]) -> Vec<u8> {
    let mut bytes = b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1".to_vec();
    bytes.extend([0u8; 100]);
    bytes.extend(extra);
    bytes
}

#[test]
fn the_api_admits_exactly_the_files_intake_reads() {
    let utf16 = |s: &str| -> Vec<u8> { s.encode_utf16().flat_map(u16::to_le_bytes).collect() };
    let mut bmp = b"BM".to_vec();
    bmp.extend([0u8; 30]);
    let files: Vec<(&str, Vec<u8>)> = vec![
        ("pdf", b"%PDF-1.7\n1 0 obj<<>>endobj\n".to_vec()),
        ("png", b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec()),
        ("jpeg", b"\xff\xd8\xff\xe0\0\x10JFIF".to_vec()),
        ("tiff", b"II*\0\x08\0\0\0".to_vec()),
        ("webp", b"RIFF\0\0\0\0WEBPVP8 ".to_vec()),
        ("gif", b"GIF89a\x01\0\x01\0".to_vec()),
        ("bmp", bmp),
        ("avif", b"\0\0\0\x1cftypavif\0\0\0\0".to_vec()),
        ("heic", b"\0\0\0\x18ftypheic\0\0\0\0".to_vec()),
        (
            "docx",
            office("wordprocessingml.document.main", "word/document.xml"),
        ),
        (
            "pptx",
            office("presentationml.presentation.main", "ppt/presentation.xml"),
        ),
        (
            "xlsx",
            office("spreadsheetml.sheet.main", "xl/workbook.xml"),
        ),
        ("zip", zip_with(&[("a.pdf", b"%PDF-1.4")])),
        ("csv", b"name;amount\nA;1\nB;2\n".to_vec()),
        ("tsv", b"name\tamount\nA\t1\nB\t2\n".to_vec()),
        (
            "utf16 csv",
            [&[0xFF, 0xFE][..], &utf16("a,b\n1,2\n")].concat(),
        ),
        (
            "eml",
            b"From: a@example.com\r\nTo: b@example.com\r\nSubject: Hi\r\n\r\nBody".to_vec(),
        ),
        ("legacy office", ole(b"")),
        ("encrypted office", ole(&utf16("EncryptedPackage"))),
        ("prose", b"just some prose without any structure\n".to_vec()),
        ("binary", b"MZ\x90\0\x03\0\0\0\x04\0".to_vec()),
    ];
    let mut kinds_seen = Vec::new();
    for (label, bytes) in &files {
        let intake = ocr_intake::sniff::sniff(bytes).and_then(|kind| kind.upload_kind());
        let api = wf_ocr::upload::sniff(bytes).ok();
        assert_eq!(
            api,
            intake.map(|kind| upload_type(kind).expect("an upload type").media_type),
            "{label}: the API admits it exactly when intake reads it"
        );
        kinds_seen.extend(intake);
    }
    // Every upload type was exercised here except the Outlook message.
    kinds_seen.sort_unstable();
    kinds_seen.dedup();
    let mut listed: Vec<&str> = UPLOAD_TYPES
        .iter()
        .map(|t| t.kind)
        .filter(|k| *k != "msg")
        .collect();
    listed.sort_unstable();
    assert_eq!(kinds_seen, listed);
    // A refused encrypted Office file says why.
    assert_eq!(
        wf_ocr::upload::sniff(&ole(&utf16("EncryptedPackage")))
            .unwrap_err()
            .code
            .as_str(),
        "file_encrypted"
    );
}
