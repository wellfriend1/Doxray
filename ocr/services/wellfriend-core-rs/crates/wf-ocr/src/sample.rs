//! The fixed result of an `ocr_test_` key (architecture §13.1, §19.6): no
//! engine work and no charge, the same document every time.

use ocr_core::{
    AlignmentQuality, Block, BlockKind, BoxN, Direction, EngineVersion, Geometry, Line,
    OcrDocument, Page, PageKind, PageSize, Paragraph, Provenance, SourceRef, TextSource, TextType,
    Usage, Word,
};

pub const TEXT: &str = "Wellfriend OCR test result";

pub fn document(job_id: &str, extract: bool) -> OcrDocument {
    let words: Vec<Word> = TEXT
        .split(' ')
        .enumerate()
        .map(|(index, text)| {
            let x0 = 0.1 + index as f32 * 0.2;
            Word {
                text: text.to_owned(),
                geometry: Geometry::from_box(BoxN::new(x0, 0.1, x0 + 0.18, 0.14)),
                confidence: 1.0,
                text_type: TextType::Printed,
                symbols: vec![],
                provenance: Provenance {
                    source: TextSource::TextLayer,
                    reads: 1,
                    agreement: 1.0,
                },
            }
        })
        .collect();
    let area = Geometry::from_box(BoxN::new(0.1, 0.1, 0.88, 0.14));
    OcrDocument {
        job_id: job_id.to_owned(),
        engine: if extract {
            EngineVersion::ExtractV1
        } else {
            EngineVersion::ReadV1
        },
        pages: vec![Page {
            page_no: 1,
            source: SourceRef {
                file_name: "sample.pdf".into(),
                path_in_archive: None,
                file_index: 0,
                page_in_file: 1,
            },
            kind: PageKind::BornDigital,
            size: PageSize {
                width_px: 1700,
                height_px: 2200,
                dpi: Some(200.0),
                rotation: 0,
                skew_degrees: 0.0,
                pdf_points: Some([612.0, 792.0]),
            },
            languages: vec!["en".into()],
            language_tier: Some(1),
            scripts: vec!["Latn".into()],
            direction: Direction::Ltr,
            blocks: vec![Block {
                id: "p1-b0".into(),
                kind: BlockKind::Title,
                geometry: area.clone(),
                paragraphs: vec![Paragraph {
                    geometry: area.clone(),
                    lines: vec![Line {
                        geometry: area,
                        words,
                        direction: Direction::Ltr,
                    }],
                }],
                confidence: 1.0,
                label: None,
            }],
            tables: vec![],
            key_values: vec![],
            selection_elements: vec![],
            alignment: AlignmentQuality::Exact,
            confidence: 1.0,
            flags: vec![],
            charged: false,
        }],
        documents: vec![],
        failed_pages: vec![],
        usage: Usage {
            pages_charged: 0,
            pages_free: 1,
        },
        shaping: None,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_sample_is_fixed_and_free() {
        let document = super::document("ocrjob_x", false);
        assert_eq!(document.pages[0].text(), super::TEXT);
        assert_eq!(document.usage.pages_charged, 0);
        assert_eq!(
            serde_json::to_value(&document).unwrap()["engine"],
            "read-v1"
        );
        assert_eq!(super::document("ocrjob_x", false), document);
    }
}
