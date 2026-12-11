//! Dispatch pinned workflows through the same checkpoint and report contracts.

use std::{collections::BTreeMap, path::Path};

use crate::checkpoints::Checkpoints;
use crate::contracts::{
    Census, EvidenceBlock, Finding, InvoiceTotals, Locator, Receipt, Report, ReportRecord,
    RunManifest, SCHEMA_VERSION, Workflow,
};
use crate::store::Result;

pub(crate) const MAX_RUN_EVIDENCE_BYTES: usize = 24 << 20;
// Block overhead is small relative to the byte ceiling, so the block allowance
// must cover many tiny files: 256 one-KiB CSV members can produce well over
// 24,000 blocks while staying far under 24 MiB of text.
pub(crate) const MAX_RUN_EVIDENCE_BLOCKS: usize = 65_536;

pub(crate) fn execute(
    manifest: &RunManifest,
    revision: u64,
    sources: &[(Receipt, Option<&Path>)],
    superseded: &BTreeMap<u64, u64>,
    observations: &Checkpoints,
    checkpoint: impl FnMut(usize) -> Result<()>,
) -> Result<(Report, Vec<EvidenceBlock>)> {
    match Workflow::from_id(&manifest.workflow) {
        Some(Workflow::DocumentAnalysis) => crate::document_analysis::build(
            manifest,
            revision,
            sources,
            superseded,
            observations,
            checkpoint,
        ),
        Some(Workflow::InvoicePo) => crate::invoice::build(
            manifest,
            revision,
            sources,
            superseded,
            observations,
            checkpoint,
        ),
        None => Err(crate::RunError::Invalid("unknown pinned workflow".into())),
    }
}

pub(crate) fn report(
    manifest: &RunManifest,
    revision: u64,
    mut records: Vec<ReportRecord>,
    invoice: Option<InvoiceTotals>,
) -> Report {
    let mut census = Census::default();
    for record in &mut records {
        census.record(record.disposition);
        for (index, finding) in record.findings.iter_mut().enumerate() {
            finding.id = Some(format!("#{}.{}", record.occurrence, index + 1));
        }
    }
    Report {
        schema_version: SCHEMA_VERSION,
        revision,
        manifest: manifest.clone(),
        census,
        invoice,
        records,
    }
}

pub(crate) fn retain_evidence(
    evidence: &mut Vec<EvidenceBlock>,
    used: &mut usize,
    blocks: Vec<EvidenceBlock>,
) -> bool {
    let bytes = blocks.iter().map(|block| block.text.len()).sum::<usize>();
    if evidence.len() + blocks.len() > MAX_RUN_EVIDENCE_BLOCKS
        || *used + bytes > MAX_RUN_EVIDENCE_BYTES
    {
        return false;
    }
    *used += bytes;
    evidence.extend(blocks);
    true
}

pub(crate) fn run_evidence_finding() -> Finding {
    Finding::new(
        "run_evidence_limit",
        "Evidence could not be retained within the local run budget",
    )
    .at(Locator::Source)
}
