//! General native document observations, independent of any business schema.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use ocr_intake::{FileKind, sniff, text::decode_text_file};
use serde_json::value::RawValue;

use crate::RunError;
use crate::adapters::{Document, MAX_BLOCK_BYTES, Observations, PdfProfile, pdf_document};
use crate::checkpoints::Checkpoints;
use crate::contracts::{
    Disposition, DocumentObservation, EvidenceBlock, Finding, Locator, Receipt, Report,
    ReportRecord, RunManifest, SourceFormat,
};
use crate::store::Result;
use crate::workflow::{report, retain_evidence, run_evidence_finding};

const MAX_BUFFERED_BYTES: u64 = 16 << 20;
const MAX_MAIL_BYTES: u64 = 4 << 20;
const MAX_BUFFERED_RASTER_BYTES: u64 = 32 << 20;

pub(crate) fn build(
    manifest: &RunManifest,
    revision: u64,
    sources: &[(Receipt, Option<&Path>)],
    superseded: &BTreeMap<u64, u64>,
    checkpoints: &Checkpoints,
    mut checkpoint: impl FnMut(usize) -> Result<()>,
) -> Result<(Report, Vec<EvidenceBlock>)> {
    let mut records = Vec::with_capacity(sources.len());
    let mut evidence = Vec::new();
    let mut retained = 0;
    for (index, (receipt, path)) in sources.iter().enumerate() {
        checkpoint(index)?;
        let mut record = ReportRecord::from_receipt(receipt);
        if let Some(replacement) = superseded.get(&receipt.occurrence) {
            record.disposition = Disposition::Superseded;
            record.findings.push(Finding::new(
                "superseded",
                format!("Replaced by occurrence {replacement}"),
            ));
        } else if let Some(path) = path {
            let document =
                checkpoints.document_with(path, receipt, manifest, || checkpoint(index))?;
            let observations = document.observations;
            let mut summary = document
                .summary
                .unwrap_or_else(|| summary(format_id(receipt)));
            let has_blocks = !observations.blocks.is_empty();
            let citations: Vec<_> = observations
                .blocks
                .iter()
                .take(8)
                .filter_map(|block| block.cite(0, block.text.len()))
                .collect();
            let count = observations.blocks.len();
            if retain_evidence(&mut evidence, &mut retained, observations.blocks) {
                summary.native_blocks = count;
                record.findings.extend(observations.findings);
                record.evidence.extend(
                    citations
                        .into_iter()
                        .map(|reference| (format!("block.{}", reference.block), reference)),
                );
                if record.findings.is_empty() && !observations.pending {
                    if receipt
                        .source
                        .as_ref()
                        .is_some_and(|source| source.format.is_container())
                    {
                        record.disposition = Disposition::Container;
                    } else if has_blocks {
                        record.disposition = Disposition::Observed;
                    } else {
                        record.disposition = Disposition::Pending;
                        record.findings.push(
                            Finding::new(
                                "no_native_content",
                                "The reader produced no readable text or cells",
                            )
                            .at(Locator::Source),
                        );
                    }
                } else {
                    record.disposition = Disposition::Pending;
                }
            } else {
                record.disposition = Disposition::Pending;
                record.findings.push(run_evidence_finding());
            }
            record.analysis = Some(summary);
        }
        records.push(record);
    }
    Ok((report(manifest, revision, records, None), evidence))
}

pub(crate) fn observe(path: &Path, receipt: &Receipt) -> Document {
    observe_with_reader(path, receipt, crate::contracts::ANALYSIS_READER)
}

