//! Capability and evidence boundary for native readers.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use ocr_intake::{FileKind, IntakeOptions, Limits, intake_file, sniff, text::decode_text_file};
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json, value::RawValue};
use wellfriendpdf_engine::{ContentEngine, text::TextSemanticOptions};

use crate::adapters::Document;
use crate::contracts::{Finding, Locator, Receipt, SourceFormat};
use crate::runtime::check_page_limit;
use crate::store::Result;
use crate::{RunError, Workspace};

const MAX_STRUCTURED_BYTES: u64 = 4 << 20;
const MAX_PREVIEW_BYTES: u64 = 16 << 20;
const MAX_FACT_BYTES: usize = 4096;

#[derive(Serialize)]
pub struct Inventory {
    pub occurrence: u64,
    pub format: String,
    pub source_sha256: String,
    pub bytes: u64,
    pub capabilities: &'static [&'static str],
    pub observed: Value,
    pub provisional: bool,
}

/// The host supplies a password only in memory. An inventory exposes
/// observations without declaring document coverage or accepting a field.
pub fn inventory(
    workspace: &Workspace,
    occurrence: u64,
    after: u64,
    limit: usize,
    password: Option<&[u8]>,
) -> Result<Inventory> {
    check_page_limit(limit)?;
    let (receipt, path) = workspace.open_source(occurrence)?;
    let source = receipt.source.as_ref().expect("stored source is available");
    let (format, capabilities, observed): (String, &'static [&'static str], Value) = match source
        .format
    {
        SourceFormat::Pdf => (
            "pdf".into(),
            &[
                "page_inventory",
                "native_words",
                "original_pdf_geometry",
                "raster",
            ],
            pdf(&path, after, limit, password)?,
        ),
        SourceFormat::Zip => (
            "zip".into(),
            &["ordinal_inventory"],
            serde_json::to_value(crate::zipmeta::inventory(File::open(&path)?, after, limit)?)?,
        ),
        SourceFormat::Eml
        | SourceFormat::Msg
        | SourceFormat::Mbox
        | SourceFormat::Tar
        | SourceFormat::TarGz
        | SourceFormat::TarXz
        | SourceFormat::TarBz2
        | SourceFormat::SevenZip => (
            match source.format {
                SourceFormat::Eml => "eml",
                SourceFormat::Msg => "msg",
                SourceFormat::Mbox => "mbox",
                SourceFormat::Tar => "tar",
                SourceFormat::TarXz => "tar_xz",
                SourceFormat::TarBz2 => "tar_bz2",
                SourceFormat::SevenZip => "7z",
                _ => "tar_gz",
            }
            .into(),
            &["registered_children"],
            json!({
                "receipts": workspace.receipts()?.into_iter().filter(|item| {
                    item.occurrence > after && item.parent.as_ref().is_some_and(|parent| parent.occurrence == occurrence)
                }).take(limit).collect::<Vec<_>>(),
                "contents_authenticated": false,
            }),
        ),
        SourceFormat::Other => other(&path, &receipt, after, limit)?,
    };
    Ok(Inventory {
        occurrence,
        format,
        source_sha256: source.sha256.clone(),
        bytes: source.bytes,
        capabilities,
        observed,
        provisional: true,
    })
}

