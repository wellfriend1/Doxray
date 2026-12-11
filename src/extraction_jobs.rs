//! Durable upload-to-export jobs, with cooperative cancellation and a fenced commit.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::contracts::Workflow;
use crate::extraction::{self, Publication, Selection};
use crate::runtime::{Phase, Runtime};
use crate::service::Service;
use crate::store::{
    Result, read_optional_json, rename_bundle, replace_json, sync_directory, write_json_new,
};
use crate::{RunError, Workspace};

const MAX_ATTEMPTS: u32 = 5;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct JobRequest {
    pub selection: Selection,
    pub occurrences: Option<Vec<u64>>,
    /// Zero selects native extraction and forbids all provider requests.
    pub max_calls: Option<usize>,
    /// Defaults to the original document analysis, creating it when necessary.
    pub revision: Option<u64>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Queued,
    Analyzing,
    Extracting,
    Ready,
    Canceled,
    Failed,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Status {
    pub stage: Stage,
    pub fence: u64,
    pub attempt: u32,
    pub completed: u64,
    pub total: u64,
    pub failure: Option<String>,
    pub publication: Option<Publication>,
}

#[derive(Deserialize, Serialize)]
struct Entry {
    #[serde(default)]
    key: String,
    #[serde(default)]
    queued_unix: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    retry_after_unix: u64,
    request: JobRequest,
    status: Status,
}

pub struct Job<'a> {
    workspace: &'a Workspace,
    key: &'a str,
    dir: PathBuf,
}

impl<'a> Job<'a> {
    pub fn open(workspace: &'a Workspace, key: &'a str) -> Result<Self> {
        Ok(Self {
            workspace,
            key,
            dir: extraction::directory(workspace, key)?,
        })
    }

    pub fn submit(&self, request: JobRequest) -> Result<Status> {
        request.selection.validate()?;
        if request.revision == Some(0)
            || request
                .max_calls
                .is_some_and(|limit| limit > 128)
        {
            return Err(RunError::Invalid(
                "invalid source revision or API operation limit".into(),
            ));
        }
        fs::create_dir_all(&self.dir)?;
        sync_directory(self.workspace.root())?;
        sync_directory(&self.workspace.root().join("extractions"))?;
        let _lock = self.lock()?;
        if let Some(entry) = self.load()? {
            if entry.request == request {
                return Ok(entry.status);
            }
            return Err(RunError::Conflict(
                "job key is already bound to a different request".into(),
            ));
        }
        let direct = self.lock_file("run.lock")?;
        direct.lock()?;
        if self.dir.join("request.json").exists() || self.dir.join("published").exists() {
            return Err(RunError::Conflict(
                "job key is already in use by a direct extraction".into(),
            ));
        }
        if let Some(revision) = request.revision {
            if self.workspace.report(revision)?.manifest.workflow != Workflow::DocumentAnalysis.id()
            {
                return Err(RunError::Invalid(
                    "a job requires a document analysis revision".into(),
                ));
            }
        } else {
            self.workspace.seal_with(Some(Workflow::DocumentAnalysis))?;
        }
        let entry = Entry {
            key: self.key.into(),
            queued_unix: unix_now(),
            retry_after_unix: 0,
            request,
            status: Status {
                stage: Stage::Queued,
                fence: 0,
                attempt: 0,
                completed: 0,
                total: 0,
                failure: None,
                publication: None,
            },
        };
        write_json_new(&self.dir.join("job.json"), &entry)?;
        Ok(entry.status)
    }

    pub fn status(&self) -> Result<Status> {
        let _lock = self.lock()?;
        if let Some(entry) = self.load()? {
            return Ok(entry.status);
        }
        let publication = crate::store::read_json(&self.dir.join("published/publication.json"))?;
        Ok(Status {
            stage: Stage::Ready,
            fence: 0,
            attempt: 0,
            completed: 0,
            total: 0,
            failure: None,
            publication: Some(publication),
        })
    }

    pub fn cancel(&self, fence: u64) -> Result<Status> {
        let _lock = self.lock()?;
        let mut entry = self.entry()?;
        if entry.status.stage == Stage::Canceled && entry.status.fence == fence.saturating_add(1) {
            return Ok(entry.status);
        }
        if entry.status.fence != fence
            || !matches!(
                entry.status.stage,
                Stage::Queued | Stage::Analyzing | Stage::Extracting
            )
        {
            return Err(RunError::Conflict(
                "this job attempt cannot be canceled".into(),
            ));
        }
        entry.status.fence += 1;
        entry.status.stage = Stage::Canceled;
        self.save(entry)
    }

