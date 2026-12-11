//! Append-only reviewer decisions and re-rendered extraction exports.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::contracts::digest;
use crate::extraction::{
    self, Citation, FieldValue, Format, OcrLayoutEvidence, Plan, Publication, Record, Results,
};
use crate::research::templates::Anchor;
use crate::store::{Result, check_key, read_json, rename_bundle, sync_directory, write_json_new};
use crate::template_library::Catalog;
use crate::{RunError, Workspace};

pub use crate::reconciliation::{LinkAction, LinkDecision, RecordId};

pub(crate) const MAX_REVISIONS: u64 = 33;

pub fn latest(workspace: &Workspace, job_key: &str) -> Result<Publication> {
    let dir = extraction::directory(workspace, job_key)?;
    extraction::available(&dir)?;
    let mut current: Publication =
        read_json(&extraction::bundle_at(&dir, 1)?.join("publication.json"))?;
    if current.id != digest(job_key) || current.extraction_revision != 1 {
        return Err(RunError::Invalid("extraction publication has mismatched identity".into()));
    }
    for revision in 2..=MAX_REVISIONS {
        let manifest = extraction::bundle_at(&dir, revision)?.join("publication.json");
        let Some(next) = crate::store::read_optional_json::<Publication>(&manifest)? else {
            break;
        };
        if next.extraction_revision != revision
            || next.id != current.id
            || next.revision != current.revision
        {
            return Err(RunError::Invalid(
                "extraction review lineage is inconsistent".into(),
            ));
        }
        current = next;
    }
    Ok(current)
}

#[derive(Serialize)]
pub struct Delivery {
    pub id: String,
    pub publication: Publication,
}

#[derive(Serialize)]
pub struct DeliveryBatch {
    pub deliveries: Vec<Delivery>,
    pub acknowledge: Option<String>,
}

pub fn outbox(
    workspace: &Workspace,
    job_key: &str,
    subscriber: &str,
    limit: usize,
) -> Result<DeliveryBatch> {
    let dir = extraction::directory(workspace, job_key)?;
    let scope = outbox_scope(workspace, job_key)?;
    let _guard = lock_directory(&dir)?;
    extraction::available(&dir)?;
    let current = if extraction::bundle_at(&dir, 1)?.try_exists()? {
        Some(latest(workspace, job_key)?)
    } else {
        None
    };
    let (publications, acknowledge) = crate::runtime::offer_outbox(
        &dir,
        &scope,
        subscriber,
        limit,
        current.as_ref().map_or(0, |publication| publication.extraction_revision),
        |after, end| {
            (after + 1..=end).map(|revision| {
                let publication: Publication =
                    read_json(&extraction::bundle_at(&dir, revision)?.join("publication.json"))?;
                if current.as_ref().is_none_or(|current| {
                    publication.id != current.id
                        || publication.revision != current.revision
                        || publication.extraction_revision != revision
                }) {
                    return Err(RunError::Invalid("extraction outbox lineage is inconsistent".into()));
                }
                Ok(publication)
            }).collect()
        },
    )?;
    Ok(DeliveryBatch {
        deliveries: publications.into_iter().map(|publication| Delivery {
            id: format!("doxray:{scope}:{}", publication.extraction_revision),
            publication,
        }).collect(),
        acknowledge,
    })
}

pub fn acknowledge(
    workspace: &Workspace,
    job_key: &str,
    subscriber: &str,
    cursor: &str,
) -> Result<u64> {
    let dir = extraction::directory(workspace, job_key)?;
    let scope = outbox_scope(workspace, job_key)?;
    let _guard = lock_directory(&dir)?;
    extraction::available(&dir)?;
    crate::runtime::acknowledge_outbox(&dir, &scope, subscriber, cursor)
}

fn outbox_scope(workspace: &Workspace, job_key: &str) -> Result<String> {
    let workspace = crate::runtime::Runtime::open(workspace)?.scope()?;
    Ok(digest(serde_json::to_vec(&("extraction-outbox-v1", workspace, digest(job_key)))?))
}

