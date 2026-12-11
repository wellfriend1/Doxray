//! Immutable redacted views of a published extraction report.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::io::Read;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::contracts::{Artifact, digest};
use crate::extraction::{Citation, FieldValue, Format, Results};
use crate::store::{Result, read_json, sync_directory, verify_file, write_json_new};
use crate::{RunError, Workspace};

const MAX_REPORT_BYTES: u64 = 512 << 20;
const MASK: &str = "[redacted]";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub extraction_revision: u64,
    pub fields: Vec<String>,
    #[serde(default)]
    pub occurrences: Option<Vec<u64>>,
    /// Additional rendered artifacts generated from the masked report.
    #[serde(default)]
    pub formats: Vec<Format>,
}

impl Request {
    fn validate(&self) -> Result<Vec<String>> {
        let unique: BTreeSet<_> = self.fields.iter().collect();
        if self.extraction_revision == 0
            || !(1..=16).contains(&self.fields.len())
            || unique.len() != self.fields.len()
            || self.fields.iter().any(|field| {
                field.is_empty()
                    || field.len() > 40
                    || !field
                        .bytes()
                        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
            })
        {
            return Err(RunError::Invalid(
                "redaction requires 1–16 distinct lowercase field IDs".into(),
            ));
        }
        if let Some(occurrences) = &self.occurrences {
            let unique: BTreeSet<_> = occurrences.iter().collect();
            if occurrences.is_empty()
                || occurrences.len() > 10_000
                || unique.len() != occurrences.len()
                || occurrences.contains(&0)
            {
                return Err(RunError::Invalid(
                    "redaction occurrences must be distinct positive IDs".into(),
                ));
            }
        }
        let unique: BTreeSet<_> = self.formats.iter().map(|format| format.name()).collect();
        if self.formats.len() != unique.len()
            || self.formats.len() > Format::ALL.len() - 2
            || self
                .formats
                .iter()
                .any(|format| matches!(format, Format::Json | Format::Zip))
        {
            return Err(RunError::Invalid(
                "redaction formats must be distinct non-JSON, non-ZIP outputs".into(),
            ));
        }
        let mut fields = self.fields.clone();
        fields.sort();
        Ok(fields)
    }

    fn format_names(&self) -> Vec<String> {
        let mut names: Vec<_> = self.formats.iter().map(|format| format.name().into()).collect();
        names.sort();
        names
    }
}

#[derive(Deserialize, Serialize)]
pub struct Manifest {
    schema_version: u32,
    id: String,
    extraction_revision: u64,
    source: Artifact,
    report: Artifact,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    evidence: Option<Artifact>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    rendered: Vec<Artifact>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    formats: Vec<String>,
    #[serde(default)]
    masked_blocks: u64,
    fields: Vec<String>,
    occurrences: Option<Vec<u64>>,
    masked_records: u64,
    masked_fields: u64,
    omitted_derived: Vec<String>,
}

