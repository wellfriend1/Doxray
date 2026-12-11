//! Bounded operator accounting for one published native report.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{BufReader, Read};

use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};

use crate::contracts::{Census, SourceVersion};
use crate::store::Result;
use crate::{RunError, Workspace};

#[derive(Serialize)]
pub struct Summary {
    schema_version: u32,
    scope: String,
    revision: u64,
    report: crate::contracts::Artifact,
    workflow: Option<String>,
    reader: Option<String>,
    cutoff: Option<u64>,
    census: Census,
    occurrences: u64,
    occurrence_bytes: u64,
    physical_units: u64,
    native_blocks: u64,
    occurrences_without_units: u64,
    findings: u64,
    findings_by_code: BTreeMap<String, u64>,
    records_with_findings: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    started_unix: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    finished_unix: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    run_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    occurrences_per_second: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bytes_per_second: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pages_per_second: Option<f64>,
    #[cfg(feature = "providers")]
    runnable_jobs: usize,
    #[cfg(feature = "providers")]
    oldest_job_seconds: u64,
}

#[derive(Deserialize)]
struct ManifestProbe {
    #[serde(default)]
    workflow: Option<String>,
    #[serde(default)]
    reader: Option<String>,
    #[serde(default)]
    cutoff: Option<u64>,
}

#[derive(Deserialize)]
struct FindingProbe {
    code: String,
}

#[derive(Deserialize)]
struct RecordProbe {
    #[serde(default)]
    source: Option<SourceVersion>,
    #[serde(default)]
    analysis: Option<crate::contracts::DocumentObservation>,
    #[serde(default)]
    findings: Vec<FindingProbe>,
}

#[derive(Default)]
pub(crate) struct Totals {
    occurrences: u64,
    bytes: u64,
    units: u64,
    blocks: u64,
    without_units: u64,
    findings: u64,
    records_with_findings: u64,
    by_code: BTreeMap<String, u64>,
}

struct TotalsSeed;

impl<'de> DeserializeSeed<'de> for TotalsSeed {
    type Value = Totals;

    fn deserialize<D: serde::Deserializer<'de>>(self, decoder: D) -> std::result::Result<Totals, D::Error> {
        decoder.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for TotalsSeed {
    type Value = Totals;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an array of report records")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<Totals, A::Error> {
        let mut totals = Totals::default();
        while let Some(record) = seq.next_element::<RecordProbe>()? {
            totals.occurrences += 1;
            totals.bytes += record.source.map_or(0, |source| source.bytes);
            let units = record
                .analysis
                .as_ref()
                .and_then(|analysis| analysis.physical_units);
            match units {
                Some(units) => totals.units += u64::from(units),
                None => totals.without_units += 1,
            }
            totals.blocks += record
                .analysis
                .map_or(0, |analysis| analysis.native_blocks as u64);
            if !record.findings.is_empty() {
                totals.records_with_findings += 1;
            }
            for finding in record.findings {
                totals.findings += 1;
                *totals.by_code.entry(finding.code).or_insert(0) += 1;
            }
        }
        Ok(totals)
    }
}

struct ReportSeed {
    manifest: Option<ManifestProbe>,
    census: Census,
    revision: Option<u64>,
    totals: Totals,
}

impl<'de> Visitor<'de> for ReportSeed {
    type Value = (u64, Option<ManifestProbe>, Census, Totals);

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a sealed native report")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<Self::Value, A::Error> {
        let Self {
            mut manifest,
            mut census,
            mut revision,
            mut totals,
        } = self;
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "revision" => revision = Some(map.next_value()?),
                "manifest" => manifest = Some(map.next_value()?),
                "census" => census = map.next_value()?,
                "records" => totals = map.next_value_seed(TotalsSeed)?,
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        let revision =
            revision.ok_or_else(|| <A::Error as serde::de::Error>::missing_field("revision"))?;
        Ok((revision, manifest, census, totals))
    }
}

/// Scan a sealed report without retaining its records.
pub(crate) fn summarize(
    reader: impl Read,
) -> Result<(u64, Option<String>, Option<String>, Option<u64>, Census, Totals)> {
    let mut decoder = serde_json::Deserializer::from_reader(BufReader::new(reader));
    let seed = ReportSeed {
        manifest: None,
        census: Census::default(),
        revision: None,
        totals: Totals::default(),
    };
    let (revision, manifest, census, totals) = serde::Deserializer::deserialize_map(&mut decoder, seed)?;
    decoder.end()?;
    Ok((
        revision,
        manifest.as_ref().and_then(|manifest| manifest.workflow.clone()),
        manifest.as_ref().and_then(|manifest| manifest.reader.clone()),
        manifest.and_then(|manifest| manifest.cutoff),
        census,
        totals,
    ))
}

