//! Fill named Word placeholders and PDF fields in caller-supplied layouts.

use quick_xml::{
    NsReader, Writer,
    events::{BytesText, Event},
    name::ResolveResult,
};
use std::collections::BTreeMap;
use std::io::{self, Cursor, Read, Write};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

use crate::extraction::{self, Format, Results};
use crate::store::Result;
use crate::{RunError, Workspace};

pub enum Target {
    Record { occurrence: u64, index: usize },
    WorkflowRow { index: usize },
}

pub fn word(
    workspace: &Workspace,
    job: &str,
    revision: u64,
    occurrence: u64,
    record: usize,
    template: &[u8],
) -> Result<Vec<u8>> {
    word_target(
        workspace,
        job,
        revision,
        Target::Record {
            occurrence,
            index: record,
        },
        template,
    )
}

pub fn word_target(
    workspace: &Workspace,
    job: &str,
    revision: u64,
    target: Target,
    template: &[u8],
) -> Result<Vec<u8>> {
    let values = values(workspace, job, revision, target)?;
    fill(
        template,
        &values
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect(),
    )
}

fn values(
    workspace: &Workspace,
    job: &str,
    revision: u64,
    target: Target,
) -> Result<BTreeMap<String, String>> {
    let result: Results = serde_json::from_reader(extraction::artifact_at(
        workspace,
        job,
        revision,
        Format::Json.name(),
    )?)?;
    let absent = || invalid("fill target does not exist in the selected export revision");
    match target {
        Target::Record { occurrence, index } => {
            let source = result
                .sources
                .iter()
                .find(|source| source.occurrence == occurrence)
                .ok_or_else(absent)?;
            let record = source.records.get(index).ok_or_else(absent)?;
            if !source.document_scope_resolved(record.logical_document) {
                return Err(RunError::Conflict("document scope must be reviewed before filling a template".into()));
            }
            let allow_unreviewed = source.allows_unreviewed_fields() && !record.needs_source_review();
            Ok(record
                .fields
                .iter()
                .filter(|(name, value)| {
                    source.field_review_accepted(index, record, name, value)
                        || (allow_unreviewed && matches!(value.evidence, extraction::Citation::Native { .. }))
                })
                .map(|(name, field)| (name.clone(), field.value.clone()))
                .collect())
        }
        Target::WorkflowRow { index } => {
            let row = result
                .workflow_result
                .as_ref()
                .and_then(|workflow| workflow.rows().get(index))
                .ok_or_else(absent)?;
            Ok(row
                .cells
                .iter()
                .map(|(name, cell)| (name.clone(), cell.value.display()))
                .collect())
        }
    }
}

