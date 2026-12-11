//! Durable single-host coordinator for a sealed local workspace.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::contracts::{Workflow, digest};
use crate::store::{
    Result, check_key, read_json, read_optional_json, rename_bundle, replace_json, sync_directory,
    write_json_new,
};
use crate::{RunError, Workspace};

const MAX_ATTEMPTS: u32 = 5;
const MAX_EVENTS: u64 = 16_384;
pub(crate) const MAX_SUBSCRIBERS: usize = 32;

#[derive(Deserialize, Serialize)]
pub(crate) struct RemoteLease {
    pub fence: u64,
    pub worker: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    claim: Option<String>,
    pub expires_at: u64,
}

fn unix_now() -> Result<u64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_secs())
        .map_err(|_| RunError::Invalid("host clock is outside the supported range".into()))
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Draft,
    Ready,
    Queued,
    Running,
    Canceled,
    Failed,
    Published,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RunStatus {
    pub phase: Phase,
    pub sequence: u64,
    pub fence: u64,
    pub attempt: u32,
    pub completed_steps: u64,
    pub total_steps: u64,
    pub revision: Option<u64>,
    pub failure: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Event {
    status: RunStatus,
    start_key: Option<String>,
}

#[derive(Serialize)]
pub struct Events {
    pub events: Vec<RunStatus>,
    pub next: Option<String>,
}

#[derive(Clone, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Subscriber {
    pub acknowledged: u64,
    pub outstanding: Option<u64>,
}

impl Subscriber {
    pub(crate) fn offer_end(&self, current: u64, limit: usize) -> Result<u64> {
        let end = self.outstanding
            .unwrap_or_else(|| current.min(self.acknowledged.saturating_add(limit as u64)));
        if end > current || end < self.acknowledged {
            return Err(RunError::Invalid(
                "outbox journal is behind the subscriber; restore matching state".into(),
            ));
        }
        Ok(end)
    }

    pub(crate) fn acknowledge(&mut self, end: u64) -> Result<bool> {
        if end == self.acknowledged {
            return Ok(false);
        }
        if end < self.acknowledged || self.outstanding != Some(end) {
            return Err(RunError::Conflict(
                "outbox acknowledgement does not match the offered batch".into(),
            ));
        }
        self.acknowledged = end;
        self.outstanding = None;
        Ok(true)
    }
}

#[derive(Serialize)]
pub struct Delivery {
    pub id: String,
    pub status: RunStatus,
}

#[derive(Serialize)]
pub struct DeliveryBatch {
    pub deliveries: Vec<Delivery>,
    pub acknowledge: Option<String>,
}

pub struct Runtime<'a> {
    workspace: &'a Workspace,
    root: PathBuf,
}

impl<'a> Runtime<'a> {
    pub fn open(workspace: &'a Workspace) -> Result<Self> {
        workspace.check_storage()?;
        workspace.check_erased()?;
        let root = workspace.root().join("runtime-v1");
        fs::create_dir_all(&root)?;
        sync_directory(workspace.root())?;
        let runtime = Self { workspace, root };
        let _guard = runtime.lock()?;
        let path = runtime.root.join("scope.json");
        if read_optional_json::<String>(&path)?.is_none() {
            let nonce = tempfile::NamedTempFile::new_in(&runtime.root)?;
            let id = digest(format!(
                "doxray-workspace-v1\0{}\0{:?}",
                runtime.root.display(),
                nonce.path().file_name(),
            ));
            write_json_new(&path, &id)?;
        }
        Ok(runtime)
    }

    pub(crate) fn scope(&self) -> Result<String> {
        read_json(&self.root.join("scope.json"))
    }

    pub fn start(&self, key: &str) -> Result<RunStatus> {
        self.start_with(key, None)
    }

    pub fn start_with(&self, key: &str, workflow: Option<Workflow>) -> Result<RunStatus> {
        check_key(key)?;
        let manifest = self.workspace.seal_with(workflow)?;
        if manifest
            .mail_trigger
            .as_deref()
            .is_some_and(|trigger| trigger != key)
        {
            return Err(RunError::Conflict(
                "this run is reserved for its signed mail cutoff".into(),
            ));
        }
        let _guard = self.lock()?;
        let mut event = self.current()?;
        if let Some(previous) = &event.start_key {
            if previous != key {
                return Err(RunError::Conflict(
                    "this run already has a different start key".into(),
                ));
            }
            return Ok(event.status);
        }
        event.start_key = Some(key.into());
        if event.status.phase != Phase::Published {
            event.status.phase = Phase::Queued;
        }
        self.append(event)
    }