    pub fn retry(&self, fence: u64) -> Result<Status> {
        let _lock = self.lock()?;
        let mut entry = self.entry()?;
        if entry.status.fence == fence && entry.status.stage == Stage::Queued {
            return Ok(entry.status);
        }
        if entry.status.fence != fence
            || entry.status.attempt >= MAX_ATTEMPTS
            || !matches!(entry.status.stage, Stage::Failed | Stage::Canceled)
        {
            return Err(RunError::Conflict(
                "this job attempt cannot be retried".into(),
            ));
        }
        entry.status.stage = Stage::Queued;
        entry.queued_unix = unix_now();
        entry.retry_after_unix = 0;
        entry.status.failure = None;
        self.save(entry)
    }

    pub fn work(&self) -> Result<Status> {
        let worker = self.lock_file("job-worker.lock")?;
        match worker.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return self.status(),
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
        let (request, fence) = {
            let _lock = self.lock()?;
            let mut entry = self.entry()?;
            if !matches!(
                entry.status.stage,
                Stage::Queued | Stage::Analyzing | Stage::Extracting
            ) {
                return Ok(entry.status);
            }
            if entry.retry_after_unix > unix_now() {
                return Ok(entry.status);
            }
            if let Err(error) = crate::resources::reserve_memory()
                .and_then(|()| crate::resources::reserve_disk(self.workspace.root(), 0))
            {
                entry.status.stage = Stage::Queued;
                entry.status.failure = Some(error.to_string());
                entry.retry_after_unix = unix_now().saturating_add(15);
                return self.save(entry);
            }
            if entry.status.attempt >= MAX_ATTEMPTS {
                entry.status.stage = Stage::Failed;
                entry.status.failure = Some("job attempt limit reached".into());
                return self.save(entry);
            }
            entry.status.fence += 1;
            entry.status.attempt += 1;
            entry.status.stage = Stage::Analyzing;
            entry.status.completed = 0;
            entry.status.total = 0;
            entry.status.failure = None;
            entry.retry_after_unix = 0;
            let fence = entry.status.fence;
            let request = entry.request.clone();
            self.save(entry)?;
            (request, fence)
        };
        let result = self.execute(fence, request);
        let _lock = self.lock()?;
        let mut entry = self.entry()?;
        if entry.status.fence != fence || entry.status.stage == Stage::Ready {
            return Ok(entry.status);
        }
        match result {
            Ok(Some(publication)) => {
                entry.status.stage = Stage::Ready;
                entry.status.publication = Some(publication);
            }
            Ok(None) => {
                entry.status.stage = Stage::Queued;
                entry.status.attempt -= 1; // The native worker is already busy.
            }
            Err(RunError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {
                entry.status.stage = Stage::Queued;
                entry.status.attempt -= 1;
                entry.status.failure = Some(error.to_string());
                entry.retry_after_unix = unix_now().saturating_add(15);
            }
            Err(error) => {
                entry.status.stage = Stage::Failed;
                entry.status.failure = Some(error.to_string());
            }
        }
        self.save(entry)
    }

    fn execute(&self, fence: u64, request: JobRequest) -> Result<Option<Publication>> {
        let revision = if let Some(revision) = request.revision {
            revision
        } else {
            let runtime = Runtime::open(self.workspace)?;
            let current = runtime.status()?;
            match current.phase {
                Phase::Draft | Phase::Ready => {
                    let trigger = self.workspace.manifest()?.and_then(|manifest| manifest.mail_trigger);
                    runtime.start_with(
                        trigger.as_deref().unwrap_or("job-native-analysis"),
                        Some(Workflow::DocumentAnalysis),
                    )?;
                }
                Phase::Failed | Phase::Canceled => {
                    runtime.retry(current.fence)?;
                }
                _ => {}
            }
            let current = if std::env::var_os("DOXRAY_NATIVE_REMOTE_ONLY").is_some() {
                runtime.status()?
            } else {
                runtime.work_with(|completed, total| {
                    self.progress(fence, Stage::Analyzing, completed, total)
                })?
            };
            match current.phase {
                Phase::Running | Phase::Queued => return Ok(None),
                Phase::Published => 1,
                _ => {
                    return Err(RunError::Conflict(
                        current
                            .failure
                            .unwrap_or_else(|| "native analysis did not finish".into()),
                    ));
                }
            }
        };
        self.progress(fence, Stage::Extracting, 0, 0)?;
        let service = Service::open(self.workspace)?;
        crate::extract_ai::run_with(
            self.workspace,
            &service,
            self.key,
            extraction::Request {
                revision,
                selection: request.selection,
                occurrences: request.occurrences,
                max_calls: request.max_calls,
            },
            true,
            |completed, total| {
                self.progress(fence, Stage::Extracting, completed as u64, total as u64)
            },
            |from, to| {
                let _lock = self.lock()?;
                self.active(fence)?;
                rename_bundle(from, to)
            },
        )
        .map(Some)
    }

    fn progress(&self, fence: u64, stage: Stage, completed: u64, total: u64) -> Result<()> {
        let _lock = self.lock()?;
        let mut entry = self.active(fence)?;
        if (stage, completed, total)
            != (
                entry.status.stage,
                entry.status.completed,
                entry.status.total,
            )
        {
            entry.status.stage = stage;
            entry.status.completed = completed;
            entry.status.total = total;
            self.save(entry)?;
        }
        Ok(())
    }

    fn active(&self, fence: u64) -> Result<Entry> {
        let entry = self.entry()?;
        if entry.status.fence != fence
            || !matches!(entry.status.stage, Stage::Analyzing | Stage::Extracting)
        {
            return Err(RunError::Conflict(
                "the job claim is stale or canceled".into(),
            ));
        }
        Ok(entry)
    }

    fn load(&self) -> Result<Option<Entry>> {
        extraction::available(&self.dir)?;
        let Some(mut entry) = read_optional_json::<Entry>(&self.dir.join("job.json"))? else {
            return Ok(None);
        };
        if entry.status.stage != Stage::Ready
            && let Some(publication) =
                read_optional_json(&self.dir.join("published/publication.json"))?
        {
            entry.status.stage = Stage::Ready;
            entry.status.completed = entry.status.total;
            entry.status.publication = Some(publication);
            entry.status.failure = None;
            replace_json(&self.dir.join("job.json"), &entry)?;
        }
        Ok(Some(entry))
    }

    fn entry(&self) -> Result<Entry> {
        self.load()?.ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotFound, "job does not exist").into()
        })
    }

    fn save(&self, entry: Entry) -> Result<Status> {
        replace_json(&self.dir.join("job.json"), &entry)?;
        Ok(entry.status)
    }

    fn lock(&self) -> Result<File> {
        let file = self.lock_file("job-state.lock")?;
        file.lock()?;
        Ok(file)
    }

    fn lock_file(&self, name: &str) -> Result<File> {
        Ok(OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.dir.join(name))?)
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |now| now.as_secs())
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

