use std::io::{self, Cursor, Write};

use wellfriendpdf_engine::authoring::{PageSize, PdfBuilder, StandardFont, TextStyle};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

use crate::contracts::{Disposition, Report, Workflow};

pub(crate) fn render(report: &Report) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let lines = report_lines(report);
    Ok((word(&lines)?, pdf(&lines, title(report))?))
}

fn title(report: &Report) -> &'static str {
    Workflow::from_id(&report.manifest.workflow).map_or("Doxray document report", Workflow::title)
}

fn report_lines(report: &Report) -> Vec<String> {
    let mut lines = vec![
        title(report).to_owned(),
        format!(
            "Revision {} | {} | input cutoff {}",
            report.revision, report.manifest.workflow, report.manifest.cutoff
        ),
    ];
    let census = &report.census;
    if let Some(invoice) = &report.invoice {
        lines.push(format!(
            "Accepted: {}  Excluded: {}  Pending: {}  Authority: {}  Containers: {}  Superseded: {}",
            census.accepted, census.excluded, census.pending, census.authority, census.containers, census.superseded,
        ));
        lines.push("Verified, matched totals by currency".to_owned());
        if invoice.totals.is_empty() {
            lines.push("No verified amounts".into());
        }
        for amount in &invoice.totals {
            lines.push(format!("{} {}", amount.currency, amount.decimal));
        }
    } else {
        lines.push(format!(
            "Observed: {}  Pending: {}  Excluded: {}  Containers: {}  Superseded: {}",
            census.observed, census.pending, census.excluded, census.containers, census.superseded,
        ));
    }
    for record in &report.records {
        let state = match record.disposition {
            Disposition::Observed => "observed",
            Disposition::Accepted => "accepted",
            Disposition::Excluded => "excluded",
            Disposition::Pending => "pending",
            Disposition::Authority => "authority",
            Disposition::Container => "container",
            Disposition::Superseded => "superseded",
        };
        lines.push(format!("#{} {state} | {}", record.occurrence, record.name));
        if let Some(parent) = &record.parent {
            lines.push(format!("  Parent occurrence: #{}", parent.occurrence));
        }
        if let Some(analysis) = &record.analysis {
            lines.push(format!(
                "  Format: {} | Retained evidence blocks: {}",
                analysis.format, analysis.native_blocks
            ));
            if let Some(count) = analysis.physical_units {
                lines.push(format!("  Physical units: {count}"));
            }
        }
        if let Some(invoice) = &record.invoice {
            if let Some(number) = &invoice.document_id {
                lines.push(format!("  Document: {number}"));
            }
            if let Some(amount) = &invoice.amount {
                lines.push(format!("  Printed: {} {}", amount.currency, amount.decimal));
            }
            if let Some(po) = &invoice.purchase_order {
                lines.push(format!("  PO: {po}"));
            } else if !invoice.purchase_order_candidates.is_empty() {
                lines.push(format!(
                    "  PO candidates: {}",
                    invoice.purchase_order_candidates.join(", ")
                ));
            }
            if let Some(original) = invoice.original_invoice {
                lines.push(format!("  Original invoice occurrence: #{original}"));
            }
        }
        for finding in &record.findings {
            let id = finding.id.as_deref().unwrap_or_default();
            lines.push(format!("  {id} {}: {}", finding.code, finding.detail));
        }
    }
    lines.push(
        "See report.json and evidence.json for source references and exact citations.".into(),
    );
    printable_lines(lines)
}

fn printable_lines(lines: Vec<String>) -> Vec<String> {
    lines
        .into_iter()
        .flat_map(|line| {
            let mut printable = String::with_capacity(line.len());
            for character in line.chars() {
                if character.is_ascii_graphic() || character == ' ' {
                    printable.push(character);
                } else {
                    printable.extend(character.escape_default());
                }
            }
            printable
                .as_bytes()
                .chunks(94)
                .map(|chunk| String::from_utf8(chunk.to_vec()).expect("printable ASCII"))
                .collect::<Vec<_>>()
        })
        .collect()
}

