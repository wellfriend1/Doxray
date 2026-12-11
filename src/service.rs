//! Version 1 embedded and local request/response contract.

use std::fs::File;
use std::io::{self, BufRead, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::contracts::{Artifact, EvidenceBlock, EvidenceRef, ReportRecord, SourceRole, Workflow};
use crate::runtime::{Runtime, check_page_limit, format_cursor, parse_cursor};
use crate::store::Result;
use crate::{RunError, Workspace};

const VERSION: u32 = 1;
const MAX_REQUEST_BYTES: u64 = 256 << 10;

#[derive(Deserialize)]
pub struct Request {
    pub version: u32,
    pub id: Option<String>,
    #[serde(flatten)]
    pub operation: Operation,
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub enum Operation {
    Attach {
        key: String,
        #[serde(default)]
        role: SourceRole,
        path: PathBuf,
    },
    Receipts,
    Workflows,
    ExtractionTemplates,
    #[cfg(feature = "providers")]
    ProviderReadiness,
    #[cfg(feature = "providers")]
    ExtractionOutbox {
        key: String,
        subscriber: String,
        limit: usize,
    },
    #[cfg(feature = "providers")]
    AcknowledgeExtraction {
        key: String,
        subscriber: String,
        cursor: String,
    },
    #[cfg(feature = "providers")]
    PlanExtraction {
        key: String,
        selection: crate::extraction::Selection,
    },
    #[cfg(feature = "providers")]
    Extract {
        key: String,
        request: crate::extraction::Request,
    },
    #[cfg(feature = "providers")]
    ExtractionField {
        key: String,
        extraction_revision: u64,
        occurrence: u64,
        record: usize,
        field: String,
    },
    Seal {
        workflow: Option<Workflow>,
    },
    Scope,
    Start {
        key: String,
        workflow: Option<Workflow>,
    },
    Work,
    Status,
    Cancel {
        fence: u64,
    },
    Retry {
        fence: u64,
    },
    Events {
        cursor: Option<String>,
        limit: usize,
    },
    Outbox {
        subscriber: String,
        limit: usize,
    },
    Acknowledge {
        subscriber: String,
        cursor: String,
    },
    Records {
        revision: u64,
        cursor: Option<String>,
        limit: usize,
    },
    Exceptions {
        revision: u64,
        cursor: Option<String>,
        limit: usize,
    },
    Evidence {
        revision: u64,
        reference: EvidenceRef,
    },
    EvidenceBlocks {
        revision: u64,
        occurrence: u64,
        start: Option<usize>,
        limit: usize,
    },
    Publication {
        revision: u64,
    },
    Inventory {
        occurrence: u64,
        after: Option<u64>,
        limit: usize,
    },
    VerifyZip {
        occurrence: u64,
        expanded_budget: u64,
    },
    ZipRows {
        audit: String,
        cursor: Option<String>,
        limit: usize,
    },
    AttachZipMembers {
        occurrence: u64,
        key: String,
        ordinals: std::collections::BTreeSet<u64>,
    },
    PagePlan {
        occurrence: u64,
        page: u32,
        pixel_budget: u64,
    },
    PdfPacket {
        occurrence: u64,
        chunk: usize,
        identity_labels: Option<Vec<String>>,
    },
    PdfAnchors {
        occurrence: u64,
        page: u32,
        required_labels: Option<Vec<String>>,
        #[serde(default)]
        include_table_headers: bool,
    },
    PageInstances {
        occurrence: u64,
        page: u32,
        identity_labels: Option<Vec<String>>,
    },
    RecognitionPlan {
        required: std::collections::BTreeSet<String>,
        actions: Vec<crate::research::recognition::ReadAction>,
        budget: crate::research::recognition::Budget,
    },
    SegmentPacket {
        packet: crate::research::segment::Packet,
        chunk: usize,
    },
    SegmentCues {
        pages: Vec<crate::research::segment::PageCues>,
        chunk: usize,
    },
    MatchTemplate {
        recipes: Vec<crate::research::templates::Recipe>,
        observed: Vec<crate::research::templates::Anchor>,
        thresholds: crate::research::templates::Thresholds,
    },
    ScoreCriticalFields {
        fields: crate::research::evaluation::CriticalFields,
        coverage_floor: f64,
    },
    ScorePacket {
        pages: usize,
        predicted: std::collections::BTreeSet<usize>,
        gold: std::collections::BTreeSet<usize>,
    },
    Review {
        expected: u64,
        key: String,
        reason: String,
        replacements: Vec<Replacement>,
    },
    VerifyRestore,
    Snapshot {
        destination: PathBuf,
    },
    #[cfg(feature = "providers")]
    Assist {
        key: String,
        input: crate::providers::Input,
    },
    #[cfg(feature = "providers")]
    CompareVision {
        key: String,
    },
    #[cfg(feature = "providers")]
    VerifyConsensus {
        extraction_key: String,
        assertions: Vec<crate::extraction::ConsensusAssertion>,
    },
    CheckLanguage {
        #[serde(default)]
        ocr_languages: Option<Vec<String>>,
        #[serde(default)]
        occurrence: Option<u64>,
        #[serde(default)]
        sample_text: Option<String>,
    },
    UnlockDocument {
        occurrence: u64,
        password: String,
    },
    QueueMail {
        request: crate::mail_outbox::MailRequest,
    },
    FlushMailOutbox,
    HardwareProfile,
}

#[derive(Deserialize)]
pub struct Replacement {
    pub occurrence: u64,
    pub path: PathBuf,
}

#[derive(Serialize)]
pub struct Response {
    pub version: u32,
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ServiceError>,
}

#[derive(Serialize)]
pub struct ServiceError {
    pub code: &'static str,
    pub message: String,
}

#[derive(Serialize)]
pub struct Records {
    pub revision: u64,
    pub records: Vec<ReportRecord>,
    pub next: Option<String>,
}

#[derive(Serialize)]
pub struct ResolvedEvidence {
    pub block: EvidenceBlock,
    pub quote: String,
}

#[derive(Serialize)]
pub struct EvidencePage {
    pub revision: u64,
    pub occurrence: u64,
    pub blocks: Vec<ResolvedBlock>,
    pub next: Option<usize>,
}

#[derive(Serialize)]
pub struct ResolvedBlock {
    pub block: EvidenceBlock,
    pub reference: EvidenceRef,
}

pub struct ArtifactRange {
    pub artifact: Artifact,
    pub start: u64,
    pub end: u64,
    content: io::Take<File>,
}

impl Read for ArtifactRange {
    fn read(&mut self, destination: &mut [u8]) -> io::Result<usize> {
        self.content.read(destination)
    }
}

#[cfg(feature = "http")]
impl ArtifactRange {
    pub(crate) fn into_file(self) -> File {
        self.content.into_inner()
    }
}

pub struct Service<'a> {
    workspace: &'a Workspace,
    runtime: Runtime<'a>,
    #[cfg(all(unix, feature = "quorum", feature = "providers"))]
    pub(crate) egress: Option<&'a crate::partitioned::quorum::Egress<'a>>,
}

impl<'a> Service<'a> {
    /// The caller authorizes and scopes access to this single workspace before
    /// constructing the service. The local protocol does not accept a workspace
    /// path or tenant identifier in a request.
    pub fn open(workspace: &'a Workspace) -> Result<Self> {
        Ok(Self {
            workspace,
            runtime: Runtime::open(workspace)?,
            #[cfg(all(unix, feature = "quorum", feature = "providers"))]
            egress: None,
        })
    }

    pub fn request(&self, request: Request) -> Response {
        let result = if request.version == VERSION {
            self.execute(request.operation)
        } else {
            Err(RunError::Invalid("unsupported service version".into()))
        };
        response(request.id, result)
    }

    pub fn scope(&self) -> Result<String> {
        self.runtime.scope()
    }

    #[cfg(feature = "providers")]
    pub(crate) fn has_batch_egress(&self) -> bool {
        #[cfg(all(unix, feature = "quorum"))]
        return self.egress.is_some();
        #[cfg(not(all(unix, feature = "quorum")))]
        false
    }

    pub(crate) fn execute(&self, operation: Operation) -> Result<Value> {
        match operation {
            Operation::Attach { key, role, path } => {
                value(self.workspace.admit(&key, role, &path)?)
            }
            Operation::Receipts => value(self.workspace.receipts()?),
            Operation::Workflows => value(workflow_catalog()),
            Operation::ExtractionTemplates => Ok(crate::extraction::catalog()),
            #[cfg(feature = "providers")]
            Operation::ProviderReadiness => crate::providers::readiness(self.workspace, self),
            #[cfg(feature = "providers")]
            Operation::ExtractionOutbox { key, subscriber, limit } => value(
                crate::extraction_review::outbox(self.workspace, &key, &subscriber, limit)?,
            ),
            #[cfg(feature = "providers")]
            Operation::AcknowledgeExtraction { key, subscriber, cursor } => value(
                crate::extraction_review::acknowledge(self.workspace, &key, &subscriber, &cursor)?,
            ),
            #[cfg(feature = "providers")]
            Operation::PlanExtraction { key, selection } => self.plan_extraction(&key, selection),
            #[cfg(feature = "providers")]
            Operation::Extract { key, request } => value(self.extract(&key, request)?),
            #[cfg(feature = "providers")]
            Operation::ExtractionField { key, extraction_revision, occurrence, record, field } => {
                value(crate::extraction::field_at(
                    self.workspace, &key, extraction_revision, occurrence, record, &field,
                )?)
            }
            Operation::Seal { workflow } => value(self.workspace.seal_with(workflow)?),
            Operation::Scope => value(self.scope()?),
            Operation::Start { key, workflow } => value(self.runtime.start_with(&key, workflow)?),
            Operation::Work => value(self.runtime.work()?),
            Operation::Status => value(self.runtime.status()?),
            Operation::Cancel { fence } => value(self.runtime.cancel(fence)?),
            Operation::Retry { fence } => value(self.runtime.retry(fence)?),
            Operation::Events { cursor, limit } => {
                value(self.runtime.events(cursor.as_deref(), limit)?)
            }
            Operation::Outbox { subscriber, limit } => {
                value(self.runtime.outbox(&subscriber, limit)?)
            }
            Operation::Acknowledge { subscriber, cursor } => {
                value(self.runtime.acknowledge(&subscriber, &cursor)?)
            }
            Operation::Records {
                revision,
                cursor,
                limit,
            } => value(self.records(revision, cursor.as_deref(), limit)?),
            Operation::Exceptions {
                revision,
                cursor,
                limit,
            } => value(self.exceptions(revision, cursor.as_deref(), limit)?),
            Operation::Evidence {
                revision,
                reference,
            } => value(self.resolve_evidence(revision, &reference)?),
            Operation::EvidenceBlocks {
                revision,
                occurrence,
                start,
                limit,
            } => value(self.evidence_blocks(revision, occurrence, start.unwrap_or(0), limit)?),
            Operation::Publication { revision } => value(self.workspace.publication(revision)?),
            Operation::Inventory {
                occurrence,
                after,
                limit,
            } => value(crate::readers::inventory(
                self.workspace,
                occurrence,
                after.unwrap_or(0),
                limit,
                None,
            )?),
            Operation::VerifyZip {
                occurrence,
                expanded_budget,
            } => value(crate::archive::verify_zip(
                self.workspace,
                occurrence,
                expanded_budget,
            )?),
            Operation::ZipRows {
                audit,
                cursor,
                limit,
            } => value(crate::archive::rows(
                self.workspace,
                &audit,
                cursor.as_deref(),
                limit,
            )?),
            Operation::AttachZipMembers {
                occurrence,
                key,
                ordinals,
            } => value(
                self.workspace
                    .attach_zip_members(occurrence, &key, &ordinals)?,
            ),
            Operation::PagePlan {
                occurrence,
                page,
                pixel_budget,
            } => value(crate::coverage::plan_page(
                self.workspace,
                occurrence,
                page,
                pixel_budget,
            )?),
            Operation::PdfPacket {
                occurrence,
                chunk,
                identity_labels,
            } => value(crate::coverage::preview_packet_with_labels(
                self.workspace,
                occurrence,
                chunk,
                identity_labels.as_deref(),
            )?),
            Operation::PageInstances {
                occurrence,
                page,
                identity_labels,
            } => value(crate::coverage::preview_instances_with_labels(
                self.workspace,
                occurrence,
                page,
                identity_labels.as_deref(),
            )?),
            Operation::PdfAnchors {
                occurrence,
                page,
                required_labels,
                include_table_headers,
            } => value(crate::coverage::pdf_layout_anchors(
                self.workspace,
                occurrence,
                page,
                required_labels.as_deref(),
                include_table_headers,
                None,
            )?),
            Operation::RecognitionPlan {
                required,
                actions,
                budget,
            } => value(crate::research::recognition::select(
                &required, &actions, budget,
            )?),
            Operation::SegmentPacket { packet, chunk } => self.segment(&packet, chunk),
            Operation::SegmentCues { pages, chunk } => {
                self.segment(&crate::research::segment::cue_packet(&pages)?, chunk)
            }
            Operation::MatchTemplate {
                recipes,
                observed,
                thresholds,
            } => value(
                crate::research::templates::Index::build(recipes)?.suggest(observed, thresholds)?,
            ),
            Operation::ScoreCriticalFields {
                fields,
                coverage_floor,
            } => value(fields.score(coverage_floor)?),
            Operation::ScorePacket {
                pages,
                predicted,
                gold,
            } => value(crate::research::evaluation::packet_metrics(
                pages, &predicted, &gold,
            )?),
            Operation::Review {
                expected,
                key,
                reason,
                replacements,
            } => {
                let paths: Vec<_> = replacements
                    .into_iter()
                    .map(|entry| (entry.occurrence, entry.path))
                    .collect();
                let publication = self.workspace.revise(expected, &key, &reason, &paths)?;
                self.runtime.status()?; // reconcile this immutable revision into the outbox
                value(publication)
            }
            Operation::VerifyRestore => {
                let (receipts, revisions) = self.workspace.verify_integrity()?;
                Ok(json!({ "receipts": receipts, "revisions": revisions }))
            }
            Operation::Snapshot { destination } => value(self.workspace.snapshot(&destination)?),
            #[cfg(feature = "providers")]
            Operation::Assist { key, input } => {
                crate::providers::assist(self.workspace, self, &key, input)
            }
            #[cfg(feature = "providers")]
            Operation::CompareVision { key } => {
                crate::providers::compare_vision(self.workspace, &key)
            }
            #[cfg(feature = "providers")]
            Operation::VerifyConsensus { extraction_key, assertions } => {
                crate::extraction::verify_consensus(self.workspace, &extraction_key, &assertions)
            }
            Operation::CheckLanguage { ocr_languages, occurrence, sample_text } => {
                crate::language_gate::check_workspace(
                    self.workspace,
                    ocr_languages.as_deref(),
                    occurrence,
                    sample_text.as_deref(),
                )
            }
            Operation::UnlockDocument { occurrence, password } => {
                crate::source_password::store_unlock(self.workspace, occurrence, &password)
            }
            Operation::QueueMail { request } => {
                crate::mail_outbox::queue(self.workspace, request)
            }
            Operation::FlushMailOutbox => {
                crate::mail_outbox::flush(self.workspace)
            }
            Operation::HardwareProfile => {
                Ok(crate::resources::hardware_profile())
            }
        }
    }

    #[cfg(feature = "providers")]
    pub fn plan_extraction(
        &self,
        key: &str,
        selection: crate::extraction::Selection,
    ) -> Result<Value> {
        crate::store::check_key(key)?;
        let (plan, request_id) = crate::extract_ai::plan(self.workspace, self, key, selection)?;
        let plan_sha256 = crate::contracts::digest(serde_json::to_vec(&plan)?);
        Ok(json!({"schema_version":1, "plan":plan, "plan_sha256":plan_sha256,
            "request_id":request_id, "provisional":request_id.is_some()}))
    }

    #[cfg(feature = "providers")]
    pub fn extract(
        &self,
        key: &str,
        request: crate::extraction::Request,
    ) -> Result<crate::extraction::Publication> {
        crate::extract_ai::run(self.workspace, self, key, request)
    }

    fn segment(&self, packet: &crate::research::segment::Packet, chunk: usize) -> Result<Value> {
        let serial = packet.serial()?;
        let composed = packet.chunked(chunk, Some(self.workspace.root()))?;
        if serial != composed {
            return Err(RunError::Invalid(
                "serial and composed segmentation disagree".into(),
            ));
        }
        value(json!({"provisional":true,"suggestion":composed}))
    }

    pub fn records(&self, revision: u64, cursor: Option<&str>, limit: usize) -> Result<Records> {
        self.record_page(revision, cursor, limit, "records", |_| true)
    }

    pub fn exceptions(&self, revision: u64, cursor: Option<&str>, limit: usize) -> Result<Records> {
        self.record_page(
            revision,
            cursor,
            limit,
            "exceptions",
            ReportRecord::is_exception,
        )
    }

    fn record_page(
        &self,
        revision: u64,
        cursor: Option<&str>,
        limit: usize,
        cursor_kind: &str,
        include: impl Fn(&ReportRecord) -> bool,
    ) -> Result<Records> {
        check_page_limit(limit)?;
        let scope = self.runtime.scope()?;
        let after = cursor
            .map(|cursor| parse_cursor(cursor, cursor_kind, &scope, revision))
            .transpose()?
            .unwrap_or(0);
        let mut records = Vec::with_capacity(limit + 1);
        let mut seen = after == 0;
        match self.workspace.open_artifact(revision, "records.jsonl") {
            Ok((_, file)) => {
                for line in io::BufReader::new(file).lines() {
                    let record: ReportRecord = serde_json::from_str(&line?)?;
                    if !include(&record) {
                        continue;
                    }
                    seen |= record.occurrence == after;
                    if record.occurrence > after {
                        records.push(record);
                    }
                    if records.len() > limit {
                        break;
                    }
                }
            }
            Err(RunError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                let (_, file) = self.workspace.open_artifact(revision, "report.json")?;
                let report: crate::contracts::Report =
                    serde_json::from_reader(io::BufReader::new(file))?;
                seen = report.revision == revision
                    && (seen
                        || report
                            .records
                            .iter()
                            .any(|record| record.occurrence == after && include(record)));
                records.extend(
                    report
                        .records
                        .into_iter()
                        .filter(|record| record.occurrence > after && include(record))
                        .take(limit + 1),
                );
            }
            Err(error) => return Err(error),
        }
        if !seen {
            return Err(RunError::Invalid(
                "record cursor does not identify a published occurrence".into(),
            ));
        }
        let next = if records.len() > limit {
            records.pop();
            records
                .last()
                .map(|record| format_cursor(cursor_kind, &scope, revision, record.occurrence))
        } else {
            None
        };
        Ok(Records {
            revision,
            records,
            next,
        })
    }

    pub fn resolve_evidence(
        &self,
        revision: u64,
        reference: &EvidenceRef,
    ) -> Result<ResolvedEvidence> {
        let (_, file) = self.workspace.open_artifact(revision, "evidence.json")?;
        let blocks: Vec<EvidenceBlock> = serde_json::from_reader(io::BufReader::new(file))?;
        for block in blocks {
            if let Some(quote) = reference.resolve(&block).map(str::to_owned) {
                return Ok(ResolvedEvidence { block, quote });
            }
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "evidence does not resolve in this revision",
        )
        .into())
    }

    pub fn evidence_blocks(
        &self,
        revision: u64,
        occurrence: u64,
        start: usize,
        limit: usize,
    ) -> Result<EvidencePage> {
        check_page_limit(limit)?;
        let (_, file) = self.workspace.open_artifact(revision, "evidence.json")?;
        let blocks: Vec<EvidenceBlock> = serde_json::from_reader(io::BufReader::new(file))?;
        let mut observed = blocks.into_iter().filter(|block| {
            block.occurrence == occurrence && block.block >= start && !block.text.is_empty()
        });
        let mut blocks = Vec::new();
        for block in observed.by_ref().take(limit) {
            let reference = block.cite(0, block.text.len()).ok_or_else(|| {
                RunError::Invalid("published evidence block cannot be resolved".into())
            })?;
            blocks.push(ResolvedBlock { block, reference });
        }
        let next = observed.next().map(|block| block.block);
        Ok(EvidencePage {
            revision,
            occurrence,
            blocks,
            next,
        })
    }

    /// An optional half-open byte range of an immutable, verified artifact.
    pub fn artifact(
        &self,
        revision: u64,
        name: &str,
        range: Option<(u64, u64)>,
    ) -> Result<ArtifactRange> {
        let (artifact, mut file) = self.workspace.open_artifact(revision, name)?;
        let (start, end) = range.unwrap_or((0, artifact.bytes));
        if start > end || end > artifact.bytes || (start == end && range.is_some()) {
            return Err(RunError::Invalid(
                "artifact range is outside the published bytes".into(),
            ));
        }
        file.seek(SeekFrom::Start(start))?;
        Ok(ArtifactRange {
            artifact,
            start,
            end,
            content: file.take(end - start),
        })
    }
}