/// Enumerate persistent managed jobs for a separate, co-located worker.
pub fn pending(workspace: &Workspace) -> Result<Vec<String>> {
    let mut jobs = Vec::new();
    visit_pending(workspace, |job| jobs.push((job.queued_unix, job.key)))?;
    jobs.sort_unstable();
    Ok(jobs.into_iter().map(|(_, key)| key).collect())
}

#[cfg(feature = "http")]
pub(crate) struct QueueChoice {
    pub queued: u64,
    pub key: String,
    pub slots: u64,
    pub occurrences: Option<u64>,
}

#[cfg(feature = "http")]
pub(crate) fn oldest_runnable(workspace: &Workspace) -> Result<Option<QueueChoice>> {
    let mut choice: Option<QueueChoice> = None;
    visit_pending(workspace, |job| {
        if choice
            .as_ref()
            .is_none_or(|prior| (job.queued_unix, &job.key) < (prior.queued, &prior.key))
        {
            choice = Some(QueueChoice {
                queued: job.queued_unix,
                key: job.key,
                slots: job
                    .request
                    .max_calls
                    .unwrap_or(crate::extract_ai::DEFAULT_CALLS) as u64,
                occurrences: job.request.occurrences.map(|ids| ids.len() as u64),
            });
        }
    })?;
    Ok(choice)
}

#[cfg(feature = "http")]
pub(crate) fn queue_metrics(workspace: &Workspace) -> Result<(usize, u64, u64)> {
    let mut count = 0;
    let mut oldest = u64::MAX;
    let mut planned_slots = 0_u64;
    visit_pending(workspace, |job| {
        count += 1;
        planned_slots = planned_slots.saturating_add(
            job.request
                .max_calls
                .unwrap_or(crate::extract_ai::DEFAULT_CALLS) as u64,
        );
        if job.queued_unix != 0 {
            oldest = oldest.min(job.queued_unix);
        }
    })?;
    Ok((count, unix_now().saturating_sub(oldest), planned_slots))
}

fn visit_pending(workspace: &Workspace, mut visit: impl FnMut(Entry)) -> Result<()> {
    workspace.check_storage()?;
    workspace.check_erased()?;
    let root = workspace.root().join("extractions");
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let now = unix_now();
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        if entry.path().join("retired.json").try_exists()? {
            continue;
        }
        let Some(job) = read_optional_json::<Entry>(&entry.path().join("job.json"))? else {
            continue;
        };
        if job.retry_after_unix <= now
            && !job.key.is_empty()
            && extraction::directory(workspace, &job.key)? == entry.path()
            && matches!(
                job.status.stage,
                Stage::Queued | Stage::Analyzing | Stage::Extracting
            )
        {
            visit(job);
        }
    }
    Ok(())
}
