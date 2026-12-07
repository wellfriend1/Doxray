//! Hostile PDFs (architecture §5.2: limits hold before the expensive work):
//! page trees that would expand without bound and streams or images that
//! would decode to gigabytes. Each must open and render in bounded memory
//! and time (vendored hayro-syntax, see its `LOCAL_CHANGES.md` under
//! `services/wellfriend-execution-rs/native-pdf-renderer/vendor/`).

use std::io::Write;
use std::time::{Duration, Instant};

use ocr_raster::{PdfDocument, to_gray};

/// A PDF from numbered object bodies (object 1 is the catalog).
fn build(objects: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend(body);
        out.extend(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
    for o in offsets {
        out.extend(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut s = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    s.extend(data);
    s.extend(b"\nendstream");
    s
}

/// One US Letter page drawing image object 5 over the whole page.
fn page_with_image(image: Vec<u8>) -> Vec<u8> {
    let content = b"q 612 0 0 792 0 0 cm /Im0 Do Q";
    build(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /XObject << /Im0 5 0 R >> >> >>".to_vec(),
        stream("", content),
        image,
    ])
}

fn zlib_zeros(len: usize) -> Vec<u8> {
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    let chunk = vec![0u8; 1 << 20];
    let mut left = len;
    while left > 0 {
        let n = left.min(chunk.len());
        z.write_all(&chunk[..n]).unwrap();
        left -= n;
    }
    z.finish().unwrap()
}

fn ink_share(doc: &PdfDocument) -> f64 {
    let gray = to_gray(&doc.render(0, 36.0).unwrap());
    let dark = gray.pixels().filter(|p| p.0[0] < 128).count();
    dark as f64 / (gray.width() * gray.height()) as f64
}

#[test]
fn a_page_tree_whose_nodes_share_their_kids_is_not_expanded() {
    // 40 levels, each node listing its single child twice: 2^40 pages if
    // every path is followed.
    let mut objects = vec![b"<< /Type /Catalog /Pages 2 0 R >>".to_vec()];
    for level in 0..40 {
        let kid = level + 3;
        objects
            .push(format!("<< /Type /Pages /Kids [{kid} 0 R {kid} 0 R] /Count 2 >>").into_bytes());
    }
    objects.push(b"<< /Type /Page /MediaBox [0 0 612 792] >>".to_vec());
    let t = Instant::now();
    let doc = PdfDocument::open(&build(&objects), None).unwrap();
    assert_eq!(doc.page_count(), 1);
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
}

#[test]
fn a_cyclic_page_tree_opens_without_overflowing_the_stack() {
    let doc = PdfDocument::open(
        &build(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [2 0 R 3 0 R 2 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".to_vec(),
        ]),
        None,
    )
    .unwrap();
    assert_eq!(doc.page_count(), 1);
    assert!(doc.render(0, 36.0).is_ok());
}

#[test]
fn an_image_declaring_more_than_60_megapixels_is_skipped_not_decoded() {
    // 30000 x 30000 RGB: 2.7 GB once decoded, from a few kilobytes of data.
    let data = zlib_zeros(30_000 * 3 * 4);
    let doc = PdfDocument::open(
        &page_with_image(stream(
            "/Type /XObject /Subtype /Image /Width 30000 /Height 30000 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode",
            &data,
        )),
        None,
    )
    .unwrap();
    let t = Instant::now();
    assert_eq!(ink_share(&doc), 0.0, "the image is not drawn");
    assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    // A small image of the same kind is drawn (black).
    let doc = PdfDocument::open(
        &page_with_image(stream(
            "/Type /XObject /Subtype /Image /Width 300 /Height 300 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode",
            &zlib_zeros(300 * 300 * 3),
        )),
        None,
    )
    .unwrap();
    assert!(ink_share(&doc) > 0.9);
}

#[test]
fn a_stream_inflating_past_the_decode_cap_is_skipped() {
    // A 4000 x 4000 image (16 MP, 48 MB of samples) whose stream inflates to
    // 300 MB: decoding stops at the 256 MiB cap and the image is skipped
    // (uncapped, the zeros would paint the page black).
    let data = zlib_zeros(300 << 20);
    assert!(data.len() < 2 << 20, "{}", data.len());
    let doc = PdfDocument::open(
        &page_with_image(stream(
            "/Type /XObject /Subtype /Image /Width 4000 /Height 4000 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode",
            &data,
        )),
        None,
    )
    .unwrap();
    assert_eq!(ink_share(&doc), 0.0);
}