impl Workspace {
    /// Operator accounting for a published native report.
    pub fn operator_summary(&self, revision: Option<u64>) -> Result<Summary> {
        let revision = match revision {
            Some(revision) if revision > 0 => revision,
            Some(_) => {
                return Err(RunError::Invalid(
                    "operator summary requires a positive revision".into(),
                ));
            }
            None => crate::runtime::Runtime::open(self)?
                .status()?
                .revision
                .unwrap_or(1),
        };
        let (report, file) = self.open_artifact(revision, "report.json")?;
        let finished = file.metadata()?.modified().ok();
        let (found, workflow, reader, cutoff, census, totals) = summarize(file)?;
        if found != revision {
            return Err(RunError::Invalid(
                "report revision does not match the requested revision".into(),
            ));
        }
        let started = self.admission_started()?;
        let seconds = started
            .zip(finished)
            .and_then(|(started, finished)| finished.duration_since(started).ok())
            .map(|elapsed| elapsed.as_secs_f64())
            .filter(|seconds| *seconds > 0.0);
        let unix = |time: Option<std::time::SystemTime>| {
            time.and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|elapsed| elapsed.as_secs())
        };
        #[cfg(feature = "providers")]
        let (runnable_jobs, oldest_job_seconds) = {
            let (count, oldest, _) = crate::extraction_jobs::queue_metrics(self)?;
            (count, oldest)
        };
        Ok(Summary {
            schema_version: 1,
            scope: crate::runtime::Runtime::open(self)?.scope()?,
            revision,
            report,
            workflow,
            reader,
            cutoff,
            census,
            occurrences: totals.occurrences,
            occurrence_bytes: totals.bytes,
            physical_units: totals.units,
            native_blocks: totals.blocks,
            occurrences_without_units: totals.without_units,
            findings: totals.findings,
            findings_by_code: totals.by_code,
            records_with_findings: totals.records_with_findings,
            started_unix: unix(started),
            finished_unix: unix(finished),
            run_seconds: seconds,
            occurrences_per_second: seconds
                .map(|seconds| totals.occurrences as f64 / seconds),
            bytes_per_second: seconds.map(|seconds| totals.bytes as f64 / seconds),
            pages_per_second: seconds.map(|seconds| totals.units as f64 / seconds),
            #[cfg(feature = "providers")]
            runnable_jobs,
            #[cfg(feature = "providers")]
            oldest_job_seconds,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aggregates_a_report_without_retaining_its_records() {
        let report = serde_json::json!({
            "schema_version": 1,
            "revision": 2,
            "manifest": {"workflow": "document_analysis.native.v1", "reader": "r", "cutoff": 3},
            "census": {"observed": 2, "pending": 1, "accepted": 0, "excluded": 0,
                       "authority": 0, "containers": 0, "superseded": 0},
            "records": [
                {"occurrence": 1, "source": {"sha256": "a".repeat(64), "bytes": 10,
                 "format": "pdf"}, "analysis": {"format": "pdf", "native_blocks": 4,
                 "physical_units": 2}, "findings": []},
                {"occurrence": 2, "source": {"sha256": "b".repeat(64), "bytes": 5,
                 "format": "pdf"}, "analysis": {"format": "pdf", "native_blocks": 1},
                 "findings": [{"code": "no_native_content"}, {"code": "no_native_content"}]},
                {"occurrence": 3, "findings": []}
            ]
        })
        .to_string();
        let (revision, workflow, reader, cutoff, census, totals) = summarize(report.as_bytes()).unwrap();
        assert_eq!(revision, 2);
        assert_eq!(workflow.as_deref(), Some("document_analysis.native.v1"));
        assert_eq!(reader.as_deref(), Some("r"));
        assert_eq!(cutoff, Some(3));
        assert_eq!(census.observed, 2);
        assert_eq!(totals.occurrences, 3);
        assert_eq!(totals.bytes, 15);
        assert_eq!(totals.units, 2);
        assert_eq!(totals.without_units, 2);
        assert_eq!(totals.blocks, 5);
        assert_eq!(totals.findings, 2);
        assert_eq!(totals.records_with_findings, 1);
        assert_eq!(totals.by_code["no_native_content"], 2);
    }
}