pub fn pdf(
    workspace: &Workspace,
    job: &str,
    revision: u64,
    target: Target,
    template: &[u8],
) -> Result<Vec<u8>> {
    use wellfriendpdf_engine::{ContentEngine, EditMode, PdfEditor, forms_report, security_report};
    if template.len() > 16 << 20 || !template.starts_with(b"%PDF-") {
        return Err(invalid("PDF template exceeds its input profile"));
    }
    let fields = values(workspace, job, revision, target)?;
    let template = template.to_vec();
    let engine = ContentEngine::open_bytes(template.clone()).map_err(pdf_error)?;
    let page_count = engine.page_count().map_err(pdf_error)?;
    if !(1..=64).contains(&page_count) || engine.document().reader().object_ids().len() > 8192 {
        return Err(invalid("PDF template exceeds its page or object limit"));
    }
    let security = security_report(&engine).map_err(pdf_error)?;
    if security.encrypted
        || !security.signatures.is_empty()
        || security.risky_content.risky_total() != 0
    {
        return Err(invalid(
            "PDF template must be unsigned, unencrypted and inert",
        ));
    }
    let form = forms_report(&engine).map_err(pdf_error)?;
    if !form.has_acroform
        || form.xfa.present
        || form.calculation_order_len != 0
        || form.fields.len() > 512
    {
        return Err(invalid("PDF template requires a bounded static AcroForm"));
    }
    let mut updates = BTreeMap::new();
    for field in form.fields {
        let Some(id) = field.full_name.strip_prefix("doxray.") else {
            continue;
        };
        let value = fields
            .get(id)
            .ok_or_else(|| invalid("a PDF placeholder has no resolved value"))?;
        if field.field_type != "text"
            || field.is_signature
            || field.has_javascript
            || field.flags.unwrap_or(0) & (1 | (1 << 12) | (1 << 13) | (1 << 24) | (1 << 25)) != 0
            || !value.bytes().all(|byte| (32..=126).contains(&byte))
            || field.widgets.is_empty()
            || field.widgets.iter().any(|widget| {
                widget
                    .page
                    .is_none_or(|page| !(1..=page_count).contains(&page))
                    || widget.rect.is_none_or(|[x0, y0, x1, y1]| {
                        let height = (y1 - y0).abs();
                        let width = (x1 - x0).abs();
                        let font = (height * 0.45).clamp(8.0, 14.0);
                        !width.is_finite()
                            || !height.is_finite()
                            || width < 6.0 + value.len() as f64 * font
                            || height < font + 4.0
                    })
            })
        {
            return Err(invalid(
                "PDF placeholder is not a writable single-line text field or its value does not fit",
            ));
        }
        if updates.insert(field.full_name, value).is_some() {
            return Err(invalid("PDF placeholder name is ambiguous"));
        }
    }
    if updates.is_empty() {
        return Err(invalid(
            "no resolved AcroForm fields named doxray.<field_id>",
        ));
    }
    let mut editor = PdfEditor::open_bytes(template).map_err(pdf_error)?;
    for (name, value) in &updates {
        editor.set_form_text(name.as_str(), value.as_str());
    }
    let output = editor
        .save_to_bytes(EditMode::FullRewrite)
        .map_err(pdf_error)?;
    if output.len() > 32 << 20 {
        return Err(invalid("filled PDF exceeds its output budget"));
    }
    let written = ContentEngine::open_bytes(output.clone()).map_err(pdf_error)?;
    let written = forms_report(&written).map_err(pdf_error)?;
    for (name, expected) in updates {
        if !written.fields.iter().any(|field| {
            field.full_name == name
                && field.value.as_deref() == Some(expected.as_str())
                && field.widgets.iter().all(|widget| widget.has_appearance)
        }) {
            return Err(invalid(
                "filled PDF field did not resolve to its expected value and appearance",
            ));
        }
    }
    Ok(output)
}

fn pdf_error(error: impl std::fmt::Display) -> RunError {
    RunError::Invalid(format!("PDF form could not be read or filled: {error}"))
}