#[cfg(feature = "providers")]
pub(crate) fn extraction_file(
    format: crate::extraction::Format,
    result: &crate::extraction::Results,
) -> crate::store::Result<Vec<u8>> {
    use crate::extraction::Format;
    if format == Format::Json {
        return Ok(serde_json::to_vec_pretty(result)?);
    }
    if format == Format::Jsonl {
        let mut bytes = Vec::new();
        if !result.entities.is_empty() {
            for entity in &result.entities {
                serde_json::to_writer(
                    &mut bytes,
                    &serde_json::json!({"kind":"entity","entity":entity}),
                )?;
                bytes.push(b'\n');
            }
        }
        for source in &result.sources {
            serde_json::to_writer(
                &mut bytes,
                &serde_json::json!({"kind":"source","source":source}),
            )?;
            bytes.push(b'\n');
        }
        for suggestion in &result.match_suggestions {
            serde_json::to_writer(
                &mut bytes,
                &serde_json::json!({"kind":"match_suggestion","suggestion":suggestion}),
            )?;
            bytes.push(b'\n');
        }
        for decision in &result.link_decisions {
            serde_json::to_writer(
                &mut bytes,
                &serde_json::json!({"kind":"link_decision","decision":decision}),
            )?;
            bytes.push(b'\n');
        }
        if let Some(workflow) = &result.workflow_result {
            for (stage, excluded, unresolved) in workflow.exceptions() {
                serde_json::to_writer(
                    &mut bytes,
                    &serde_json::json!({
                        "kind":"workflow_census","stage":stage,"excluded":excluded,"unresolved":unresolved,
                    }),
                )?;
                bytes.push(b'\n');
            }
            for row in workflow.rows() {
                serde_json::to_writer(
                    &mut bytes,
                    &serde_json::json!({"kind":"workflow_row","row":row}),
                )?;
                bytes.push(b'\n');
            }
        }
        return Ok(bytes);
    }
    if matches!(format, Format::Csv | Format::Tsv) {
        return extraction_csv(result, if format == Format::Csv { b',' } else { b'\t' });
    }
    if format == Format::Xlsx {
        use ocr_render::xlsx::{Cell, Sheet, render_sheets};
        let rows = tabular_rows(result)
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|value| Cell::Plain(single_line(&value)))
                    .collect()
            })
            .collect();
        return Ok(render_sheets(&[Sheet {
            name: "Records".into(),
            rows,
            merges: vec![],
            header_rows: 1,
        }]));
    }
    if format == Format::Parquet {
        let mut bytes = Vec::new();
        parquet_table(&mut bytes, result)?;
        return Ok(bytes);
    }
    if format == Format::DocumentZip {
        return document_bundle(result);
    }
    let title = "Doxray provisional field extraction";
    let mut lines = vec![
        title.into(),
        format!("Source report revision: {}", result.revision),
    ];
    if let Some(counts) = crate::extraction::RequiredDataCounts::from_sources(&result.sources) {
        lines.push(format!("Required data: {} verified, {} review required, {} missing",
            counts.verified, counts.review_required, counts.missing));
    }
    let linked = linked_records(result);
    for entity in &result.entities {
        lines.push(format!("Record ID: {}", single_line(&entity.identity)));
        for field in &result.plan.fields {
            let value = match entity.fields.get(&field.id).map(Vec::as_slice) {
                Some([item]) => single_line(&item.value),
                Some(alternatives) => format!(
                    "[conflict: {}]",
                    alternatives
                        .iter()
                        .map(|item| single_line(&item.value))
                        .collect::<Vec<_>>()
                        .join(" | ")
                ),
                None => "[unresolved]".into(),
            };
            lines.push(format!("    {}: {value}", field.label));
        }
    }
    for source in &result.sources {
        lines.push(format!(
            "#{} {}",
            source.occurrence,
            single_line(&source.name)
        ));
        if let Some(status) = source.required_data {
            lines.push(format!("  Required data: {}", status.label()));
        }
        for document in &source.documents {
            let extent = document.pages().map_or_else(
                || "whole source".to_owned(),
                |pages| format!("pages {}–{}", pages.start(), pages.end()),
            );
            lines.push(format!(
                "  Document {}: {extent} ({})",
                document.id, document.status
            ));
        }
        if !source.stitched_rows.is_empty() {
            lines.push(format!(
                "  Review: {} proposed cross-page table row(s); see JSON evidence",
                source.stitched_rows.len()
            ));
        }
        for (index, record) in source.records.iter().enumerate() {
            if linked.contains(&(source.occurrence, index)) {
                continue;
            }
            lines.push(format!(
                "  Candidate {} | batch {}",
                index + 1,
                record.batch
            ));
            for field in &result.plan.fields {
                let value = record
                    .fields
                    .get(&field.id)
                    .map_or("[unresolved]", |value| value.value.as_str());
                lines.push(format!("    {}: {}", field.label, single_line(value)));
            }
        }
        for finding in &source.findings {
            lines.push(format!("  Review: {}", single_line(finding)));
        }
    }
    for suggestion in &result.match_suggestions {
        lines.push(format!(
            "Review possible match: #{} candidate {} and #{} candidate {} | matching: {} | similar: {} | conflicting: {}",
            suggestion.left.0, suggestion.left.1 + 1, suggestion.right.0, suggestion.right.1 + 1,
            suggestion.matching_fields.join(", "), suggestion.similar_fields.join(", "), suggestion.conflicting_fields.join(", "),
        ));
    }
    if let Some(workflow) = &result.workflow_result {
        lines.push("Workflow output".into());
        for (stage, excluded, unresolved) in workflow.exceptions() {
            lines.push(format!(
                "  {stage}: {excluded} excluded, {unresolved} unresolved"
            ));
        }
        for row in workflow.rows() {
            lines.push(
                workflow
                    .columns
                    .iter()
                    .map(|column| {
                        let value = row.cells.get(column).map_or_else(
                            || "[unresolved]".into(),
                            |cell| single_line(&cell.value.display()),
                        );
                        format!("{column}: {value}")
                    })
                    .collect::<Vec<_>>()
                    .join(" | "),
            );
            lines.extend(
                row.findings
                    .iter()
                    .map(|finding| format!("  Workflow review: {finding}")),
            );
        }
    }
    match format {
        Format::Md => Ok(format!(
            "# {title}\n\n{}\n",
            lines[1..]
                .iter()
                .map(|line| format!("    {line}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
        .into_bytes()),
        Format::Txt => Ok(format!("{}\n", lines.join("\n")).into_bytes()),
        Format::Pdf => Ok(extraction_pdf(lines, title)?),
        Format::Docx => Ok(word(&lines)?),
        Format::Html => {
            use std::fmt::Write;
            let mut html = format!(
                "<!doctype html>\n<html lang=\"en\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>{title}</title><main><h1>{title}</h1>\n"
            );
            for line in &lines[1..] {
                let text = line
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;");
                writeln!(&mut html, "<p>{text}</p>").expect("writing to a String cannot fail");
            }
            html.push_str("</main></html>\n");
            Ok(html.into_bytes())
        }
        _ => Err(crate::RunError::Invalid(
            "format requires a separate extraction writer".into(),
        )),
    }
}

#[cfg(feature = "providers")]
fn linked_records(result: &crate::extraction::Results) -> std::collections::BTreeSet<(u64, usize)> {
    result
        .entities
        .iter()
        .flat_map(|entity| entity.members.iter().copied())
        .collect()
}

#[cfg(feature = "providers")]
fn single_line(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_control() || matches!(character, '\u{fffe}' | '\u{ffff}') {
                ' '
            } else {
                character
            }
        })
        .collect()
}

