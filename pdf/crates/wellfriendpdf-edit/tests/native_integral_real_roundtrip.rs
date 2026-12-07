//! QF-9550: a source PDF that spells an integral number as a real (`72.0`,
//! as dvips + Ghostscript and many TeX outputs do in outline destinations)
//! must not fail the post-write "unchanged objects are preserved" checks:
//! the writer prints that real as `72`, which re-parses as an integer.

use lopdf::{Dictionary, Document, Object, Stream, dictionary};
use std::fs;
use tempfile::tempdir;
use wellfriend_pdf_edit::{
    EditMetadataRequest, PdfMetadataSpec, PdfXmpMode, ReorderPagesRequest, edit_metadata,
    inspect_pdf, reorder_pages,
};

/// Two pages and a named destination `[page /XYZ <x> 700.5 null]` whose x is
/// spelled with five characters in the file (`72.00`, `72.50`); lopdf itself
/// would write an integral real as `72`.
fn real_destination_fixture(path: &std::path::Path, x: &str) {
    assert_eq!(x.len(), 5);
    let mut document = Document::with_version("1.7");
    let pages = document.new_object_id();
    let mut page_ids = Vec::new();
    for _ in 0..2 {
        let content = document.add_object(Stream::new(Dictionary::new(), Vec::new()));
        page_ids.push(document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => content,
            "Resources" => Dictionary::new(),
        }));
    }
    document.objects.insert(
        pages,
        dictionary! {
            "Type" => "Pages",
            "Kids" => page_ids.iter().copied().map(Object::Reference).collect::<Vec<_>>(),
            "Count" => 2,
        }
        .into(),
    );
    let destination = document.add_object(dictionary! {
        "D" => vec![
            page_ids[1].into(),
            Object::Name(b"XYZ".to_vec()),
            Object::Real(72.25),
            Object::Real(700.5),
            Object::Null,
        ],
    });
    let names = document.add_object(dictionary! {
        "Names" => vec![Object::string_literal("section.1"), destination.into()],
    });
    let catalog = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages,
        "Dests" => names,
    });
    document.trailer.set("Root", catalog);
    let info = document.add_object(dictionary! {
        "Title" => Object::string_literal("Original"),
    });
    document.trailer.set("Info", info);
    document.save(path).unwrap();
    // Same byte length, so the cross-reference offsets stay valid.
    let mut bytes = fs::read(path).unwrap();
    let needle = b"72.25";
    let at = bytes
        .windows(needle.len())
        .position(|window| window == needle)
        .unwrap();
    bytes[at..at + needle.len()].copy_from_slice(x.as_bytes());
    fs::write(path, bytes).unwrap();
}

fn destination_x(document: &Document) -> Option<Object> {
    document.objects.values().find_map(|object| {
        object
            .as_dict()
            .and_then(|dictionary| dictionary.get(b"D"))
            .and_then(Object::as_array)
            .ok()
            .and_then(|destination| destination.get(2).cloned())
    })
}

#[test]
fn the_fixture_holds_a_real_that_the_writer_prints_as_an_integer() {
    let directory = tempdir().unwrap();
    let input = directory.path().join("input.pdf");
    let resaved = directory.path().join("resaved.pdf");
    real_destination_fixture(&input, "72.00");
    let mut source = Document::load(&input).unwrap();
    assert_eq!(destination_x(&source), Some(Object::Real(72.0)));
    source.save(&resaved).unwrap();
    assert_eq!(
        destination_x(&Document::load(&resaved).unwrap()),
        Some(Object::Integer(72))
    );
}

#[test]
fn page_reorder_accepts_integral_reals_in_unchanged_objects() {
    let directory = tempdir().unwrap();
    let input = directory.path().join("input.pdf");
    let output = directory.path().join("output.pdf");
    real_destination_fixture(&input, "72.00");
    let result = reorder_pages(&ReorderPagesRequest {
        input_path: input,
        output_path: output.clone(),
        page_order: vec![2, 1],
        allow_signature_invalidation: false,
    })
    .unwrap();
    assert!(result.validation.passed());
    assert!(output.exists());
}

