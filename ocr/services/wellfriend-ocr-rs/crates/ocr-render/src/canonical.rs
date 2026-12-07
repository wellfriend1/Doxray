//! Canonical JSON: the `ocr-core` document as serde writes it. Field order
//! is the struct declaration order and extracted fields keep their insertion
//! order (`serde_json/preserve_order`), so the bytes are stable. A failed
//! page carries its public code (architecture §13.4,
//! `ocr_core::public_page_failure_code`), never the engine's own.

use ocr_core::OcrDocument;

/// Compact canonical JSON.
pub fn render(doc: &OcrDocument) -> Vec<u8> {
    let mut out = Vec::new();
    write(doc, &mut out).expect("the canonical model always serializes");
    out
}

/// [`render`] written to `w` as it is serialized: the same bytes, never
/// held whole (the JSON of a sheet of a million values is 650 MB).
pub fn write(doc: &OcrDocument, w: impl std::io::Write) -> serde_json::Result<()> {
    if doc.failed_pages.is_empty() {
        serde_json::to_writer(w, doc)
    } else {
        serde_json::to_writer(w, &doc.clone().with_public_failure_codes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture;

    #[test]
    fn round_trips_and_keeps_field_order() {
        let doc = fixture::document();
        let bytes = render(&doc);
        let back: OcrDocument = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(back, doc);
        let text = String::from_utf8(bytes.clone()).unwrap();
        assert!(
            text.starts_with(
                r#"{"job_id":"ocrjob_fixture","engine":"extract-v1","pages":[{"page_no":1,"#
            ),
            "{}",
            &text[..80]
        );
        let order = ["invoice_number", "total", "note", "po_number"]
            .map(|k| text.find(&format!("\"{k}\"")).unwrap());
        assert!(
            order.windows(2).all(|w| w[0] < w[1]),
            "fields keep their order"
        );
        assert_eq!(render(&doc), bytes);
    }

    #[test]
    fn failed_pages_carry_their_public_codes() {
        let mut doc = fixture::document();
        doc.failed_pages = vec![
            ocr_core::FailedPage {
                page_no: 4,
                code: "engine_output_invalid".into(),
                retryable: false,
            },
            ocr_core::FailedPage {
                page_no: 5,
                code: "file_corrupt".into(),
                retryable: false,
            },
        ];
        let back: OcrDocument = serde_json::from_slice(&render(&doc)).unwrap();
        let codes: Vec<&str> = back.failed_pages.iter().map(|f| f.code.as_str()).collect();
        assert_eq!(codes, ["engine_failed", "unreadable"]);
        assert_eq!(
            doc.failed_pages[0].code, "engine_output_invalid",
            "the input is not changed"
        );
    }
}