pub(crate) fn observe_with_reader(path: &Path, receipt: &Receipt, reader: &str) -> Document {
    let Some(source) = &receipt.source else {
        return Document::default();
    };
    if source.format == SourceFormat::Eml
        && receipt.mail.as_ref().is_some_and(|mail| mail.pdf_attachments_only)
    {
        return Document {
            summary: Some(summary("eml")),
            ..Document::default()
        };
    }
    if source.format == SourceFormat::Pdf {
        return pdf_document(
            path,
            receipt,
            PdfProfile::AllVisibleText { reader },
        );
    }
    let extension = crate::readers::extension(receipt);
    if source.format == SourceFormat::Other && crate::native_office::applies(path, &extension) {
        return match crate::native_office::observe(path, receipt) {
            Ok(mut document) => {
                document
                    .summary
                    .get_or_insert_with(|| summary("compound_office"));
                document
            }
            Err(error) => {
                let mut document = Document {
                    summary: Some(summary("compound_office")),
                    ..Document::default()
                };
                pending(
                    &mut document.observations,
                    "compound_office_unavailable",
                    error.to_string(),
                );
                document
            }
        };
    }
    if source.format.is_container()
        && !matches!(source.format, SourceFormat::Eml | SourceFormat::Msg)
    {
        return Document {
            summary: Some(summary(format_id(receipt))),
            ..Document::default()
        };
    }
    let mut document = Document {
        summary: Some(summary(format_id(receipt))),
        ..Document::default()
    };
    let observed = (|| -> Result<()> {
        let limit = match source.format {
            SourceFormat::Eml | SourceFormat::Msg => MAX_MAIL_BYTES,
            SourceFormat::Other if matches!(
                reader, crate::contracts::ANALYSIS_READER | crate::contracts::POSITIONED_ANALYSIS_READER
                    | crate::contracts::RASTER_ANALYSIS_READER
            )
                && (MAX_BUFFERED_BYTES + 1..=MAX_BUFFERED_RASTER_BYTES).contains(&source.bytes) =>
            {
                let mut header = [0; 64];
                File::open(path)?.read_exact(&mut header)?;
                if matches!(sniff(&header), Some(FileKind::Image(_))) {
                    MAX_BUFFERED_RASTER_BYTES
                } else {
                    MAX_BUFFERED_BYTES
                }
            }
            _ => MAX_BUFFERED_BYTES,
        };
        if source.bytes > limit {
            return Err(RunError::Invalid(
                "source exceeds the buffered native observation limit".into(),
            ));
        }
        let mut bytes = Vec::new();
        File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit {
            return Err(RunError::Invalid(
                "source exceeds the buffered native observation limit".into(),
            ));
        }
        observe_bytes(&bytes, receipt, source.format, &mut document)
    })();
    if let Err(error) = observed {
        pending(
            &mut document.observations,
            "native_read_unavailable",
            error.to_string(),
        );
    }
    document
}

fn observe_bytes(
    bytes: &[u8],
    receipt: &Receipt,
    format: SourceFormat,
    document: &mut Document,
) -> Result<()> {
    let suffix = crate::readers::extension(receipt);
    if suffix == "rtf" || bytes.starts_with(b"{\\rtf") {
        document.summary = Some(summary("rtf"));
        let text = crate::rtf::text(bytes)?;
        lines(&text, "decoded_rtf", receipt, &mut document.observations);
        pending(
            &mut document.observations,
            "rtf_layout_review",
            "RTF text is decoded without applying embedded objects or page layout.",
        );
        return Ok(());
    }
    if matches!(suffix.as_str(), "odt" | "ods" | "odp") && bytes.starts_with(b"PK\x03\x04") {
        document.summary = Some(summary(&suffix));
        document.observations = crate::office::observe_odf(bytes, receipt, &suffix)?.observations;
        return Ok(());
    }
    let guessed = sniff(bytes);
    let mail_kind = match format {
        SourceFormat::Eml => Some(FileKind::Eml),
        SourceFormat::Msg => Some(FileKind::Msg),
        _ => guessed.filter(|kind| matches!(kind, FileKind::Eml | FileKind::Msg)),
    };
    if let Some(kind) = mail_kind {
        if bytes.len() as u64 > MAX_MAIL_BYTES {
            return Err(RunError::Invalid(
                "message exceeds the native mail limit".into(),
            ));
        }
        let text = if kind == FileKind::Eml {
            ocr_intake::eml::read_message(bytes).text
        } else {
            ocr_intake::msg::read_message(bytes)
                .map_err(|error| RunError::Invalid(error.to_string()))?
                .text
        };
        document.summary = kind.upload_kind().map(summary);
        lines(&text, "decoded_mail", receipt, &mut document.observations);
        if !format.is_container() {
            pending(
                &mut document.observations,
                "mail_discovery_unqualified",
                "Mail text was observed; child discovery was not completed",
            );
        }
        return Ok(());
    }
    match guessed {
        Some(kind @ FileKind::Image(_)) => {
            document.summary = kind.upload_kind().map(summary);
            let info = ocr_raster::image_info_with_cap(bytes, 60_000_000)
                .map_err(|error| RunError::Invalid(error.to_string()))?;
            if let Some(summary) = &mut document.summary {
                summary.physical_units = Some(info.frames);
            }
            pending(
                &mut document.observations,
                "recognition_required",
                "Raster frames require API vision or human review",
            );
            return Ok(());
        }
        Some(kind @ (FileKind::Docx | FileKind::Pptx | FileKind::Xlsx)) => {
            document.summary = kind.upload_kind().map(summary);
            document.observations = crate::office::observe(bytes, receipt).observations;
            return Ok(());
        }
        Some(kind @ (FileKind::LegacyOffice | FileKind::EncryptedOffice | FileKind::Heic)) => {
            document.summary = Some(summary(match kind {
                FileKind::LegacyOffice => "legacy_office",
                FileKind::EncryptedOffice => "encrypted_office",
                _ => "heic",
            }));
            pending(
                &mut document.observations,
                "format_unavailable",
                "Recognized format requires an unavailable reader, decoder, or authorization",
            );
            return Ok(());
        }
        _ => {}
    }
    let Some(text) = decode_text_file(bytes) else {
        pending(
            &mut document.observations,
            "unsupported_format",
            "No native reader resolved this source",
        );
        return Ok(());
    };
    let leading = text.trim_start();
    if suffix == "jsonl" {
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            serde_json::from_str::<&RawValue>(line)?;
        }
        document.summary = Some(summary("jsonl"));
        lines(&text, "jsonl_lexemes", receipt, &mut document.observations);
    } else if suffix == "json"
        || ((leading.starts_with('{') || leading.starts_with('['))
            && serde_json::from_str::<&RawValue>(&text).is_ok())
    {
        serde_json::from_str::<&RawValue>(&text)?;
        document.summary = Some(summary("json"));
        lines(&text, "json_lexemes", receipt, &mut document.observations);
    } else if matches!(suffix.as_str(), "html" | "htm")
        || leading
            .get(..14)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("<!doctype html"))
    {
        document.summary = Some(summary("html"));
        let visible = ocr_intake::text::html_to_text(&text);
        lines(
            &visible,
            "html_text_preview",
            receipt,
            &mut document.observations,
        );
        pending(
            &mut document.observations,
            "html_coverage_unverified",
            "Inert text preview does not certify the rendered document",
        );
    } else if suffix == "xml" || leading.starts_with("<?xml") {
        document.summary = Some(summary("xml"));
        let mut retaining = true;
        crate::readers::walk_xml(bytes, |_, path, start, end, text| {
            if retaining && !text.trim().is_empty() {
                retaining = document
                    .observations
                    .push(
                        receipt,
                        text.to_owned(),
                        Locator::XmlText {
                            path: path.to_vec(),
                            xml_start: start,
                            xml_end: end,
                        },
                    )
                    .is_some();
            }
            Ok(())
        })?;
    } else {
        let delimiter = match suffix.as_str() {
            "csv" => Some(b','),
            "tsv" => Some(b'\t'),
            _ => match guessed {
                Some(FileKind::Csv { delimiter }) => Some(delimiter),
                _ => None,
            },
        };
        if let Some(delimiter) = delimiter {
            let format = match delimiter {
                b'\t' => "tsv",
                b',' => "csv",
                _ => "delimited_text",
            };
            document.summary = Some(summary(format));
            cells(&text, delimiter, receipt, &mut document.observations)?;
        } else {
            document.summary = Some(summary(if matches!(suffix.as_str(), "md" | "markdown") {
                "markdown"
            } else {
                "text"
            }));
            lines(&text, "decoded_text", receipt, &mut document.observations);
        }
    }
    Ok(())
}

