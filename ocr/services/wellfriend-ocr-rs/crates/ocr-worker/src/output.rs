//! Output formats: the API's names (`json`, `txt`, `searchable_pdf`, …) and
//! rendering them with `ocr-render`, shared by the worker and the CLI.

use std::collections::BTreeMap;

use ocr_core::{OcrDocument, OcrResult, PageImage};
use ocr_pipeline::extract::schemas::{self, FieldKind};
use ocr_render::{OutputFormat, RenderInputs, RenderOptions, RenderedArtifact, ValueKind};

use crate::engine::JobOptions;

/// The API calls canonical JSON `json`; every other name is the renderer's.
pub fn api_name(format: OutputFormat) -> &'static str {
    match format {
        OutputFormat::CanonicalJson => "json",
        other => other.as_str(),
    }
}

/// API output names → formats, in order, unknown names skipped, canonical
/// JSON always included (the result every other format is rendered from).
pub fn formats(outputs: &[String]) -> Vec<OutputFormat> {
    let mut out = vec![OutputFormat::CanonicalJson];
    for name in outputs {
        let format = if name == "json" {
            Some(OutputFormat::CanonicalJson)
        } else {
            OutputFormat::parse(name)
        };
        if let Some(format) = format
            && !out.contains(&format)
        {
            out.push(format);
        }
    }
    out
}

/// Whether any format draws the page images (searchable PDF, HTML overlay).
pub fn needs_page_images(formats: &[OutputFormat]) -> bool {
    formats
        .iter()
        .any(|f| matches!(f, OutputFormat::SearchablePdf | OutputFormat::Html))
}

/// What an HTML page of a re-rendered result shows where its page image was
/// (the worker's inputs and page images are deleted 1 hour after a job
/// finishes; architecture §15.5).
pub const PAGE_IMAGE_NOT_KEPT: &str = "Page image not included: page images are deleted 1 hour after upload, so this copy, made later from the corrected results, shows the page's text only.";

/// How the service draws HTML: the printable page with its highlights (each
/// page image with a box over every word, architecture §12), and for a copy
/// re-rendered after the page images were deleted, `missing` in place of
/// each image that is gone.
pub fn service_options(base_name: &str, missing: Option<&str>) -> RenderOptions {
    RenderOptions {
        base_name: base_name.to_owned(),
        html_overlay: true,
        missing_page_image: missing.map(str::to_owned),
        ..RenderOptions::default()
    }
}

/// The kind of every extracted field, from the schema each document was
/// extracted with (the job's custom schema or questions, else its type's
/// built-in schema), keyed like shaping columns (`total`,
/// `line_items.amount`): XLSX and CSV type and format values by it.
pub fn field_kinds(doc: &OcrDocument, options: &JobOptions) -> BTreeMap<String, ValueKind> {
    let kind = |k: FieldKind| match k {
        FieldKind::Number => ValueKind::Number,
        FieldKind::Money => ValueKind::Money,
        FieldKind::Date => ValueKind::Date,
        FieldKind::Text | FieldKind::Boolean | FieldKind::TaxId | FieldKind::Enum => {
            ValueKind::Text
        }
    };
    let mut out = BTreeMap::new();
    for d in &doc.documents {
        let schema = match (&options.schema, options.queries.is_empty()) {
            (Some(custom), _) => match schemas::validate_custom(&d.doc_type, custom) {
                Ok(schema) => schema,
                Err(_) => continue,
            },
            (None, false) => schemas::queries(&d.doc_type, &options.queries),
            (None, true) => schemas::builtin(&d.doc_type),
        };
        for f in &schema.fields {
            out.entry(f.name.clone()).or_insert(kind(f.kind));
        }
        for f in &schema.items {
            out.entry(format!(
                "{}{}",
                ocr_core::shaping::LINE_ITEMS_PREFIX,
                f.name
            ))
            .or_insert(kind(f.kind));
        }
    }
    out
}