#[cfg(feature = "providers")]
fn extraction_csv(
    result: &crate::extraction::Results,
    delimiter: u8,
) -> crate::store::Result<Vec<u8>> {
    let mut csv = csv::WriterBuilder::new()
        .delimiter(delimiter)
        .from_writer(Vec::new());
    for cells in tabular_rows(result) {
        csv.write_record(cells.iter().map(|cell| {
            if cell.trim_start().starts_with(['=', '+', '-', '@'])
                || cell.starts_with(['\t', '\r', '\n'])
            {
                std::borrow::Cow::Owned(format!("'{cell}").into_bytes())
            } else {
                std::borrow::Cow::Borrowed(cell.as_bytes())
            }
        }))
        .map_err(io::Error::other)?;
    }
    Ok(csv.into_inner().map_err(io::Error::other)?)
}

#[cfg(feature = "providers")]
fn tabular_rows(result: &crate::extraction::Results) -> Vec<Vec<String>> {
    let with_required_data = result.sources.iter().any(|source| source.required_data.is_some());
    if let Some(workflow) = &result.workflow_result {
        let mut header = workflow.columns.clone();
        header.push("doxray_findings".into());
        if with_required_data {
            header.extend(["doxray_record_kind", "doxray_occurrence", "doxray_required_data"].map(str::to_owned));
        }
        let mut rows = vec![header];
        for row in workflow.rows() {
            let mut cells: Vec<_> = workflow
                .columns
                .iter()
                .map(|column| {
                    row.cells
                        .get(column)
                        .map_or_else(String::new, |cell| cell.value.display())
                })
                .collect();
            cells.push(row.findings.join("; "));
            if with_required_data {
                cells.extend(["workflow_row".into(), String::new(), String::new()]);
            }
            rows.push(cells);
        }
        for source in &result.sources {
            if let Some(status) = source.required_data {
                let mut row = vec![String::new(); workflow.columns.len()];
                row.extend([source.findings.join("; "), "source_status".into(),
                    source.occurrence.to_string(), status.label().into()]);
                rows.push(row);
            }
        }
        return rows;
    }
    let mut header = ["occurrence", "source", "batch", "status"]
        .map(str::to_owned)
        .to_vec();
    if with_required_data {
        header.push("doxray_required_data".into());
    }
    header.extend(
        result
            .plan
            .fields
            .iter()
            .map(|field| format!("field:{}", field.id)),
    );
    let mut rows = vec![header];
    let linked = linked_records(result);
    for entity in &result.entities {
        let mut row = vec![
            entity
                .members
                .iter()
                .map(|(occurrence, _)| occurrence.to_string())
                .collect::<Vec<_>>()
                .join(", "),
            entity.identity.clone(),
            String::new(),
            if entity.fields.values().any(|values| values.len() > 1) {
                "conflict"
            } else {
                "provisional"
            }
            .into(),
        ];
        if with_required_data {
            row.push(String::new());
        }
        row.extend(result.plan.fields.iter().map(|field| {
            match entity.fields.get(&field.id).map(Vec::as_slice) {
                Some([value]) => value.value.clone(),
                _ => String::new(),
            }
        }));
        rows.push(row);
    }
    for source in &result.sources {
        for record in source
            .records
            .iter()
            .enumerate()
            .filter(|(index, _)| !linked.contains(&(source.occurrence, *index)))
            .map(|(_, record)| record)
            .map(Some)
            .chain(source.records.is_empty().then_some(None))
        {
            let mut row = vec![
                source.occurrence.to_string(),
                source.name.clone(),
                record.map_or_else(String::new, |record| record.batch.to_string()),
                if record.is_some() {
                    "provisional"
                } else {
                    "unresolved"
                }
                .into(),
            ];
            if with_required_data {
                row.push(source.required_data.map_or("", |status| status.label()).into());
            }
            row.extend(result.plan.fields.iter().map(|field| {
                record
                    .and_then(|record| record.fields.get(&field.id))
                    .map_or_else(String::new, |value| value.value.clone())
            }));
            rows.push(row);
        }
    }
    rows
}

