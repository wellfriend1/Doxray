//! Versioned Doxray records shared by storage, the library and the CLI.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const SCHEMA_VERSION: u32 = 1;
pub const READER: &str = "doxray.native.v3";
pub(crate) const ANALYSIS_READER: &str = "doxray.native.v10";
pub(crate) const POSITIONED_ANALYSIS_READER: &str = "doxray.native.v9";
pub(crate) const RASTER_ANALYSIS_READER: &str = "doxray.native.v8";
pub(crate) const WINDOWED_ANALYSIS_READER: &str = "doxray.native.v7";
pub(crate) const WIDE_ANALYSIS_READER: &str = "doxray.native.v6";
pub(crate) const LEGACY_READER: &str = "doxray.native.v1";
pub const EVIDENCE_NORMALIZATION: &str = "native_canonical_utf8.v1";
pub const PDF_PIN: &str = "f29eee6f2c26433e65a473e618e3594ec7d15358";
pub const OCR_PIN: &str = "6046ab06ec022c24952789a16281112951a86328";
pub const MONOREPO_PIN: &str = "b79f1959de56a7adc0b52ef7650a9e06097d5c3e";

pub(crate) fn windowed_analysis_reader(reader: &str) -> bool {
    matches!(reader,
        ANALYSIS_READER | POSITIONED_ANALYSIS_READER | RASTER_ANALYSIS_READER | WINDOWED_ANALYSIS_READER
    )
}

pub(crate) fn digest(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes.as_ref()))
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceRole {
    #[default]
    Document,
    PurchaseOrders,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Workflow {
    #[default]
    DocumentAnalysis,
    InvoicePo,
}

impl Workflow {
    pub const ALL: [Self; 2] = [Self::DocumentAnalysis, Self::InvoicePo];

    pub const fn id(self) -> &'static str {
        match self {
            Self::DocumentAnalysis => "document_analysis.native.v1",
            Self::InvoicePo => "invoice_po.native.v1",
        }
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::DocumentAnalysis => "Doxray document analysis",
            Self::InvoicePo => "Doxray invoice-to-PO report",
        }
    }

    pub fn from_id(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|workflow| workflow.id() == value)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceFormat {
    Pdf,
    Zip,
    Eml,
    Msg,
    Mbox,
    Tar,
    TarGz,
    TarXz,
    TarBz2,
    SevenZip,
    Other,
}