fn cells(
    text: &str,
    delimiter: u8,
    receipt: &Receipt,
    observations: &mut Observations,
) -> Result<()> {
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .delimiter(delimiter)
        .from_reader(text.as_bytes());
    for (row, record) in reader.records().enumerate() {
        let record = record.map_err(|error| RunError::Invalid(error.to_string()))?;
        for (column, value) in record.iter().enumerate() {
            if !value.trim().is_empty()
                && observations
                    .push(
                        receipt,
                        value.to_owned(),
                        Locator::CsvCell {
                            row: row as u64 + 1,
                            column: column + 1,
                        },
                    )
                    .is_none()
            {
                return Ok(());
            }
        }
    }
    Ok(())
}

fn lines(text: &str, view: &str, receipt: &Receipt, observations: &mut Observations) {
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let mut start = 0;
        while start < line.len() {
            let mut end = (start + MAX_BLOCK_BYTES).min(line.len());
            while !line.is_char_boundary(end) {
                end -= 1;
            }
            if observations
                .push(
                    receipt,
                    line[start..end].to_owned(),
                    Locator::TextFragment {
                        view: view.into(),
                        line: index as u64 + 1,
                        byte_start: start,
                        byte_end: end,
                    },
                )
                .is_none()
            {
                return;
            }
            start = end;
        }
    }
}

fn pending(observations: &mut Observations, code: &str, detail: impl Into<String>) {
    observations.pending = true;
    observations
        .findings
        .push(Finding::new(code, detail).at(Locator::Source));
}

fn summary(format: &str) -> DocumentObservation {
    DocumentObservation {
        format: format.into(),
        ..DocumentObservation::default()
    }
}

fn format_id(receipt: &Receipt) -> &'static str {
    match receipt.source.as_ref().map(|source| source.format) {
        Some(SourceFormat::Pdf) => "pdf",
        Some(SourceFormat::Zip) => "zip",
        Some(SourceFormat::Eml) => "eml",
        Some(SourceFormat::Msg) => "msg",
        Some(SourceFormat::Mbox) => "mbox",
        Some(SourceFormat::Tar) => "tar",
        Some(SourceFormat::TarGz) => "tar_gz",
        Some(SourceFormat::TarXz) => "tar_xz",
        Some(SourceFormat::TarBz2) => "tar_bz2",
        Some(SourceFormat::SevenZip) => "7z",
        _ => "unknown",
    }
}