#[cfg(feature = "providers")]
fn parquet_table(
    target: impl Write + Send,
    result: &crate::extraction::Results,
) -> crate::store::Result<()> {
    use crate::extraction::FieldType;
    use parquet::data_type::{ByteArray, ByteArrayType, FixedLenByteArray, FixedLenByteArrayType};
    use parquet::file::writer::SerializedFileWriter;
    use parquet::schema::parser::parse_message_type;
    use std::sync::Arc;

    #[derive(Clone, Copy)]
    enum Representation {
        String,
        Decimal,
        Currency,
    }

    let table = tabular_rows(result);
    let fields = result
        .plan
        .workflow
        .as_ref()
        .map(|workflow| workflow.output_types(&result.plan.fields))
        .transpose()?;
    let mut schema = String::from("message records { ");
    let mut columns = Vec::new();
    for (index, name) in table[0].iter().enumerate() {
        let name = name.replace(':', "_");
        let kind = fields
            .as_ref()
            .and_then(|fields| fields.get(&name))
            .filter(|_| {
                result
                    .workflow_result
                    .as_ref()
                    .is_some_and(|workflow| index < workflow.columns.len())
            });
        match kind {
            Some(FieldType::Number | FieldType::Money) => {
                schema.push_str(&format!(
                    "OPTIONAL FIXED_LEN_BYTE_ARRAY(16) c{index}_{name} (DECIMAL(38,6)); "
                ));
                columns.push((index, Representation::Decimal));
                if kind == Some(&FieldType::Money) {
                    schema.push_str(&format!(
                        "OPTIONAL BYTE_ARRAY currency{index}_{name} (UTF8); "
                    ));
                    columns.push((index, Representation::Currency));
                }
            }
            _ => {
                schema.push_str(&format!("OPTIONAL BYTE_ARRAY c{index}_{name} (UTF8); "));
                columns.push((index, Representation::String));
            }
        }
    }
    schema.push('}');
    let schema = Arc::new(parse_message_type(&schema).map_err(io::Error::other)?);
    let mut output =
        SerializedFileWriter::new(target, schema, Default::default()).map_err(io::Error::other)?;
    for rows in table[1..].chunks(512) {
        let mut group = output.next_row_group().map_err(io::Error::other)?;
        for &(index, representation) in &columns {
            let mut column = group
                .next_column()
                .map_err(io::Error::other)?
                .ok_or_else(|| io::Error::other("Parquet column is missing"))?;
            let mut levels = Vec::with_capacity(rows.len());
            match representation {
                Representation::Decimal => {
                    let mut values = Vec::new();
                    for row in rows {
                        let text = &row[index];
                        levels.push(i16::from(!text.is_empty()));
                        if text.is_empty() {
                            continue;
                        }
                        let amount = text
                            .rsplit_once(' ')
                            .map_or(text.as_str(), |(amount, _)| amount);
                        let (whole, fraction) = amount.split_once('.').unwrap_or((amount, ""));
                        let digits = format!("{whole}{fraction:0<6}");
                        let coefficient = digits
                            .parse::<i128>()
                            .ok()
                            .filter(|value| value.unsigned_abs() < 10_u128.pow(38))
                            .ok_or_else(|| {
                                io::Error::other("workflow amount exceeds Parquet DECIMAL(38,6)")
                            })?;
                        values.push(FixedLenByteArray::from(coefficient.to_be_bytes().to_vec()));
                    }
                    column
                        .typed::<FixedLenByteArrayType>()
                        .write_batch(&values, Some(&levels), None)
                        .map_err(io::Error::other)?;
                }
                _ => {
                    let mut values = Vec::new();
                    for row in rows {
                        let text = &row[index];
                        let value = match representation {
                            Representation::Currency => text
                                .rsplit_once(' ')
                                .map(|(_, currency)| currency)
                                .unwrap_or(""),
                            _ => text,
                        };
                        levels.push(i16::from(!value.is_empty()));
                        if !value.is_empty() {
                            values.push(ByteArray::from(value.as_bytes().to_vec()));
                        }
                    }
                    column
                        .typed::<ByteArrayType>()
                        .write_batch(&values, Some(&levels), None)
                        .map_err(io::Error::other)?;
                }
            }
            column.close().map_err(io::Error::other)?;
        }
        group.close().map_err(io::Error::other)?;
    }
    output.close().map_err(io::Error::other)?;
    Ok(())
}