    pub fn status(&self) -> Result<RunStatus> {
        let _guard = self.lock()?;
        Ok(self.current()?.status)
    }

    pub fn events(&self, cursor: Option<&str>, limit: usize) -> Result<Events> {
        let _guard = self.lock()?;
        let current = self.current()?.status;
        let scope = self.scope()?;
        let after = cursor
            .map(|cursor| parse_cursor(cursor, "events", &scope, 0))
            .transpose()?
            .unwrap_or(0);
        if after > current.sequence {
            return Err(RunError::Invalid(
                "event cursor is ahead; resnapshot the run".into(),
            ));
        }
        check_page_limit(limit)?;
        let end = current.sequence.min(after + limit as u64);
        Ok(Events {
            events: self.read_events(after, end)?,
            next: Some(format_cursor("events", &scope, 0, end)),
        })
    }

    /// Retain exactly one unacknowledged batch per durable subscriber. Repeated
    /// polls return the same batch and delivery IDs, even after process loss.
    pub fn outbox(&self, subscriber: &str, limit: usize) -> Result<DeliveryBatch> {
        let _guard = self.lock()?;
        let current = self.current()?.status.sequence;
        let scope = self.scope()?;
        let (events, acknowledge) = offer_outbox(
            &self.root, &scope, subscriber, limit, current, |after, end| self.read_events(after, end),
        )?;
        let deliveries = events
            .into_iter()
            .map(|status| Delivery {
                id: format!("doxray:{scope}:{}", status.sequence),
                status,
            })
            .collect();
        Ok(DeliveryBatch {
            deliveries,
            acknowledge,
        })
    }

    pub fn acknowledge(&self, subscriber: &str, cursor: &str) -> Result<u64> {
        let _guard = self.lock()?;
        acknowledge_outbox(&self.root, &self.scope()?, subscriber, cursor)
    }

    fn read_events(&self, after: u64, end: u64) -> Result<Vec<RunStatus>> {
        (after + 1..=end)
            .map(|sequence| {
                let event: Event = read_json(&self.event_path(sequence))?;
                if event.status.sequence != sequence {
                    return Err(RunError::Invalid(
                        "runtime journal sequence mismatch".into(),
                    ));
                }
                Ok(event.status)
            })
            .collect()
    }

    /// Claim and execute one local job. The worker lock makes a dead process's
    /// claim recoverable; the journal fence still gates the final rename.
    pub fn work(&self) -> Result<RunStatus> {
        self.work_with(|_, _| Ok(()))
    }

    #[cfg_attr(not(feature = "providers"), allow(dead_code))]
    pub(crate) fn work_with(
        &self,
        mut progress: impl FnMut(u64, u64) -> Result<()>,
    ) -> Result<RunStatus> {
        let worker = self.lock_file("worker.lock")?;
        match worker.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return self.status(),
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
        let fence = {
            let _guard = self.lock()?;
            let mut event = self.current()?;
            if !matches!(event.status.phase, Phase::Queued | Phase::Running) {
                return Ok(event.status);
            }
            if self.lease()?.is_some_and(|lease| {
                lease.fence == event.status.fence && lease.expires_at > unix_now().unwrap_or(0)
            }) {
                return Ok(event.status);
            }
            if event.status.attempt >= MAX_ATTEMPTS {
                event.status.phase = Phase::Failed;
                event.status.failure = Some("attempt_limit".into());
                return self.append(event);
            }
            event.status.fence += 1;
            event.status.attempt += 1;
            event.status.phase = Phase::Running;
            event.status.completed_steps = 0;
            event.status.failure = None;
            self.append(event)?.fence
        };
        let published = self.workspace.publish_with(
            |completed, total| {
                progress(completed, total)?;
                self.checkpoint(fence, completed, total)
            },
            |from, to| self.commit(fence, from, to),
        );
        let _guard = self.lock()?;
        let mut event = self.current()?;
        if event.status.phase == Phase::Running && event.status.fence == fence {
            if published.is_ok() {
                event.status.phase = Phase::Published;
                event.status.revision = Some(1);
            } else {
                event.status.phase = Phase::Failed;
                event.status.failure = Some(published.unwrap_err().to_string());
            }
            return self.append(event);
        }
        Ok(event.status)
    }