impl SourceFormat {
    pub(crate) fn is_container(self) -> bool {
        matches!(
            self,
            Self::Zip
                | Self::Eml
                | Self::Msg
                | Self::Mbox
                | Self::Tar
                | Self::TarGz
                | Self::TarXz
                | Self::TarBz2
                | Self::SevenZip
        )
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SourceEdge {
    ZipMember {
        ordinal: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        central_offset: Option<u64>,
    },
    MimePart {
        path: Vec<usize>,
    },
    MsgAttachment {
        ordinal: usize,
    },
    MailMessage {
        ordinal: usize,
        start: u64,
        end: u64,
    },
    TarMember {
        ordinal: usize,
        decompressed_offset: u64,
    },
    SevenZipMember {
        ordinal: usize,
    },
    OfficePart {
        ordinal: usize,
        part: String,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Parent {
    pub occurrence: u64,
    pub edge: SourceEdge,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ArchiveOrigin {
    pub batch_parent: u64,
    pub archive_sha256: String,
    pub member: SourceEdge,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SourceVersion {
    pub sha256: String,
    pub bytes: u64,
    pub format: SourceFormat,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Receipt {
    pub schema_version: u32,
    pub occurrence: u64,
    pub delivery_key: String,
    pub name: String,
    pub role: SourceRole,
    pub source: Option<SourceVersion>,
    pub parent: Option<Parent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_origin: Option<ArchiveOrigin>,
    pub rejected: Option<Finding>,
    pub discovery_finding: Option<Finding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mail: Option<MailProvenance>,
    pub(crate) failed_input_path_sha256: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MailProvenance {
    pub gateway: String,
    pub delivery: String,
    pub sender: String,
    pub recipient: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pdf_attachments_only: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RunManifest {
    pub schema_version: u32,
    pub cutoff: u64,
    pub workflow: String,
    pub reader: String,
    pub evidence_normalization: String,
    pub pdf_pin: String,
    pub ocr_pin: String,
    pub monorepo_pin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) mail_trigger: Option<String>,
}

impl RunManifest {
    pub(crate) fn new(cutoff: u64, workflow: Workflow) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            cutoff,
            workflow: workflow.id().into(),
            reader: match workflow {
                Workflow::DocumentAnalysis => ANALYSIS_READER,
                Workflow::InvoicePo => READER,
            }
            .into(),
            evidence_normalization: EVIDENCE_NORMALIZATION.into(),
            pdf_pin: PDF_PIN.into(),
            ocr_pin: OCR_PIN.into(),
            monorepo_pin: MONOREPO_PIN.into(),
            mail_trigger: None,
        }
    }

    pub(crate) fn supported(&self) -> bool {
        let Some(workflow) = Workflow::from_id(&self.workflow) else {
            return false;
        };
        let mut expected = Self::new(self.cutoff, workflow);
        if workflow == Workflow::DocumentAnalysis {
            expected.mail_trigger = self.mail_trigger.clone();
        }
        if (workflow == Workflow::InvoicePo
            && matches!(self.reader.as_str(), LEGACY_READER | "doxray.native.v2"))
            || (workflow == Workflow::DocumentAnalysis
                && matches!(
                    self.reader.as_str(),
                    READER | "doxray.native.v4" | "doxray.native.v5"
                        | WIDE_ANALYSIS_READER | WINDOWED_ANALYSIS_READER | RASTER_ANALYSIS_READER
                        | POSITIONED_ANALYSIS_READER
                ))
        {
            expected.reader = self.reader.clone();
        }
        *self == expected
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Locator {
    PdfPage {
        page: u32,
        bounds: [f64; 4],
    },
    PdfLine {
        page: u32,
        block: usize,
        line: usize,
        bounds: [f64; 4],
    },
    CsvCell {
        row: u64,
        column: usize,
    },
    TextLine {
        line: u64,
    },
    TextFragment {
        view: String,
        line: u64,
        byte_start: usize,
        byte_end: usize,
    },
    JsonValue {
        line: Option<u64>,
        pointer: String,
    },
    XmlText {
        path: Vec<String>,
        xml_start: u64,
        xml_end: u64,
    },
    PackageXmlText {
        part: String,
        path: Vec<String>,
        xml_start: u64,
        xml_end: u64,
    },
    OfficeParagraph {
        part: String,
        paragraph: u32,
        shape: Option<u32>,
        xml_start: u64,
        xml_end: u64,
    },
    OfficeCell {
        part: String,
        address: String,
        xml_start: u64,
        xml_end: u64,
        value_kind: String,
        cached_formula: bool,
    },
    LegacySpreadsheetCell {
        sheet: String,
        row: u32,
        column: u32,
        cached_formula: bool,
        value_kind: String,
    },
    LegacyOfficeText {
        part: String,
        ordinal: u32,
        segment: u32,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        hidden: bool,
    },
    Source,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct EvidenceBlock {
    pub occurrence: u64,
    pub source_sha256: String,
    pub block: usize,
    pub normalization: String,
    pub text_sha256: String,
    pub text: String,
    pub locator: Locator,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct EvidenceRef {
    pub occurrence: u64,
    pub source_sha256: String,
    pub block: usize,
    pub normalization: String,
    pub text_sha256: String,
    pub start: usize,
    pub end: usize,
    pub locator: Locator,
}

impl EvidenceBlock {
    pub(crate) fn new(
        occurrence: u64,
        source_sha256: &str,
        block: usize,
        text: String,
        locator: Locator,
    ) -> Self {
        Self {
            occurrence,
            source_sha256: source_sha256.into(),
            block,
            normalization: EVIDENCE_NORMALIZATION.into(),
            text_sha256: digest(&text),
            text,
            locator,
        }
    }

    pub fn cite(&self, start: usize, end: usize) -> Option<EvidenceRef> {
        let reference = EvidenceRef {
            occurrence: self.occurrence,
            source_sha256: self.source_sha256.clone(),
            block: self.block,
            normalization: self.normalization.clone(),
            text_sha256: self.text_sha256.clone(),
            start,
            end,
            locator: self.locator.clone(),
        };
        reference.resolve(self)?;
        Some(reference)
    }
}

impl EvidenceRef {
    /// Resolve only the exact UTF-8 byte span in the referenced evidence block.
    pub fn resolve<'a>(&self, block: &'a EvidenceBlock) -> Option<&'a str> {
        if self.occurrence != block.occurrence
            || self.source_sha256 != block.source_sha256
            || self.block != block.block
            || self.normalization != EVIDENCE_NORMALIZATION
            || self.normalization != block.normalization
            || self.text_sha256 != block.text_sha256
            || self.locator != block.locator
            || self.text_sha256 != digest(&block.text)
            || self.end <= self.start
        {
            return None;
        }
        block.text.get(self.start..self.end)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Finding {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub code: String,
    pub detail: String,
    pub candidates: Vec<EvidenceRef>,
    pub region: Option<Locator>,
}

impl Finding {
    pub(crate) fn new(code: &str, detail: impl Into<String>) -> Self {
        Self {
            id: None,
            code: code.into(),
            detail: detail.into(),
            candidates: Vec::new(),
            region: None,
        }
    }

    pub(crate) fn at(mut self, locator: Locator) -> Self {
        self.region = Some(locator);
        self
    }

    pub(crate) fn with(mut self, candidates: impl IntoIterator<Item = EvidenceRef>) -> Self {
        self.candidates.extend(candidates);
        self
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    Observed,
    Accepted,
    Excluded,
    Pending,
    Authority,
    Container,
    Superseded,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ReportRecord {
    pub occurrence: u64,
    pub name: String,
    pub source: Option<SourceVersion>,
    pub parent: Option<Parent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_origin: Option<ArchiveOrigin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mail: Option<MailProvenance>,
    pub role: SourceRole,
    pub disposition: Disposition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis: Option<DocumentObservation>,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub invoice: Option<InvoiceRecord>,
    pub evidence: BTreeMap<String, EvidenceRef>,
    pub findings: Vec<Finding>,
}

impl ReportRecord {
    pub(crate) fn is_exception(&self) -> bool {
        matches!(
            self.disposition,
            Disposition::Pending | Disposition::Excluded
        )
    }

    pub(crate) fn from_receipt(receipt: &Receipt) -> Self {
        Self {
            occurrence: receipt.occurrence,
            name: receipt.name.clone(),
            source: receipt.source.clone(),
            parent: receipt.parent.clone(),
            archive_origin: receipt.archive_origin.clone(),
            mail: receipt.mail.clone(),
            role: receipt.role,
            disposition: Disposition::Excluded,
            analysis: None,
            invoice: None,
            evidence: BTreeMap::new(),
            findings: receipt
                .rejected
                .clone()
                .into_iter()
                .chain(receipt.discovery_finding.clone())
                .collect(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct InvoiceRecord {
    pub document_type: Option<String>,
    pub document_id: Option<String>,
    pub purchase_order: Option<String>,
    pub original_invoice: Option<u64>,
    pub purchase_order_candidates: Vec<String>,
    pub amount: Option<Amount>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct DocumentObservation {
    /// Reader format, independent of the document's business type.
    pub format: String,
    pub native_blocks: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub physical_units: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Amount {
    pub currency: String,
    pub decimal: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Report {
    pub schema_version: u32,
    pub revision: u64,
    pub manifest: RunManifest,
    #[serde(default)]
    pub census: Census,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub invoice: Option<InvoiceTotals>,
    pub records: Vec<ReportRecord>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct InvoiceTotals {
    pub authority_occurrence: Option<u64>,
    pub totals: Vec<Amount>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Census {
    #[serde(default, skip_serializing_if = "is_zero")]
    pub observed: usize,
    pub accepted: usize,
    pub excluded: usize,
    pub pending: usize,
    pub authority: usize,
    pub containers: usize,
    pub superseded: usize,
}

impl Census {
    pub(crate) fn record(&mut self, disposition: Disposition) {
        let count = match disposition {
            Disposition::Observed => &mut self.observed,
            Disposition::Accepted => &mut self.accepted,
            Disposition::Excluded => &mut self.excluded,
            Disposition::Pending => &mut self.pending,
            Disposition::Authority => &mut self.authority,
            Disposition::Container => &mut self.containers,
            Disposition::Superseded => &mut self.superseded,
        };
        *count += 1;
    }
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Artifact {
    pub name: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Publication {
    pub schema_version: u32,
    pub revision: u64,
    pub artifacts: Vec<Artifact>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Snapshot {
    pub schema_version: u32,
    pub receipt_count: usize,
    pub revision_count: u64,
    pub manifest_sha256: String,
}