pub(crate) fn extension(receipt: &Receipt) -> String {
    Path::new(&receipt.name)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn pdf(path: &Path, after: u64, limit: usize, password: Option<&[u8]>) -> Result<Value> {
    let engine = match password {
        Some(password) => ContentEngine::open_path_with_password(path, password).map_err(pdf_error),
        None => crate::adapters::open_analysis_pdf(path),
    }?;
    let count = engine.page_count().map_err(pdf_error)?;
    if after > count as u64 {
        return Err(RunError::Invalid(
            "page cursor is beyond the PDF inventory".into(),
        ));
    }
    let options = TextSemanticOptions {
        include_structure: false,
        include_chars: false,
        prefer_actual_text: false,
        max_chunks_per_page: 4_096,
        max_chars_per_page: 32_768,
        ..TextSemanticOptions::visible_text()
    };
    let end = count.min(after as usize + limit.min(16));
    let mut units = Vec::new();
    for page in after as usize + 1..=end {
        let observation = (|| {
            let layout = engine.extract_text_semantic_model(&[page], options)?;
            let images = engine.find_page_images(page)?;
            Ok::<_, wellfriendpdf_engine::WellfriendError>((layout, images.len()))
        })();
        match observation {
            Ok((layout, images)) => {
                let Some(page_layout) = layout.pages.first() else {
                    units.push(json!({"page":page,"status":"missing_page"}));
                    continue;
                };
                let mut lines = page_layout
                    .blocks
                    .iter()
                    .flat_map(|block| block.lines.iter());
                let sample: Vec<_> = lines
                    .by_ref()
                    .take(64)
                    .map(|line| {
                        json!({
                            "text": truncate(&line.text),
                            "bounds": [line.quad.x0, line.quad.y0, line.quad.x1, line.quad.y1]
                        })
                    })
                    .collect();
                units.push(json!({
                    "page":page, "frame":"pdf_user_space", "bounds":page_layout.page_box,
                    "native_lines":sample, "more_lines":lines.next().is_some(), "image_resources":images,
                    "needs_review": images != 0 || page_layout.counters.words == 0,
                    "diagnostics":page_layout.diagnostics
                }));
            }
            Err(error) => units
                .push(json!({"page":page,"status":"page_unavailable","detail":error.to_string()})),
        }
    }
    let metrics = engine.document().reader().source_metrics();
    Ok(
        json!({ "pages":count, "units":units, "next":(end < count).then_some(end), "source_metrics":metrics }),
    )
}

fn pdf_error(error: impl fmt::Display) -> RunError {
    RunError::Invalid(format!("PDF inventory could not open the source: {error}"))
}

type Preview = (String, &'static [&'static str], Value);

fn other(path: &Path, receipt: &Receipt, after: u64, limit: usize) -> Result<Preview> {
    let suffix = extension(receipt);
    if crate::native_office::applies(path, &suffix) {
        let document = crate::document_analysis::observe(path, receipt);
        let observed = document.observations;
        let end = (after as usize)
            .saturating_add(limit)
            .min(observed.blocks.len());
        return Ok((
            document.summary.map_or(suffix, |summary| summary.format),
            &["native_office_locators"],
            json!({
                "findings": observed.findings,
                "next": (end < observed.blocks.len()).then_some(end),
                "blocks": observed.blocks.into_iter().skip(after as usize).take(limit).collect::<Vec<_>>(),
            }),
        ));
    }
    if receipt
        .source
        .as_ref()
        .is_some_and(|source| source.bytes > MAX_PREVIEW_BYTES)
    {
        return Ok((suffix, &[], json!({"reason":"preview_byte_limit"})));
    }
    let bytes = fs::read(path)?;
    let guessed = sniff(&bytes);
    if let Some(format) = guessed
        .filter(|kind| matches!(kind, FileKind::Docx | FileKind::Xlsx | FileKind::Pptx))
        .and_then(FileKind::upload_kind)
    {
        let observed = crate::office::observe(&bytes, receipt).observations;
        let end = (after as usize)
            .saturating_add(limit)
            .min(observed.blocks.len());
        return Ok((
            format.into(),
            &["native_office_locators"],
            json!({
                "findings": observed.findings,
                "next": (end < observed.blocks.len()).then_some(end),
                "blocks": observed.blocks.into_iter().skip(after as usize).take(limit).collect::<Vec<_>>(),
            }),
        ));
    }
    match guessed {
        Some(FileKind::Image(format)) => {
            let info = raster_info(&bytes)?;
            return Ok((
                format!("{format:?}").to_ascii_lowercase(),
                &["raster_inventory"],
                info,
            ));
        }
        Some(FileKind::EncryptedOffice | FileKind::LegacyOffice | FileKind::Heic) => {
            return Ok((
                suffix,
                &[],
                json!({"reason":"unsupported_or_encrypted_format"}),
            ));
        }
        Some(FileKind::Msg) => {
            return preview_intake(&bytes, receipt, after, limit);
        }
        _ => {}
    }
    if matches!(suffix.as_str(), "txt" | "md" | "json" | "jsonl") {
        let observed = crate::document_analysis::observe(path, receipt).observations;
        return Ok((
            suffix,
            &["native_text_observations"],
            json!({
                "findings": observed.findings,
                "blocks": observed.blocks.into_iter().skip(after as usize).take(limit).collect::<Vec<_>>(),
            }),
        ));
    }
    if matches!(suffix.as_str(), "csv" | "tsv") {
        let delimiter = if suffix == "tsv" { b'\t' } else { b',' };
        let mut reader = csv::ReaderBuilder::new()
            .delimiter(delimiter)
            .has_headers(false)
            .flexible(true)
            .from_reader(&bytes[..]);
        let mut rows = Vec::new();
        for (index, row) in reader
            .records()
            .enumerate()
            .skip(after as usize)
            .take(limit.min(16))
        {
            let row = row.map_err(|error| RunError::Invalid(error.to_string()))?;
            rows.push(json!({"row": index + 1, "values": row.iter().take(64).map(truncate).collect::<Vec<_>>() }));
        }
        return Ok((suffix, &["delimited_rows"], json!({"rows":rows})));
    }
    if matches!(suffix.as_str(), "htm" | "html") {
        let text = decode_text_file(&bytes)
            .ok_or_else(|| RunError::Invalid("HTML encoding did not resolve".into()))?;
        let text = ocr_intake::text::html_to_text(&text);
        return Ok((
            suffix,
            &["inert_text_preview"],
            text_preview(&text, after, limit),
        ));
    }
    if suffix == "xml" {
        return Ok((
            suffix,
            &["xml_text_observations"],
            xml_preview(&bytes, after, limit)?,
        ));
    }
    Ok((suffix, &[], json!({"reason":"no_qualified_reader"})))
}