    pub fn cancel(&self, expected_fence: u64) -> Result<RunStatus> {
        let _guard = self.lock()?;
        let mut event = self.current()?;
        if event.status.phase == Phase::Canceled
            && event.status.fence == expected_fence.saturating_add(1)
        {
            return Ok(event.status);
        }
        if event.status.fence != expected_fence
            || !matches!(event.status.phase, Phase::Queued | Phase::Running)
        {
            return Err(RunError::Conflict(
                "the requested run attempt is no longer cancelable".into(),
            ));
        }
        event.status.fence += 1;
        event.status.phase = Phase::Canceled;
        self.append(event)
    }

    fn lease(&self) -> Result<Option<RemoteLease>> {
        read_optional_json(&self.root.join("remote-native.json"))
    }

    #[cfg(feature = "http")]
    pub(crate) fn claim_remote(
        &self,
        worker: &str,
        seconds: u64,
        claim: Option<&str>,
    ) -> Result<Option<RemoteLease>> {
        if !(5..=300).contains(&seconds) {
            return Err(RunError::Invalid(
                "native worker lease must be 5–300 seconds".into(),
            ));
        }
        if let Some(claim) = claim {
            check_key(claim)?;
        }
        let os_worker = self.lock_file("worker.lock")?;
        match os_worker.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
        let _guard = self.lock()?;
        let mut event = self.current()?;
        let now = unix_now()?;
        if !matches!(event.status.phase, Phase::Queued | Phase::Running) {
            return Ok(None);
        }
        if let Some(lease) = self
            .lease()?
            .filter(|lease| lease.fence == event.status.fence && lease.expires_at > now)
        {
            return Ok((claim.is_some()
                && lease.claim.as_deref() == claim
                && lease.worker == worker)
                .then_some(lease));
        }
        if event.status.attempt >= MAX_ATTEMPTS {
            event.status.phase = Phase::Failed;
            event.status.failure = Some("attempt_limit".into());
            self.append(event)?;
            return Ok(None);
        }
        let manifest = self
            .workspace
            .manifest()?
            .ok_or_else(|| RunError::Conflict("the native queue has no sealed manifest".into()))?;
        if !manifest.supported() {
            return Err(RunError::Conflict(
                "this binary does not support the run's pinned versions".into(),
            ));
        }
        event.status.fence += 1;
        event.status.attempt += 1;
        event.status.phase = Phase::Running;
        event.status.completed_steps = 0;
        event.status.total_steps = manifest.cutoff.saturating_mul(2);
        event.status.failure = None;
        let lease = RemoteLease {
            fence: event.status.fence,
            worker: worker.into(),
            claim: claim.map(str::to_owned),
            expires_at: now + seconds,
        };
        replace_json(&self.root.join("remote-native.json"), &lease)?;
        self.append(event)?;
        Ok(Some(lease))
    }

    #[cfg(feature = "http")]
    pub(crate) fn authorize_remote(&self, worker: &str, fence: u64) -> Result<()> {
        let _guard = self.lock()?;
        self.remote_fence(worker, fence)?;
        Ok(())
    }

    #[cfg(feature = "http")]
    pub(crate) fn remote_publication(
        &self,
        worker: &str,
        fence: u64,
    ) -> Result<Option<crate::contracts::Publication>> {
        {
            let _guard = self.lock()?;
            let event = self.current()?;
            if event.status.phase != Phase::Published
                || event.status.fence != fence
                || !self
                    .lease()?
                    .is_some_and(|lease| lease.fence == fence && lease.worker == worker)
            {
                self.remote_fence(worker, fence)?;
                return Ok(None);
            }
        }
        self.workspace.publication(1).map(Some)
    }

    #[cfg(feature = "http")]
    pub(crate) fn renew_remote(&self, worker: &str, fence: u64) -> Result<RemoteLease> {
        let _guard = self.lock()?;
        let (_, mut lease) = self.remote_fence(worker, fence)?;
        lease.expires_at = unix_now()? + 120;
        replace_json(&self.root.join("remote-native.json"), &lease)?;
        Ok(lease)
    }