/// Applies a job's output shaping before rendering (architecture §9.5), as
/// the worker and the CLI's `--shaping` both do: the shaping is recorded on
/// the document (the canonical JSON names it, and a re-render after a
/// correction shapes it the same way) and every field's kind is passed to
/// the renderer, so XLSX and CSV follow the shaping with typed values. A Read
/// job has no shaping ([`JobOptions::output_shaping`]).
pub fn shaped(
    document: &mut OcrDocument,
    options: &JobOptions,
    mut render: RenderOptions,
) -> RenderOptions {
    document.shaping = options.output_shaping();
    render.field_kinds = field_kinds(document, options);
    render
}

/// Renders `formats`. Born-digital PDF pages are copied from `source_pdfs`
/// (keyed by `SourceRef.file_index`); if that fails (an encrypted source),
/// the searchable PDF is drawn from the page images instead.
pub fn render(
    doc: &OcrDocument,
    formats: &[OutputFormat],
    page_images: &BTreeMap<u32, PageImage>,
    source_pdfs: &BTreeMap<u32, Vec<u8>>,
    base_name: &str,
) -> OcrResult<Vec<RenderedArtifact>> {
    let options = RenderOptions {
        base_name: base_name.to_owned(),
        ..RenderOptions::default()
    };
    render_with(doc, formats, page_images, source_pdfs, options)
}