fn lock_directory(dir: &Path) -> Result<File> {
    if !dir.is_dir() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "extraction does not exist").into());
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("run.lock"))?;
    lock.lock()?;
    Ok(lock)
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Review {
    pub expected_revision: u64,
    pub key: String,
    pub reason: String,
    #[serde(default)]
    pub changes: Vec<Change>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<LinkDecision>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stitches: Vec<Stitch>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub boundaries: Vec<BoundaryReview>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recheck_layouts: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BoundaryReview {
    pub occurrence: u64,
    pub document: u32,
    /// Increasing physical page numbers within the span. Empty confirms
    /// the existing span or a provisional same-page region.
    #[serde(default)]
    pub split_before: Vec<u32>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Stitch {
    pub occurrence: u64,
    /// Zero-based proposal index in the source's stitched_rows array.
    pub proposal: usize,
    /// Extraction field IDs and their zero-based table column indexes.
    pub fields: BTreeMap<String, usize>,
    /// Candidate fragments being replaced by the verified stitched row.
    #[serde(default)]
    pub fragments: BTreeSet<usize>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub occurrence: u64,
    /// Zero-based candidate index within this occurrence in the JSON export.
    pub record: usize,
    pub field: String,
    pub decision: Decision,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Decision {
    Accept,
    Reject,
    Correct { value: String },
}

pub(crate) fn validate(review: &Review) -> Result<()> {
    check_key(&review.key)?;
    if review.expected_revision == 0
        || review.reason.trim().is_empty()
        || review.reason.len() > 1024
        || !(1..=128).contains(
            &review
                .changes
                .len()
                .saturating_add(review.links.len())
                .saturating_add(review.stitches.len())
                .saturating_add(review.boundaries.len())
                .saturating_add(usize::from(review.recheck_layouts)),
        )
    {
        return Err(RunError::Invalid(
            "invalid revision, reason, or number of review changes".into(),
        ));
    }
    Ok(())
}

pub fn revise(workspace: &Workspace, job_key: &str, review: Review) -> Result<Publication> {
    validate(&review)?;
    let dir = extraction::directory(workspace, job_key)?;
    let _guard = lock_directory(&dir)?;
    let _ = extraction::artifact(workspace, job_key, Format::Json.name())?;
    let reviews = dir.join("reviews");
    fs::create_dir_all(&reviews)?;
    sync_directory(&dir)?;
    let mut current = 1;
    for revision in 2..=MAX_REVISIONS {
        let bundle = extraction::bundle_at(&dir, revision)?;
        if !bundle.exists() {
            break;
        }
        current = revision;
        let prior: Review = read_json(&bundle.join("review.json"))?;
        if prior.key == review.key {
            return if prior == review {
                read_json(&bundle.join("publication.json"))
            } else {
                Err(RunError::Conflict(
                    "review key is already bound to a different request".into(),
                ))
            };
        }
    }
    if current != review.expected_revision {
        return Err(RunError::Conflict(format!(
            "latest extraction revision is {current}"
        )));
    }
    let mut results: Results = serde_json::from_reader(extraction::artifact_at(
        workspace,
        job_key,
        current,
        Format::Json.name(),
    )?)?;
    apply_review(
        workspace,
        &mut results,
        &review,
        |_| crate::template_library::catalog(workspace),
        |occurrence, sha256, evidence| {
            crate::extract_ai::retained_layout_anchors(workspace, occurrence, sha256, evidence)
        },
    )?;
    let target = extraction::bundle_at(&dir, results.extraction_revision)?;
    crate::extract_ai::publish_with(&reviews, &target, digest(job_key), &results, |from, to| {
        write_json_new(&from.join("review.json"), &review)?;
        rename_bundle(from, to)
    })
}

pub(crate) fn apply_review(
    workspace: &Workspace,
    results: &mut Results,
    review: &Review,
    load_catalog: impl FnOnce(&Plan) -> Result<Catalog>,
    read_ocr: impl Fn(u64, &str, &OcrLayoutEvidence) -> Result<Vec<Anchor>>,
) -> Result<()> {
    let current = results.extraction_revision;
    if current != review.expected_revision {
        return Err(RunError::Conflict(format!(
            "latest extraction revision is {current}"
        )));
    }
    if current >= MAX_REVISIONS {
        return Err(RunError::Conflict("extraction review limit reached".into()));
    }
    results.extraction_revision = current + 1;
    let approvals: BTreeSet<_> = review
        .changes
        .iter()
        .filter(|change| matches!(change.decision, Decision::Accept))
        .map(|change| (change.occurrence, change.record))
        .collect();
    if review.recheck_layouts || !approvals.is_empty() {
        recheck_layouts(
            workspace,
            results,
            (!review.recheck_layouts).then_some(&approvals),
            load_catalog,
            read_ocr,
        )?;
    }
    apply_boundaries(results, &review.boundaries)?;
    apply(results, &review.changes)?;
    apply_stitches(workspace, results, &review.stitches)?;
    for source in &mut results.sources {
        source.refresh_required_data(&results.plan)?;
    }
    results.apply_links(&review.links)?;
    results.reconcile()?;
    results.execute_workflow()?;
    Ok(())
}

fn apply_boundaries(results: &mut Results, boundaries: &[BoundaryReview]) -> Result<()> {
    use crate::extraction_layout::LogicalDocument;

    for review in boundaries {
        let source = results
            .sources
            .iter_mut()
            .find(|source| source.occurrence == review.occurrence)
            .ok_or_else(|| RunError::Invalid("boundary source does not exist".into()))?;
        let index = source
            .documents
            .iter()
            .position(|document| document.id == review.document)
            .ok_or_else(|| RunError::Invalid("boundary document does not exist".into()))?;
        let document = &source.documents[index];
        if !matches!(document.status.as_str(), "uncertain_boundary" | "provisional_region" | "provisional_source") {
            return Err(RunError::Conflict("document boundaries are already resolved".into()));
        }
        if document.whole_source {
            if !review.split_before.is_empty() {
                return Err(RunError::Invalid(
                    "a whole-source scope has no physical page cuts".into(),
                ));
            }
            source.documents[index].status = "bounded".into();
            source.findings.retain(|finding| finding != "native_source_scope_requires_review");
            continue;
        }
        let pages = document
            .pages()
            .ok_or_else(|| RunError::Invalid("boundary document has no physical range".into()))?;
        let (first, last) = (*pages.start(), *pages.end());
        if review.split_before.len() > 128
            || review.split_before.windows(2).any(|pair| pair[0] >= pair[1])
            || review.split_before.iter().any(|&page| {
                document.region.is_some()
                    || page <= first
                    || page > last
            })
        {
            return Err(RunError::Invalid(
                "boundary cuts must be distinct, increasing pages within the unresolved span"
                    .into(),
            ));
        }
        if document.region.is_some() {
            source.documents[index].status = "bounded".into();
            if !source.documents.iter().any(|doc| doc.status == "provisional_region") {
                source
                    .findings
                    .retain(|finding| finding != "ocr_page_instances_require_boundary_review");
            }
            continue;
        }
        let mut next_id = source.documents.iter().map(|doc| doc.id).max().unwrap_or(0);
        let mut starts = std::iter::once(first).chain(review.split_before.iter().copied());
        let mut spans = Vec::with_capacity(review.split_before.len() + 1);
        let mut start = starts.next().expect("the reviewed span has a first page");
        let mut id = document.id;
        for end in starts.map(|page| page - 1).chain(std::iter::once(last)) {
            spans.push(LogicalDocument {
                id,
                first_page: Some(start),
                last_page: Some(end),
                whole_source: false,
                region: None,
                region_space: None,
                status: "bounded".into(),
                boundary_windows: Vec::new(),
            });
            if end != last {
                start = end + 1;
                next_id += 1;
                id = next_id;
            }
        }
        for (index, record) in source.records.iter_mut().enumerate() {
            if record.logical_document.is_some_and(|id| id != review.document) {
                continue;
            }
            let mut pages = record.fields.values().map(|field| {
                citation_page(&field.evidence, review.occurrence)
            });
            let Some(Some(page)) = pages.next() else {
                continue;
            };
            let Some(span) = spans.iter().find(|span| span.pages().is_some_and(|pages| pages.contains(&page))) else {
                continue;
            };
            if pages.all(|page| page.is_some_and(|page| span.pages().is_some_and(|pages| pages.contains(&page)))) {
                record.logical_document = Some(span.id);
            } else {
                record.logical_document = None;
                if !review.split_before.is_empty() {
                    record.accepted.clear();
                    let finding = format!("candidate_{index}:boundary_assignment_requires_review");
                    if !source.findings.contains(&finding) {
                        source.findings.push(finding);
                    }
                }
            }
        }
        source.documents.splice(index..=index, spans);
        source
            .boundary_suggestions
            .retain(|suggestion| !(first < suggestion.before_page && suggestion.before_page <= last));
        if !source.documents.iter().any(|doc| doc.status == "uncertain_boundary") {
            source.findings.retain(|finding| finding != "uncertain_packet_boundaries");
        }
    }
    Ok(())
}

fn citation_page(citation: &Citation, occurrence: u64) -> Option<u32> {
    use crate::contracts::Locator;
    match citation {
        Citation::Native { reference } if reference.occurrence == occurrence => {
            match &reference.locator {
                Locator::PdfLine { page, .. } | Locator::PdfPage { page, .. } => Some(*page),
                _ => None,
            }
        }
        Citation::Vision { locator, .. }
            if locator["occurrence"].as_u64() == Some(occurrence) =>
        {
            let frame = &locator["region"]["frame"];
            match frame["kind"].as_str() {
                Some("pdf_crop_viewport") => frame["page"].as_u64(),
                Some("oriented_raster") => frame["frame"].as_u64(),
                _ => None,
            }
                .and_then(|page| u32::try_from(page).ok())
        }
        Citation::LocalOcr { occurrence: source, page, .. } if *source == occurrence => Some(*page),
        Citation::LocalOcrSpan { occurrence: source, page, .. } if *source == occurrence => Some(*page),
        Citation::Reviewer { prior: Some(prior), .. } => citation_page(prior, occurrence),
        _ => None,
    }
}

fn recheck_layouts(
    workspace: &Workspace,
    results: &mut Results,
    targets: Option<&BTreeSet<RecordId>>,
    load_catalog: impl FnOnce(&Plan) -> Result<Catalog>,
    read_ocr: impl Fn(u64, &str, &OcrLayoutEvidence) -> Result<Vec<Anchor>>,
) -> Result<()> {
    use crate::template_library::Cohort;
    let selected = |occurrence, index| {
        targets.is_none_or(|targets| targets.contains(&(occurrence, index)))
    };
    if !results.sources.iter().any(|source| {
        source.records.iter().enumerate().any(|(index, record)| {
            selected(source.occurrence, index) && record.layout_recipe().is_some()
        })
    }) {
        return Ok(());
    }
    let current = Cohort::build(load_catalog(&results.plan)?, &results.plan)?;
    for source in &mut results.sources {
        for (index, record) in source.records.iter_mut().enumerate() {
            if !selected(source.occurrence, index) {
                continue;
            }
            let Some(pinned) = record.layout_recipe() else {
                continue;
            };
            let document = source
                .documents
                .iter()
                .find(|document| Some(document.id) == record.logical_document);
            let matches = current.as_ref().is_some_and(|cohort| {
                let anchors = if let Some(evidence) = &record.ocr_layout {
                    source.source.as_ref().and_then(|input| {
                        if evidence.local {
                            crate::extract_ai::local_layout_anchors(
                                source.occurrence, &input.sha256, &source.local_ocr, evidence,
                            ).ok()
                        } else {
                            read_ocr(source.occurrence, &input.sha256, evidence).ok()
                        }
                    })
                } else {
                    document.and_then(|document| document.single_page()).and_then(|page| {
                        cohort.native_anchors(workspace, source.occurrence, page, true).ok()
                    })
                };
                anchors.is_some_and(|anchors| {
                    cohort
                        .verifies(anchors, pinned, record.layout_sha256.as_deref())
                        .unwrap_or(false)
                })
            });
            let finding = extraction::layout_review_finding(index);
            if matches {
                source.findings.retain(|value| value != &finding);
            } else {
                record.accepted.retain(|field| {
                    record.fields.get(field).is_some_and(|value| {
                        matches!(value.evidence, Citation::Reviewer { .. })
                    })
                });
                if !source.findings.contains(&finding) {
                    source.findings.push(finding);
                }
            }
        }
    }
    Ok(())
}

fn apply_stitches(workspace: &Workspace, results: &mut Results, stitches: &[Stitch]) -> Result<()> {
    if stitches.is_empty() {
        return Ok(());
    }
    let evidence = workspace.evidence(results.revision)?;
    let evidence: BTreeMap<_, _> = evidence
        .iter()
        .map(|block| ((block.occurrence, block.block), block))
        .collect();
    for stitch in stitches {
        if stitch.fields.is_empty()
            || stitch.fields.len() > results.plan.fields.len()
            || stitch.fields.values().collect::<BTreeSet<_>>().len() != stitch.fields.len()
        {
            return Err(RunError::Invalid(
                "a stitch must map distinct populated columns to extraction fields".into(),
            ));
        }
        let source = results
            .sources
            .iter_mut()
            .find(|source| source.occurrence == stitch.occurrence)
            .ok_or_else(|| RunError::Invalid("stitch source does not exist".into()))?;
        let row = source
            .stitched_rows
            .get_mut(stitch.proposal)
            .filter(|row| row.status == "review_required")
            .ok_or_else(|| {
                RunError::Conflict("stitch does not exist or has already been reviewed".into())
            })?;
        let mut fields = extraction::Fields::new();
        for (id, column) in &stitch.fields {
            if !results.plan.fields.iter().any(|field| field.id == *id) {
                return Err(RunError::Invalid(
                    "stitch maps an unknown extraction field".into(),
                ));
            }
            let reference = row
                .columns
                .get(*column)
                .and_then(Option::as_ref)
                .filter(|reference| reference.occurrence == source.occurrence)
                .ok_or_else(|| {
                    RunError::Invalid("stitch column does not have resolved evidence".into())
                })?;
            let value = evidence
                .get(&(reference.occurrence, reference.block))
                .and_then(|block| reference.resolve(block))
                .ok_or_else(|| RunError::Conflict("stitch citation no longer resolves".into()))?;
            fields.insert(
                id.clone(),
                FieldValue {
                    value: value.into(),
                    evidence: Citation::Native {
                        reference: reference.clone(),
                    },
                },
            );
        }
        let from_row = |field: &FieldValue| {
            let Citation::Native { reference } = &field.evidence else {
                return false;
            };
            row.columns.iter().flatten().any(|cell| {
                cell.occurrence == reference.occurrence
                    && cell.source_sha256 == reference.source_sha256
                    && cell.text_sha256 == reference.text_sha256
                    && cell.block == reference.block
                    && cell.start <= reference.start
                    && cell.end >= reference.end
            })
        };
        let touching: BTreeSet<_> = source
            .records
            .iter()
            .enumerate()
            .filter(|(_, record)| record.fields.values().any(&from_row))
            .map(|(index, _)| index)
            .collect();
        if touching != stitch.fragments
            || touching.iter().any(|&index| {
                let record = &source.records[index];
                !record.accepted.is_empty() || !record.fields.values().all(&from_row)
            })
        {
            return Err(RunError::Conflict("identify all overlapping fragments; a stitch cannot replace unrelated or accepted evidence".into()));
        }
        let accepted = fields.keys().cloned().collect();
        for index in touching {
            source.records[index].fields.clear();
            source.findings.push(format!(
                "candidate_{index}:replaced_by_reviewed_stitch_{}",
                stitch.proposal
            ));
        }
        let batch = source
            .records
            .iter()
            .map(|record| record.batch)
            .max()
            .unwrap_or(0)
            + 1;
        source.records.push(Record {
            batch,
            request_id: format!("reviewed-table-stitch:{}", stitch.proposal),
            fields,
            accepted,
            logical_document: Some(row.document),
            layout_sha256: None,
            ocr_layout: None,
        });
        row.status = "accepted".into();
    }
    Ok(())
}

fn apply(results: &mut Results, changes: &[Change]) -> Result<()> {
    let mut touched = BTreeSet::new();
    for change in changes {
        if !touched.insert((change.occurrence, change.record, &change.field))
            || !results
                .plan
                .fields
                .iter()
                .any(|field| field.id == change.field)
        {
            return Err(RunError::Invalid(
                "unknown field or repeated review target".into(),
            ));
        }
        let source = results
            .sources
            .iter_mut()
            .find(|source| source.occurrence == change.occurrence)
            .ok_or_else(|| RunError::Invalid("review target does not exist".into()))?;
        let stale_layout = source.layout_stale(change.record);
        if matches!(change.decision, Decision::Accept)
            && let Some(value) = source.records.get(change.record)
                .and_then(|record| record.fields.get(&change.field))
        {
            source.verify_local_field(value)?;
        }
        let record = source
            .records
            .get_mut(change.record)
            .ok_or_else(|| RunError::Invalid("review target does not exist".into()))?;
        match &change.decision {
            Decision::Accept => {
                let value = record.fields.get(&change.field).ok_or_else(|| {
                    RunError::Invalid("cannot accept an unresolved field".into())
                })?;
                if stale_layout && !matches!(value.evidence, Citation::Reviewer { .. }) {
                    return Err(RunError::Conflict(
                        "template changed; re-extract or correct this field before accepting it"
                            .into(),
                    ));
                }
                record.accepted.insert(change.field.clone());
            }
            Decision::Reject => {
                if record.fields.remove(&change.field).is_none() {
                    return Err(RunError::Invalid(
                        "cannot reject an unresolved field".into(),
                    ));
                }
                record.accepted.remove(&change.field);
            }
            Decision::Correct { value } => {
                if value.trim().is_empty()
                    || value.len() > 512
                    || value.chars().any(char::is_control)
                {
                    return Err(RunError::Invalid(
                        "corrected value must have 1–512 bytes of text".into(),
                    ));
                }
                let prior = record
                    .fields
                    .remove(&change.field)
                    .map(|field| Box::new(field.evidence));
                record.fields.insert(
                    change.field.clone(),
                    FieldValue {
                        value: value.clone(),
                        evidence: Citation::Reviewer {
                            extraction_revision: results.extraction_revision,
                            prior,
                        },
                    },
                );
                record.accepted.remove(&change.field);
            }
        }
    }
    Ok(())
}