impl Workspace {
    /// Build (or replay) a redacted report view. The original revision and its
    /// evidence bundle are never modified.
    pub fn redact(&self, key: &str, request: Request) -> Result<Manifest> {
        let fields = request.validate()?;
        let (source, mut file) = self.open_extraction_report(key, request.extraction_revision)?;
        if source.bytes > MAX_REPORT_BYTES {
            return Err(RunError::Invalid(
                "redaction requires a report within its size profile".into(),
            ));
        }
        let mut bytes = Vec::with_capacity(source.bytes as usize);
        file.read_to_end(&mut bytes)?;
        if bytes.len() as u64 != source.bytes || digest(&bytes) != source.sha256 {
            return Err(RunError::Invalid(
                "extraction report changed while being redacted".into(),
            ));
        }
        let mut results: Results = serde_json::from_slice(&bytes)?;
        if results.extraction_revision != request.extraction_revision {
            return Err(RunError::Invalid(
                "report revision does not match the redaction request".into(),
            ));
        }
        let targets = evidence_targets(&results, &fields, request.occurrences.as_deref());
        let (masked_records, masked_fields, omitted_derived) =
            apply(&mut results, &fields, request.occurrences.as_deref());
        if masked_fields == 0 {
            return Err(RunError::Invalid(
                "none of the requested fields resolved in this extraction".into(),
            ));
        }
        let report_bytes = serde_json::to_vec(&results)?;
        let report = Artifact {
            name: Format::Json.name().into(),
            sha256: digest(&report_bytes),
            bytes: report_bytes.len() as u64,
        };
        let (evidence, evidence_bytes, masked_blocks) =
            self.redacted_evidence(request.extraction_revision, &targets)?;
        let mut rendered = Vec::new();
        for format in &request.formats {
            let bytes = crate::output::extraction_file(*format, &results)?;
            rendered.push((
                Artifact {
                    name: format.name().into(),
                    sha256: digest(&bytes),
                    bytes: bytes.len() as u64,
                },
                bytes,
            ));
        }
        let id = redaction_id(
            key,
            &source,
            &fields,
            request.occurrences.as_deref(),
            &request.format_names(),
        );
        let root = self.redaction_root(key, true)?;
        let directory = root.join(&id);
        let manifest = Manifest {
            schema_version: 1,
            id: id.clone(),
            extraction_revision: request.extraction_revision,
            source,
            report,
            evidence,
            rendered: rendered.iter().map(|(artifact, _)| artifact.clone()).collect(),
            formats: request.format_names(),
            masked_blocks,
            fields,
            occurrences: request.occurrences.map(|mut occurrences| {
                occurrences.sort_unstable();
                occurrences
            }),
            masked_records,
            masked_fields,
            omitted_derived,
        };
        if directory.join("manifest.json").try_exists()? {
            let prior: Manifest = read_json(&directory.join("manifest.json"))?;
            if prior.id != manifest.id
                || prior.fields != manifest.fields
                || prior.occurrences != manifest.occurrences
                || prior.formats != manifest.formats
                || prior.source != manifest.source
            {
                return Err(RunError::Conflict(
                    "redaction identity is already bound to another request".into(),
                ));
            }
            verify_artifacts(&directory, &prior)?;
            return Ok(prior);
        }
        let stage = tempfile::Builder::new()
            .prefix(".redaction-")
            .tempdir_in(&root)?;
        let mut staged = fs::File::create(stage.path().join(&manifest.report.name))?;
        std::io::Write::write_all(&mut staged, &report_bytes)?;
        staged.sync_all()?;
        if let Some(artifact) = &manifest.evidence {
            let bytes = evidence_bytes
                .as_ref()
                .expect("an evidence artifact carries bytes");
            let mut staged = fs::File::create(stage.path().join(&artifact.name))?;
            std::io::Write::write_all(&mut staged, bytes)?;
            staged.sync_all()?;
        }
        for (artifact, bytes) in &rendered {
            let mut staged = fs::File::create(stage.path().join(&artifact.name))?;
            std::io::Write::write_all(&mut staged, bytes)?;
            staged.sync_all()?;
        }
        write_json_new(&stage.path().join("manifest.json"), &manifest)?;
        sync_directory(stage.path())?;
        match fs::rename(stage.path(), &directory) {
            Ok(()) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::DirectoryNotEmpty
                ) => {}
            Err(error) => return Err(error.into()),
        }
        sync_directory(&root)?;
        let stored: Manifest = read_json(&directory.join("manifest.json"))?;
        verify_artifacts(&directory, &stored)?;
        Ok(stored)
    }

    /// Mask the evidence blocks that carried a redacted field's citation.
    fn redacted_evidence(
        &self,
        revision: u64,
        targets: &BTreeSet<(u64, usize)>,
    ) -> Result<(Option<Artifact>, Option<Vec<u8>>, u64)> {
        if targets.is_empty() {
            return Ok((None, None, 0));
        }
        let (bundle, mut file) = self.open_artifact(revision, "evidence.json")?;
        if bundle.bytes > MAX_REPORT_BYTES {
            return Err(RunError::Invalid(
                "redaction requires an evidence bundle within its size profile".into(),
            ));
        }
        let mut bytes = Vec::with_capacity(bundle.bytes as usize);
        file.read_to_end(&mut bytes)?;
        if bytes.len() as u64 != bundle.bytes || digest(&bytes) != bundle.sha256 {
            return Err(RunError::Invalid(
                "evidence bundle changed while being redacted".into(),
            ));
        }
        let mut blocks: Vec<crate::contracts::EvidenceBlock> = serde_json::from_slice(&bytes)?;
        let mut masked = 0_u64;
        for block in &mut blocks {
            if targets.contains(&(block.occurrence, block.block)) {
                block.text = MASK.into();
                block.text_sha256 = digest(MASK);
                masked += 1;
            }
        }
        if masked == 0 {
            return Ok((None, None, 0));
        }
        let masked_bytes = serde_json::to_vec(&blocks)?;
        Ok((
            Some(Artifact {
                name: "evidence.json".into(),
                sha256: digest(&masked_bytes),
                bytes: masked_bytes.len() as u64,
            }),
            Some(masked_bytes),
            masked,
        ))
    }

    /// Stream a redacted artifact (`report.json` or `evidence.json`).
    pub fn redacted_artifact(&self, key: &str, id: &str, name: &str) -> Result<fs::File> {
        if !hash(id) {
            return Err(RunError::Invalid("invalid redaction identity".into()));
        }
        let directory = self.redaction_directory(key, id)?;
        let manifest: Manifest = read_json(&directory.join("manifest.json"))?;
        if manifest.id != id {
            return Err(RunError::Invalid("redaction manifest identity differs".into()));
        }
        let artifact = [Some(&manifest.report), manifest.evidence.as_ref()]
            .into_iter()
            .flatten()
            .chain(manifest.rendered.iter())
            .find(|artifact| artifact.name == name)
            .ok_or_else(|| RunError::Invalid("redacted view has no such artifact".into()))?;
        let path = directory.join(&artifact.name);
        verify_file(&path, &artifact.sha256, artifact.bytes)?;
        Ok(fs::File::open(path)?)
    }

    pub fn redacted_report(&self, key: &str, id: &str) -> Result<fs::File> {
        self.redacted_artifact(key, id, Format::Json.name())
    }

    fn open_extraction_report(&self, key: &str, revision: u64) -> Result<(Artifact, fs::File)> {
        let directory = crate::extraction::directory(self, key)?;
        let bundle = crate::extraction::bundle_at(&directory, revision)?;
        let publication: crate::extraction::Publication = read_json(&bundle.join("publication.json"))?;
        if publication.id != digest(key) || publication.extraction_revision != revision {
            return Err(RunError::Invalid(
                "extraction publication has mismatched identity".into(),
            ));
        }
        let artifact = publication
            .artifacts
            .iter()
            .find(|artifact| artifact.name == Format::Json.name())
            .ok_or_else(|| {
                RunError::Invalid("extraction publication has no canonical report".into())
            })?
            .clone();
        let path = bundle.join(&artifact.name);
        verify_file(&path, &artifact.sha256, artifact.bytes)?;
        Ok((artifact, fs::File::open(path)?))
    }

    fn redaction_root(&self, key: &str, create: bool) -> Result<PathBuf> {
        crate::store::check_key(key)?;
        let base = self.root().join("redactions");
        let root = base.join(digest(key));
        if create {
            fs::create_dir_all(&root)?;
            sync_directory(&base)?;
            sync_directory(self.root())?;
        }
        Ok(root)
    }

    fn redaction_directory(&self, key: &str, id: &str) -> Result<PathBuf> {
        if !hash(id) {
            return Err(RunError::Invalid("invalid redaction identity".into()));
        }
        Ok(self.redaction_root(key, false)?.join(id))
    }
}