#[test]
fn metadata_edit_accepts_integral_reals_in_unchanged_objects() {
    let directory = tempdir().unwrap();
    let input = directory.path().join("input.pdf");
    let output = directory.path().join("output.pdf");
    real_destination_fixture(&input, "72.00");
    let metadata = inspect_pdf(&input).unwrap().editable_metadata.unwrap();
    let result = edit_metadata(&EditMetadataRequest {
        input_path: input,
        output_path: output.clone(),
        selector: metadata.selector,
        values: PdfMetadataSpec {
            title: Some("Edited".to_string()),
            author: None,
            subject: None,
            keywords: Vec::new(),
        },
        xmp_mode: PdfXmpMode::Preserve,
        allow_signature_invalidation: false,
    })
    .unwrap();
    assert!(result.validation.passed());
    assert!(output.exists());
}

/// A two-page file whose first object is a linearization parameter
/// dictionary (no /Type, a /Linearized key), as linearized web PDFs carry.
/// The writer never copies that dictionary, so it must not count as a lost
/// object.
fn linearized_fixture(path: &std::path::Path) {
    let objects = [
        "<</Linearized 1/L 1000/O 4/E 100/N 2/T 900/H [100 50]>>",
        "<</Type/Catalog/Pages 3 0 R>>",
        "<</Type/Pages/Kids[4 0 R 5 0 R]/Count 2>>",
        "<</Type/Page/Parent 3 0 R/MediaBox[0 0 612 792]/Resources<<>>/Contents 6 0 R>>",
        "<</Type/Page/Parent 3 0 R/MediaBox[0 0 612 792]/Resources<<>>/Contents 6 0 R>>",
        "<</Length 0>>stream\n\nendstream",
    ];
    let mut bytes = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (index, body) in objects.iter().enumerate() {
        offsets.push(bytes.len());
        bytes.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", index + 1).as_bytes());
    }
    let xref = bytes.len();
    bytes.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        bytes.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    bytes.extend_from_slice(
        format!(
            "trailer\n<</Size {}/Root 2 0 R>>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    fs::write(path, bytes).unwrap();
}

#[test]
fn page_reorder_accepts_a_linearized_source() {
    let directory = tempdir().unwrap();
    let input = directory.path().join("input.pdf");
    let output = directory.path().join("output.pdf");
    linearized_fixture(&input);
    assert!(
        Document::load(&input)
            .unwrap()
            .objects
            .values()
            .any(|object| {
                object
                    .as_dict()
                    .is_ok_and(|dictionary| dictionary.has(b"Linearized"))
            })
    );
    let result = reorder_pages(&ReorderPagesRequest {
        input_path: input,
        output_path: output.clone(),
        page_order: vec![2, 1],
        allow_signature_invalidation: false,
    })
    .unwrap();
    assert!(result.validation.passed());
    assert!(
        !Document::load(&output)
            .unwrap()
            .objects
            .values()
            .any(|object| {
                object
                    .as_dict()
                    .is_ok_and(|dictionary| dictionary.has(b"Linearized"))
            })
    );
}

#[test]
fn a_non_integral_real_still_round_trips_exactly() {
    let directory = tempdir().unwrap();
    let input = directory.path().join("input.pdf");
    let output = directory.path().join("output.pdf");
    real_destination_fixture(&input, "72.50");
    reorder_pages(&ReorderPagesRequest {
        input_path: input,
        output_path: output.clone(),
        page_order: vec![2, 1],
        allow_signature_invalidation: false,
    })
    .unwrap();
    assert_eq!(
        destination_x(&Document::load(&output).unwrap()),
        Some(Object::Real(72.5))
    );
}
