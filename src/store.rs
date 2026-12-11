//! Immutable local source objects, an admission journal and atomic report bundles.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, Read, Seek, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use tempfile::{Builder, NamedTempFile};

#[cfg(feature = "http")]
use crate::contracts::Census;
use crate::contracts::{
    ArchiveOrigin, Artifact, EvidenceBlock, Finding, Locator, Parent, Publication, Receipt, Report,
    ReportRecord, RunManifest, SCHEMA_VERSION, Snapshot, SourceEdge, SourceFormat, SourceRole,
    SourceVersion, Workflow, digest,
};

pub(crate) const MAX_SOURCE_BYTES: u64 = 50 << 20;
const MAX_SEEKABLE_BYTES: u64 = 1_000_000_000;
pub(crate) const MAX_WORKSPACE_BYTES: u64 = 12_000_000_000;
pub(crate) const MAX_RECEIPTS: usize = 256;
const MAX_REVISIONS: u64 = 32;
const MAX_DISCOVERY_DEPTH: u8 = 4;
const ARTIFACT_NAMES: [&str; 4] = ["report.json", "report.docx", "report.pdf", "evidence.json"];
const RECORDS_ARTIFACT: &str = "records.jsonl";

#[derive(Debug)]
pub enum RunError {
    Io(io::Error),
    Data(serde_json::Error),
    Invalid(String),
    Conflict(String),
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "{error}"),
            Self::Data(error) => write!(f, "{error}"),
            Self::Invalid(message) => f.write_str(message),
            Self::Conflict(message) => write!(f, "conflict: {message}"),
        }
    }
}

impl std::error::Error for RunError {}

impl From<io::Error> for RunError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for RunError {
    fn from(error: serde_json::Error) -> Self {
        Self::Data(error)
    }
}

pub(crate) type Result<T> = std::result::Result<T, RunError>;

/// A trusted, caller-owned directory for one sealed document workflow run.
#[cfg(any(feature = "http", feature = "providers"))]
#[derive(Clone, Default, Deserialize, Serialize)]
pub struct LaneCensus {
    pub entries: u64,
    pub bytes: u64,
}

#[cfg(any(feature = "http", feature = "providers"))]
#[derive(Default, Deserialize, Serialize)]
pub struct ErasureReport {
    pub request: String,
    pub complete: bool,
    pub lanes: BTreeMap<String, LaneCensus>,
    pub provider_calls: u64,
    /// Calls that may still exist in a provider's own retention system.
    pub remote_provider_copies: bool,
    /// Snapshot workspaces exported outside this workspace. Erasure accounts
    /// for them but leaves the operator-owned copies in place.
    #[serde(default)]
    pub external_snapshots: Vec<SnapshotCopy>,
    /// Provider calls whose inputs or outputs may remain in a provider's own
    /// retention system. Workspace erasure cannot delete those copies.
    #[serde(default)]
    pub provider_copies: Vec<ProviderCopy>,
    /// Root entries that are neither Doxray lanes nor operator-reserved files.
    /// They are left in place and enumerated for retention review.
    #[serde(default)]
    pub unrecognized: Vec<WorkspaceEntry>,
}

#[cfg(any(feature = "http", feature = "providers"))]
#[derive(Clone, Deserialize, Serialize)]
pub struct WorkspaceEntry {
    pub path: String,
    pub directory: bool,
    pub entries: u64,
    pub bytes: u64,
}

#[cfg(any(feature = "http", feature = "providers"))]
#[derive(Clone, Default, Deserialize, Serialize)]
pub struct ProviderCopy {
    pub ledger_id: String,
    #[serde(default)]
    pub route: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reserved_micro_usd: Option<u64>,
    #[serde(default)]
    pub charged_micro_usd: Option<u64>,
    #[serde(default)]
    pub timestamp: Option<u64>,
}

#[cfg(any(feature = "http", feature = "providers"))]
#[derive(Clone, Deserialize, Serialize)]
pub struct SnapshotCopy {
    pub path: String,
    pub receipt_count: usize,
    pub revision_count: u64,
    pub manifest_sha256: String,
    pub created_unix: Option<u64>,
    pub present: bool,
}

#[derive(Clone, Deserialize, Serialize)]
struct SnapshotRecord {
    path: String,
    receipt_count: usize,
    revision_count: u64,
    manifest_sha256: String,
    created_unix: Option<u64>,
}

#[derive(Default, Deserialize, Serialize)]
struct SnapshotLedger {
    #[serde(default)]
    entries: Vec<SnapshotRecord>,
}

#[cfg(any(feature = "http", feature = "providers"))]
fn walk_census(path: &Path, census: &mut LaneCensus) -> Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    if metadata.file_type().is_symlink() {
        census.entries += 1;
        return Ok(());
    }
    if metadata.is_file() {
        census.entries += 1;
        census.bytes += metadata.len();
        return Ok(());
    }
    for entry in fs::read_dir(path)? {
        walk_census(&entry?.path(), census)?;
    }
    Ok(())
}

#[cfg(any(feature = "http", feature = "providers"))]
fn count_reserves(path: &Path) -> Result<u64> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_dir() {
        return Ok(0);
    }
    let mut count = 0;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let metadata = fs::symlink_metadata(entry.path())?;
        if metadata.is_dir() {
            count += count_reserves(&entry.path())?;
        } else if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.ends_with(".reserve.json"))
        {
            count += 1;
        }
    }
    Ok(count)
}

pub struct Workspace {
    root: PathBuf,
    #[cfg(unix)]
    workspace_volume: Option<u64>,
    #[cfg(unix)]
    object_volume: Option<u64>,
    #[cfg(all(unix, feature = "quorum"))]
    _replica_pin: Option<File>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Replacement {
    previous: u64,
    receipt: Receipt,
}

#[derive(Deserialize, Serialize)]
struct Amendment {
    expected: u64,
    delivery_key: String,
    reason: String,
    replacements: Vec<Replacement>,
}

struct State {
    receipts: Vec<Receipt>,
    superseded: BTreeMap<u64, u64>,
    amendments: Vec<Amendment>,
}

struct Staged {
    receipt: Receipt,
    copy: Option<NamedTempFile>,
}

pub(crate) struct BatchMembers {
    workspace: Workspace,
    _lock: File,
    pub(crate) receipts: Vec<Receipt>,
    sealed: bool,
}

impl BatchMembers {
    pub(crate) fn admit(
        &mut self,
        key: &str,
        parent: u64,
        archive_sha256: &str,
        child: crate::containers::Child,
        mixed_containers: bool,
    ) -> Result<Receipt> {
        self.workspace.admit_batch_member(
            &mut self.receipts,
            self.sealed,
            key,
            parent,
            archive_sha256,
            child,
            mixed_containers,
        )
    }
}

#[cfg(feature = "http")]
#[derive(Deserialize, Serialize)]
struct SourceRetirement {
    native_revision: u64,
    #[serde(default)]
    complete: bool,
}

impl Workspace {
    #[cfg(feature = "http")]
    pub(crate) fn remote_inputs(&self) -> Result<(RunManifest, Vec<Vec<Receipt>>)> {
        let _lock = self.lock()?;
        let manifest = self.require_manifest()?;
        let batches = self
            .admission_paths()?
            .iter()
            .map(|path| read_json(path))
            .collect::<Result<Vec<_>>>()?;
        Ok((manifest, batches))
    }

    #[cfg(feature = "http")]
    pub(crate) fn accept_remote_bundle(
        &self,
        upload: &Path,
        worker: &str,
        fence: u64,
    ) -> Result<Publication> {
        const FILES: [&str; 2] = ["report.json", "evidence.json"];
        let runtime = crate::runtime::Runtime::open(self)?;
        runtime.authorize_remote(worker, fence)?;
        let staged = Builder::new()
            .prefix(".remote-bundle-")
            .tempdir_in(self.root.join("revisions"))?;
        let mut archive = tar::Archive::new(File::open(upload)?);
        let mut retained = BTreeSet::new();
        for item in archive.entries()? {
            let mut item = item?;
            let file_name = item.path_bytes();
            let name = FILES
                .into_iter()
                .find(|name| name.as_bytes() == file_name.as_ref())
                .filter(|name| retained.insert(*name))
                .ok_or_else(|| {
                    RunError::Invalid("unexpected or duplicate file in worker bundle".into())
                })?;
            if !item.header().entry_type().is_file() || item.size() > 96 << 20 {
                return Err(RunError::Invalid(
                    "worker bundle must contain bounded regular files".into(),
                ));
            }
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(staged.path().join(name))?;
            if io::copy(&mut item, &mut file)? != item.size() {
                return Err(RunError::Invalid("truncated worker bundle".into()));
            }
            file.sync_all()?;
        }
        if retained.len() != FILES.len() {
            return Err(RunError::Invalid("worker bundle is incomplete".into()));
        }
        let report: Report = read_json(&staged.path().join("report.json"))?;
        let evidence: Vec<EvidenceBlock> = read_json(&staged.path().join("evidence.json"))?;
        let _lock = self.lock()?;
        let manifest = self.require_manifest()?;
        let receipts = self.admissions()?;
        let mut census = Census::default();
        for record in &report.records {
            census.record(record.disposition);
        }
        if report.schema_version != SCHEMA_VERSION
            || report.revision != 1
            || !manifest.supported()
            || report.manifest != manifest
            || report.census != census
            || census.superseded != 0
            || (manifest.workflow == Workflow::DocumentAnalysis.id()
                && (report.invoice.is_some()
                    || report.records.iter().any(|record| record.invoice.is_some())))
            || report.records.len() != receipts.len()
            || report
                .records
                .iter()
                .zip(&receipts)
                .any(|(record, receipt)| {
                    record.occurrence != receipt.occurrence
                        || record.source != receipt.source
                        || record.role != receipt.role
                        || record.parent != receipt.parent
                        || record.archive_origin != receipt.archive_origin
                        || record.mail != receipt.mail
                        || record.name != receipt.name
                })
        {
            return Err(RunError::Invalid(
                "worker report does not match sealed admissions".into(),
            ));
        }
        verify_citations(&report, &evidence)?;
        self.write_publication(&report, &evidence, None, |from, _| {
            runtime.commit_remote(worker, fence, from)
        })
    }

    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        fs::create_dir_all(root.as_ref())?;
        let workspace = Self {
            root: root.as_ref().canonicalize()?,
            #[cfg(unix)]
            workspace_volume: None,
            #[cfg(unix)]
            object_volume: None,
            #[cfg(all(unix, feature = "quorum"))]
            _replica_pin: None,
        };
        let _lock = workspace.lock_for_maintenance()?;
        if workspace.root.join("erasure.json").try_exists()? {
            return Ok(workspace);
        }
        for name in ["objects", "admissions", "revisions"] {
            fs::create_dir_all(workspace.root.join(name))?;
        }
        sync_directory(&workspace.root)?;
        Ok(workspace)
    }