fn evidence_targets(
    results: &Results,
    fields: &[String],
    occurrences: Option<&[u64]>,
) -> BTreeSet<(u64, usize)> {
    let selected: BTreeSet<u64> = occurrences
        .map(|occurrences| occurrences.iter().copied().collect())
        .unwrap_or_default();
    let mut targets = BTreeSet::new();
    for source in &results.sources {
        if !selected.is_empty() && !selected.contains(&source.occurrence) {
            continue;
        }
        for record in &source.records {
            for field in fields {
                if let Some(value) = record.fields.get(field) {
                    collect_native(&value.evidence, &mut targets);
                }
            }
        }
    }
    targets
}

fn collect_native(citation: &Citation, targets: &mut BTreeSet<(u64, usize)>) {
    match citation {
        Citation::Native { reference } => {
            targets.insert((reference.occurrence, reference.block));
        }
        Citation::Reviewer {
            prior: Some(prior), ..
        } => collect_native(prior, targets),
        Citation::Vision { .. } | Citation::LocalOcr { .. } | Citation::LocalOcrSpan { .. }
        | Citation::Reviewer { prior: None, .. } | Citation::Redacted => {}
    }
}

fn verify_artifacts(directory: &PathBuf, manifest: &Manifest) -> Result<()> {
    for artifact in [Some(&manifest.report), manifest.evidence.as_ref()]
        .into_iter()
        .flatten()
        .chain(manifest.rendered.iter())
    {
        verify_file(
            &directory.join(&artifact.name),
            &artifact.sha256,
            artifact.bytes,
        )?;
    }
    Ok(())
}