    #[cfg(feature = "http")]
    pub(crate) fn commit_remote(&self, worker: &str, fence: u64, from: &Path) -> Result<()> {
        let _guard = self.lock()?;
        let (mut event, _) = self.remote_fence(worker, fence)?;
        rename_bundle(from, &self.workspace.bundle(1))?;
        event.status.phase = Phase::Published;
        event.status.revision = Some(1);
        event.status.completed_steps = event.status.total_steps;
        self.append(event)?;
        Ok(())
    }

    #[cfg(feature = "http")]
    fn remote_fence(&self, worker: &str, fence: u64) -> Result<(Event, RemoteLease)> {
        let event = self.check_fence(fence)?;
        let now = unix_now()?;
        let lease = self
            .lease()?
            .filter(|lease| {
                lease.fence == fence && lease.worker == worker && lease.expires_at > now
            })
            .ok_or_else(|| {
                RunError::Conflict("native worker lease expired or was replaced".into())
            })?;
        Ok((event, lease))
    }

    pub fn retry(&self, expected_fence: u64) -> Result<RunStatus> {
        let _guard = self.lock()?;
        let mut event = self.current()?;
        if event.status.fence != expected_fence {
            return Err(RunError::Conflict("run attempt has changed".into()));
        }
        if event.status.phase == Phase::Queued {
            return Ok(event.status);
        }
        if !matches!(event.status.phase, Phase::Canceled | Phase::Failed)
            || event.status.attempt >= MAX_ATTEMPTS
        {
            return Err(RunError::Conflict("this run cannot be retried".into()));
        }
        event.status.phase = Phase::Queued;
        event.status.failure = None;
        self.append(event)
    }

    fn checkpoint(&self, fence: u64, completed: u64, total: u64) -> Result<()> {
        let _guard = self.lock()?;
        let mut event = self.check_fence(fence)?;
        if completed == total
            || event.status.total_steps != total
            || completed.saturating_sub(event.status.completed_steps) >= 16
        {
            event.status.completed_steps = completed;
            event.status.total_steps = total;
            self.append(event)?;
        }
        Ok(())
    }

    fn commit(&self, fence: u64, from: &Path, to: &Path) -> Result<()> {
        let _guard = self.lock()?;
        let mut event = self.check_fence(fence)?;
        rename_bundle(from, to)?;
        event.status.phase = Phase::Published;
        event.status.revision = Some(1);
        self.append(event)?;
        Ok(())
    }

    fn check_fence(&self, fence: u64) -> Result<Event> {
        let event = self.current()?;
        if event.status.phase != Phase::Running || event.status.fence != fence {
            return Err(RunError::Conflict(
                "the worker claim is stale or canceled".into(),
            ));
        }
        Ok(event)
    }

    fn current(&self) -> Result<Event> {
        let last = self.last_sequence()?;
        let mut event = if last == 0 {
            Event {
                start_key: None,
                status: RunStatus {
                    phase: if self.workspace.manifest()?.is_some() {
                        Phase::Ready
                    } else {
                        Phase::Draft
                    },
                    sequence: 0,
                    fence: 0,
                    attempt: 0,
                    completed_steps: 0,
                    total_steps: 0,
                    revision: None,
                    failure: None,
                },
            }
        } else {
            let event: Event = read_json(&self.event_path(last))?;
            if event.status.sequence != last {
                return Err(RunError::Invalid(
                    "runtime journal sequence mismatch".into(),
                ));
            }
            event
        };
        // A rename may be durable even if the process quit before the outbox
        // event. It is authoritative and can be reconciled without rerendering.
        if self.workspace.bundle(1).join("publication.json").is_file() {
            let mut revision = 1;
            while self
                .workspace
                .bundle(revision + 1)
                .join("publication.json")
                .is_file()
            {
                revision += 1;
            }
            let logged = event.status.revision.unwrap_or(0);
            if logged > revision {
                return Err(RunError::Invalid(
                    "a previously committed revision is missing; restore the run".into(),
                ));
            }
            for revision in logged + 1..=revision {
                event.status.phase = Phase::Published;
                event.status.revision = Some(revision);
                event.status.completed_steps = event.status.total_steps;
                event.status.failure = None;
                event.status = self.append(event.clone())?;
            }
        } else if event.status.phase == Phase::Published {
            return Err(RunError::Invalid(
                "the committed publication is missing; restore the run".into(),
            ));
        }
        Ok(event)
    }