/// [`render`] with explicit options (the service's: [`service_options`]).
pub fn render_with(
    doc: &OcrDocument,
    formats: &[OutputFormat],
    page_images: &BTreeMap<u32, PageImage>,
    source_pdfs: &BTreeMap<u32, Vec<u8>>,
    options: RenderOptions,
) -> OcrResult<Vec<RenderedArtifact>> {
    let images: BTreeMap<u32, &PageImage> = page_images.iter().map(|(k, v)| (*k, v)).collect();
    let pdfs: BTreeMap<u32, &[u8]> = source_pdfs
        .iter()
        .map(|(k, v)| (*k, v.as_slice()))
        .collect();
    let inputs = RenderInputs {
        page_images: images.clone(),
        source_pdfs: pdfs,
        options: options.clone(),
    };
    match ocr_render::render(doc, formats, &inputs) {
        Ok(artifacts) => Ok(artifacts),
        Err(_) if !source_pdfs.is_empty() => ocr_render::render(
            doc,
            formats,
            &RenderInputs {
                page_images: images,
                source_pdfs: BTreeMap::new(),
                options,
            },
        ),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_names_map_to_formats_with_canonical_first() {
        let names = ["txt", "json", "searchable_pdf", "nope", "txt"].map(String::from);
        let f = formats(&names);
        assert_eq!(
            f,
            [
                OutputFormat::CanonicalJson,
                OutputFormat::Txt,
                OutputFormat::SearchablePdf
            ]
        );
        assert!(needs_page_images(&f));
        assert_eq!(api_name(OutputFormat::CanonicalJson), "json");
        assert_eq!(api_name(OutputFormat::TextractJson), "textract_json");
        assert_eq!(formats(&[]), [OutputFormat::CanonicalJson]);
    }

    #[test]
    fn field_kinds_come_from_the_schema_each_document_used() {
        let mut doc = ocr_core::OcrDocument {
            job_id: "j".into(),
            engine: ocr_core::EngineVersion::ExtractV1,
            pages: vec![],
            documents: vec![],
            failed_pages: vec![],
            usage: Default::default(),
            shaping: None,
        };
        doc.documents.push(ocr_core::ExtractedDocument {
            doc_type: "invoice".into(),
            type_confidence: 1.0,
            pages: vec![1],
            fields: Default::default(),
            line_items: vec![],
            checks: vec![],
            document_inconsistent: false,
            flags: vec![],
        });
        let kinds = field_kinds(&doc, &JobOptions::default());
        assert_eq!(kinds["total"], ValueKind::Money);
        assert_eq!(kinds["invoice_date"], ValueKind::Date);
        assert_eq!(kinds["invoice_number"], ValueKind::Text);
        assert_eq!(kinds["vendor_tax_id"], ValueKind::Text);
        assert_eq!(kinds["line_items.quantity"], ValueKind::Number);
        assert_eq!(kinds["line_items.amount"], ValueKind::Money);
        let custom = JobOptions {
            schema: Some(
                serde_json::json!({"properties": {"paid_on": {"type": "date"}, "rows": {"type": "array", "items": {"properties": {"fee": {"type": "money"}}}}}}),
            ),
            ..JobOptions::default()
        };
        let kinds = field_kinds(&doc, &custom);
        assert_eq!(kinds.len(), 2);
        assert_eq!(kinds["paid_on"], ValueKind::Date);
        assert_eq!(kinds["line_items.fee"], ValueKind::Money);
        let questions = JobOptions {
            queries: vec!["What is the total?".into()],
            ..JobOptions::default()
        };
        assert_eq!(field_kinds(&doc, &questions)["q1"], ValueKind::Text);
    }

    /// `cells_page` as it was: a cell for every slot and a paragraph for
    /// every row, empty or not (the reference the sparse page must render
    /// like).
    fn cells_page_dense(
        page_no: u32,
        unit: &ocr_core::PageUnit,
        cells: &[Vec<String>],
    ) -> ocr_core::Page {
        use ocr_core::*;
        let rows = cells.len().max(1);
        let cols = cells.iter().map(Vec::len).max().unwrap_or(1).max(1);
        let (cw, rh) = (1.0 / cols as f32, 1.0 / rows as f32);
        let provenance = Provenance {
            source: TextSource::Native,
            reads: 1,
            agreement: 1.0,
        };
        let mut paragraphs = Vec::new();
        let mut table_cells = Vec::new();
        for (r, row) in cells.iter().enumerate() {
            let mut words = Vec::new();
            for (c, cell) in row.iter().enumerate() {
                let cb = BoxN::new(
                    c as f32 * cw,
                    r as f32 * rh,
                    (c + 1) as f32 * cw,
                    (r + 1) as f32 * rh,
                );
                let toks: Vec<&str> = cell.split_whitespace().collect();
                let start = words.len();
                let n = toks.len().max(1) as f32;
                for (k, t) in toks.iter().enumerate() {
                    let wb = BoxN::new(
                        cb.x0 + cb.width() * k as f32 / n,
                        cb.y0,
                        cb.x0 + cb.width() * (k + 1) as f32 / n,
                        cb.y1,
                    );
                    words.push(Word {
                        text: (*t).to_owned(),
                        geometry: Geometry::from_box(wb),
                        confidence: 1.0,
                        text_type: TextType::Printed,
                        symbols: vec![],
                        provenance: provenance.clone(),
                    });
                }
                table_cells.push(ocr_core::Cell {
                    row: r as u32,
                    col: c as u32,
                    row_span: 1,
                    col_span: 1,
                    header: r == 0,
                    text: toks.join(" "),
                    word_refs: (start..words.len())
                        .map(|w| ocr_core::WordRef {
                            block: 0,
                            paragraph: r as u32,
                            line: 0,
                            word: w as u32,
                        })
                        .collect(),
                    geometry: Geometry::from_box(cb),
                    confidence: 1.0,
                });
            }
            let rb = BoxN::new(0.0, r as f32 * rh, 1.0, (r + 1) as f32 * rh);
            paragraphs.push(Paragraph {
                geometry: Geometry::from_box(rb),
                lines: vec![Line {
                    geometry: Geometry::from_box(rb),
                    words,
                    direction: Direction::Ltr,
                }],
            });
        }
        let all = Geometry::from_box(BoxN::new(0.0, 0.0, 1.0, 1.0));
        Page {
            page_no,
            source: unit.source.clone(),
            kind: PageKind::Cells,
            size: PageSize {
                width_px: (cols * 100) as u32,
                height_px: (rows * 20) as u32,
                dpi: None,
                rotation: 0,
                skew_degrees: 0.0,
                pdf_points: None,
            },
            languages: vec![],
            language_tier: None,
            scripts: vec![],
            direction: Direction::Ltr,
            blocks: vec![Block {
                id: format!("p{page_no}-b0"),
                kind: BlockKind::Table,
                geometry: all.clone(),
                paragraphs,
                confidence: 1.0,
                label: None,
            }],
            tables: vec![Table {
                geometry: all,
                rows: rows as u32,
                cols: cols as u32,
                cells: table_cells,
                has_ruling: false,
                confidence: 1.0,
            }],
            key_values: vec![],
            selection_elements: vec![],
            alignment: AlignmentQuality::Exact,
            confidence: 1.0,
            flags: vec![],
            charged: true,
        }
    }

    #[test]
    fn a_sparse_sheet_renders_the_same_without_its_empty_cells() {
        use ocr_core::*;
        let row = |cells: &[&str]| cells.iter().map(|c| (*c).to_owned()).collect::<Vec<_>>();
        let cells = vec![
            row(&["Item", "", "Price", "Date"]),
            row(&["Tea", "", "1.80", ""]),
            row(&["", "", "", ""]),
            row(&["Cake", " ", "3.10", "2026-10-31"]),
            row(&["", "", ""]),
            row(&["", "", "", "note at the end"]),
            row(&["Total"]),
        ];
        let unit = PageUnit {
            page_no: 1,
            source: SourceRef {
                file_name: "sheet.csv".into(),
                path_in_archive: None,
                file_index: 0,
                page_in_file: 1,
            },
            image: None,
            native_words: None,
            cells: Some(cells.clone()),
            image_sha256: None,
            text_sha256: None,
        };
        let doc = |page: Page| OcrDocument {
            job_id: "j".into(),
            engine: EngineVersion::ReadV1,
            pages: vec![page],
            documents: vec![],
            failed_pages: vec![],
            usage: Default::default(),
            shaping: None,
        };
        let sparse = ocr_pipeline::assemble::cells_page(1, &unit, &cells);
        let dense = cells_page_dense(1, &unit, &cells);
        let slots: usize = cells.iter().map(Vec::len).sum();
        assert_eq!(dense.tables[0].cells.len(), slots);
        // The header row keeps its slots; elsewhere only cells with text.
        assert_eq!(sparse.tables[0].cells.len(), 4 + 7);
        assert_eq!(
            (sparse.tables[0].rows, sparse.tables[0].cols),
            (dense.tables[0].rows, dense.tables[0].cols)
        );
        // The same text; an empty row no longer adds a blank paragraph.
        let rows = |p: &Page| -> Vec<String> {
            p.text()
                .split("\n\n")
                .filter(|r| !r.is_empty())
                .map(str::to_owned)
                .collect()
        };
        assert_eq!(rows(&sparse), rows(&dense));
        let formats: Vec<OutputFormat> = OutputFormat::ALL
            .into_iter()
            .filter(|f| *f != OutputFormat::SearchablePdf)
            .collect();
        let render = |d: &OcrDocument| {
            render(d, &formats, &BTreeMap::new(), &BTreeMap::new(), "sheet").unwrap()
        };
        let (a, b) = (render(&doc(sparse)), render(&doc(dense)));
        assert_eq!(a.len(), b.len());
        for (x, y) in a.iter().zip(&b) {
            assert_eq!((x.format, &x.file_name), (y.format, &y.file_name));
            match x.format {
                // The canonical JSON lists only the cells with text, and
                // hOCR no longer writes an empty paragraph per empty row.
                OutputFormat::CanonicalJson | OutputFormat::Hocr => {
                    let text = String::from_utf8_lossy(&x.bytes);
                    for w in [
                        "Item", "Price", "Tea", "1.80", "Cake", "3.10", "note", "Total",
                    ] {
                        assert!(text.contains(w), "{:?} lost {w}", x.format);
                    }
                }
                _ => assert!(x.bytes == y.bytes, "{:?} differs", x.format),
            }
        }
    }
}