fn hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn redaction_id(
    key: &str,
    source: &Artifact,
    fields: &[String],
    occurrences: Option<&[u64]>,
    formats: &[String],
) -> String {
    let mut material = String::new();
    let _ = write!(material, "doxray-redaction-v1\0{key}\0{}\0", source.sha256);
    for field in fields {
        let _ = write!(material, "{field},");
    }
    if let Some(occurrences) = occurrences {
        let _ = write!(material, "\0occurrences:");
        for occurrence in occurrences {
            let _ = write!(material, "{occurrence},");
        }
    }
    if !formats.is_empty() {
        let _ = write!(material, "\0formats:");
        for format in formats {
            let _ = write!(material, "{format},");
        }
    }
    digest(material)
}

/// Replace requested field values with a redacted marker and drop derived
/// values that could disclose them.
fn apply(
    results: &mut Results,
    fields: &[String],
    occurrences: Option<&[u64]>,
) -> (u64, u64, Vec<String>) {
    let selected: BTreeSet<u64> = occurrences
        .map(|occurrences| occurrences.iter().copied().collect())
        .unwrap_or_default();
    let (mut records, mut masked) = (0_u64, 0_u64);
    for source in &mut results.sources {
        if !selected.is_empty() && !selected.contains(&source.occurrence) {
            continue;
        }
        let before = masked;
        for record in &mut source.records {
            let mut touched = false;
            for field in fields {
                if record.fields.contains_key(field) {
                    record.fields.insert(
                        field.clone(),
                        FieldValue {
                            value: MASK.into(),
                            evidence: Citation::Redacted,
                        },
                    );
                    record.accepted.remove(field);
                    masked += 1;
                    touched = true;
                }
            }
            if touched {
                record.ocr_layout = None;
                records += 1;
            }
        }
        if masked != before || !source.local_ocr.is_empty() {
            source.boundary_suggestions.clear();
            source.local_ocr.clear();
            source.required_data = None;
            for record in &mut source.records {
                if record.ocr_layout.as_ref().is_some_and(|evidence| evidence.local) {
                    record.ocr_layout = None;
                }
            }
        }
    }
    let mut omitted = Vec::new();
    if masked > 0 {
        if !results.entities.is_empty() {
            results.entities.clear();
            omitted.push("entities".into());
        }
        if results.workflow_result.take().is_some() {
            omitted.push("workflow_result".into());
        }
    }
    (records, masked, omitted)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::extraction::{Field, FieldType, Plan, Record, SourceResult};

    fn results() -> Results {
        let plan = Plan {
            fields: vec![Field {
                id: "amount".into(),
                label: "Amount".into(),
                kind: FieldType::Money,
                description: String::new(),
                aliases: vec![],
            }],
            required_fields: vec![],
            ocr_languages: vec![],
            receipt_layout: false,
            receipt_total_assist: false,
            formats: vec![Format::Json],
            record_instructions: String::new(),
            identity_field: None,
            match_fields: Vec::new(),
            recognize: false,
            workflow: None,
        };
        let mut fields = BTreeMap::new();
        fields.insert(
            "amount".into(),
            FieldValue {
                value: "10.00 USD".into(),
                evidence: Citation::Reviewer {
                    extraction_revision: 1,
                    prior: None,
                },
            },
        );
        Results {
            schema_version: 1,
            revision: 1,
            extraction_revision: 1,
            plan,
            planning_request_id: None,
            provisional: true,
            sources: vec![SourceResult {
                occurrence: 2,
                name: "fixture.pdf".into(),
                source: None,
                parent: None,
                archive_origin: None,
                disposition: None,
                records: vec![Record {
                    batch: 1,
                    request_id: "r".into(),
                    fields,
                    accepted: ["amount".to_string()].into_iter().collect(),
                    logical_document: None,
                    layout_sha256: None,
                    ocr_layout: None,
                }],
                findings: vec![],
                documents: vec![],
                boundary_suggestions: vec![],
                stitched_rows: vec![],
                recognition_coverage: None,
                local_ocr: vec![],
                required_data: None,
            }],
            entities: vec![crate::extraction::Entity {
                identity: "x".into(),
                members: vec![(2, 0)],
                fields: BTreeMap::new(),
            }],
            link_decisions: Vec::new(),
            match_suggestions: Vec::new(),
            workflow_result: None,
        }
    }

    #[test]
    fn masks_only_requested_fields_and_drops_value_bearing_derivations() {
        let mut report = results();
        let (records, masked, omitted) = apply(&mut report, &["amount".to_string()], None);
        assert_eq!((records, masked), (1, 1));
        assert_eq!(omitted, vec!["entities"]);
        let field = &report.sources[0].records[0].fields["amount"];
        assert_eq!(field.value, MASK);
        assert!(matches!(field.evidence, Citation::Redacted));
        assert!(report.sources[0].records[0].accepted.is_empty());
        assert!(report.entities.is_empty());
        // Re-applying is idempotent and reports no further rows.
        assert_eq!(apply(&mut report, &["amount".to_string()], None), (1, 1, vec![]));
    }

    #[test]
    fn native_and_reviewer_citations_name_the_blocks_to_mask() {
        use crate::contracts::{EvidenceRef, Locator};
        let mut report = results();
        let reference = EvidenceRef {
            occurrence: 2,
            source_sha256: "a".repeat(64),
            block: 3,
            normalization: "n".into(),
            text_sha256: "b".repeat(64),
            start: 0,
            end: 4,
            locator: Locator::Source,
        };
        report.sources[0].records[0]
            .fields
            .get_mut("amount")
            .unwrap()
            .evidence = Citation::Reviewer {
            extraction_revision: 1,
            prior: Some(Box::new(Citation::Native { reference })),
        };
        assert_eq!(
            evidence_targets(&report, &["amount".to_string()], None),
            [(2, 3)].into_iter().collect()
        );
        assert!(evidence_targets(&report, &["amount".to_string()], Some(&[9])).is_empty());
    }

    #[test]
    fn occurrence_filter_leaves_other_sources_untouched() {
        let mut report = results();
        let (_, masked, _) = apply(&mut report, &["amount".to_string()], Some(&[9]));
        assert_eq!(masked, 0);
        assert_eq!(report.sources[0].records[0].fields["amount"].value, "10.00 USD");
    }
}