    #[cfg(all(unix, feature = "quorum"))]
    pub(crate) fn with_replica_pin(mut self, pin: Option<File>) -> Self {
        self._replica_pin = pin;
        self
    }

    #[cfg(all(feature = "http", unix))]
    pub(crate) fn require_workspace_volume(mut self, device: u64) -> Result<Self> {
        self.workspace_volume = Some(device);
        self.check_storage()?;
        Ok(self)
    }

    #[cfg(all(feature = "http", not(unix)))]
    pub(crate) fn require_workspace_volume(self, _device: u64) -> Result<Self> {
        Err(RunError::Invalid(
            "shared workspace mounts require Unix".into(),
        ))
    }

    pub(crate) fn check_storage(&self) -> Result<()> {
        #[cfg(unix)]
        if let Some(expected) = self.workspace_volume {
            use std::os::unix::fs::MetadataExt;
            if fs::metadata(&self.root)?.dev() != expected {
                return Err(RunError::Conflict(
                    "shared workspace filesystem is unavailable".into(),
                ));
            }
        }
        Ok(())
    }

    #[cfg(all(feature = "http", unix))]
    pub(crate) fn require_external_object_volume(mut self) -> Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let path = self.root.join("objects");
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_dir() || metadata.dev() == fs::metadata(&self.root)?.dev() {
            return Err(RunError::Invalid(
                "the workspace objects directory must be mounted on a separate filesystem".into(),
            ));
        }
        self.object_volume = Some(metadata.dev());
        Ok(self)
    }

    #[cfg(all(feature = "http", not(unix)))]
    pub(crate) fn require_external_object_volume(self) -> Result<Self> {
        Err(RunError::Invalid(
            "external object mounts require a Unix coordinator".into(),
        ))
    }

    fn object_directory(&self) -> Result<PathBuf> {
        self.check_source_retention()?;
        self.mounted_object_directory()
    }

    fn mounted_object_directory(&self) -> Result<PathBuf> {
        self.check_storage()?;
        let path = self.root.join("objects");
        #[cfg(unix)]
        if let Some(expected) = self.object_volume {
            use std::os::unix::fs::MetadataExt;
            let metadata = fs::symlink_metadata(&path)?;
            if !metadata.is_dir() || metadata.dev() != expected {
                return Err(RunError::Conflict(
                    "workspace object volume is unavailable".into(),
                ));
            }
        }
        Ok(path)
    }

    fn check_source_retention(&self) -> Result<()> {
        self.check_erased()?;
        if self.root.join("sources-retired.json").try_exists()? {
            return Err(RunError::Conflict(
                "workspace source objects were retired".into(),
            ));
        }
        Ok(())
    }

    #[cfg(any(feature = "http", feature = "providers"))]
    fn source_lock(&self) -> Result<File> {
        self.check_storage()?;
        Ok(OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.root.join("source-use.lock"))?)
    }

    #[cfg(feature = "providers")]
    pub(crate) fn retain_sources_during_call(&self) -> Result<File> {
        let guard = self.source_lock()?;
        guard.lock_shared()?;
        self.check_source_retention()?;
        Ok(guard)
    }

    #[cfg(feature = "http")]
    pub(crate) fn retire_sources(&self, before: Option<std::time::SystemTime>) -> Result<bool> {
        let tombstone = self.root.join("sources-retired.json");
        if before.is_none() && !tombstone.try_exists()? {
            return Ok(false);
        }
        let _workspace = self.lock()?;
        let guard = self.source_lock()?;
        match guard.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Ok(false),
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        let prior: Option<SourceRetirement> = read_optional_json(&tombstone)?;
        if prior.as_ref().is_some_and(|retirement| retirement.complete) {
            return Ok(false);
        }
        let Some(manifest) = self.manifest()? else {
            return Ok(false);
        };
        let state = self.state(&manifest)?;
        let revision = 1 + state.amendments.len() as u64;
        if prior
            .as_ref()
            .is_some_and(|retirement| retirement.native_revision != revision)
        {
            return Err(RunError::Conflict(
                "source retirement no longer matches the native revision".into(),
            ));
        }
        let bundle = self.bundle(revision).join("publication.json");
        let metadata = match fs::metadata(&bundle) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        let directory = self.mounted_object_directory()?;
        if prior.is_none() {
            let Some(before) = before else {
                return Ok(false);
            };
            if metadata.modified()? >= before {
                return Ok(false);
            }
            write_json_new(
                &tombstone,
                &SourceRetirement {
                    native_revision: revision,
                    complete: false,
                },
            )?;
        }
        let mut hashes = BTreeSet::new();
        for source in state
            .receipts
            .iter()
            .filter_map(|receipt| receipt.source.as_ref())
        {
            if !hashes.insert(&source.sha256) {
                continue;
            }
            let path = directory.join(checked_object_name(source)?);
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        sync_directory(&directory)?;
        replace_json(
            &tombstone,
            &SourceRetirement {
                native_revision: revision,
                complete: true,
            },
        )?;
        Ok(true)
    }

    pub(crate) fn lock(&self) -> Result<File> {
        let guard = self.lock_for_maintenance()?;
        self.check_erased()?;
        Ok(guard)
    }

    pub(crate) fn check_erased(&self) -> Result<()> {
        if self.root.join("erasure.json").try_exists()? {
            return Err(RunError::Conflict(
                "workspace data was erased or is being erased".into(),
            ));
        }
        Ok(())
    }

    #[cfg(any(feature = "http", feature = "providers"))]
    pub(crate) fn retention_lock(&self) -> Result<File> {
        self.check_storage()?;
        Ok(OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.root.join("retention.lock"))?)
    }

    #[cfg(any(feature = "http", feature = "providers"))]
    pub(crate) fn allow_retention(&self) -> Result<File> {
        #[derive(Deserialize)]
        struct State {
            active: bool,
        }
        let guard = self.retention_lock()?;
        guard.lock_shared()?;
        self.check_erased()?;
        if read_optional_json::<State>(&self.root.join("legal-hold.json"))?
            .is_some_and(|hold| hold.active)
        {
            return Err(RunError::Conflict("a legal hold prevents retention".into()));
        }
        Ok(guard)
    }

    pub(crate) fn lock_for_maintenance(&self) -> Result<File> {
        self.check_storage()?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.root.join("workspace.lock"))?;
        file.lock()?;
        Ok(file)
    }

    #[cfg(feature = "http")]
    pub(crate) fn erase_workspace_files(&self) -> Result<()> {
        let objects = self.mounted_object_directory()?;
        let object_status = fs::symlink_metadata(&objects)?;
        if !object_status.is_dir() {
            return Err(RunError::Conflict(
                "the workspace object directory is unavailable".into(),
            ));
        }
        for entry in fs::read_dir(&objects)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                return Err(RunError::Conflict(
                    "unexpected subdirectory in workspace object storage".into(),
                ));
            }
            fs::remove_file(entry.path())?;
        }
        sync_directory(&objects)?;
        for directory in [
            "admissions",
            "revisions",
            "extractions",
            "native-checkpoints",
            "provider-ledger-v1",
            "runtime-v1",
            "archive-audits",
            "workflow-templates",
            "uploads",
            "mail-sync",
            "audit-v1",
        ] {
            match fs::remove_dir_all(self.root.join(directory)) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        for file in [
            "manifest.json",
            "snapshot.json",
            "snapshots-v1.json",
            "sources-retired.json",
            "legal-hold.json",
            "mail-trigger.json",
            "provider-disabled.json",
        ] {
            match fs::remove_file(self.root.join(file)) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        sync_directory(&self.root)?;
        Ok(())
    }

    /// Best-effort start of the admitted run: the oldest admission receipt.
    pub(crate) fn admission_started(&self) -> Result<Option<std::time::SystemTime>> {
        let directory = self.root.join("admissions");
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let mut oldest: Option<(std::ffi::OsString, std::time::SystemTime)> = None;
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            if entry.file_type()?.is_dir() || entry.path().extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let metadata = entry.metadata()?;
            let time = metadata.created().or_else(|_| metadata.modified())?;
            if oldest.as_ref().is_none_or(|(prior, _)| name < *prior) {
                oldest = Some((name, time));
            }
        }
        Ok(oldest.map(|(_, time)| time))
    }

    /// Erase a standalone workspace after an explicit offline confirmation.
    /// Tenant deployments should use the registered erasure path instead.
    #[cfg(any(feature = "http", feature = "providers"))]
    pub fn erase_standalone(&self, request: &str) -> Result<ErasureReport> {
        check_key(request)?;
        let retention = self.retention_lock()?;
        retention.lock()?;
        let _guard = self.lock_for_maintenance()?;
        let path = self.root.join("erasure.json");
        #[derive(Deserialize, Serialize)]
        struct Erasure {
            request: String,
            complete: bool,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            report: Option<ErasureReport>,
        }
        #[derive(Deserialize)]
        struct LegalHold {
            active: bool,
        }
        let mut erasure = match read_optional_json::<Erasure>(&path)? {
            Some(prior) if prior.request == request => prior,
            Some(_) => {
                return Err(RunError::Conflict(
                    "erasure request does not match the recorded request".into(),
                ));
            }
            None => {
                if read_optional_json::<LegalHold>(&self.root.join("legal-hold.json"))?
                    .is_some_and(|hold| hold.active)
                {
                    return Err(RunError::Conflict("a legal hold prevents erasure".into()));
                }
                let erasure = Erasure {
                    request: request.into(),
                    complete: false,
                    report: None,
                };
                write_json_new(&path, &erasure)?;
                erasure
            }
        };
        if !erasure.complete {
            let lanes = self.measure_workspace()?;
            let provider_calls = count_reserves(&self.root.join("provider-ledger-v1"))?;
            let provider_copies = self.provider_copies()?;
            let external_snapshots = self.snapshot_copies()?;
            let unrecognized = self.unrecognized_entries()?;
            self.erase_workspace_files()?;
            erasure.complete = true;
            erasure.report = Some(ErasureReport {
                request: erasure.request.clone(),
                complete: true,
                lanes,
                provider_calls,
                remote_provider_copies: provider_calls > 0,
                external_snapshots,
                provider_copies,
                unrecognized,
            });
            replace_json(&path, &erasure)?;
        }
        Ok(erasure.report.unwrap_or_else(|| ErasureReport {
            request: erasure.request,
            complete: erasure.complete,
            ..ErasureReport::default()
        }))
    }

    /// Provider calls recorded in the workspace ledger before erasure.
    #[cfg(any(feature = "http", feature = "providers"))]
    fn provider_copies(&self) -> Result<Vec<ProviderCopy>> {
        #[derive(Default, Deserialize)]
        struct Reserve {
            route: Option<String>,
            reserved_micro_usd: Option<u64>,
            timestamp: Option<u64>,
        }
        #[derive(Default, Deserialize)]
        struct Settlement {
            model: Option<String>,
            charged_micro_usd: Option<u64>,
        }
        let root = self.root.join("provider-ledger-v1");
        let entries = match fs::read_dir(&root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut copies = Vec::new();
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let Some(ledger_id) = name
                .to_str()
                .and_then(|name| name.strip_suffix(".reserve.json"))
            else {
                continue;
            };
            let reserve = read_optional_json::<Reserve>(&entry.path())?
                .unwrap_or_default();
            let settled = read_optional_json::<Settlement>(
                &root.join(format!("{ledger_id}.result.json")),
            )?
            .filter(|settled| settled.charged_micro_usd.is_some() || settled.model.is_some());
            copies.push(ProviderCopy {
                ledger_id: ledger_id.into(),
                route: reserve.route,
                model: settled.as_ref().and_then(|settled| settled.model.clone()),
                reserved_micro_usd: reserve.reserved_micro_usd,
                charged_micro_usd: settled.and_then(|settled| settled.charged_micro_usd),
                timestamp: reserve.timestamp,
            });
        }
        copies.sort_by(|left, right| left.ledger_id.cmp(&right.ledger_id));
        Ok(copies)
    }

    /// Root entries outside the erasure envelope. They are reported, not
    /// erased, so legacy bundles remain visible to the operator.
    #[cfg(any(feature = "http", feature = "providers"))]
    fn unrecognized_entries(&self) -> Result<Vec<WorkspaceEntry>> {
        const KNOWN: [&str; 23] = [
            "objects",
            "admissions",
            "revisions",
            "extractions",
            "native-checkpoints",
            "provider-ledger-v1",
            "runtime-v1",
            "archive-audits",
            "workflow-templates",
            "uploads",
            "mail-sync",
            "audit-v1",
            "manifest.json",
            "snapshot.json",
            "snapshots-v1.json",
            "sources-retired.json",
            "legal-hold.json",
            "mail-trigger.json",
            "provider-disabled.json",
            "erasure.json",
            "workspace.lock",
            "retention.lock",
            "source-use.lock",
        ];
        let mut entries = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if KNOWN.contains(&name.as_str()) {
                continue;
            }
            let mut census = LaneCensus::default();
            walk_census(&entry.path(), &mut census)?;
            entries.push(WorkspaceEntry {
                path: name,
                directory: entry.file_type()?.is_dir(),
                entries: census.entries,
                bytes: census.bytes,
            });
        }
        entries.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(entries)
    }

    /// Snapshot workspaces recorded at export time, with a present check.
    #[cfg(any(feature = "http", feature = "providers"))]
    fn snapshot_copies(&self) -> Result<Vec<SnapshotCopy>> {
        let ledger = read_optional_json::<SnapshotLedger>(&self.root.join("snapshots-v1.json"))?
            .unwrap_or_default();
        Ok(ledger
            .entries
            .into_iter()
            .map(|entry| SnapshotCopy {
                present: Path::new(&entry.path).is_dir(),
                path: entry.path,
                receipt_count: entry.receipt_count,
                revision_count: entry.revision_count,
                manifest_sha256: entry.manifest_sha256,
                created_unix: entry.created_unix,
            })
            .collect())
    }

    /// File and byte census of the lanes that erasure removes.
    #[cfg(any(feature = "http", feature = "providers"))]
    fn measure_workspace(&self) -> Result<BTreeMap<String, LaneCensus>> {
        let mut lanes = BTreeMap::new();
        for lane in [
            "objects",
            "admissions",
            "revisions",
            "extractions",
            "native-checkpoints",
            "provider-ledger-v1",
            "runtime-v1",
            "archive-audits",
            "workflow-templates",
            "uploads",
            "mail-sync",
            "audit-v1",
            "root-files",
        ] {
            let mut census = LaneCensus::default();
            if lane == "root-files" {
                for file in [
                    "manifest.json",
                    "snapshot.json",
                    "snapshots-v1.json",
                    "sources-retired.json",
                    "legal-hold.json",
                    "mail-trigger.json",
                    "provider-disabled.json",
                ] {
                    if let Ok(metadata) = fs::symlink_metadata(self.root.join(file))
                        && metadata.is_file()
                    {
                        census.entries += 1;
                        census.bytes += metadata.len();
                    }
                }
            } else {
                walk_census(&self.root.join(lane), &mut census)?;
            }
            lanes.insert(lane.into(), census);
        }
        Ok(lanes)
    }

    /// Spool and hash a delivery before appending its receipt. Identical bytes
    /// sent under different delivery keys are separate occurrences.
    pub fn admit(&self, key: &str, role: SourceRole, path: &Path) -> Result<Receipt> {
        self.admit_checked(key, role, path, None)
    }

    pub(crate) fn admit_checked(
        &self,
        key: &str,
        role: SourceRole,
        path: &Path,
        mail: Option<crate::mail::VerifiedMail>,
    ) -> Result<Receipt> {
        self.admit_with_discovery(key, role, path, mail, None)
    }

    pub(crate) fn admit_batch_archive(
        &self,
        key: &str,
        path: &Path,
        zip_only: bool,
    ) -> Result<Receipt> {
        self.admit_with_discovery(key, SourceRole::Document, path, None, Some(zip_only))
    }

    fn admit_with_discovery(
        &self,
        key: &str,
        role: SourceRole,
        path: &Path,
        mail: Option<crate::mail::VerifiedMail>,
        batch_archive_zip_only: Option<bool>,
    ) -> Result<Receipt> {
        check_key(key)?;
        let _lock = self.lock()?;
        let receipts = self.admissions()?;
        let previous = receipts
            .iter()
            .find(|receipt| receipt.parent.is_none() && receipt.delivery_key == key);
        if previous.is_none() {
            if self.manifest()?.is_some() {
                return Err(RunError::Conflict(
                    "this run is sealed; use a new workspace for new deliveries".into(),
                ));
            }
            check_capacity(&receipts, 1, 0)?;
        }
        let occurrence = previous.map_or(receipts.len() as u64 + 1, |receipt| receipt.occurrence);
        let mut staged = self.stage(occurrence, key, role, path, batch_archive_zip_only.is_some())?;
        if let Some(zip_only) = batch_archive_zip_only {
            if staged.receipt.source.as_ref().is_none_or(|source| {
                !crate::containers::supports_batch_inventory(source.format)
                    || (zip_only && source.format != SourceFormat::Zip)
            }) {
                return Err(RunError::Invalid(
                    if zip_only {
                        "batch archive intake requires a verified ZIP or ZIP64 source"
                    } else {
                        "source does not match a supported batch archive format"
                    }
                    .into(),
                ));
            }
            staged.receipt.discovery_finding = Some(
                Finding::new(
                    "batch_archive_inventory",
                    "Members are admitted across the batch under the archive inventory.",
                )
                .at(Locator::Source),
            );
            if previous.is_some_and(|receipt| {
                receipt
                    .discovery_finding
                    .as_ref()
                    .map(|finding| finding.code.as_str())
                    != Some("batch_archive_inventory")
            }) {
                return Err(RunError::Conflict(
                    "archive delivery key already belongs to ordinary workspace intake".into(),
                ));
            }
        }
        if let Some(mut mail) = mail {
            let source =
                staged.receipt.source.as_ref().ok_or_else(|| {
                    RunError::Invalid("authenticated mail could not be read".into())
                })?;
            let copy = staged
                .copy
                .as_ref()
                .expect("a source version has a stored snapshot");
            mail.verify_bytes(source, copy.path())?;
            staged.receipt.mail = Some(mail.provenance);
        }
        if let Some(previous) = previous {
            if same_delivery(previous, &staged.receipt) {
                return Ok(previous.clone());
            }
            return Err(RunError::Conflict(
                "delivery key was already used for another request".into(),
            ));
        }
        let bytes = staged
            .receipt
            .source
            .as_ref()
            .map_or(0, |object| object.bytes);
        check_capacity(&receipts, 1, bytes)?;
        let mut staged = vec![(0_u8, staged)];
        let mut next = 0;
        let mut committed_bytes = bytes;
        let mut nested_bytes = 0;
        while next < staged.len() {
            let (depth, item) = &mut staged[next];
            let parent = item.receipt.occurrence;
            if batch_archive_zip_only.is_none()
                && role == SourceRole::Document
                && let Some((source, copy)) = item.receipt.source.as_ref().zip(item.copy.as_ref())
                && crate::containers::has_discovery(source.format, copy.path())?
            {
                if *depth >= MAX_DISCOVERY_DEPTH {
                    item.receipt.discovery_finding = Some(
                        Finding::new(
                            "nested_discovery_limit",
                            "Container nesting exceeds the local discovery limit",
                        )
                        .at(Locator::Source),
                    );
                } else {
                    let password = if source.format == SourceFormat::SevenZip {
                        crate::source_password::read(
                            "DOXRAY_7Z_PASSWORD_DIR",
                            &self.root,
                            &source.sha256,
                        )?
                    } else {
                        None
                    };
                    let mut discovery = crate::containers::discover(
                        source.format,
                        copy.path(),
                        password.as_deref(),
                    )?;
                    if item.receipt.mail.as_ref().is_some_and(|mail| mail.pdf_attachments_only) {
                        discovery.restrict_to_pdf_attachments()?;
                    }
                    item.receipt.discovery_finding = discovery.finding;
                    let child_bytes = discovery
                        .children
                        .iter()
                        .map(|child| child.payload.as_ref().map_or(0, crate::containers::Payload::len))
                        .sum::<u64>();
                    let depth = *depth + 1;
                    if nested_bytes + child_bytes > 64 << 20
                        || check_capacity(
                            &receipts,
                            staged.len() + discovery.children.len(),
                            committed_bytes + child_bytes,
                        )
                        .is_err()
                    {
                        staged[next].1.receipt.discovery_finding = Some(
                            Finding::new(
                                "workspace_discovery_limit",
                                "Workspace capacity cannot account for all discovered children",
                            )
                            .at(Locator::Source),
                        );
                    } else {
                        for child in discovery.children {
                            let sequence = occurrence + staged.len() as u64;
                            staged.push((depth, self.stage_child(parent, sequence, key, child)?));
                        }
                        committed_bytes += child_bytes;
                        nested_bytes += child_bytes;
                    }
                }
            }
            next += 1;
        }
        let mut batch = Vec::with_capacity(staged.len());
        for (_, item) in staged {
            self.persist_object(&item.receipt, item.copy)?;
            batch.push(item.receipt);
        }
        self.write_json_new(
            &self
                .root
                .join("admissions")
                .join(format!("{occurrence:020}.json")),
            &batch,
        )?;
        Ok(batch.remove(0))
    }

    pub(crate) fn batch_members(self) -> Result<BatchMembers> {
        let lock = self.lock()?;
        let receipts = self.admissions()?;
        let sealed = self.manifest()?.is_some();
        Ok(BatchMembers {
            workspace: self,
            _lock: lock,
            receipts,
            sealed,
        })
    }

    fn admit_batch_member(
        &self,
        receipts: &mut Vec<Receipt>,
        sealed: bool,
        key: &str,
        parent: u64,
        archive_sha256: &str,
        child: crate::containers::Child,
        mixed_containers: bool,
    ) -> Result<Receipt> {
        check_key(key)?;
        let old = receipts
            .iter()
            .find(|receipt| receipt.parent.is_none() && receipt.delivery_key == key);
        if old.is_none() && sealed {
            return Err(RunError::Conflict(
                "archive member partition is already sealed".into(),
            ));
        }
        let occurrence = old.map_or(receipts.len() as u64 + 1, |old| old.occurrence);
        let member = child.edge.clone();
        let mut staged = self.stage_child(0, occurrence, key, child)?;
        staged.receipt.parent = None;
        staged.receipt.archive_origin = Some(ArchiveOrigin {
            batch_parent: parent,
            archive_sha256: archive_sha256.into(),
            member,
        });
        if let Some(source) = staged
            .receipt
            .source
            .as_ref()
            .filter(|source| source.format.is_container())
        {
            let (code, detail) = if source.format == SourceFormat::Zip {
                (
                    "nested_archive_inventory",
                    "See the batch archive inventory and child receipts for coverage of this nested ZIP.",
                )
            } else if mixed_containers {
                (
                    "nested_container_inventory",
                    "See the pinned batch archive inventory and child receipts for this container's discovery result.",
                )
            } else {
                (
                    "nested_discovery_pending",
                    "This nested container is outside the batch ZIP traversal profile.",
                )
            };
            staged.receipt.discovery_finding = Some(Finding::new(code, detail).at(Locator::Source));
        }
        if let Some(old) = old {
            return if same_delivery(old, &staged.receipt) {
                Ok(old.clone())
            } else {
                Err(RunError::Conflict(
                    "archive member key already belongs to different bytes or lineage".into(),
                ))
            };
        }
        check_capacity(
            receipts,
            1,
            staged
                .receipt
                .source
                .as_ref()
                .map_or(0, |source| source.bytes),
        )?;
        self.persist_object(&staged.receipt, staged.copy)?;
        self.write_json_new(
            &self
                .root
                .join("admissions")
                .join(format!("{occurrence:020}.json")),
            &[&staged.receipt],
        )?;
        receipts.push(staged.receipt.clone());
        Ok(staged.receipt)
    }

    pub fn receipts(&self) -> Result<Vec<Receipt>> {
        let _lock = self.lock()?;
        let Some(manifest) = self.manifest()? else {
            return self.admissions();
        };
        Ok(self.state(&manifest)?.receipts)
    }

    /// Materialize a bounded, explicitly selected parent ZIP window into the
    /// draft. The unselected central records remain in the separate audit.
    pub fn attach_zip_members(
        &self,
        parent: u64,
        key: &str,
        selected: &BTreeSet<u64>,
    ) -> Result<Vec<Receipt>> {
        check_key(key)?;
        if selected.is_empty() || selected.len() > 32 || selected.contains(&0) {
            return Err(RunError::Invalid(
                "select 1–32 nonzero ZIP member ordinals".into(),
            ));
        }
        let key = digest(serde_json::to_vec(&("zip-member-admission-v1", key))?);
        let _lock = self.lock()?;
        let receipts = self.admissions()?;
        let related: Vec<_> = receipts
            .iter()
            .filter(|receipt| receipt.delivery_key == key)
            .collect();
        if !related.is_empty() {
            let prior: BTreeSet<_> = related
                .iter()
                .filter_map(|receipt| zip_ordinal(receipt, parent))
                .collect();
            if prior != *selected || related.len() != selected.len() {
                return Err(RunError::Conflict(
                    "ZIP selection key was used for a different parent or member set".into(),
                ));
            }
            return Ok(related.into_iter().cloned().collect());
        }
        if self.manifest()?.is_some() {
            return Err(RunError::Conflict(
                "select ZIP members before sealing the draft".into(),
            ));
        }
        let parent_receipt = receipts
            .iter()
            .find(|receipt| receipt.occurrence == parent)
            .ok_or_else(|| RunError::Invalid("ZIP selection parent does not exist".into()))?;
        let source = parent_receipt
            .source
            .as_ref()
            .filter(|source| source.format == SourceFormat::Zip)
            .ok_or_else(|| RunError::Invalid("selection parent is not a retained ZIP".into()))?;
        let password =
            crate::source_password::read("DOXRAY_ZIP_PASSWORD_DIR", &self.root, &source.sha256)?;
        if parent_receipt.role != SourceRole::Document
            || receipts.iter().any(|receipt| {
                zip_ordinal(receipt, parent).is_some_and(|ordinal| selected.contains(&ordinal))
                    && !(password.is_some()
                        && receipt.source.is_none()
                        && receipt.rejected.as_ref().is_some_and(|finding| {
                            finding.code == "archive_member_rejected"
                                && matches!(
                                    finding.detail.as_str(),
                                    "encrypted ZIP entry" | crate::zipmeta::PASSWORD_REQUIRED
                                )
                        }))
            })
        {
            return Err(RunError::Conflict(
                "ZIP selection overlaps existing admissions or is outside the document scope"
                    .into(),
            ));
        }
        check_capacity(&receipts, selected.len(), 0)?;
        let object = self.object_path(source)?;
        verify_file(&object, &source.sha256, source.bytes)?;
        let discovery =
            crate::zipmeta::selected(File::open(object)?, selected, 32 << 20, password.as_deref());
        if let Some(finding) = discovery.finding {
            return Err(RunError::Invalid(finding.detail));
        }
        let expanded = discovery
            .children
            .iter()
            .map(|child| child.payload.as_ref().map_or(0, crate::containers::Payload::len))
            .sum();
        check_capacity(&receipts, discovery.children.len(), expanded)?;
        let first = receipts.len() as u64 + 1;
        let mut batch = Vec::with_capacity(discovery.children.len());
        for (index, child) in discovery.children.into_iter().enumerate() {
            let mut stage = self.stage_child(parent, first + index as u64, &key, child)?;
            if stage
                .receipt
                .source
                .as_ref()
                .is_some_and(|source| source.format.is_container())
            {
                stage.receipt.discovery_finding = Some(
                    Finding::new(
                        "nested_discovery_pending",
                        "Selected member is itself a container",
                    )
                    .at(Locator::Source),
                );
            }
            self.persist_object(&stage.receipt, stage.copy)?;
            batch.push(stage.receipt);
        }
        self.write_json_new(
            &self
                .root
                .join("admissions")
                .join(format!("{first:020}.json")),
            &batch,
        )?;
        Ok(batch)
    }

    /// Pin the input cutoff and the workflow, reader and evidence versions.
    pub fn seal(&self) -> Result<RunManifest> {
        self.seal_with(None)
    }

    /// An omitted selection keeps the existing workflow, or uses the general
    /// document analysis preset for a new run.
    pub fn seal_with(&self, workflow: Option<Workflow>) -> Result<RunManifest> {
        self.seal_if(workflow, None, |_| Ok(()))
    }

    pub(crate) fn seal_if(
        &self,
        workflow: Option<Workflow>,
        mail_trigger: Option<&str>,
        check: impl FnOnce(&[Receipt]) -> Result<()>,
    ) -> Result<RunManifest> {
        let _lock = self.lock()?;
        let receipts = self.admissions()?;
        check(&receipts)?;
        if let Some(existing) = self.manifest()? {
            if workflow.is_some_and(|requested| requested.id() != existing.workflow) {
                return Err(RunError::Conflict(
                    "workflow is already pinned for this run".into(),
                ));
            }
            if let Some(key) = mail_trigger {
                if let Some(previous) = &existing.mail_trigger {
                    if previous != key {
                        return Err(RunError::Conflict(
                            "mail cutoff already has a different trigger key".into(),
                        ));
                    }
                } else {
                    // Previously sealed drafts used a separate trigger file.
                    let marker = self.root.join("mail-trigger.json");
                    match read_optional_json::<String>(&marker)? {
                        Some(previous) if previous == key => {}
                        Some(_) => {
                            return Err(RunError::Conflict(
                                "mail cutoff already has a different trigger key".into(),
                            ));
                        }
                        None => self.write_json_new(&marker, &key)?,
                    }
                }
            }
            return Ok(existing);
        }
        if receipts.is_empty() {
            return Err(RunError::Invalid(
                "admit at least one input before sealing".into(),
            ));
        }
        let mut manifest = RunManifest::new(receipts.len() as u64, workflow.unwrap_or_default());
        manifest.mail_trigger = mail_trigger.map(str::to_owned);
        self.write_json_new(&self.root.join("manifest.json"), &manifest)?;
        Ok(manifest)
    }

    /// Publish the original revision. An interrupted build can be retried.
    pub fn publish(&self) -> Result<Publication> {
        let manifest = self.require_manifest()?;
        let runtime = crate::runtime::Runtime::open(self)?;
        use crate::runtime::Phase;
        if runtime.status()?.phase == Phase::Ready {
            runtime.start(manifest.mail_trigger.as_deref().unwrap_or("local-publish-v1"))?;
        }
        let status = runtime.work()?;
        if status.phase != Phase::Published {
            return Err(RunError::Conflict(status.failure.unwrap_or_else(|| {
                format!("publication is in phase {:?}; see run status", status.phase,)
            })));
        }
        self.publication(1)
    }

    pub(crate) fn publish_with(
        &self,
        progress: impl FnMut(u64, u64) -> Result<()>,
        commit: impl FnOnce(&Path, &Path) -> Result<()>,
    ) -> Result<Publication> {
        let _lock = self.lock()?;
        let manifest = self.require_manifest()?;
        if self.bundle(1).is_dir() {
            return self.checked_publication(1);
        }
        let state = self.state(&manifest)?;
        self.publish_bundle(&manifest, 1, &state, None, progress, commit)
    }

    /// Publish an append-only correction using replacement source bytes.
    /// Every replacement preserves the old receipt's role.
    pub fn revise(
        &self,
        expected: u64,
        key: &str,
        reason: &str,
        replacements: &[(u64, PathBuf)],
    ) -> Result<Publication> {
        check_key(key)?;
        let reason = reason.trim();
        if reason.is_empty()
            || reason.len() > 512
            || replacements.is_empty()
            || replacements.len() > MAX_RECEIPTS
        {
            return Err(RunError::Invalid(
                "provide a bounded correction reason and at least one source replacement".into(),
            ));
        }
        let mut requests: Vec<_> = replacements.iter().collect();
        requests.sort_by_key(|(id, _)| *id);
        if requests.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Err(RunError::Invalid(
                "a correction cannot replace an occurrence twice".into(),
            ));
        }
        let _lock = self.lock()?;
        let manifest = self.require_manifest()?;
        let mut state = self.state(&manifest)?;
        if !self.bundle(1).is_dir() {
            return Err(RunError::Conflict(
                "publish the initial revision first".into(),
            ));
        }
        if let Some(prior) = state
            .amendments
            .iter()
            .find(|amendment| amendment.delivery_key == key)
        {
            if prior.expected != expected
                || prior.reason != reason
                || prior.replacements.len() != requests.len()
            {
                return Err(RunError::Conflict(
                    "correction key was already used for another request".into(),
                ));
            }
            for (replacement, (previous, path)) in prior.replacements.iter().zip(requests) {
                let receipt = &replacement.receipt;
                if replacement.previous != *previous
                    || !same_delivery(
                        &self
                            .stage(receipt.occurrence, key, receipt.role, path, false)?
                            .receipt,
                        receipt,
                    )
                {
                    return Err(RunError::Conflict(
                        "correction key was already used for another request".into(),
                    ));
                }
            }
            return self.checked_publication(expected + 1);
        }
        let current = state.amendments.len() as u64 + 1;
        if expected != current {
            return Err(RunError::Conflict(format!(
                "expected revision {expected}, current revision is {current}"
            )));
        }
        if current >= MAX_REVISIONS {
            return Err(RunError::Invalid(
                "revision limit reached for this workspace".into(),
            ));
        }
        check_capacity(&state.receipts, requests.len(), 0)?;
        let mut staged = Vec::with_capacity(requests.len());
        let mut added_bytes = 0_u64;
        for (previous, path) in requests {
            let old = state
                .receipts
                .iter()
                .find(|entry| entry.occurrence == *previous)
                .filter(|entry| !state.superseded.contains_key(&entry.occurrence))
                .ok_or_else(|| {
                    RunError::Conflict(format!(
                        "occurrence {previous} is absent or already superseded"
                    ))
                })?;
            let occurrence = state.receipts.len() as u64 + staged.len() as u64 + 1;
            let mut item = self.stage(occurrence, key, old.role, path, false)?;
            let Some(source) = &item.receipt.source else {
                let detail = item
                    .receipt
                    .rejected
                    .as_ref()
                    .map_or("", |issue| issue.detail.as_str());
                return Err(RunError::Invalid(format!(
                    "replacement for occurrence {previous} was not admitted: {detail}"
                )));
            };
            if old
                .source
                .as_ref()
                .is_some_and(|source| source.format.is_container())
                || source.format.is_container()
            {
                return Err(RunError::Invalid("correct individual inputs or members; container replacement requires a new run".into()));
            }
            item.receipt.parent = old.parent.clone();
            item.receipt.archive_origin = old.archive_origin.clone();
            added_bytes += source.bytes;
            check_capacity(&state.receipts, staged.len() + 1, added_bytes)?;
            staged.push((*previous, item));
        }
        let mut amendment = Amendment {
            expected,
            delivery_key: key.into(),
            reason: reason.into(),
            replacements: Vec::new(),
        };
        for (previous, item) in staged {
            self.persist_object(&item.receipt, item.copy)?;
            state.superseded.insert(previous, item.receipt.occurrence);
            state.receipts.push(item.receipt.clone());
            amendment.replacements.push(Replacement {
                previous,
                receipt: item.receipt,
            });
        }
        self.publish_bundle(
            &manifest,
            current + 1,
            &state,
            Some(&amendment),
            |_, _| Ok(()),
            rename_bundle,
        )
    }

    pub fn publication(&self, revision: u64) -> Result<Publication> {
        let _lock = self.lock()?;
        self.checked_publication(revision)
    }

    pub fn report(&self, revision: u64) -> Result<Report> {
        let _lock = self.lock()?;
        self.checked_publication(revision)?;
        read_json(&self.bundle(revision).join("report.json"))
    }

    pub fn evidence(&self, revision: u64) -> Result<Vec<EvidenceBlock>> {
        let _lock = self.lock()?;
        self.checked_publication(revision)?;
        read_json(&self.bundle(revision).join("evidence.json"))
    }

    pub(crate) fn open_artifact(&self, revision: u64, name: &str) -> Result<(Artifact, File)> {
        let _lock = self.lock()?;
        let bundle = self.bundle(revision);
        let publication = self.publication_index(revision)?;
        let artifact = publication
            .artifacts
            .into_iter()
            .find(|artifact| artifact.name == name)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "artifact is not in the publication",
                )
            })?;
        let mut file = File::open(bundle.join(&artifact.name)).map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                RunError::Invalid(format!(
                    "published artifact {} is missing; restore the run",
                    artifact.name
                ))
            } else {
                error.into()
            }
        })?;
        verify_reader(&mut file, &artifact.sha256, artifact.bytes, name)?;
        file.rewind()?;
        Ok((artifact, file))
    }

    pub(crate) fn verify_integrity(&self) -> Result<(usize, u64)> {
        let _lock = self.lock()?;
        let manifest = self.require_manifest()?;
        let state = self.state(&manifest)?;
        for receipt in &state.receipts {
            if let Some(source) = &receipt.source {
                verify_file(&self.object_path(source)?, &source.sha256, source.bytes)?;
            }
        }
        let revision_count = if self.bundle(1).is_dir() {
            state.amendments.len() as u64 + 1
        } else {
            0
        };
        for revision in 1..=revision_count {
            let publication = self.checked_publication(revision)?;
            let bundle = self.bundle(revision);
            let report: Report = read_json(&bundle.join("report.json"))?;
            if report.revision != revision
                || report.manifest != manifest
                || report
                    .records
                    .iter()
                    .enumerate()
                    .any(|(index, record)| record.occurrence != index as u64 + 1)
            {
                return Err(RunError::Invalid(
                    "report lineage does not match the sealed workspace".into(),
                ));
            }
            verify_citations(
                &report,
                &read_json::<Vec<_>>(&bundle.join("evidence.json"))?,
            )?;
            if publication
                .artifacts
                .iter()
                .any(|artifact| artifact.name == RECORDS_ARTIFACT)
            {
                let mut stream =
                    io::BufReader::new(File::open(bundle.join(RECORDS_ARTIFACT))?).lines();
                for record in &report.records {
                    let line = stream.next().transpose()?.ok_or_else(|| {
                        RunError::Invalid("published record stream is truncated".into())
                    })?;
                    if serde_json::from_str::<ReportRecord>(&line)? != *record {
                        return Err(RunError::Invalid(
                            "published record stream disagrees with the report".into(),
                        ));
                    }
                }
                if stream.next().transpose()?.is_some() {
                    return Err(RunError::Invalid(
                        "published record stream contains extra rows".into(),
                    ));
                }
            }
        }
        if let Some(snapshot) = read_optional_json::<Snapshot>(&self.root.join("snapshot.json"))? {
            let (hash, _) = hash_stream(File::open(self.root.join("manifest.json"))?)?;
            if snapshot.schema_version != SCHEMA_VERSION
                || snapshot.manifest_sha256 != hash
                || snapshot.receipt_count > state.receipts.len()
                || snapshot.revision_count > revision_count
            {
                return Err(RunError::Invalid(
                    "snapshot marker does not match restored data".into(),
                ));
            }
        }
        crate::extraction::visit_publications(self, None, revision_count)?;
        Ok((state.receipts.len(), revision_count))
    }

    /// Export a consistent sealed run to a fresh directory. The snapshot
    /// retains data and review history and starts a separate delivery scope.
    pub fn snapshot(&self, destination: &Path) -> Result<Snapshot> {
        let _lock = self.lock()?;
        let manifest = self.require_manifest()?;
        let state = self.state(&manifest)?;
        let parent = destination
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .canonicalize()?;
        let name = destination
            .file_name()
            .ok_or_else(|| RunError::Invalid("snapshot directory name is required".into()))?;
        if parent.starts_with(&self.root) {
            return Err(RunError::Invalid(
                "snapshot must be outside the source workspace".into(),
            ));
        }
        let destination = parent.join(name);
        fs::create_dir(&destination)?;
        let candidate = Builder::new()
            .prefix(".snapshot-")
            .tempdir_in(&destination)?;
        let copy = Self::open(candidate.path())?;
        for receipt in &state.receipts {
            if let Some(source) = &receipt.source {
                let output = copy.object_path(source)?;
                if !output.exists() {
                    copy_immutable(&self.object_path(source)?, &output)?;
                }
            }
        }
        for admission in self.admission_paths()? {
            let name = admission.file_name().expect("admission file has a name");
            copy_immutable(&admission, &copy.root.join("admissions").join(name))?;
        }
        copy_immutable(
            &self.root.join("manifest.json"),
            &copy.root.join("manifest.json"),
        )?;
        // A historical snapshot does not contain valid provider usage state.
        copy.write_json_new(&copy.root.join("provider-disabled.json"), &true)?;

        let revisions = if self.bundle(1).is_dir() {
            state.amendments.len() as u64 + 1
        } else {
            0
        };
        for revision in 1..=revisions {
            let publication = self.publication_index(revision)?;
            let target = copy.bundle(revision);
            fs::create_dir(&target)?;
            for name in publication
                .artifacts
                .iter()
                .map(|artifact| artifact.name.as_str())
                .chain(std::iter::once("publication.json"))
            {
                copy_immutable(&self.bundle(revision).join(name), &target.join(name))?;
            }
            sync_directory(&target)?;
        }
        for name in ["objects", "admissions", "revisions"] {
            sync_directory(&copy.root.join(name))?;
        }
        crate::extraction::visit_publications(self, Some(&copy), revisions)?;
        let (receipt_count, revision_count) = copy.verify_integrity()?;
        if receipt_count != state.receipts.len() || revision_count != revisions {
            return Err(RunError::Invalid(
                "snapshot census differs from the source workspace".into(),
            ));
        }
        let (manifest_sha256, _) = hash_stream(File::open(copy.root.join("manifest.json"))?)?;
        let snapshot = Snapshot {
            schema_version: SCHEMA_VERSION,
            receipt_count,
            revision_count,
            manifest_sha256,
        };
        copy.write_json_new(&copy.root.join("snapshot.json"), &snapshot)?;
        rename_bundle(candidate.path(), &destination.join("workspace"))?;
        sync_directory(&parent)?;
        let snapshot_path = destination
            .join("workspace")
            .to_str()
            .ok_or_else(|| RunError::Invalid("snapshot path is not valid UTF-8".into()))?
            .to_owned();
        let ledger_path = self.root.join("snapshots-v1.json");
        let mut ledger = read_optional_json::<SnapshotLedger>(&ledger_path)?.unwrap_or_default();
        ledger.entries.push(SnapshotRecord {
            path: snapshot_path,
            receipt_count,
            revision_count: revisions,
            manifest_sha256: snapshot.manifest_sha256.clone(),
            created_unix: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .map(|elapsed| elapsed.as_secs()),
        });
        replace_json(&ledger_path, &ledger)?;
        Ok(snapshot)
    }

    /// Path to an immutable publication once returned by `publish` or `revise`.
    pub fn bundle(&self, revision: u64) -> PathBuf {
        self.root.join("revisions").join(format!("{revision:020}"))
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn open_source(&self, occurrence: u64) -> Result<(Receipt, PathBuf)> {
        let receipt = self
            .receipts()?
            .into_iter()
            .find(|receipt| receipt.occurrence == occurrence)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "source occurrence not found")
            })?;
        let source = receipt
            .source
            .as_ref()
            .ok_or_else(|| RunError::Invalid("source occurrence has no intact bytes".into()))?;
        let path = self.object_path(source)?;
        verify_file(&path, &source.sha256, source.bytes)?;
        Ok((receipt, path))
    }

    pub(crate) fn manifest(&self) -> Result<Option<RunManifest>> {
        read_optional_json(&self.root.join("manifest.json"))
    }

    fn require_manifest(&self) -> Result<RunManifest> {
        self.manifest()?
            .ok_or_else(|| RunError::Conflict("seal the run first".into()))
    }

    fn admission_paths(&self) -> Result<Vec<PathBuf>> {
        let root = self.root.join("admissions");
        let mut paths = Vec::new();
        for entry in fs::read_dir(&root)? {
            let entry = entry?;
            let name = entry.file_name();
            if let Some(name) = name.to_str().and_then(|name| name.strip_suffix(".json"))
                && name.len() == 20
                && name.bytes().all(|byte| byte.is_ascii_digit())
            {
                paths.push(entry.path());
            }
        }
        paths.sort_unstable();
        Ok(paths)
    }

    fn admissions(&self) -> Result<Vec<Receipt>> {
        let root = self.root.join("admissions");
        let mut receipts = Vec::new();
        for path in self.admission_paths()? {
            let batch: Vec<Receipt> = read_json(&path)?;
            let first = receipts.len() as u64 + 1;
            if batch.is_empty() || path != root.join(format!("{first:020}.json")) {
                return Err(RunError::Invalid(
                    "admission journal is out of sequence or has an unsupported schema".into(),
                ));
            }
            let key = batch[0].delivery_key.clone();
            let selected = batch[0].parent.as_ref().map(|parent| parent.occurrence);
            for (index, receipt) in batch.into_iter().enumerate() {
                let parents_match = match &receipt.parent {
                    Some(parent) if selected.is_some() => {
                        selected == Some(parent.occurrence)
                            && parent.occurrence < first
                            && matches!(parent.edge, SourceEdge::ZipMember { .. })
                            && receipts
                                .get((parent.occurrence.saturating_sub(1)) as usize)
                                .is_some_and(|owner: &Receipt| {
                                    owner.occurrence == parent.occurrence
                                        && owner.source.as_ref().is_some_and(|source| {
                                            source.format == SourceFormat::Zip
                                        })
                                })
                    }
                    Some(parent) => {
                        index != 0 && (first..receipt.occurrence).contains(&parent.occurrence)
                    }
                    None => index == 0 && selected.is_none(),
                };
                if receipt.occurrence != first + index as u64
                    || receipt.schema_version != SCHEMA_VERSION
                    || receipt.delivery_key != key
                    || !parents_match
                {
                    return Err(RunError::Invalid(
                        "invalid receipt or lineage in admission journal".into(),
                    ));
                }
                receipts.push(receipt);
            }
        }
        Ok(receipts)
    }

    fn state(&self, manifest: &RunManifest) -> Result<State> {
        let receipts = self.admissions()?;
        if receipts.len() as u64 != manifest.cutoff {
            return Err(RunError::Invalid(
                "admission journal does not match the sealed cutoff".into(),
            ));
        }
        let mut state = State {
            receipts,
            superseded: BTreeMap::new(),
            amendments: Vec::new(),
        };
        for revision in 2..=MAX_REVISIONS {
            let bundle = self.bundle(revision);
            if !bundle.is_dir() {
                break;
            }
            self.checked_publication(revision)?;
            let amendment: Amendment = read_json(&bundle.join("amendment.json"))?;
            if amendment.expected != revision - 1 || amendment.replacements.is_empty() {
                return Err(RunError::Invalid("invalid correction history".into()));
            }
            for replacement in &amendment.replacements {
                let occurrence = state.receipts.len() as u64 + 1;
                let previous = state
                    .receipts
                    .iter()
                    .find(|receipt| receipt.occurrence == replacement.previous);
                if replacement.receipt.occurrence != occurrence
                    || previous.is_none_or(|old| {
                        old.role != replacement.receipt.role
                            || old.parent != replacement.receipt.parent
                            || old.archive_origin != replacement.receipt.archive_origin
                    })
                    || state
                        .superseded
                        .insert(replacement.previous, occurrence)
                        .is_some()
                {
                    return Err(RunError::Invalid(
                        "invalid source lineage in the correction history".into(),
                    ));
                }
                state.receipts.push(replacement.receipt.clone());
            }
            state.amendments.push(amendment);
        }
        Ok(state)
    }

    fn stage(
        &self,
        occurrence: u64,
        key: &str,
        role: SourceRole,
        path: &Path,
        batch_archive: bool,
    ) -> Result<Staged> {
        let name = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned();
        let mut receipt = Receipt {
            schema_version: SCHEMA_VERSION,
            occurrence,
            delivery_key: key.into(),
            name,
            role,
            source: None,
            parent: None,
            archive_origin: None,
            rejected: None,
            discovery_finding: None,
            mail: None,
            failed_input_path_sha256: None,
        };
        let limit = if role == SourceRole::Document {
            MAX_SEEKABLE_BYTES
        } else {
            MAX_SOURCE_BYTES
        };
        let directory = self.object_directory()?;
        let requested = fs::metadata(path)
            .map(|value| value.len().min(limit))
            .unwrap_or(0);
        crate::resources::reserve_disk(&directory, requested)?;
        let temporary = NamedTempFile::new_in(directory)?;
        match crate::copy_source(path, limit, temporary) {
            Ok((copy, bytes, sha256, is_pdf)) => {
                let format = crate::containers::source_format(copy.path(), &receipt.name, is_pdf)?;
                if bytes > MAX_SOURCE_BYTES
                    && !matches!(
                        format,
                        crate::contracts::SourceFormat::Pdf | crate::contracts::SourceFormat::Zip
                    )
                    && !(batch_archive && crate::containers::supports_batch_inventory(format))
                {
                    receipt.rejected = Some(
                        Finding::new(
                            "file_too_large",
                            "Only file-backed PDF, ZIP and batch archive lanes accept more than 50 MiB",
                        )
                        .at(Locator::Source),
                    );
                    receipt.failed_input_path_sha256 =
                        Some(digest(path.as_os_str().as_encoded_bytes()));
                    return Ok(Staged {
                        receipt,
                        copy: None,
                    });
                }
                receipt.source = Some(SourceVersion {
                    sha256,
                    bytes,
                    format,
                });
                Ok(Staged {
                    receipt,
                    copy: Some(copy),
                })
            }
            Err(crate::SnapshotError::Input(error)) => {
                let code = if error.kind() == io::ErrorKind::FileTooLarge {
                    "file_too_large"
                } else {
                    "input_unavailable"
                };
                receipt.rejected = Some(Finding::new(code, error.to_string()).at(Locator::Source));
                receipt.failed_input_path_sha256 =
                    Some(digest(path.as_os_str().as_encoded_bytes()));
                Ok(Staged {
                    receipt,
                    copy: None,
                })
            }
            Err(crate::SnapshotError::Storage(error)) => Err(error.into()),
        }
    }

    fn stage_child(
        &self,
        parent: u64,
        occurrence: u64,
        key: &str,
        child: crate::containers::Child,
    ) -> Result<Staged> {
        let mut receipt = Receipt {
            schema_version: SCHEMA_VERSION,
            occurrence,
            delivery_key: key.into(),
            name: child.name,
            role: SourceRole::Document,
            source: None,
            parent: Some(Parent {
                occurrence: parent,
                edge: child.edge,
            }),
            archive_origin: None,
            rejected: child.finding,
            discovery_finding: None,
            mail: None,
            failed_input_path_sha256: None,
        };
        let Some(payload) = child.payload else {
            return Ok(Staged {
                receipt,
                copy: None,
            });
        };
        let directory = self.object_directory()?;
        crate::resources::reserve_disk(&directory, payload.len())?;
        let temporary = NamedTempFile::new_in(directory)?;
        let (copy, bytes, sha256, is_pdf) = payload.with_reader(|reader| {
            crate::copy_stream(reader, MAX_SOURCE_BYTES, temporary).map_err(|error| {
                match error {
                    crate::SnapshotError::Input(error) | crate::SnapshotError::Storage(error) => {
                        error
                    }
                }
            })
        })?;
        if bytes != payload.len() {
            return Err(RunError::Invalid("staged archive member size changed".into()));
        }
        let format = crate::containers::source_format(copy.path(), &receipt.name, is_pdf)?;
        receipt.source = Some(SourceVersion {
            sha256,
            bytes,
            format,
        });
        Ok(Staged {
            receipt,
            copy: Some(copy),
        })
    }

    fn persist_object(&self, receipt: &Receipt, copy: Option<NamedTempFile>) -> Result<()> {
        let Some((source, copy)) = receipt.source.as_ref().zip(copy) else {
            return Ok(());
        };
        let path = self.object_path(source)?;
        copy.as_file().sync_all()?;
        match copy.persist_noclobber(&path) {
            Ok(_) => {}
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                verify_file(&path, &source.sha256, source.bytes)?;
            }
            Err(error) => return Err(error.error.into()),
        }
        sync_directory(&self.object_directory()?)?;
        Ok(())
    }

    fn object_path(&self, source: &SourceVersion) -> Result<PathBuf> {
        Ok(self.object_directory()?.join(checked_object_name(source)?))
    }

    fn write_json_new(&self, path: &Path, value: &impl Serialize) -> Result<()> {
        write_json_new(path, value)
    }

    fn publish_bundle(
        &self,
        manifest: &RunManifest,
        revision: u64,
        state: &State,
        amendment: Option<&Amendment>,
        mut progress: impl FnMut(u64, u64) -> Result<()>,
        commit: impl FnOnce(&Path, &Path) -> Result<()>,
    ) -> Result<Publication> {
        if !manifest.supported() {
            return Err(RunError::Conflict(
                "this binary does not support the run's pinned versions".into(),
            ));
        }
        let mut paths = Vec::with_capacity(state.receipts.len());
        let total = state.receipts.len() as u64;
        for (index, receipt) in state.receipts.iter().enumerate() {
            progress(index as u64, total * 2)?;
            let path = match &receipt.source {
                Some(source) if !state.superseded.contains_key(&receipt.occurrence) => {
                    let path = self.object_path(source)?;
                    verify_file(&path, &source.sha256, source.bytes)?;
                    Some(path)
                }
                _ => None,
            };
            paths.push(path);
        }
        let inputs: Vec<_> = state
            .receipts
            .iter()
            .cloned()
            .zip(paths.iter().map(Option::as_deref))
            .collect();
        let observations = crate::checkpoints::Checkpoints::open(&self.root)?;
        let (report, evidence) = crate::workflow::execute(
            manifest,
            revision,
            &inputs,
            &state.superseded,
            &observations,
            |index| progress(total + index as u64, total * 2),
        )?;
        verify_citations(&report, &evidence)?;
        progress(total * 2, total * 2)?;
        self.write_publication(&report, &evidence, amendment, commit)
    }

    fn write_publication(
        &self,
        report: &Report,
        evidence: &[EvidenceBlock],
        amendment: Option<&Amendment>,
        commit: impl FnOnce(&Path, &Path) -> Result<()>,
    ) -> Result<Publication> {
        let revision = report.revision;
        let (word, pdf) = crate::output::render(report)?;
        let parent = self.root.join("revisions");
        let temporary = Builder::new().prefix(".staging-").tempdir_in(&parent)?;
        let mut files = Vec::new();
        for (name, bytes) in
            ARTIFACT_NAMES
                .into_iter()
                .zip([json_bytes(report)?, word, pdf, json_bytes(&evidence)?])
        {
            write_bytes(&temporary.path().join(name), &bytes)?;
            files.push(Artifact {
                name: name.into(),
                sha256: digest(&bytes),
                bytes: bytes.len() as u64,
            });
        }
        let records_path = temporary.path().join(RECORDS_ARTIFACT);
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&records_path)?;
        let mut output = io::BufWriter::new(file);
        for record in &report.records {
            serde_json::to_writer(&mut output, record)?;
            output.write_all(b"\n")?;
        }
        output.flush()?;
        output.get_ref().sync_all()?;
        let (sha256, bytes) = hash_stream(File::open(records_path)?)?;
        files.push(Artifact {
            name: RECORDS_ARTIFACT.into(),
            sha256,
            bytes,
        });
        if let Some(amendment) = amendment {
            let name = "amendment.json";
            let bytes = json_bytes(amendment)?;
            write_bytes(&temporary.path().join(name), &bytes)?;
            files.push(Artifact {
                name: name.into(),
                sha256: digest(&bytes),
                bytes: bytes.len() as u64,
            });
        }
        let publication = Publication {
            schema_version: SCHEMA_VERSION,
            revision,
            artifacts: files,
        };
        write_bytes(
            &temporary.path().join("publication.json"),
            &json_bytes(&publication)?,
        )?;
        sync_directory(temporary.path())?;
        commit(temporary.path(), &self.bundle(revision))?;
        Ok(publication)
    }

    fn publication_index(&self, revision: u64) -> Result<Publication> {
        let bundle = self.bundle(revision);
        let publication: Publication = read_json(&bundle.join("publication.json"))?;
        let mut names = publication.artifacts.iter().map(|item| item.name.as_str());
        let body_valid = names.by_ref().take(ARTIFACT_NAMES.len()).eq(ARTIFACT_NAMES);
        // M1 publications predate the record stream and remain addressable.
        let trailer: Vec<_> = names.collect();
        let trailer_valid = if revision > 1 {
            trailer == ["amendment.json"] || trailer == [RECORDS_ARTIFACT, "amendment.json"]
        } else {
            trailer.is_empty() || trailer == [RECORDS_ARTIFACT]
        };
        if publication.revision != revision
            || publication.schema_version != SCHEMA_VERSION
            || !body_valid
            || !trailer_valid
        {
            return Err(RunError::Invalid("invalid publication manifest".into()));
        }
        Ok(publication)
    }

    fn checked_publication(&self, revision: u64) -> Result<Publication> {
        let publication = self.publication_index(revision)?;
        let bundle = self.bundle(revision);
        for artifact in &publication.artifacts {
            verify_file(
                &bundle.join(&artifact.name),
                &artifact.sha256,
                artifact.bytes,
            )?;
        }
        Ok(publication)
    }
}

