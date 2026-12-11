//! Quorum-fenced native partitions with independently mounted data replicas.
//!
//! etcd owns the immutable admissions, leases, and publication references.
//! Workers use local scratch; only complete, verified copies become visible.

#[cfg(feature = "providers")]
mod egress;
mod etcd;
mod maintenance;
mod pdf_windows;
mod retention;
mod scheduler;
pub use scheduler::{Dispatch, dispatch, queue_eta};
#[cfg(feature = "spill")]
mod shuffle;
#[cfg(feature = "spill")]
pub use shuffle::ShuffleMaintenance;
mod task;
mod timing;
use timing::{NativeTiming, WorkEstimate, elapsed_millis};
#[cfg(feature = "http")]
pub(crate) mod transport;
#[cfg(feature = "providers")]
pub(crate) use egress::Egress;

use std::os::unix::fs::MetadataExt;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;

use super::*;
use crate::contracts::Publication as NativePublication;
use etcd::Store;
pub use maintenance::{DerivedMaintenance, MaintenanceCursor};
pub use pdf_windows::{PdfPlan, PdfProgress, PdfWindow};
#[cfg(feature = "spill")]
use task::Lease;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    namespace: String,
    worker: String,
    cluster_id: String,
    endpoints: Vec<String>,
    ca_file: PathBuf,
    identity_file: PathBuf,
    scratch: PathBuf,
    replicas: [ReplicaConfig; 2],
    #[serde(default)]
    backup: Option<ReplicaConfig>,
    lease_seconds: u64,
    #[serde(default)]
    reclaim_superseded: bool,
    #[cfg(feature = "providers")]
    #[serde(default)]
    provider_policy: Option<PathBuf>,
    #[cfg(feature = "providers")]
    #[serde(default)]
    template_catalog: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplicaConfig {
    id: String,
    root: PathBuf,
}

struct Replica {
    id: String,
    root: PathBuf,
    device: u64,
}