fn fill(template: &[u8], fields: &BTreeMap<&str, &str>) -> Result<Vec<u8>> {
    const CAP: u64 = 16 << 20;
    if template.len() as u64 > CAP {
        return Err(invalid("Word template exceeds the input limit"));
    }
    let mut source = ZipArchive::new(Cursor::new(template)).map_err(io::Error::other)?;
    if source.len() > 256
        || source.has_duplicate_names()
        || source.has_overlapping_entries().map_err(io::Error::other)?
        || source.index_for_name("word/document.xml").is_none()
        || source.index_for_name("[Content_Types].xml").is_none()
    {
        return Err(invalid("invalid or ambiguous Word template package"));
    }
    let mut output = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let mut expanded = 0;
    let mut replaced = 0;
    for index in 0..source.len() {
        let entry = source.by_index(index).map_err(io::Error::other)?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().map_err(io::Error::other)?.into_owned();
        let lower = name.to_ascii_lowercase();
        if entry.enclosed_name().is_none()
            || entry.encrypted()
            || entry
                .unix_mode()
                .is_some_and(|mode| mode & 0o170000 == 0o120000)
            || lower.contains("vba")
            || lower.starts_with("word/embeddings/")
            || lower.starts_with("word/activex/")
        {
            return Err(invalid(
                "template contains active, encrypted, or unsafe package members",
            ));
        }
        expanded += entry.size().min(CAP + 1);
        if expanded > CAP {
            return Err(invalid("expanded Word template exceeds its byte budget"));
        }
        let mut bytes = Vec::new();
        let size = entry.size();
        entry.take(size + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != size {
            return Err(invalid("template member length mismatch"));
        }
        if name.ends_with(".rels") || name == "[Content_Types].xml" {
            check_metadata(&bytes, name.ends_with(".rels"))?;
        }
        let is_story = name == "word/document.xml"
            || (name.ends_with(".xml")
                && (name.starts_with("word/header") || name.starts_with("word/footer")));
        if is_story {
            bytes = fill_story(&bytes, fields, &mut replaced)?;
        }
        output
            .start_file(&name, options)
            .map_err(io::Error::other)?;
        output.write_all(&bytes)?;
    }
    if replaced == 0 {
        return Err(invalid(
            "no placeholders resolved; place each {{field_id}} in one Word text run",
        ));
    }
    Ok(output.finish().map_err(io::Error::other)?.into_inner())
}

fn check_metadata(bytes: &[u8], relationships: bool) -> Result<()> {
    let mut reader = quick_xml::Reader::from_reader(bytes);
    loop {
        match reader.read_event().map_err(io::Error::other)? {
            Event::Start(event) | Event::Empty(event) => {
                for attr in event.attributes() {
                    let attr = attr.map_err(io::Error::other)?;
                    let value = attr
                        .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                        .map_err(io::Error::other)?;
                    if (relationships
                        && attr.key.as_ref() == "TargetMode"
                        && value.eq_ignore_ascii_case("external"))
                        || (!relationships
                            && attr.key.as_ref() == "ContentType"
                            && value.to_ascii_lowercase().contains("macroenabled"))
                    {
                        return Err(invalid(
                            "Word templates must not contain external relationships or macro content",
                        ));
                    }
                }
            }
            Event::DocType(_) => return Err(invalid("template XML cannot contain a DTD")),
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(())
}

fn fill_story(
    bytes: &[u8],
    fields: &BTreeMap<&str, &str>,
    replaced: &mut usize,
) -> Result<Vec<u8>> {
    let mut reader = NsReader::from_reader(bytes);
    let mut output = Writer::new(Vec::with_capacity(bytes.len()));
    let mut in_text = false;
    loop {
        let (namespace, event) = reader.read_resolved_event().map_err(io::Error::other)?;
        let word = matches!(namespace, ResolveResult::Bound(ns) if ns.as_ref() == "http://schemas.openxmlformats.org/wordprocessingml/2006/main");
        match &event {
            Event::Start(element) if word && element.local_name().as_ref() == "t" => in_text = true,
            Event::End(element) if word && element.local_name().as_ref() == "t" => in_text = false,
            Event::Start(element) | Event::Empty(element)
                if word
                    && matches!(
                        element.local_name().as_ref(),
                        "fldSimple" | "instrText" | "object" | "altChunk"
                    ) =>
            {
                return Err(invalid(
                    "Word template contains executable fields or embedded objects",
                ));
            }
            Event::Text(text) if in_text => {
                let text = text.as_ref();
                if let Some(field) = text
                    .strip_prefix("{{")
                    .and_then(|text| text.strip_suffix("}}"))
                {
                    let value = fields
                        .get(field)
                        .ok_or_else(|| invalid("a Word placeholder has no resolved field value"))?;
                    let value: String = value
                        .chars()
                        .map(|ch| {
                            if ch.is_control() || matches!(ch, '\u{fffe}' | '\u{ffff}') {
                                ' '
                            } else {
                                ch
                            }
                        })
                        .collect();
                    output.write_event(Event::Text(BytesText::new(&value)))?;
                    *replaced += 1;
                    if *replaced > 512 {
                        return Err(invalid("Word template placeholder limit exceeded"));
                    }
                    continue;
                }
            }
            Event::DocType(_) => return Err(invalid("template XML cannot contain a DTD")),
            Event::Eof => break,
            _ => {}
        }
        output.write_event(event)?;
    }
    Ok(output.into_inner())
}

fn invalid(message: &str) -> RunError {
    RunError::Invalid(message.into())
}