fn zip_ordinal(receipt: &Receipt, owner: u64) -> Option<u64> {
    match &receipt.parent {
        Some(Parent {
            occurrence,
            edge: SourceEdge::ZipMember { ordinal, .. },
        }) if *occurrence == owner => Some(*ordinal as u64),
        _ => None,
    }
}

pub(crate) fn check_key(key: &str) -> Result<()> {
    if key.is_empty() || key.len() > 128 || key.chars().any(|character| character.is_control()) {
        return Err(RunError::Invalid(
            "provide a delivery key of 1–128 bytes without control characters".into(),
        ));
    }
    Ok(())
}

fn same_delivery(left: &Receipt, right: &Receipt) -> bool {
    let same_mail = match (&left.mail, &right.mail) {
        (Some(left), Some(right)) => {
            left.gateway == right.gateway
                && left.delivery == right.delivery
                && left.sender == right.sender
                && left.recipient == right.recipient
                && left.pdf_attachments_only == right.pdf_attachments_only
        }
        (None, None) => true,
        _ => false,
    };
    left.name == right.name
        && left.role == right.role
        && left.source == right.source
        && left.archive_origin == right.archive_origin
        && left.rejected == right.rejected
        && left.failed_input_path_sha256 == right.failed_input_path_sha256
        && same_mail
}