impl Replica {
    fn check(&self) -> Result<()> {
        let root = fs::symlink_metadata(&self.root)?;
        if !root.is_dir() || root.dev() != self.device || replica_id(&self.root)? != self.id {
            return Err(conflict("replica mount changed or is unavailable"));
        }
        Ok(())
    }
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
struct Seal {
    cutoff: Cutoff,
    stores: [String; 2],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backup: Option<String>,
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
struct Owner {
    worker: String,
    attempt: String,
    lease: String,
}

type Ownership = Mutex<(Owner, Instant)>;

fn current_owner(state: &Ownership) -> Result<MutexGuard<'_, (Owner, Instant)>> {
    state
        .lock()
        .map_err(|_| conflict("worker lease state is unavailable"))
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub struct PublishedShard {
    shard: Shard,
    attempt: String,
    publication: NativePublication,
    metrics: BatchMetrics,
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub struct Root {
    seal: Seal,
    index: Artifact,
    metrics: BatchMetrics,
}

#[derive(Serialize)]
pub struct Progress {
    partition: u64,
    status: &'static str,
    metrics: Option<BatchMetrics>,
    #[serde(skip_serializing_if = "Option::is_none")]
    work: Option<WorkProfile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timing: Option<NativeTiming>,
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
struct WorkProfile {
    occurrences: u64,
    source_bytes: u64,
    largest_source: u64,
}

impl WorkProfile {
    fn light(&self) -> bool {
        self.occurrences <= 64 && self.source_bytes <= 32 << 20 && self.largest_source <= 8 << 20
    }
}

#[derive(Serialize)]
pub struct ProgressWindow {
    partitions: Vec<Progress>,
    next_after: Option<u64>,
    outside_window_partitions: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    estimate: Option<WorkEstimate>,
}

#[derive(Serialize)]
pub struct WorkWindow {
    published: Option<PublishedShard>,
    next_after: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    predicted_native_millis: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    deferred: Vec<DeferredPartition>,
}

#[derive(Serialize)]
struct DeferredPartition {
    partition: u64,
    reason: CapacityWait,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum CapacityWait {
    ComputeLaneBusy,
    AwaitingDisk,
    AwaitingMemory,
    PartitionLeased,
    SharedScheduleChanged,
}

impl CapacityWait {
    fn into_error(self) -> RunError {
        match self {
            Self::ComputeLaneBusy => conflict("host compute lane is busy"),
            Self::AwaitingDisk => {
                conflict("awaiting_disk: free space is below the required headroom")
            }
            Self::AwaitingMemory => {
                conflict("awaiting_memory: process group has insufficient memory headroom")
            }
            Self::PartitionLeased => conflict("partition is already leased"),
            Self::SharedScheduleChanged => conflict("shared schedule changed; retry dispatch"),
        }
    }
}

enum ComputeCapacity {
    Ready(File, Option<File>),
    Deferred(CapacityWait),
}

enum NativeWork {
    Published(PublishedShard),
    Existing(PublishedShard),
    Deferred(CapacityWait),
}

pub struct Coordinator {
    config: Config,
    store: Store,
    replicas: [Replica; 2],
    backup: Option<Replica>,
    scratch: PathBuf,
}

impl Coordinator {
    pub fn open(path: &Path) -> Result<Self> {
        if fs::metadata(path)?.len() > 64 << 10 {
            return Err(invalid("quorum config exceeds its size limit"));
        }
        let config: Config = read_json(path)?;
        if !component(&config.namespace)
            || !component(&config.worker)
            || !(30..=1800).contains(&config.lease_seconds)
        {
            return Err(invalid(
                "invalid quorum namespace, worker or lease duration",
            ));
        }
        let scratch = config.scratch.canonicalize()?;
        let scratch_device = fs::metadata(&scratch)?.dev();
        let replica = |config: &ReplicaConfig| -> Result<Replica> {
            if !component(&config.id) {
                return Err(invalid("invalid replica identifier"));
            }
            // The second store can be unavailable when opening for reads. The
            // expected identity and filesystem are checked whenever it is used.
            let root = config.root.clone();
            if !root.is_absolute() || root.parent().is_none() || root.starts_with(&scratch) {
                return Err(invalid(
                    "replica roots must be absolute and separate from scratch",
                ));
            }
            let device = match replica_id(&root) {
                Ok(id) if id == config.id && root.canonicalize()? == root => {
                    fs::metadata(&root)?.dev()
                }
                _ => 0,
            };
            if device == scratch_device {
                return Err(invalid(
                    "replica storage cannot share the scratch filesystem",
                ));
            }
            Ok(Replica {
                id: config.id.clone(),
                root,
                device,
            })
        };
        let replicas = [replica(&config.replicas[0])?, replica(&config.replicas[1])?];
        if replicas[0].id == replicas[1].id
            || replicas[0].root == replicas[1].root
            || replicas[0].device != 0 && replicas[0].device == replicas[1].device
        {
            return Err(invalid(
                "replicas require two separate mounts and identities",
            ));
        }
        let backup = config.backup.as_ref().map(replica).transpose()?;
        if backup.as_ref().is_some_and(|backup| {
            replicas.iter().any(|replica| {
                backup.id == replica.id
                    || backup.root == replica.root
                    || (backup.device != 0 && backup.device == replica.device)
            })
        }) {
            return Err(invalid("managed backup must be on a third distinct store"));
        }
        let cluster = config
            .cluster_id
            .parse()
            .map_err(|_| invalid("invalid etcd cluster ID"))?;
        let store = Store::open(
            &config.endpoints,
            cluster,
            &config.ca_file,
            &config.identity_file,
        )?;
        Ok(Self {
            config,
            store,
            replicas,
            backup,
            scratch,
        })
    }

    /// Copy and register each sealed input before publishing the cutoff. A
    /// competing initialization may resume identical inputs but cannot replace them.
    pub fn initialize(&self, batch: &Batch) -> Result<Cutoff> {
        self.check_retained()?;
        let cutoff: Cutoff = read_json(&batch.root.join("cutoff.json"))?;
        if !(1..=MAX_SHARDS).contains(&cutoff.partitions) || cutoff.occurrences == 0 {
            return Err(invalid("invalid sealed cutoff"));
        }
        let seal = Seal {
            cutoff,
            stores: self.store_ids(),
            backup: self.backup.as_ref().map(|store| store.id.clone()),
        };
        let seal_key = self.key("seal");
        if let Some(existing) = self.store.get::<Seal>(&seal_key)? {
            if existing != seal {
                return Err(conflict(
                    "quorum namespace is bound to another cutoff or replica set",
                ));
            }
            for partition in 1..=seal.cutoff.partitions {
                if batch.shard(partition)? != self.shard(partition)? {
                    return Err(conflict("quorum namespace is bound to other shard inputs"));
                }
            }
            return Ok(seal.cutoff);
        }
        let input = [
            self.directory(&self.replicas[0], "input", true)?,
            self.directory(&self.replicas[1], "input", true)?,
        ];
        let mut next = 1;
        for partition in 1..=seal.cutoff.partitions {
            let shard = batch.shard(partition)?;
            if shard.first_occurrence != next {
                return Err(invalid("sealed shard offsets are inconsistent"));
            }
            let workspace = batch.workspace(partition)?;
            let mut profile = WorkProfile {
                occurrences: shard.manifest.cutoff,
                source_bytes: 0,
                largest_source: 0,
            };
            for receipt in workspace.receipts()? {
                if let Some(source) = receipt.source {
                    profile.source_bytes += source.bytes;
                    profile.largest_source = profile.largest_source.max(source.bytes);
                }
            }
            for root in &input {
                Batch::copy_shard(&workspace, &shard, root, 0)?;
            }
            self.put_once(&self.partition_key(partition, "work-profile"), &profile)?;
            self.put_once(&self.partition_key(partition, "input"), &shard)?;
            next += shard.manifest.cutoff;
        }
        if next - 1 != seal.cutoff.occurrences {
            return Err(invalid("sealed occurrence count is inconsistent"));
        }
        if let Some(artifact) = &seal.cutoff.archive_inventory {
            self.copy_index(
                "archives",
                artifact,
                &mut batch.open_archive_index(&seal.cutoff)?,
            )?;
        }
        self.put_once(&seal_key, &seal)?;
        Ok(seal.cutoff)
    }

    fn compute_lane(&self) -> Result<File> {
        match self.compute_capacity(false, 0)? {
            ComputeCapacity::Ready(lane, _) => Ok(lane),
            ComputeCapacity::Deferred(reason) => Err(reason.into_error()),
        }
    }

    fn open_compute_lock(&self, name: &str) -> Result<File> {
        Ok(OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.scratch.join(name))?)
    }

    /// Two bounded small native tasks or one exclusive task per scratch root.
    /// File locks coordinate separate worker processes and release on exit.
    fn compute_capacity(&self, light: bool, estimated_bytes: u64) -> Result<ComputeCapacity> {
        use std::fs::TryLockError;
        let lane = self.open_compute_lock("doxray-compute.lock")?;
        let check_headroom = |lane, slot| {
            if !crate::resources::has_memory_headroom()? {
                return Ok(ComputeCapacity::Deferred(CapacityWait::AwaitingMemory));
            }
            if !crate::resources::has_disk_headroom(&self.scratch, estimated_bytes)? {
                return Ok(ComputeCapacity::Deferred(CapacityWait::AwaitingDisk));
            }
            Ok(ComputeCapacity::Ready(lane, slot))
        };
        let claim = if light {
            lane.try_lock_shared()
        } else {
            lane.try_lock()
        };
        match claim {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Ok(ComputeCapacity::Deferred(CapacityWait::ComputeLaneBusy));
            }
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
        if light {
            for slot in ["doxray-light-1.lock", "doxray-light-2.lock"] {
                let slot = self.open_compute_lock(slot)?;
                match slot.try_lock() {
                    Ok(()) => {
                        return check_headroom(lane, Some(slot));
                    }
                    Err(TryLockError::WouldBlock) => {}
                    Err(TryLockError::Error(error)) => return Err(error.into()),
                }
            }
            return Ok(ComputeCapacity::Deferred(CapacityWait::ComputeLaneBusy));
        }
        check_headroom(lane, None)
    }

    fn native_capacity(&self, work: Option<&WorkProfile>) -> Result<ComputeCapacity> {
        self.compute_capacity(
            work.is_some_and(WorkProfile::light),
            work.map_or(0, |work| work.source_bytes.saturating_add(64 << 20)),
        )
    }

    /// Pick the oldest ready partition that fits the host within the window.
    /// A deferred partition remains eligible on the next sweep.
    pub fn work_next(&self, after: u64, limit: u64) -> Result<WorkWindow> {
        self.work_next_with(after, limit, None)
    }

    fn work_next_with(
        &self,
        after: u64,
        limit: u64,
        shared: Option<&scheduler::SharedClaim<'_>>,
    ) -> Result<WorkWindow> {
        let mut window = self.status_rows(after, limit)?;
        if shared.is_some_and(scheduler::SharedClaim::uses_timing)
            && window.partitions.iter().any(|entry| entry.status == "ready")
        {
            self.append_native_timing(&mut window, after)?;
        }
        let last = window
            .partitions
            .last()
            .map_or(after, |entry| entry.partition);
        let mut deferred = Vec::new();
        for candidate in window
            .partitions
            .into_iter()
            .filter(|entry| entry.status == "ready")
        {
            let partition = candidate.partition;
            match self.native_capacity(candidate.work.as_ref())? {
                ComputeCapacity::Deferred(reason) => {
                    deferred.push(DeferredPartition { partition, reason });
                }
                ComputeCapacity::Ready(lane, slot) => {
                    let _capacity = (lane, slot);
                    let debit = shared
                        .map(|claim| claim.debit(window.estimate.as_ref(), candidate.work.as_ref()))
                        .transpose()?;
                    match self.work_on_shard(self.shard(partition)?, debit.as_ref())? {
                        NativeWork::Published(published) => {
                            return Ok(WorkWindow {
                                published: Some(published),
                                next_after: (partition < last || window.next_after.is_some())
                                    .then_some(partition),
                                predicted_native_millis: debit
                                    .and_then(|debit| debit.predicted_native_millis),
                                deferred,
                            });
                        }
                        NativeWork::Existing(_) => {}
                        NativeWork::Deferred(reason) => {
                            let reschedule = matches!(reason, CapacityWait::SharedScheduleChanged);
                            deferred.push(DeferredPartition { partition, reason });
                            if reschedule {
                                return Ok(WorkWindow {
                                    published: None,
                                    next_after: (after != 0).then_some(after),
                                    predicted_native_millis: None,
                                    deferred,
                                });
                            }
                        }
                    }
                }
            }
        }
        Ok(WorkWindow {
            published: None,
            next_after: window.next_after,
            predicted_native_millis: None,
            deferred,
        })
    }

    pub fn work(&self, partition: u64) -> Result<PublishedShard> {
        let seal = self.seal()?;
        self.check_partition(&seal, partition)?;
        if let Some(result) = self.committed(partition)? {
            return Ok(result);
        }
        let shard = self.shard(partition)?;
        let work: Option<WorkProfile> = self
            .store
            .get(&self.partition_key(partition, "work-profile"))?;
        let _capacity = match self.native_capacity(work.as_ref())? {
            ComputeCapacity::Ready(lane, slot) => (lane, slot),
            ComputeCapacity::Deferred(reason) => return Err(reason.into_error()),
        };
        match self.work_on_shard(shard, None)? {
            NativeWork::Published(result) | NativeWork::Existing(result) => Ok(result),
            NativeWork::Deferred(reason) => Err(reason.into_error()),
        }
    }

    fn work_on_shard(
        &self,
        shard: Shard,
        shared: Option<&scheduler::SharedDebit>,
    ) -> Result<NativeWork> {
        let partition = shard.partition;
        if let Some(result) = self.committed(partition)? {
            return Ok(NativeWork::Existing(result));
        }
        // The unique private directory is also the non-reusable attempt ID.
        let stage = match tempfile::Builder::new()
            .prefix(".quorum-worker-")
            .tempdir_in(&self.scratch)
        {
            Ok(stage) => stage,
            Err(error) if error.kind() == io::ErrorKind::StorageFull => {
                return Ok(NativeWork::Deferred(CapacityWait::AwaitingDisk));
            }
            Err(error) => return Err(error.into()),
        };
        let attempt = digest(stage.path().as_os_str().as_encoded_bytes());
        let key = self.partition_key(partition, "owner");
        let published = self.partition_key(partition, "published");
        let owner = Owner {
            worker: self.config.worker.clone(),
            attempt,
            lease: self.store.grant(self.config.lease_seconds)?,
        };
        let started = Instant::now();
        let mut compare = vec![
            Store::absent(&key),
            Store::absent(&published),
            self.retained()?,
        ];
        let mut updates = vec![Store::put(&key, &owner, Some(&owner.lease))?];
        if let Some(shared) = shared {
            compare.push(shared.compare.clone());
            updates.push(shared.charge.clone());
        }
        let acquired = self.store.txn(&compare, &updates);
        if !matches!(acquired, Ok(true)) {
            let current: Option<Owner> = self.store.get(&key)?;
            if current.as_ref() != Some(&owner) {
                if let Some(result) = self.committed(partition)? {
                    return Ok(NativeWork::Existing(result));
                }
                self.check_retained()?;
                if current.is_none() {
                    // No observed winner can corroborate an ambiguous write.
                    acquired?;
                    if shared.is_some() {
                        return Ok(NativeWork::Deferred(CapacityWait::SharedScheduleChanged));
                    }
                }
                return Ok(NativeWork::Deferred(CapacityWait::PartitionLeased));
            }
        }
        let state = Mutex::new((owner, started));
        let result = self.with_heartbeat(
            || self.renew_owner(&key, &state),
            || self.run_claimed(&shard, &key, &published, &state, stage.path()),
        );
        if result.is_err() {
            // A stale attempt cannot release a replacement lease.
            let predicate = Store::equal(&key, &current_owner(&state)?.0)?;
            let _ = self.store.txn(&[predicate], &[Store::delete(&key)]);
        }
        match result {
            Ok(result) => Ok(NativeWork::Published(result)),
            Err(RunError::Io(error)) if error.kind() == io::ErrorKind::StorageFull => {
                Ok(NativeWork::Deferred(CapacityWait::AwaitingDisk))
            }
            Err(error) => Err(error),
        }
    }

    fn run_claimed(
        &self,
        shard: &Shard,
        key: &str,
        published: &str,
        state: &Ownership,
        stage: &Path,
    ) -> Result<PublishedShard> {
        let hydrate = Instant::now();
        let (_hydration, workspace) = self.hydrate_input(stage, shard)?;
        self.preload_pdf_windows(shard, &workspace, || self.renew_owner(key, state))?;
        self.renew_owner(key, state)?;
        let hydrate_millis = elapsed_millis(hydrate);
        let analyze = Instant::now();
        let runtime = Runtime::open(&workspace)?;
        runtime.start("quorum-native-v1")?;
        let status = runtime.work_with(|_, _| self.renew_owner(key, state))?;
        if status.phase != Phase::Published {
            return Err(RunError::Conflict(
                status
                    .failure
                    .unwrap_or_else(|| "native partition did not publish".into()),
            ));
        }
        let publication = workspace.publication(1)?;
        let metrics = Batch::write_records(&workspace, shard, io::sink())?;
        let analyze_millis = elapsed_millis(analyze);
        let replicate = Instant::now();
        let attempt = current_owner(state)?.0.attempt.clone();
        let location = format!("published/{:08}/{attempt}", shard.partition);
        // Each completed artifact is verified by the snapshot path. Separate
        // attempt locations prevent a stale worker from overwriting a winner.
        for replica in &self.replicas {
            self.renew_owner(key, state)?;
            let root = self.directory(replica, &location, true)?;
            Batch::copy_shard(&workspace, shard, &root, 1)?;
            replica.check()?;
        }
        let result = PublishedShard {
            shard: shard.clone(),
            attempt,
            publication,
            metrics,
        };
        let owner = current_owner(state)?;
        let timing = NativeTiming {
            hydrate_millis,
            analyze_millis,
            replicate_millis: elapsed_millis(replicate),
        };
        let committed = self.store.txn(
            &[
                Store::equal(key, &owner.0)?,
                Store::absent(published),
                self.retained()?,
            ],
            &[
                Store::put(published, &result, None)?,
                Store::put(
                    &self.partition_key(shard.partition, "native-timing"),
                    &timing,
                    None,
                )?,
                Store::delete(key),
            ],
        );
        if matches!(committed, Ok(true))
            || self.committed(shard.partition)?.as_ref() == Some(&result)
        {
            return Ok(result);
        }
        Err(conflict("shard commit lost its lease or quorum"))
    }

    fn hydrate_input(&self, stage: &Path, shard: &Shard) -> Result<(tempfile::TempDir, Workspace)> {
        for input in self.input_candidates(shard) {
            let attempt = tempfile::Builder::new()
                .prefix(".hydrate-")
                .tempdir_in(stage)?;
            let working = attempt.path().join("source");
            let hydrate = || -> Result<Workspace> {
                let workspace = if pack::exists(&input)? {
                    pack::restore(&input, &working)?
                } else {
                    let snapshot = input.snapshot(&working)?;
                    if snapshot.revision_count != 0
                        || snapshot.receipt_count as u64 != shard.manifest.cutoff
                    {
                        return Err(invalid("worker input does not match the sealed shard"));
                    }
                    Workspace::open(working.join("workspace"))?
                };
                Batch::verify_admissions(&workspace, shard)?;
                Ok(workspace)
            };
            match hydrate() {
                Ok(workspace) => return Ok((attempt, workspace)),
                Err(RunError::Io(error)) if error.kind() == io::ErrorKind::StorageFull => {
                    return Err(error.into());
                }
                Err(_) => {}
            }
        }
        Err(conflict("no verified input replica could be restored"))
    }

    fn with_heartbeat<T>(
        &self,
        checkpoint: impl Fn() -> Result<()> + Sync,
        work: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let interval = Duration::from_secs(self.config.lease_seconds / 4);
        std::thread::scope(|scope| {
            let (stop, signal) = std::sync::mpsc::channel::<()>();
            let checkpoint = &checkpoint;
            std::thread::Builder::new()
                .name("doxray-lease".into())
                .spawn_scoped(scope, move || {
                    while signal.recv_timeout(interval)
                        == Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                    {
                        // Retry temporary transport failures. The action's own
                        // checkpoint and final CAS still enforce ownership.
                        let _ = checkpoint();
                    }
                })?;
            let result = work();
            drop(stop);
            result
        })
    }

    fn renew_owner(&self, key: &str, state: &Ownership) -> Result<()> {
        let mut state = current_owner(state)?;
        let seconds = self.config.lease_seconds;
        if state.1.elapsed() < Duration::from_secs(seconds / 3) {
            return Ok(());
        }
        let replacement = Owner {
            worker: state.0.worker.clone(),
            attempt: state.0.attempt.clone(),
            lease: self.store.grant(seconds)?,
        };
        let updated = self.store.txn(
            &[Store::equal(key, &state.0)?, self.retained()?],
            &[Store::put(key, &replacement, Some(&replacement.lease))?],
        );
        if !matches!(updated, Ok(true))
            && self.store.get::<Owner>(key)?.as_ref() != Some(&replacement)
        {
            return Err(conflict("worker lease is no longer current"));
        }
        *state = (replacement, Instant::now());
        Ok(())
    }

    pub fn records(&self, partition: u64, output: impl Write) -> Result<u64> {
        let (result, workspace) = self.published_native(partition)?;
        Ok(Batch::write_records(&workspace, &result.shard, output)?.occurrences)
    }

    pub fn exceptions(&self, partition: u64, output: impl Write) -> Result<u64> {
        let (result, workspace) = self.published_native(partition)?;
        let (_, emitted) = Batch::write_record_selection(
            &workspace,
            &result.shard,
            output,
            ReportRecord::is_exception,
        )?;
        Ok(emitted)
    }

    fn published_native(&self, partition: u64) -> Result<(PublishedShard, Workspace)> {
        let seal = self.seal()?;
        self.check_partition(&seal, partition)?;
        let result = self
            .committed(partition)?
            .ok_or_else(|| conflict("partition has not committed"))?;
        let workspace = self.native_workspace(&result, false)?;
        Ok((result, workspace))
    }

    #[cfg(feature = "http")]
    fn native_artifact(&self, partition: u64, name: &str) -> Result<File> {
        let (_, workspace) = self.published_native(partition)?;
        Ok(workspace.open_artifact(1, name)?.1)
    }

    #[cfg(feature = "http")]
    fn exception_stream(&self, partition: u64) -> Result<File> {
        use std::io::Seek;

        let (result, workspace) = self.published_native(partition)?;
        let source = result
            .publication
            .artifacts
            .iter()
            .find(|artifact| artifact.name == "records.jsonl")
            .ok_or_else(|| invalid("partition publication does not contain its record stream"))?;
        crate::resources::reserve_disk(
            &self.scratch,
            source
                .bytes
                .saturating_add(result.shard.manifest.cutoff.saturating_mul(256)),
        )?;
        let mut file = tempfile::tempfile_in(&self.scratch)?;
        {
            let mut output = BufWriter::new(&mut file);
            Batch::write_record_selection(
                &workspace,
                &result.shard,
                &mut output,
                ReportRecord::is_exception,
            )?;
            output.flush()?;
        }
        file.rewind()?;
        Ok(file)
    }

    pub fn summary(&self) -> Result<Root> {
        let seal = self.seal()?;
        self.committed_root(&seal)?
            .ok_or_else(|| conflict("batch aggregate has not been published"))
    }

    fn committed_root(&self, seal: &Seal) -> Result<Option<Root>> {
        let root = self.store.get::<Root>(&self.key("root"))?;
        if root.as_ref().is_some_and(|root| {
            &root.seal != seal || root.metrics.occurrences != seal.cutoff.occurrences
        }) {
            return Err(invalid("root does not match the sealed cutoff"));
        }
        Ok(root)
    }

    pub fn status(&self, after: u64, limit: u64) -> Result<ProgressWindow> {
        let mut window = self.status_rows(after, limit)?;
        self.append_native_timing(&mut window, after)?;
        Ok(window)
    }

    fn status_rows(&self, after: u64, limit: u64) -> Result<ProgressWindow> {
        let seal = self.seal()?;
        self.status_rows_at(&seal, after, limit, None)
    }

    fn status_rows_at(
        &self,
        seal: &Seal,
        after: u64,
        limit: u64,
        revision: Option<i64>,
    ) -> Result<ProgressWindow> {
        if after > seal.cutoff.partitions || !(1..=128).contains(&limit) {
            return Err(invalid("invalid partition status window"));
        }
        let last = seal.cutoff.partitions.min(after + limit);
        let ids: Vec<_> = (after + 1..=last).collect();
        let mut partitions = Vec::with_capacity(ids.len());
        // Four keys per partition fit in one linearizable read of four rows.
        // In particular, the owner and publication come from the same revision.
        for group in ids.chunks(4) {
            let keys: Vec<_> = group
                .iter()
                .flat_map(|&id| {
                    ["work-profile", "published", "owner", "input"]
                        .map(|suffix| self.partition_key(id, suffix))
                })
                .collect();
            let rows = self.store.get_many_at::<serde_json::Value>(&keys, revision)?;
            for (&partition, fields) in group.iter().zip(rows.chunks_exact(4)) {
                let [work, published, owner, input] = fields else {
                    unreachable!("status read has four keys per partition");
                };
                let work = work.as_ref().map(WorkProfile::deserialize).transpose()?;
                let (status, metrics) = if let Some(value) = published {
                    let result = PublishedShard::deserialize(value)?;
                    let shard = self.validate_shard(
                        partition,
                        input.as_ref().map(Shard::deserialize).transpose()?,
                    )?;
                    Self::validate_commit(&result, &shard)?;
                    ("published", Some(result.metrics))
                } else if let Some(value) = owner {
                    Owner::deserialize(value)?;
                    ("leased", None)
                } else {
                    ("ready", None)
                };
                partitions.push(Progress {
                    partition,
                    status,
                    metrics,
                    work,
                    timing: None,
                });
            }
        }
        Ok(ProgressWindow {
            partitions,
            next_after: (last < seal.cutoff.partitions).then_some(last),
            outside_window_partitions: seal.cutoff.partitions - (last - after),
            estimate: None,
        })
    }

    /// Publish a small root only when every partition has a quorum commit.
    /// The index is written and verified on each store without retaining the
    /// batch in memory.
    pub fn publish(&self) -> Result<Root> {
        let seal = self.seal()?;
        let root_key = self.key("root");
        if let Some(root) = self.committed_root(&seal)? {
            self.open_index(&root)?;
            return Ok(root);
        }
        let file = tempfile::NamedTempFile::new_in(&self.scratch)?;
        let mut index = BufWriter::new(file.reopen()?);
        let mut next = 1;
        let mut metrics = BatchMetrics::default();
        for partition in 1..=seal.cutoff.partitions {
            let entry = self
                .committed(partition)?
                .ok_or_else(|| conflict("not all partitions committed"))?;
            if entry.shard.first_occurrence != next {
                return Err(invalid("committed occurrences are not contiguous"));
            }
            next += entry.shard.manifest.cutoff;
            metrics.merge(&entry.metrics);
            serde_json::to_writer(&mut index, &entry)?;
            index.write_all(b"\n")?;
        }
        if next - 1 != seal.cutoff.occurrences {
            return Err(invalid("root census is incomplete"));
        }
        index.flush()?;
        let (sha256, bytes) = hash_stream(file.reopen()?)?;
        let root = Root {
            seal,
            index: Artifact {
                name: "partitions.jsonl".into(),
                sha256,
                bytes,
            },
            metrics,
        };
        self.copy_index("roots", &root.index, &mut file.reopen()?)?;
        self.put_once(&root_key, &root)?;
        Ok(root)
    }

    fn copy_index(&self, location: &str, artifact: &Artifact, source: &mut File) -> Result<()> {
        use std::io::Seek;

        if !hash(&artifact.sha256) {
            return Err(invalid("invalid index digest"));
        }
        for replica in &self.replicas {
            let directory = self.directory(replica, location, true)?;
            let target = directory.join(&artifact.sha256);
            if !target.try_exists()? {
                let mut copy = tempfile::NamedTempFile::new_in(&directory)?;
                source.rewind()?;
                io::copy(source, &mut copy)?;
                copy.as_file().sync_all()?;
                if let Err(error) = copy.persist_noclobber(&target)
                    && error.error.kind() != io::ErrorKind::AlreadyExists
                {
                    return Err(error.error.into());
                }
            }
            crate::store::verify_file(&target, &artifact.sha256, artifact.bytes)?;
            sync_directory(&directory)?;
            replica.check()?;
        }
        Ok(())
    }

    fn repair_artifact(
        &self,
        replica: &Replica,
        location: &str,
        artifact: &Artifact,
        mut source: File,
    ) -> Result<()> {
        self.check_retained()?;
        let directory = self.directory(replica, location, true)?;
        crate::resources::reserve_disk(&directory, artifact.bytes)?;
        let mut staged = tempfile::NamedTempFile::new_in(&directory)?;
        io::copy(&mut source, &mut staged)?;
        staged.as_file().sync_all()?;
        crate::store::verify_file(staged.path(), &artifact.sha256, artifact.bytes)?;
        self.check_retained()?;
        replica.check()?;
        staged
            .persist(directory.join(&artifact.name))
            .map_err(|error| error.error)?;
        sync_directory(&directory)?;
        replica.check()
    }

    pub fn index(&self, mut output: impl Write) -> Result<u64> {
        let root: Root = self
            .store
            .get(&self.key("root"))?
            .ok_or_else(|| conflict("batch root has not committed"))?;
        if root.seal != self.seal()? {
            return Err(invalid("published root does not match its cutoff"));
        }
        Ok(io::copy(&mut self.open_index(&root)?, &mut output)?)
    }

    fn open_index(&self, root: &Root) -> Result<File> {
        self.open_index_replica("roots", &root.index)
    }

    pub fn archive_index(&self, mut out: impl Write) -> Result<u64> {
        Ok(io::copy(&mut self.open_archive_inventory()?, &mut out)?)
    }

    fn open_archive_inventory(&self) -> Result<File> {
        let seal = self.seal()?;
        let artifact = seal
            .cutoff
            .archive_inventory
            .as_ref()
            .ok_or_else(|| invalid("batch has no sealed ZIP inventory"))?;
        if artifact.name != "archive-inventory.jsonl" {
            return Err(invalid("invalid archive inventory artifact name"));
        }
        self.open_index_replica("archives", artifact)
    }

    fn open_index_replica(&self, location: &str, artifact: &Artifact) -> Result<File> {
        for replica in &self.replicas {
            if let Ok(file) = self.verified_index_copy(replica, location, artifact) {
                return Ok(file);
            }
        }
        self.backup_artifact_file(artifact)
            .map_err(|_| conflict("no verified index replica or backup is available"))
    }

    fn verified_index_copy(
        &self,
        replica: &Replica,
        location: &str,
        artifact: &Artifact,
    ) -> Result<File> {
        use std::io::Seek;
        if !hash(&artifact.sha256) {
            return Err(invalid("invalid index digest"));
        }
        let directory = self.directory(replica, location, false)?;
        let mut file = File::open(directory.join(&artifact.sha256))?;
        crate::store::verify_reader(&mut file, &artifact.sha256, artifact.bytes, &artifact.name)?;
        file.rewind()?;
        Ok(file)
    }

    fn maintain_index(&self, location: &str, artifact: &Artifact) -> Result<()> {
        let _lane = self.compute_lane()?;
        let stored = Artifact {
            name: artifact.sha256.clone(),
            ..artifact.clone()
        };
        for replica in &self.replicas {
            if self
                .verified_index_copy(replica, location, artifact)
                .is_err()
            {
                self.repair_artifact(
                    replica,
                    location,
                    &stored,
                    self.open_index_replica(location, artifact)?,
                )?;
            }
        }
        self.backup_artifact(artifact, || self.open_index_replica(location, artifact))
    }

    pub fn maintain_indexes(&self) -> Result<Vec<Artifact>> {
        let seal = self.seal()?;
        let mut verified = Vec::new();
        if let Some(root) = self.store.get::<Root>(&self.key("root"))? {
            if root.seal != seal {
                return Err(invalid("published root does not match its cutoff"));
            }
            self.maintain_index("roots", &root.index)?;
            verified.push(root.index);
        }
        if let Some(inventory) = seal.cutoff.archive_inventory {
            self.maintain_index("archives", &inventory)?;
            verified.push(inventory);
        }
        Ok(verified)
    }

    fn open_replica(
        &self,
        replica: &Replica,
        location: &str,
        shard: &Shard,
        publication: Option<&NativePublication>,
    ) -> Result<Workspace> {
        let workspace = self.replica_workspace(replica, location, shard)?;
        if let Some(expected) = publication {
            if &workspace.publication(1)? != expected {
                return Err(invalid(
                    "replica publication differs from the committed shard",
                ));
            }
        } else if pack::exists(&workspace)? {
            pack::verify(&workspace)?;
        } else {
            workspace.verify_integrity()?;
        }
        Ok(workspace)
    }

    fn replica_workspace(
        &self,
        replica: &Replica,
        location: &str,
        shard: &Shard,
    ) -> Result<Workspace> {
        let pin = self.pin_replacement_reader(replica, location, shard.partition)?;
        let path = self
            .directory(replica, location, false)?
            .join(format!("partition-{:08}", shard.partition));
        if read_json::<Shard>(&path.join("shard.json"))? != *shard {
            return Err(invalid("replica shard identity differs"));
        }
        let path = path.join("snapshot/workspace");
        if path.canonicalize()? != path || fs::metadata(&path)?.dev() != replica.device {
            return Err(invalid("replica workspace is missing or on another mount"));
        }
        let workspace = Workspace::open(path)?.with_replica_pin(pin);
        Batch::verify_admissions(&workspace, shard)?;
        Ok(workspace)
    }

    fn directory(&self, replica: &Replica, relative: &str, create: bool) -> Result<PathBuf> {
        replica.check()?;
        let mut path = replica.root.clone();
        for segment in std::iter::once(self.config.namespace.as_str()).chain(relative.split('/')) {
            path.push(segment);
            if create {
                match fs::create_dir(&path) {
                    Ok(()) => sync_directory(path.parent().expect("replica directory has parent"))?,
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error.into()),
                }
            }
            let metadata = fs::symlink_metadata(&path)?;
            if !metadata.is_dir() || metadata.dev() != replica.device {
                return Err(invalid("replica path leaves its pinned filesystem"));
            }
        }
        replica.check()?;
        Ok(path)
    }

    fn store_ids(&self) -> [String; 2] {
        let mut ids = self.replicas.each_ref().map(|replica| replica.id.clone());
        ids.sort();
        ids
    }

    fn seal(&self) -> Result<Seal> {
        self.check_retained()?;
        let seal: Seal = self
            .store
            .get(&self.key("seal"))?
            .ok_or_else(|| conflict("quorum batch has no sealed cutoff"))?;
        self.validate_seal(&seal)?;
        Ok(seal)
    }

    fn validate_seal(&self, seal: &Seal) -> Result<()> {
        if seal.stores != self.store_ids()
            || seal.backup.as_deref() != self.backup.as_ref().map(|store| store.id.as_str())
            || !(1..=MAX_SHARDS).contains(&seal.cutoff.partitions)
        {
            return Err(invalid("quorum seal does not match the configured stores"));
        }
        Ok(())
    }

    fn check_partition(&self, seal: &Seal, partition: u64) -> Result<()> {
        if !(1..=seal.cutoff.partitions).contains(&partition) {
            return Err(invalid("partition is outside the quorum cutoff"));
        }
        Ok(())
    }

    fn shard(&self, partition: u64) -> Result<Shard> {
        self.validate_shard(
            partition,
            self.store.get(&self.partition_key(partition, "input"))?,
        )
    }

    fn validate_shard(&self, partition: u64, shard: Option<Shard>) -> Result<Shard> {
        let shard = shard.ok_or_else(|| invalid("missing quorum shard input"))?;
        if shard.partition != partition
            || shard.manifest.cutoff == 0
            || !shard.manifest.supported()
            || !hash(&shard.admissions_sha256)
        {
            return Err(invalid("invalid quorum shard input"));
        }
        Ok(shard)
    }

    fn committed(&self, partition: u64) -> Result<Option<PublishedShard>> {
        let prior: Option<PublishedShard> = self
            .store
            .get(&self.partition_key(partition, "published"))?;
        if let Some(prior) = &prior {
            Self::validate_commit(prior, &self.shard(partition)?)?;
        }
        Ok(prior)
    }

    fn validate_commit(prior: &PublishedShard, shard: &Shard) -> Result<()> {
        if !hash(&prior.attempt)
            || prior.publication.revision != 1
            || prior.metrics.occurrences != prior.shard.manifest.cutoff
            || &prior.shard != shard
        {
            return Err(invalid(
                "quorum publication does not match the sealed shard",
            ));
        }
        Ok(())
    }

    fn put_once<T: Serialize + DeserializeOwned + PartialEq>(
        &self,
        key: &str,
        value: &T,
    ) -> Result<()> {
        let committed = self.store.txn(
            &[Store::absent(key), self.retained()?],
            &[Store::put(key, value, None)?],
        );
        if matches!(committed, Ok(true)) || self.store.get::<T>(key)?.as_ref() == Some(value) {
            return Ok(());
        }
        Err(conflict("quorum key already holds a different value"))
    }

    fn key(&self, suffix: &str) -> String {
        format!("/doxray/v1/{}/{}", self.config.namespace, suffix)
    }

    fn partition_key(&self, partition: u64, suffix: &str) -> String {
        self.key(&format!("shards/{partition:08}/{suffix}"))
    }
}

fn replica_id(root: &Path) -> Result<String> {
    use std::io::Read;
    let mut id = String::new();
    File::open(root.join("doxray-replica-id"))?
        .take(80)
        .read_to_string(&mut id)?;
    if !component(id.trim_end()) {
        return Err(invalid("replica identity marker is invalid"));
    }
    Ok(id.trim_end().to_owned())
}

fn component(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn conflict(message: &str) -> RunError {
    RunError::Conflict(message.into())
}