fn xml_preview(bytes: &[u8], after: u64, limit: usize) -> Result<Value> {
    let mut text = Vec::new();
    let ordinal = walk_xml(bytes, |ordinal, path, start, end, value| {
        if ordinal > after && text.len() < limit.min(64) {
            text.push(json!({ "ordinal":ordinal, "byte_start":start,
                "byte_end":end, "qualified_name_path":path, "text":truncate(value) }));
        }
        Ok(())
    })?;
    Ok(json!({ "units":text, "text_events":ordinal, "observation_only":true }))
}

pub(crate) fn walk_xml(
    bytes: &[u8],
    mut observe: impl FnMut(u64, &[String], u64, u64, &str) -> Result<()>,
) -> Result<u64> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_reader(bytes);
    let mut path = Vec::<String>::new();
    let mut root_seen = false;
    let mut ordinal = 0_u64;
    loop {
        let offset = reader.buffer_position();
        match reader
            .read_event()
            .map_err(|error| RunError::Invalid(error.to_string()))?
        {
            event @ (Event::Start(_) | Event::Empty(_)) => {
                if path.is_empty() && std::mem::replace(&mut root_seen, true) {
                    return Err(RunError::Invalid(
                        "XML contains multiple root elements".into(),
                    ));
                }
                let Event::Start(element) = event else {
                    continue;
                };
                let name = element.name().into_inner();
                if name.len() > 256
                    || path.len() >= 64
                    || path.iter().map(String::len).sum::<usize>() + name.len() > 2048
                {
                    return Err(RunError::Invalid(
                        "XML name or nesting limit exceeded".into(),
                    ));
                }
                path.push(name.to_owned());
            }
            Event::End(_) => {
                if path.pop().is_none() {
                    return Err(RunError::Invalid("XML has an unmatched end tag".into()));
                }
            }
            Event::Text(value) => {
                let value = value.as_ref();
                if !path.is_empty() {
                    ordinal += 1;
                    observe(ordinal, &path, offset, reader.buffer_position(), value)?;
                } else if !value.trim().is_empty() {
                    return Err(RunError::Invalid(
                        "XML has text outside its root element".into(),
                    ));
                }
            }
            Event::CData(value) if !path.is_empty() => {
                ordinal += 1;
                observe(
                    ordinal,
                    &path,
                    offset,
                    reader.buffer_position(),
                    value.as_ref(),
                )?;
            }
            Event::GeneralRef(value) if !path.is_empty() => {
                let character = match value.as_ref() {
                    "amp" => '&',
                    "lt" => '<',
                    "gt" => '>',
                    "apos" => '\'',
                    "quot" => '"',
                    _ => value
                        .resolve_char_ref()
                        .map_err(|error| RunError::Invalid(error.to_string()))?
                        .ok_or_else(|| {
                            RunError::Invalid("XML entity is outside the reader profile".into())
                        })?,
                };
                ordinal += 1;
                observe(
                    ordinal,
                    &path,
                    offset,
                    reader.buffer_position(),
                    character.encode_utf8(&mut [0; 4]),
                )?;
            }
            Event::DocType(_) | Event::GeneralRef(_) | Event::CData(_) => {
                return Err(RunError::Invalid(
                    "XML DTD or markup outside the root element is outside the reader profile"
                        .into(),
                ));
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !root_seen || !path.is_empty() {
        return Err(RunError::Invalid("XML has no complete root element".into()));
    }
    Ok(ordinal)
}

fn text_preview(text: &str, after: u64, limit: usize) -> Value {
    let lines: Vec<_> = text
        .lines()
        .enumerate()
        .skip(after as usize)
        .take(limit.min(16))
        .map(|(index, line)| json!({"line":index + 1, "text":truncate(line)}))
        .collect();
    json!({ "lines":lines, "observation_only":true })
}

fn preview_intake(bytes: &[u8], receipt: &Receipt, after: u64, limit: usize) -> Result<Preview> {
    let options = IntakeOptions {
        render_pdf_pages: false,
        limits: Limits {
            max_pages: 48,
            max_archive_bytes: 24 << 20,
            max_pixels: 4_000_000,
            ..Limits::default()
        },
        ..IntakeOptions::default()
    };
    let input = intake_file(&receipt.name, bytes, &options)
        .map_err(|error| RunError::Invalid(error.to_string()))?;
    let units: Vec<_> = input
        .units
        .into_iter()
        .skip(after as usize)
        .take(limit.min(12))
        .map(|unit| {
            let indexed = unit.cells.map(|cells| {
                cells
                    .into_iter()
                    .take(24)
                    .map(|row| {
                        row.iter()
                            .take(24)
                            .map(|cell| truncate(cell).to_owned())
                            .collect::<Vec<_>>()
                    })
                    .collect::<Vec<_>>()
            });
            let words = unit.native_words.map(|words| {
                words
                    .into_iter()
                    .take(96)
                    .map(|word| truncate(&word.text).to_owned())
                    .collect::<Vec<_>>()
            });
            json!({ "unit":unit.page_no, "native_words":words, "cached_cells":indexed,
            "recognition_required":unit.image.is_some(), "member":unit.source.path_in_archive,
            "native_index":unit.source.page_in_file, "verified_native_locator":false })
        })
        .collect();
    let rejected: Vec<_> = input.rejected.into_iter().take(48).map(|entry| {
        json!({"code":entry.code,"detail":entry.detail,"member":entry.path_in_archive,"page":entry.page_in_file})
    }).collect();
    Ok((
        extension(receipt),
        &["native_preview"],
        json!({ "units":units, "rejected":rejected }),
    ))
}

fn raster_info(bytes: &[u8]) -> Result<Value> {
    let info = ocr_raster::image_info_with_cap(bytes, 60_000_000)
        .map_err(|error| RunError::Invalid(error.to_string()))?;
    Ok(
        json!({ "width": info.width, "height": info.height, "frames": info.frames, "recognition_required": true }),
    )
}

fn truncate(text: &str) -> &str {
    if text.len() <= MAX_FACT_BYTES {
        return text;
    }
    let mut end = MAX_FACT_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

pub(crate) fn structured(path: &Path, receipt: &Receipt, format: &str) -> Document {
    let mut document = Document::default();
    match read_structured(path, receipt, format, &mut document) {
        Ok(()) => document,
        Err(error) => {
            document.observations.pending = true;
            document.observations.findings.push(
                Finding::new("structured_read_failed", error.to_string()).at(Locator::Source),
            );
            document
        }
    }
}

fn read_structured(
    path: &Path,
    receipt: &Receipt,
    format: &str,
    document: &mut Document,
) -> Result<()> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_STRUCTURED_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_STRUCTURED_BYTES {
        return Err(RunError::Invalid(
            "structured document exceeds 4 MiB".into(),
        ));
    }
    let text = decode_text_file(&bytes)
        .ok_or_else(|| RunError::Invalid("unsupported or ambiguous text encoding".into()))?;
    if format == "json" {
        json_fields(serde_json::from_str(&text)?, None, receipt, document)?;
    } else if format == "jsonl" {
        for (index, line) in text.lines().enumerate() {
            if !line.trim().is_empty() {
                json_fields(
                    serde_json::from_str(line)?,
                    Some(index as u64 + 1),
                    receipt,
                    document,
                )?;
            }
        }
    } else {
        for (index, line) in text.lines().enumerate() {
            let locator = Locator::TextLine {
                line: index as u64 + 1,
            };
            if line.trim().is_empty() {
                continue;
            }
            let Some((label, tail)) = line.split_once(':') else {
                return Err(RunError::Invalid(format!(
                    "line {} does not follow the label/value profile",
                    index + 1
                )));
            };
            let start = line.len() - tail.len() + (tail.len() - tail.trim_start().len());
            let end = start + tail.trim().len();
            record_field(
                document,
                receipt,
                label.trim(),
                line.into(),
                start,
                end,
                locator,
            )?;
        }
    }
    Ok(())
}

fn json_fields(
    fields: JsonFields,
    line: Option<u64>,
    receipt: &Receipt,
    document: &mut Document,
) -> Result<()> {
    for (key, raw) in fields.0 {
        let pointer = format!("/{}", key.replace('~', "~0").replace('/', "~1"));
        let text = raw.get();
        if text.starts_with('[') && key.eq_ignore_ascii_case("line") {
            for (index, item) in serde_json::from_str::<Vec<Box<RawValue>>>(text)?
                .into_iter()
                .enumerate()
            {
                json_field(
                    document,
                    receipt,
                    &key,
                    item.get(),
                    Locator::JsonValue {
                        line,
                        pointer: format!("{pointer}/{index}"),
                    },
                )?;
            }
        } else {
            json_field(
                document,
                receipt,
                &key,
                text,
                Locator::JsonValue { line, pointer },
            )?;
        }
    }
    Ok(())
}

fn json_field(
    document: &mut Document,
    receipt: &Receipt,
    key: &str,
    raw: &str,
    locator: Locator,
) -> Result<()> {
    let text = if raw.starts_with('"') {
        serde_json::from_str(raw)?
    } else if raw
        .bytes()
        .next()
        .is_some_and(|byte| byte == b'-' || byte.is_ascii_digit())
    {
        raw.to_owned()
    } else {
        return Err(RunError::Invalid(
            "invoice JSON fields require strings or exact numeric tokens".into(),
        ));
    };
    let end = text.len();
    record_field(document, receipt, key, text, 0, end, locator)
}

fn record_field(
    document: &mut Document,
    receipt: &Receipt,
    label: &str,
    text: String,
    start: usize,
    end: usize,
    locator: Locator,
) -> Result<()> {
    let block = document
        .observations
        .push(receipt, text, locator.clone())
        .ok_or_else(|| RunError::Invalid("structured evidence exceeds native limits".into()))?;
    if let Some(value) = document.observations.value(block, start, end) {
        document.field(label, value);
    } else {
        document.observations.findings.push(
            Finding::new("empty_field", format!("No readable value for {label}")).at(locator),
        );
    }
    Ok(())
}

struct JsonFields(BTreeMap<String, Box<RawValue>>);

impl<'de> Deserialize<'de> for JsonFields {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct Fields;
        impl<'de> Visitor<'de> for Fields {
            type Value = JsonFields;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("one object containing unique invoice field labels")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut values = BTreeMap::new();
                let mut keys = BTreeSet::new();
                while let Some((key, value)) = map.next_entry::<String, Box<RawValue>>()? {
                    if key.is_empty()
                        || key.len() > 96
                        || values.len() >= 128
                        || !keys.insert(key.to_ascii_lowercase())
                    {
                        return Err(serde::de::Error::custom(
                            "duplicate, over-limit, or invalid invoice JSON key",
                        ));
                    }
                    values.insert(key, value);
                }
                Ok(JsonFields(values))
            }
        }
        deserializer.deserialize_map(Fields)
    }
}