fn check_capacity(receipts: &[Receipt], added: usize, bytes: u64) -> Result<()> {
    let total = receipts
        .iter()
        .filter_map(|receipt| receipt.source.as_ref())
        .try_fold(bytes, |total, source| total.checked_add(source.bytes));
    if receipts.len() + added > MAX_RECEIPTS
        || total.is_none_or(|total| total > MAX_WORKSPACE_BYTES)
    {
        return Err(RunError::Invalid(
            "native workspace receipt or input byte limit reached".into(),
        ));
    }
    Ok(())
}

pub(crate) fn read_optional_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match File::open(path) {
        Ok(file) => Ok(Some(serde_json::from_reader(io::BufReader::new(file))?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    read_optional_json(path)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("{} does not exist", path.display()),
        )
        .into()
    })
}

fn json_bytes(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn write_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn verify_citations(report: &Report, evidence: &[EvidenceBlock]) -> Result<()> {
    let sources: BTreeMap<_, _> = report
        .records
        .iter()
        .filter_map(|record| {
            record
                .source
                .as_ref()
                .map(|source| (record.occurrence, source.sha256.as_str()))
        })
        .collect();
    if evidence.iter().any(|block| {
        sources.get(&block.occurrence).copied() != Some(block.source_sha256.as_str())
            || block.text_sha256 != digest(&block.text)
    }) {
        return Err(RunError::Invalid(
            "evidence block does not match the published source".into(),
        ));
    }
    let blocks: BTreeMap<_, _> = evidence
        .iter()
        .map(|block| ((block.occurrence, block.block), block))
        .collect();
    if blocks.len() != evidence.len() {
        return Err(RunError::Invalid(
            "duplicate evidence block identifier".into(),
        ));
    }
    for record in &report.records {
        let citations = record.evidence.values().chain(
            record
                .findings
                .iter()
                .flat_map(|finding| &finding.candidates),
        );
        for reference in citations {
            let resolved = blocks
                .get(&(reference.occurrence, reference.block))
                .and_then(|block| reference.resolve(block));
            if resolved.is_none() {
                return Err(RunError::Invalid(format!(
                    "unresolvable evidence for occurrence {}",
                    record.occurrence,
                )));
            }
        }
    }
    Ok(())
}

fn checked_object_name(source: &SourceVersion) -> Result<&str> {
    let hash = &source.sha256;
    if hash.len() != 64
        || !hash
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(RunError::Invalid("invalid source hash in receipt".into()));
    }
    Ok(hash)
}