pub fn workflow_catalog() -> Vec<Value> {
    Workflow::ALL
        .into_iter()
        .map(|workflow| {
            json!({ "workflow": workflow, "id": workflow.id(), "title": workflow.title(),
            "default": workflow == Workflow::default() })
        })
        .collect()
}

pub fn serve_stdio(
    service: &Service<'_>,
    mut input: impl BufRead,
    mut output: impl Write,
) -> Result<()> {
    let mut line = Vec::new();
    loop {
        line.clear();
        let count = (&mut input)
            .take(MAX_REQUEST_BYTES + 1)
            .read_until(b'\n', &mut line)?;
        if count == 0 {
            return Ok(());
        }
        let oversized = line.len() as u64 > MAX_REQUEST_BYTES;
        let reply = if oversized {
            response(
                None,
                Err(RunError::Invalid(
                    "request exceeds the local frame limit".into(),
                )),
            )
        } else {
            match serde_json::from_slice(&line) {
                Ok(request) => service.request(request),
                Err(error) => response(None, Err(RunError::Data(error))),
            }
        };
        serde_json::to_writer(&mut output, &reply)?;
        output.write_all(b"\n")?;
        output.flush()?;
        if oversized {
            return Ok(());
        }
    }
}

fn value(data: impl Serialize) -> Result<Value> {
    Ok(serde_json::to_value(data)?)
}

fn response(id: Option<String>, result: Result<Value>) -> Response {
    let (result, error) = match result {
        Ok(result) => (Some(result), None),
        Err(error) => {
            let code = match &error {
                RunError::Conflict(_) => "conflict",
                RunError::Invalid(_) => "invalid_request",
                RunError::Data(_) => "invalid_json",
                RunError::Io(error) if error.kind() == io::ErrorKind::NotFound => "not_found",
                RunError::Io(_) => "storage_error",
            };
            (
                None,
                Some(ServiceError {
                    code,
                    message: error.to_string(),
                }),
            )
        }
    };
    Response {
        version: VERSION,
        id,
        result,
        error,
    }
}
