//! Reader boundary: upstream values are converted into Doxray evidence here.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use wellfriendpdf_engine::{ContentEngine, text::TextSemanticOptions};

use crate::contracts::{
    DocumentObservation, EvidenceBlock, EvidenceRef, Finding, Locator, Receipt, SourceFormat,
};

const MAX_BLOCKS: usize = 4_096;
pub(crate) const MAX_BLOCK_BYTES: usize = 4_096;
const MAX_SOURCE_TEXT_BYTES: usize = 2 << 20;

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Observations {
    pub blocks: Vec<EvidenceBlock>,
    pub findings: Vec<Finding>,
    pub pending: bool,
    pub first_region: Option<Locator>,
    pub bytes: usize,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Value {
    pub text: String,
    pub evidence: EvidenceRef,
}

impl Observations {
    pub(crate) fn push(
        &mut self,
        receipt: &Receipt,
        text: String,
        locator: Locator,
    ) -> Option<usize> {
        if self.blocks.len() >= MAX_BLOCKS
            || text.len() > MAX_BLOCK_BYTES
            || self.bytes + text.len() > MAX_SOURCE_TEXT_BYTES
        {
            self.findings.push(
                Finding::new(
                    "evidence_limit",
                    "Native evidence exceeded the v1 reader limits",
                )
                .at(locator),
            );
            return None;
        }
        let block = self.blocks.len();
        self.bytes += text.len();
        self.blocks.push(EvidenceBlock::new(
            receipt.occurrence,
            &receipt.source.as_ref()?.sha256,
            block,
            text,
            locator,
        ));
        Some(block)
    }

    pub fn value(&self, block: usize, start: usize, end: usize) -> Option<Value> {
        let block = self.blocks.get(block)?;
        let evidence = block.cite(start, end)?;
        Some(Value {
            text: block.text.get(start..end)?.into(),
            evidence,
        })
    }
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Document {
    pub observations: Observations,
    pub fields: BTreeMap<String, Vec<Value>>,
    #[serde(default)]
    pub summary: Option<DocumentObservation>,
}

impl Document {
    pub(crate) fn field(&mut self, label: &str, value: Value) {
        self.fields
            .entry(label.to_ascii_lowercase())
            .or_default()
            .push(value);
    }

    pub(crate) fn matches_source(&self, receipt: &Receipt) -> bool {
        let Some(source) = &receipt.source else {
            return false;
        };
        let blocks = &self.observations.blocks;
        if blocks.len() > MAX_BLOCKS
            || self.observations.bytes > MAX_SOURCE_TEXT_BYTES
            || blocks.iter().map(|block| block.text.len()).sum::<usize>() != self.observations.bytes
            || blocks.iter().enumerate().any(|(index, block)| {
                block.block != index
                    || block.occurrence != receipt.occurrence
                    || block.source_sha256 != source.sha256
                    || block.text.len() > MAX_BLOCK_BYTES
                    || block.normalization != crate::contracts::EVIDENCE_NORMALIZATION
                    || block.text_sha256 != crate::contracts::digest(&block.text)
            })
        {
            return false;
        }
        let resolve = |evidence: &EvidenceRef| {
            blocks
                .get(evidence.block)
                .and_then(|block| evidence.resolve(block))
        };
        self.fields
            .values()
            .flatten()
            .all(|value| resolve(&value.evidence) == Some(value.text.as_str()))
            && self
                .observations
                .findings
                .iter()
                .flat_map(|finding| &finding.candidates)
                .all(|evidence| resolve(evidence).is_some())
    }
}

pub(crate) fn document(path: &Path, receipt: &Receipt, reader: &str) -> Document {
    if receipt
        .source
        .as_ref()
        .is_some_and(|source| source.format == SourceFormat::Pdf)
    {
        return pdf_document(path, receipt, PdfProfile::LabeledFields);
    }
    let suffix = crate::readers::extension(receipt);
    if is_csv(receipt) || (reader != crate::contracts::LEGACY_READER && suffix == "tsv") {
        let (observations, rows) = csv_cells(path, receipt, &["field", "value"]);
        let mut document = Document {
            observations,
            ..Document::default()
        };
        for row in rows {
            let label = document.observations.blocks[row[0]].text.trim().to_owned();
            let block = &document.observations.blocks[row[1]];
            if let Some(value) = document.observations.value(row[1], 0, block.text.len()) {
                document.field(&label, value);
            } else {
                let anchor = document
                    .observations
                    .value(row[0], 0, document.observations.blocks[row[0]].text.len())
                    .map(|label| label.evidence);
                let locator = block.locator.clone();
                document.observations.findings.push(
                    Finding::new("empty_field", format!("No readable value for {label}"))
                        .at(locator)
                        .with(anchor),
                );
            }
        }
        return document;
    }
    if reader != crate::contracts::LEGACY_READER
        && matches!(suffix.as_str(), "txt" | "md" | "json" | "jsonl")
    {
        return crate::readers::structured(path, receipt, &suffix);
    }
    if reader == crate::contracts::READER && matches!(suffix.as_str(), "docx" | "pptx" | "xlsx") {
        return crate::office::document(path, receipt);
    }

    // Other formats may be inspected independently; they cannot assert fields
    // in the narrow, provider-free invoice/PO workflow.
    Document {
        observations: Observations {
            pending: true,
            findings: vec![
                Finding::new(
                    "native_profile_unavailable",
                    "No verified invoice profile for this input",
                )
                .at(Locator::Source),
            ],
            ..Observations::default()
        },
        ..Document::default()
    }
}

pub(crate) fn is_csv(receipt: &Receipt) -> bool {
    receipt
        .source
        .as_ref()
        .is_some_and(|source| source.format == SourceFormat::Other)
        && Path::new(&receipt.name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("csv"))
}

pub(crate) fn csv_cells(
    path: &Path,
    receipt: &Receipt,
    columns: &[&str],
) -> (Observations, Vec<Vec<usize>>) {
    let mut observed = Observations {
        first_region: Some(Locator::Source),
        ..Observations::default()
    };
    let result = (|| -> Result<Vec<Vec<usize>>, csv::Error> {
        let delimiter = if crate::readers::extension(receipt) == "tsv" {
            b'\t'
        } else {
            b','
        };
        let mut csv = csv::ReaderBuilder::new()
            .delimiter(delimiter)
            .from_path(path)?;
        if !csv.headers()?.iter().eq(columns.iter().copied()) {
            observed.findings.push(
                Finding::new(
                    "csv_header",
                    format!("Expected CSV columns: {}", columns.join(",")),
                )
                .at(Locator::Source),
            );
            return Ok(Vec::new());
        }
        let mut rows = Vec::new();
        for (index, record) in csv.records().enumerate() {
            let record = record?;
            let mut row = Vec::with_capacity(columns.len());
            for (column, cell) in record.iter().enumerate() {
                let locator = Locator::CsvCell {
                    row: index as u64 + 2,
                    column: column + 1,
                };
                let Some(block) = observed.push(receipt, cell.into(), locator) else {
                    return Ok(rows);
                };
                row.push(block);
            }
            rows.push(row);
        }
        Ok(rows)
    })();
    match result {
        Ok(rows) => (observed, rows),
        Err(error) => {
            observed
                .findings
                .push(Finding::new("csv_read_failed", error.to_string()).at(Locator::Source));
            (observed, Vec::new())
        }
    }
}

fn valid_bounds(bounds: [f64; 4]) -> bool {
    bounds.iter().all(|coordinate| coordinate.is_finite())
        && bounds[0] < bounds[2]
        && bounds[1] < bounds[3]
}

pub(crate) enum PdfProfile<'a> {
    AllVisibleText { reader: &'a str },
    LabeledFields,
}

pub(crate) const ANALYSIS_PAGES: usize = 256;

pub(crate) fn pdf_document(path: &Path, receipt: &Receipt, profile: PdfProfile<'_>) -> Document {
    let mut document = Document::default();
    let reader = match profile {
        PdfProfile::AllVisibleText { reader } => Some(reader),
        PdfProfile::LabeledFields => None,
    };
    let all_text = reader.is_some();
    let extended_window = reader.is_some_and(|reader| crate::contracts::windowed_analysis_reader(reader)
        || reader == crate::contracts::WIDE_ANALYSIS_READER);
    let opened = if all_text {
        open_analysis_pdf(path)
    } else {
        ContentEngine::open_path(path).map_err(|error| crate::RunError::Invalid(error.to_string()))
    };
    let (engine, pages) = match opened.and_then(|engine| {
        let pages = engine
            .page_count()
            .map_err(|error| crate::RunError::Invalid(error.to_string()))?;
        Ok((engine, pages))
    }) {
        Ok(result) => result,
        Err(error) => {
            document
                .observations
                .findings
                .push(Finding::new("pdf_read_failed", error.to_string()).at(Locator::Source));
            return document;
        }
    };
    if all_text {
        document.summary = Some(DocumentObservation {
            format: "pdf".into(),
            physical_units: u32::try_from(pages).ok(),
            ..DocumentObservation::default()
        });
    }
    if pages == 0 || (!extended_window && pages > crate::MAX_PAGES as usize) {
        document.observations.findings.push(
            Finding::new("pdf_page_limit", format!("Unsupported page count: {pages}"))
                .at(Locator::Source),
        );
        return document;
    }
    let scan = if extended_window {
        pages.min(ANALYSIS_PAGES)
    } else {
        pages
    };
    if scan < pages {
        document.observations.pending = true;
        document.observations.findings.push(
            Finding::new(
                "pdf_page_limit",
                format!(
                    "Pages {}–{pages} are outside the bounded native page window",
                    scan + 1
                ),
            )
            .at(Locator::Source),
        );
    }
    read_pdf_pages(&engine, receipt, 1..=scan, reader, &mut document);
    document
}

pub(crate) fn pdf_range(
    engine: &ContentEngine,
    receipt: &Receipt,
    pages: std::ops::RangeInclusive<usize>,
    reader: &str,
) -> Document {
    let mut document = Document::default();
    read_pdf_pages(engine, receipt, pages, Some(reader), &mut document);
    document
}

fn read_pdf_pages(
    engine: &ContentEngine,
    receipt: &Receipt,
    pages: std::ops::RangeInclusive<usize>,
    reader: Option<&str>,
    document: &mut Document,
) {
    let all_text = reader.is_some();
    let positioned_ltr = matches!(reader,
        Some(crate::contracts::ANALYSIS_READER | crate::contracts::POSITIONED_ANALYSIS_READER));
    let content_order = reader == Some(crate::contracts::ANALYSIS_READER);
    let options = TextSemanticOptions {
        prefer_actual_text: false,
        deduplicate: false,
        include_structure: false,
        positioned_ltr,
        ..TextSemanticOptions::visible_text()
    };
    for page in pages {
        let bounds = match engine.page_box(page) {
            Ok(bounds) if valid_bounds(bounds) => bounds,
            _ => {
                document.observations.findings.push(
                    Finding::new("pdf_geometry", format!("Invalid bounds on page {page}"))
                        .at(Locator::Source),
                );
                continue;
            }
        };
        let region = Locator::PdfPage {
            page: page as u32,
            bounds,
        };
        document
            .observations
            .first_region
            .get_or_insert_with(|| region.clone());

        match engine.find_page_images(page) {
            Ok(images) if images.is_empty() => {}
            result => {
                document.observations.pending = true;
                let detail = match result {
                    Ok(_) => {
                        "Image-bearing page requires coverage review or API recognition".into()
                    }
                    Err(error) => format!("Could not establish native coverage: {error}"),
                };
                document
                    .observations
                    .findings
                    .push(Finding::new("pdf_image_or_unknown_coverage", detail).at(region.clone()));
            }
        }
        let extracted = match engine.extract_text_semantic_model(&[page], options) {
            Ok(extracted) => extracted,
            Err(error) => {
                document
                    .observations
                    .findings
                    .push(Finding::new("pdf_text_failed", error.to_string()).at(region));
                continue;
            }
        };
        let Some(native) = extracted.pages.into_iter().next() else {
            document
                .observations
                .findings
                .push(Finding::new("pdf_text_missing", "Reader returned no page").at(region));
            continue;
        };
        if native.diagnostics.iter().any(|diagnostic| {
            matches!(
                diagnostic.code.as_str(),
                "text.semantic.chunk_cap" | "text.semantic.char_cap"
            )
        }) {
            document.observations.findings.push(
                Finding::new("pdf_text_limit", "Text extraction hit a cap").at(region.clone()),
            );
        }
        if native.counters.words == 0 {
            document.observations.pending = true;
            document.observations.findings.push(
                Finding::new("recognition_required", "No visible native words on page")
                    .at(region.clone()),
            );
        }
        let mut lines: Vec<_> = native.blocks.into_iter().flat_map(|block| {
            block.lines.into_iter().map(move |line| (block.block_index, line))
        }).collect();
        // Keep the existing line geometry and provenance. Only reorder fully
        // mapped LTR pages, using each line's first source chunk.
        if content_order && lines.iter().all(|(_, line)| {
            !line.chars.is_empty()
                && line.direction == wellfriendpdf_engine::text::SemanticTextDirection::LeftToRight
        }) {
            lines.sort_by_cached_key(|(_, line)| line.chars.iter().map(|glyph| glyph.chunk_index).min());
        }
        for (block, line) in lines {
            if line.text.trim().is_empty()
                || (!all_text
                    && !line
                        .text
                        .split_once(':')
                        .is_some_and(|(label, _)| !label.trim().is_empty()))
            {
                continue;
            }
            let quad = line.quad;
            let line_bounds = [quad.x0, quad.y0, quad.x1, quad.y1];
            if !valid_bounds(line_bounds)
                || line.provenance_summary.unknown_unmapped != 0
                || line.provenance_summary.hidden_or_invisible != 0
            {
                document.observations.findings.push(
                    Finding::new(
                        "pdf_text_unreliable",
                        if all_text {
                            "Native text or geometry is unreliable"
                        } else {
                            "Label or value has unreliable native text"
                        },
                    )
                    .at(region.clone()),
                );
                continue;
            }
            let locator = Locator::PdfLine {
                page: page as u32,
                block,
                line: line.line_index,
                bounds: line_bounds,
            };
            if all_text {
                if document
                    .observations
                    .push(receipt, line.text, locator)
                    .is_none()
                {
                    return;
                }
                continue;
            }
            let (label, tail) = line
                .text
                .split_once(':')
                .expect("the labeled profile selects labeled lines");
            let label = label.trim().to_owned();
            let value = tail.trim();
            let start = line.text.len() - tail.len() + (tail.len() - tail.trim_start().len());
            let end = start + value.len();
            let empty = value.is_empty();
            let Some(index) = document
                .observations
                .push(receipt, line.text, locator.clone())
            else {
                return;
            };
            if empty {
                let anchor = document.observations.value(
                    index,
                    0,
                    document.observations.blocks[index].text.len(),
                );
                document.observations.findings.push(
                    Finding::new("empty_field", format!("No readable value for {label}"))
                        .at(locator)
                        .with(anchor.into_iter().map(|anchor| anchor.evidence)),
                );
            } else if let Some(value) = document.observations.value(index, start, end) {
                document.field(&label, value);
            }
        }
    }
}

pub(crate) fn open_analysis_pdf(path: &Path) -> crate::store::Result<ContentEngine> {
    let password = match (
        path.parent().and_then(Path::parent),
        path.file_name().and_then(|name| name.to_str()),
    ) {
        (Some(workspace), Some(hash)) => {
            crate::source_password::read("DOXRAY_PDF_PASSWORD_DIR", workspace, hash)?
        }
        _ => None,
    };
    match password {
        Some(password) => ContentEngine::open_path_with_password(path, &password),
        None => ContentEngine::open_path(path),
    }
    .map_err(|error| crate::RunError::Invalid(error.to_string()))
}