pub(crate) fn copy_immutable(from: &Path, to: &Path) -> io::Result<()> {
    let mut input = File::open(from)?;
    let mut output = OpenOptions::new().write(true).create_new(true).open(to)?;
    io::copy(&mut input, &mut output)?;
    output.sync_all()
}

pub(crate) fn verify_file(path: &Path, sha256: &str, bytes: u64) -> Result<()> {
    verify_reader(
        File::open(path)?,
        sha256,
        bytes,
        &path.display().to_string(),
    )
}

pub(crate) fn verify_reader(reader: impl Read, sha256: &str, bytes: u64, name: &str) -> Result<()> {
    let (actual_sha256, size) = hash_stream(reader.take(bytes.saturating_add(1)))?;
    if size != bytes || actual_sha256 != sha256 {
        return Err(RunError::Invalid(format!("hash or size mismatch: {name}")));
    }
    Ok(())
}

pub(crate) fn hash_stream(mut source: impl Read) -> io::Result<(String, u64)> {
    let mut hash = Sha256::new();
    let mut size = 0_u64;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = source.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        size += count as u64;
        hash.update(&buffer[..count]);
    }
    Ok((format!("{:x}", hash.finalize()), size))
}

pub(crate) fn write_json_new(path: &Path, value: &impl Serialize) -> Result<()> {
    write_json_atomic(path, value, false)
}

pub(crate) fn replace_json(path: &Path, value: &impl Serialize) -> Result<()> {
    write_json_atomic(path, value, true)
}

fn write_json_atomic(path: &Path, value: &impl Serialize, replace: bool) -> Result<()> {
    let parent = path.parent().expect("workspace path has a parent");
    let mut temporary = NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut temporary, value)?;
    temporary.write_all(b"\n")?;
    temporary.as_file().sync_all()?;
    if replace {
        temporary.persist(path).map_err(|error| error.error)?;
    } else {
        temporary
            .persist_noclobber(path)
            .map_err(|error| error.error)?;
    }
    sync_directory(parent)?;
    Ok(())
}

pub(crate) fn rename_bundle(from: &Path, to: &Path) -> Result<()> {
    fs::rename(from, to)?;
    sync_directory(to.parent().expect("bundle directory has a parent"))?;
    Ok(())
}

#[cfg(unix)]
pub(crate) fn sync_directory(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

#[cfg(not(unix))]
pub(crate) fn sync_directory(_path: &Path) -> io::Result<()> {
    Ok(())
}