    fn last_sequence(&self) -> Result<u64> {
        let mut last = 0;
        let mut count = 0;
        for entry in fs::read_dir(&self.root)? {
            let name = entry?.file_name();
            let Some(sequence) = name
                .to_str()
                .and_then(|name| name.strip_suffix(".event.json"))
                .and_then(|stem| stem.parse::<u64>().ok())
            else {
                continue;
            };
            last = last.max(sequence);
            count += 1;
        }
        if last != count || last > MAX_EVENTS {
            return Err(RunError::Invalid(
                "runtime journal has a gap or exceeds its bound".into(),
            ));
        }
        Ok(last)
    }

    fn event_path(&self, sequence: u64) -> PathBuf {
        self.root.join(format!("{sequence:020}.event.json"))
    }

    fn append(&self, mut event: Event) -> Result<RunStatus> {
        event.status.sequence += 1;
        if event.status.sequence > MAX_EVENTS {
            return Err(RunError::Invalid("runtime history limit reached".into()));
        }
        write_json_new(&self.event_path(event.status.sequence), &event)?;
        Ok(event.status)
    }

    fn lock_file(&self, name: &str) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.root.join(name))
    }

    fn lock(&self) -> Result<File> {
        let file = self.lock_file("journal.lock")?;
        file.lock()?;
        Ok(file)
    }
}

pub(crate) fn check_page_limit(limit: usize) -> Result<()> {
    if !(1..=128).contains(&limit) {
        return Err(RunError::Invalid("page limit must be 1–128".into()));
    }
    Ok(())
}

pub(crate) fn format_cursor(kind: &str, scope: &str, revision: u64, position: u64) -> String {
    format!("v1:{kind}:{scope}:{revision}:{position}")
}

/// Callers hold their journal lock so publications and subscriber state
/// present one durable sequence to concurrent readers.
pub(crate) fn offer_outbox<T>(
    root: &Path,
    scope: &str,
    subscriber: &str,
    limit: usize,
    current: u64,
    read: impl FnOnce(u64, u64) -> Result<Vec<T>>,
) -> Result<(Vec<T>, Option<String>)> {
    check_key(subscriber)?;
    check_page_limit(limit)?;
    let key = digest(subscriber);
    let directory = root.join("subscribers");
    fs::create_dir_all(&directory)?;
    sync_directory(root)?;
    let path = directory.join(format!("{key}.json"));
    let mut state = match read_optional_json(&path)? {
        Some(state) => state,
        None => {
            if fs::read_dir(&directory)?
                .filter(|entry| {
                    entry.as_ref().is_ok_and(|file| {
                        file.path().extension().is_some_and(|ext| ext == "json")
                    })
                })
                .count()
                >= MAX_SUBSCRIBERS
            {
                return Err(RunError::Conflict("subscriber limit reached".into()));
            }
            Subscriber::default()
        }
    };
    let end = state.offer_end(current, limit)?;
    let deliveries = read(state.acknowledged, end)?;
    if end == state.acknowledged {
        return Ok((deliveries, None));
    }
    if state.outstanding.is_none() {
        state.outstanding = Some(end);
        replace_json(&path, &state)?;
    }
    Ok((deliveries, Some(format_cursor("outbox", &format!("{scope}.{key}"), 0, end))))
}

pub(crate) fn acknowledge_outbox(
    root: &Path,
    scope: &str,
    subscriber: &str,
    cursor: &str,
) -> Result<u64> {
    check_key(subscriber)?;
    let key = digest(subscriber);
    let end = parse_cursor(cursor, "outbox", &format!("{scope}.{key}"), 0)?;
    let path = root.join("subscribers").join(format!("{key}.json"));
    let mut state: Subscriber = read_json(&path)?;
    if state.acknowledge(end)? {
        replace_json(&path, &state)?;
    }
    Ok(end)
}

pub(crate) fn parse_cursor(cursor: &str, kind: &str, scope: &str, revision: u64) -> Result<u64> {
    let invalid =
        || RunError::Invalid("cursor belongs to another scope, version, revision or stream".into());
    let prefix = format!("v1:{kind}:{scope}:{revision}:");
    cursor
        .strip_prefix(&prefix)
        .and_then(|tail| tail.parse().ok())
        .ok_or_else(invalid)
}
