//! Stream a verified canonical report to resolve one source field.

use std::fmt;
use std::io::{self, BufReader, Read};

use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};

use super::*;
use crate::contracts::SourceVersion;

#[derive(Serialize)]
pub struct FieldLookup {
    schema_version: u32,
    revision: u64,
    extraction_revision: u64,
    pub(crate) occurrence: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) partition_occurrence: Option<u64>,
    record: usize,
    logical_document: Option<u32>,
    source: Option<SourceVersion>,
    field: String,
    review_accepted: bool,
    value: Option<FieldValue>,
}

/// Read a field by workspace occurrence and zero-based canonical record index.
pub fn field_at(
    workspace: &Workspace,
    key: &str,
    revision: u64,
    occurrence: u64,
    record: usize,
    field: &str,
) -> Result<FieldLookup> {
    let artifact = artifact_at(workspace, key, revision, Format::Json.name())?;
    let result = read_field(artifact, occurrence, record, field)?;
    if result.extraction_revision != revision {
        return Err(RunError::Invalid("field report has a different extraction revision".into()));
    }
    Ok(result)
}

pub(crate) fn read_field(
    input: impl Read,
    occurrence: u64,
    record: usize,
    field: &str,
) -> Result<FieldLookup> {
    if occurrence == 0 || field.is_empty() || field.len() > 40
        || !field.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        return Err(RunError::Invalid("invalid extraction field address".into()));
    }
    let scan = read_report(input, occurrence)?;
    if !scan.plan.is_some_and(|plan| plan.fields.iter().any(|entry| entry.id == field)) {
        return Err(not_found("field is not present in the extraction plan"));
    }
    let source = scan.source.ok_or_else(|| not_found("occurrence is not in the extraction"))?;
    let row = source.records.get(record).ok_or_else(|| not_found("record is not in the extraction"))?;
    let value = row.fields.get(field).cloned();
    if let Some(value) = &value {
        source.verify_local_field(value)?;
    }
    Ok(FieldLookup {
        schema_version: 1,
        revision: scan.revision.expect("verified report revision"),
        extraction_revision: scan.extraction_revision.unwrap_or_else(initial_revision),
        occurrence,
        partition_occurrence: None,
        record,
        logical_document: row.logical_document,
        source: source.source,
        field: field.into(),
        review_accepted: row.accepted.contains(field),
        value,
    })
}

fn read_report(input: impl Read, occurrence: u64) -> Result<ReportHeader> {
    let mut decoder = serde_json::Deserializer::from_reader(BufReader::new(input));
    let scan = serde::Deserializer::deserialize_map(&mut decoder, ReportScan(occurrence))?;
    decoder.end()?;
    if scan.schema_version != Some(1) || scan.revision.is_none_or(|revision| revision == 0) {
        return Err(RunError::Invalid("invalid canonical extraction report header".into()));
    }
    Ok(scan)
}

pub(crate) fn read_source(input: impl Read, occurrence: u64) -> Result<SourceResult> {
    read_report(input, occurrence)?
        .source
        .ok_or_else(|| not_found("occurrence is not in the extraction"))
}

fn not_found(message: &'static str) -> RunError {
    io::Error::new(io::ErrorKind::NotFound, message).into()
}

#[derive(Default)]
struct ReportHeader {
    schema_version: Option<u32>,
    revision: Option<u64>,
    extraction_revision: Option<u64>,
    plan: Option<Plan>,
    source: Option<SourceResult>,
}

struct ReportScan(u64);

impl<'de> Visitor<'de> for ReportScan {
    type Value = ReportHeader;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a canonical extraction report")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<Self::Value, A::Error> {
        let mut report = ReportHeader::default();
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "schema_version" => report.schema_version = Some(map.next_value()?),
                "revision" => report.revision = Some(map.next_value()?),
                "extraction_revision" => report.extraction_revision = Some(map.next_value()?),
                "plan" => report.plan = Some(map.next_value()?),
                "sources" => report.source = map.next_value_seed(SourceScan(self.0))?,
                _ => { map.next_value::<IgnoredAny>()?; }
            }
        }
        Ok(report)
    }
}

struct SourceScan(u64);

impl<'de> DeserializeSeed<'de> for SourceScan {
    type Value = Option<SourceResult>;

    fn deserialize<D: serde::Deserializer<'de>>(self, decoder: D) -> std::result::Result<Self::Value, D::Error> {
        decoder.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for SourceScan {
    type Value = Option<SourceResult>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an array of extracted sources")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<Self::Value, A::Error> {
        while let Some(source) = seq.next_element::<SourceResult>()? {
            if self.0 == source.occurrence {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                return Ok(Some(source));
            }
        }
        Ok(None)
    }
}