#[cfg(feature = "providers")]
fn document_bundle(result: &crate::extraction::Results) -> crate::store::Result<Vec<u8>> {
    use crate::contracts::{Artifact, digest};
    use std::io::Cursor;
    use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

    let mut manifest = Vec::new();
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let mut retained = 0_usize;
    for source in &result.sources {
        let groups: std::collections::BTreeSet<_> = source
            .documents
            .iter()
            .map(|doc| Some(doc.id))
            .chain(source.records.iter().map(|record| record.logical_document))
            .collect();
        for document in groups.into_iter().chain(
            source
                .records
                .is_empty()
                .then_some(None)
                .filter(|_| source.documents.is_empty()),
        ) {
            let name = format!(
                "documents/{:020}-{:05}.json",
                source.occurrence,
                document.unwrap_or(0)
            );
            let records: Vec<_> = source.records.iter().enumerate().filter(|(_, record)| record.logical_document == document)
                .map(|(record_index, record)| serde_json::json!({"index":record_index,"record":record})).collect();
            let bytes = serde_json::to_vec(&serde_json::json!({
                "revision":result.revision,"extraction_revision":result.extraction_revision,"occurrence":source.occurrence,
                "name":source.name,"source":source.source,"parent":source.parent,"findings":source.findings,
                "required_data":source.required_data,
                "document":source.documents.iter().find(|span| Some(span.id) == document),
                "stitched_rows":source.stitched_rows.iter().filter(|row| Some(row.document) == document).collect::<Vec<_>>(),
                "records":records,
            }))?;
            retained = retained.saturating_add(bytes.len());
            if retained > 128 << 20 || manifest.len() >= 4096 {
                return Err(crate::RunError::Invalid(
                    "document ZIP exceeds its volume limit".into(),
                ));
            }
            zip.start_file(&name, options).map_err(io::Error::other)?;
            zip.write_all(&bytes)?;
            manifest.push(Artifact {
                name,
                sha256: digest(&bytes),
                bytes: bytes.len() as u64,
            });
        }
    }
    zip.start_file("manifest.json", options)
        .map_err(io::Error::other)?;
    serde_json::to_writer(
        &mut zip,
        &serde_json::json!({"version":1,"documents":manifest}),
    )?;
    Ok(zip.finish().map_err(io::Error::other)?.into_inner())
}

