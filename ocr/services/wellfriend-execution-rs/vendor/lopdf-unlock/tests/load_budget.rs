//! Wellfriend local change (security assessment 2026-11-10 WF-12): with a
//! per-stream cap set, the whole load is bounded too: inflated object-stream
//! bytes in all, objects taken from object streams, parsed values in those
//! objects, and an index that lists one offset twice is refused.

use flate2::Compression;
use flate2::write::ZlibEncoder;
use std::io::Write;

use lopdf::{Document, LoadOptions};

const MIB: usize = 1024 * 1024;

/// An object stream whose objects are `bodies` (numbered from `first_id`),
/// padded with `padding` spaces after the last object; or, with `offsets`,
/// that exact index.
fn object_stream(id: u32, first_id: u32, bodies: &[Vec<u8>], padding: usize, offsets: Option<&str>) -> Vec<u8> {
    let mut index = String::new();
    let mut data = Vec::new();
    for (i, body) in bodies.iter().enumerate() {
        index.push_str(&format!("{} {} ", first_id + i as u32, data.len()));
        data.extend(body);
        data.push(b' ');
    }
    if let Some(offsets) = offsets {
        index = offsets.to_owned();
    }
    let first = index.len();
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(index.as_bytes()).unwrap();
    encoder.write_all(&data).unwrap();
    let spaces = vec![b' '; MIB];
    let mut left = padding;
    while left > 0 {
        let n = left.min(spaces.len());
        encoder.write_all(&spaces[..n]).unwrap();
        left -= n;
    }
    let compressed = encoder.finish().unwrap();
    let mut out = format!(
        "{id} 0 obj\n<< /Type /ObjStm /N {} /First {first} /Filter /FlateDecode /Length {} >>\nstream\n",
        bodies.len(),
        compressed.len()
    )
    .into_bytes();
    out.extend(compressed);
    out.extend(b"\nendstream\nendobj\n");
    out
}

/// A one-page PDF followed by the given indirect objects (numbered from 4).
fn pdf_with(objects: Vec<Vec<u8>>) -> Vec<u8> {
    let mut out = b"%PDF-1.5\n".to_vec();
    let mut offsets = Vec::new();
    for body in [
        b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_vec(),
        b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_vec(),
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 10 10] >>\nendobj\n".to_vec(),
    ]
    .into_iter()
    .chain(objects)
    {
        offsets.push(out.len());
        out.extend(body);
    }
    let xref = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes());
    for offset in &offsets {
        out.extend(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", offsets.len() + 1).as_bytes());
    out
}

fn bounded() -> LoadOptions {
    LoadOptions::with_max_decompressed_size(64 * MIB)
}

#[test]
fn many_streams_under_the_per_stream_cap_are_bounded_in_total() {
    // Eight object streams of 60 MiB each (480 MiB in all, every one under
    // the 64 MiB cap); the whole-load budget is 256 MiB.
    let mut objects = Vec::new();
    for i in 0..8u32 {
        objects.push(object_stream(4 + i, 100 + i, &[b"<< /Marker true >>".to_vec()], 60 * MIB, None));
    }
    let bytes = pdf_with(objects);
    let doc = Document::load_mem_with_options(&bytes, bounded()).expect("the document still loads");
    let taken = (100..108u32).filter(|id| doc.objects.contains_key(&(*id, 0))).count();
    assert!(taken < 8, "every stream was inflated and kept: {taken}");
    assert!(taken >= 1, "streams within the budget still load");
    // Without a cap (trusted input) nothing changes.
    let doc = Document::load_mem(&bytes).unwrap();
    assert_eq!((100..108u32).filter(|id| doc.objects.contains_key(&(*id, 0))).count(), 8);
}

#[test]
fn an_index_listing_one_offset_twice_is_refused() {
    let stream = object_stream(4, 10, &[b"[1 2 3]".to_vec()], 0, Some("10 0 11 0 12 0 "));
    let bytes = pdf_with(vec![stream]);
    let doc = Document::load_mem_with_options(&bytes, bounded()).unwrap();
    assert!(!doc.objects.contains_key(&(10, 0)) && !doc.objects.contains_key(&(11, 0)));
}

#[test]
fn parsed_values_from_object_streams_are_bounded() {
    // One array of 10.5 million integers (21 MB of text, about 1.3 GB once
    // parsed): past the 10 million parsed-value budget, so it is not taken.
    let mut array = Vec::with_capacity(22 * MIB);
    array.push(b'[');
    for _ in 0..10_500_000 {
        array.extend(b"0 ");
    }
    array.push(b']');
    let stream = object_stream(4, 20, &[array, b"<< /Small true >>".to_vec()], 0, None);
    let bytes = pdf_with(vec![stream]);
    let doc = Document::load_mem_with_options(&bytes, bounded()).unwrap();
    assert!(!doc.objects.contains_key(&(20, 0)), "the oversized array was parsed and kept");
}