fn pdf(lines: &[String], title: &str) -> io::Result<Vec<u8>> {
    pdf_with_font(
        PdfBuilder::new(),
        lines,
        title,
        TextStyle::standard(StandardFont::Courier, 9.0),
    )
}

#[cfg(feature = "providers")]
fn extraction_pdf(lines: Vec<String>, title: &str) -> io::Result<Vec<u8>> {
    let Some(path) = std::env::var_os("DOXRAY_PDF_FONT") else {
        return pdf(&printable_lines(lines), title);
    };
    use std::io::Read;
    const LIMIT: u64 = 32 << 20;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(io::Error::other("configured PDF font exceeds 32 MiB"));
    }
    let mut document = PdfBuilder::new();
    let font = document
        .register_font_bytes("DoxrayExport", bytes)
        .map_err(io::Error::other)?;
    let mut wrapped = Vec::new();
    for line in lines {
        let chars: Vec<_> = line.chars().collect();
        wrapped.extend(
            chars
                .chunks(52)
                .map(|chunk| chunk.iter().collect::<String>()),
        );
    }
    pdf_with_font(document, &wrapped, title, TextStyle::new(font, 9.0))
}

fn pdf_with_font(
    mut document: PdfBuilder,
    lines: &[String],
    title: &str,
    style: TextStyle,
) -> io::Result<Vec<u8>> {
    document.set_title(title);
    for rows in lines.chunks(50) {
        let page = document.add_page(PageSize::LETTER);
        for (index, line) in rows.iter().enumerate() {
            page.draw_text_from_top(line.as_str(), 42.0, 48.0 + index as f64 * 14.0, &style)
                .map_err(|error| io::Error::other(error.to_string()))?;
        }
    }
    document
        .to_bytes()
        .map_err(|error| io::Error::other(error.to_string()))
}

fn word(lines: &[String]) -> io::Result<Vec<u8>> {
    const TYPES: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
<Default Extension="xml" ContentType="application/xml"/>
<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
</Types>"#;
    const RELATIONS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;

    let mut xml = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
    );
    for (index, text) in lines.iter().enumerate() {
        xml.push_str("<w:p><w:r>");
        if index == 0 {
            xml.push_str("<w:rPr><w:b/><w:sz w:val=\"32\"/></w:rPr>");
        }
        xml.push_str("<w:t xml:space=\"preserve\">");
        for character in text.chars() {
            match character {
                '&' => xml.push_str("&amp;"),
                '<' => xml.push_str("&lt;"),
                '>' => xml.push_str("&gt;"),
                character => xml.push(character),
            }
        }
        xml.push_str("</w:t></w:r></w:p>");
    }
    xml.push_str("</w:body></w:document>");

    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for (name, contents) in [
        ("[Content_Types].xml", TYPES),
        ("_rels/.rels", RELATIONS),
        ("word/document.xml", &xml),
    ] {
        zip.start_file(name, options).map_err(io::Error::other)?;
        zip.write_all(contents.as_bytes())?;
    }
    Ok(zip.finish().map_err(io::Error::other)?.into_inner())
}
