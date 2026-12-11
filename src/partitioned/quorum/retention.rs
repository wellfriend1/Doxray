//! Namespace retirement. The control record survives the data-prefix purge
//! so the same namespace cannot be recreated or modified after erasure.

use serde_json::Value;

use super::maintenance::{ATTEMPT_GRACE_SECONDS, REPLACEMENT_ATTEMPTS, now};
use super::*;

#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub struct Hold {
    active: bool,
    reason: String,
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub struct Erasure {
    request: String,
    stores: [String; 2],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backup: Option<String>,
    complete: bool,
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub struct NativeRepair {
    partition: u64,
    store: String,
    native_attempt: String,
    copy: String,
    snapshot: crate::contracts::Snapshot,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ReplacementKind {
    Input,
    Native,
    Backup,
}

#[derive(Deserialize, Serialize)]
struct ReplacementAttempt {
    partition: u64,
    replica: String,
    kind: ReplacementKind,
    started: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    superseded: bool,
}

impl ReplacementKind {
    fn location(self, partition: u64, attempt: &str) -> String {
        match self {
            Self::Input => input_copy_location(partition, attempt),
            Self::Native => repair_location(partition, attempt),
            Self::Backup => backup_generation(partition, attempt),
        }
    }
}

struct ReplacementCommit<T> {
    value: T,
    compare: Vec<Value>,
    writes: Vec<Value>,
    published: Vec<Value>,
    prior_generation: Option<String>,
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub struct BackupExpiry {
    request: String,
    store: String,
    complete: bool,
}

#[derive(Serialize)]
pub struct MaintenanceWindow {
    partitions: Vec<MaintenancePartition>,
    pub(super) next_after: Option<u64>,
    scratch_attempts_removed: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    scratch_cleanup_error: Option<String>,
}

#[derive(Serialize)]
struct MaintenancePartition {
    partition: u64,
    native: Vec<MaintenanceStore>,
    inputs: Vec<MaintenanceStore>,
    #[serde(skip_serializing_if = "Option::is_none")]
    input_backup: Option<MaintenanceStore>,
    extraction: Vec<MaintenanceStore>,
    backup: Option<MaintenanceStore>,
    #[serde(skip_serializing_if = "Option::is_none")]
    legacy_backup: Option<MaintenanceStore>,
    #[serde(skip_serializing_if = "Option::is_none")]
    extraction_backup: Option<MaintenanceStore>,
    pending_native: bool,
    abandoned_native: Vec<MaintenanceStore>,
}

#[derive(Serialize)]
struct MaintenanceStore {
    store: String,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

impl MaintenanceStore {
    fn result(replica: &Replica, action: Result<()>, success: &'static str) -> Self {
        let (status, reason) = match action {
            Ok(()) => (success, None),
            Err(error) => ("unavailable", Some(error.to_string())),
        };
        Self {
            store: replica.id.clone(),
            status,
            reason,
        }
    }
}

impl Coordinator {
    fn replacement_lock(&self, replica: &Replica, lane: &str, generation: &str) -> Result<File> {
        // Bound the lock files per namespace and keep them outside payload
        // directories so unlinking an attempt cannot invalidate the lock.
        if !hash(generation) {
            return Err(invalid("invalid replica replacement identifier"));
        }
        let directory = self.directory(replica, lane, true)?;
        Ok(OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(directory.join(format!("{}.lock", &generation[..2])))?)
    }

    pub(super) fn pin_replacement_reader(
        &self,
        replica: &Replica,
        location: &str,
        partition: u64,
    ) -> Result<Option<File>> {
        if location == "backups" {
            let lock = self.legacy_backup_reader_lock(replica, partition)?;
            lock.lock_shared()?;
            return Ok(Some(lock));
        }
        let mut segments = location.split('/');
        match (
            segments.next(),
            segments.next(),
            segments.next(),
            segments.next(),
        ) {
            (
                Some("input-copies" | "native-repairs" | "backup-generations"),
                Some(_),
                Some(generation),
                None,
            ) => {
                let lock = self.replacement_lock(replica, "replacement-readers", generation)?;
                lock.lock_shared()?;
                Ok(Some(lock))
            }
            _ => Ok(None),
        }
    }

    fn legacy_backup_reader_lock(&self, replica: &Replica, partition: u64) -> Result<File> {
        self.replacement_lock(
            replica,
            "legacy-backup-readers",
            &digest(&format!("legacy-native-backup/{partition}")),
        )
    }

    fn replacement_pointer(
        &self,
        replica: &Replica,
        partition: u64,
        kind: ReplacementKind,
    ) -> Result<Option<String>> {
        let pointer = match kind {
            ReplacementKind::Input => self.store.get(&self.input_copy_key(partition, replica))?,
            ReplacementKind::Native => self
                .store
                .get::<NativeRepair>(&self.repair_key(partition, replica))?
                .map(|repair| repair.copy),
            ReplacementKind::Backup => self
                .store
                .get(&self.partition_key(partition, "backup-generation"))?,
        };
        if pointer
            .as_deref()
            .is_some_and(|generation| !hash(generation))
        {
            return Err(invalid("invalid replica replacement pointer"));
        }
        Ok(pointer)
    }

    fn write_replacement<T>(
        &self,
        target: &Replica,
        partition: u64,
        kind: ReplacementKind,
        generation: &str,
        stage: impl FnOnce(&Path) -> Result<ReplacementCommit<T>>,
    ) -> Result<T> {
        let key = self.key(&format!("{REPLACEMENT_ATTEMPTS}{generation}"));
        let owner_key = self.key(&format!("replacement-owners/{generation}"));
        let attempt = ReplacementAttempt {
            partition,
            replica: target.id.clone(),
            kind,
            started: now()?,
            superseded: false,
        };
        let owner = Owner {
            worker: self.config.worker.clone(),
            attempt: generation.into(),
            lease: self.store.grant(self.config.lease_seconds)?,
        };
        let acquired = self.store.txn(
            &[
                self.retained()?,
                Store::absent(&key),
                Store::absent(&owner_key),
            ],
            &[
                Store::put(&key, &attempt, None)?,
                Store::put(&owner_key, &owner, Some(&owner.lease))?,
            ],
        );
        if !matches!(acquired, Ok(true))
            && self.store.get::<Owner>(&owner_key)?.as_ref() != Some(&owner)
        {
            return Err(conflict(
                "replica replacement could not register its attempt",
            ));
        }
        let state = Mutex::new((owner, Instant::now()));
        let outcome = self.with_heartbeat(
            || self.renew_owner(&owner_key, &state),
            || {
                let lock = self.replacement_lock(target, "replacement-control", generation)?;
                lock.lock()?;
                {
                    let current = current_owner(&state)?;
                    if self.store.get::<Owner>(&owner_key)?.as_ref() != Some(&current.0) {
                        return Err(conflict("replica replacement lease expired before writing"));
                    }
                }
                self.check_retained()?;
                let location = kind.location(partition, generation);
                let directory = self.directory(target, &location, true)?;
                let mut result = stage(&directory)?;
                target.check()?;
                let current = current_owner(&state)?;
                result
                    .compare
                    .extend([self.retained()?, Store::equal(&owner_key, &current.0)?]);
                result
                    .writes
                    .extend([Store::delete(&owner_key), Store::delete(&key)]);
                if let Some(prior) = result.prior_generation.as_deref() {
                    if !hash(prior) || prior == generation {
                        return Err(invalid("invalid superseded replica generation"));
                    }
                    let prior_key = self.key(&format!("{REPLACEMENT_ATTEMPTS}{prior}"));
                    result.compare.push(Store::absent(&prior_key));
                    result.writes.push(Store::put(
                        &prior_key,
                        &ReplacementAttempt {
                            superseded: true,
                            started: now()?,
                            ..attempt
                        },
                        None,
                    )?);
                }
                let committed = self.store.txn(&result.compare, &result.writes);
                if matches!(committed, Ok(true)) || self.store.txn(&result.published, &[])? {
                    return Ok(result.value);
                }
                Err(conflict("replica replacement lost its publication fence"))
            },
        );
        if outcome.is_err()
            && let Ok(current) = current_owner(&state)
            && let Ok(predicate) = Store::equal(&owner_key, &current.0)
        {
            let _ = self.store.txn(&[predicate], &[Store::delete(&owner_key)]);
        }
        outcome
    }

    pub(super) fn clean_replacement(&self, generation: &str) -> Result<usize> {
        if !hash(generation) {
            return Err(invalid("invalid replica replacement identifier"));
        }
        let key = self.key(&format!("{REPLACEMENT_ATTEMPTS}{generation}"));
        let Some(attempt) = self.store.get::<ReplacementAttempt>(&key)? else {
            return Ok(0);
        };
        if now()?.saturating_sub(attempt.started) < ATTEMPT_GRACE_SECONDS {
            return Ok(0);
        }
        // Older binaries do not pin readers. Enable reclamation only after
        // the operator has upgraded every worker using these replica mounts.
        if attempt.superseded && !self.config.reclaim_superseded {
            return Ok(0);
        }
        let seal = self.seal()?;
        self.check_partition(&seal, attempt.partition)?;
        let target = match attempt.kind {
            ReplacementKind::Input => self
                .replicas
                .iter()
                .chain(self.backup.as_ref())
                .find(|replica| replica.id == attempt.replica),
            ReplacementKind::Native => self
                .replicas
                .iter()
                .find(|replica| replica.id == attempt.replica),
            ReplacementKind::Backup => self
                .backup
                .as_ref()
                .filter(|replica| replica.id == attempt.replica),
        }
        .ok_or_else(|| invalid("replica replacement refers to an unconfigured store"))?;
        let _backup_lock = if self
            .backup
            .as_ref()
            .is_some_and(|backup| backup.id == target.id)
        {
            Some(self.backup_lock(target)?)
        } else {
            None
        };
        let lock = self.replacement_lock(target, "replacement-control", generation)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => return Ok(0),
            Err(fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        let readers = self.replacement_lock(target, "replacement-readers", generation)?;
        match readers.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => return Ok(0),
            Err(fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        let owner_key = self.key(&format!("replacement-owners/{generation}"));
        let owner: Option<Owner> = self.store.get(&owner_key)?;
        if owner.is_some() {
            return Ok(0);
        }
        // A generation cannot publish after its owner disappears. Read its
        // pointer after the owner to cover a commit that already removed it.
        if self
            .replacement_pointer(target, attempt.partition, attempt.kind)?
            .as_deref()
            == Some(generation)
        {
            return Ok(0);
        }
        let registered = Store::equal(&key, &attempt)?;
        if !self.store.txn(
            &[
                self.retained()?,
                registered.clone(),
                Store::absent(&owner_key),
            ],
            &[],
        )? {
            return Ok(0);
        }
        let location = attempt.kind.location(attempt.partition, generation);
        let Some(removed) = self.clean_attempt_directory(target, &location)? else {
            return Ok(0);
        };
        self.store
            .txn(&[self.retained()?, registered], &[Store::delete(&key)])?;
        Ok(usize::from(removed))
    }

    /// Retire the entire managed backup lane while retaining published
    /// results on the live replica mounts. The persistent marker prevents
    /// automatic maintenance from recreating the expired copies.
    pub fn expire_backups(&self, request: &str) -> Result<BackupExpiry> {
        self.seal()?;
        crate::store::check_key(request)?;
        let backup = self
            .backup
            .as_ref()
            .ok_or_else(|| invalid("no managed backup store is configured"))?;
        let _lock = self.backup_lock(backup)?;
        let key = self.key("backup-expiry");
        let mut state = match self.store.get::<BackupExpiry>(&key)? {
            Some(state) if state.request == request && state.store == backup.id => state,
            Some(_) => {
                return Err(conflict(
                    "managed backup expiry is bound to another request",
                ));
            }
            None => {
                let hold_key = self.key("legal-hold");
                let hold: Option<Hold> = self.store.get(&hold_key)?;
                let predicate = match hold {
                    Some(hold) if hold.active => {
                        return Err(conflict("an active legal hold prevents backup expiry"));
                    }
                    Some(hold) => Store::equal(&hold_key, &hold)?,
                    None => Store::absent(&hold_key),
                };
                let pending = BackupExpiry {
                    request: request.into(),
                    store: backup.id.clone(),
                    complete: false,
                };
                let committed = self.store.txn(
                    &[self.retained()?, predicate, Store::absent(&key)],
                    &[Store::put(&key, &pending, None)?],
                );
                if !matches!(committed, Ok(true))
                    && self.store.get::<BackupExpiry>(&key)?.as_ref() != Some(&pending)
                {
                    return Err(conflict("backup expiry lost its retention fence"));
                }
                pending
            }
        };
        if !state.complete {
            let namespace = backup.root.join(&self.config.namespace);
            backup.check()?;
            purge(&namespace.join("backups"), backup.device)?;
            purge(&namespace.join("backup-generations"), backup.device)?;
            purge(&namespace.join("artifact-backups"), backup.device)?;
            purge(&namespace.join("input-copies"), backup.device)?;
            sync_directory(&namespace)?;
            backup.check()?;
            let prior = Store::equal(&key, &state)?;
            state.complete = true;
            let committed = self.store.txn(
                &[self.retained()?, prior],
                &[Store::put(&key, &state, None)?],
            );
            if !matches!(committed, Ok(true))
                && self.store.get::<BackupExpiry>(&key)?.as_ref() != Some(&state)
            {
                return Err(conflict("backup expiry is pending metadata completion"));
            }
        }
        Ok(state)
    }

    fn backup_lock(&self, backup: &Replica) -> Result<File> {
        let directory = self.directory(backup, "backup-control", true)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(directory.join("maintenance.lock"))?;
        lock.lock()?;
        backup.check()?;
        Ok(lock)
    }

    fn backups_retained(&self) -> Result<()> {
        if self
            .store
            .get::<BackupExpiry>(&self.key("backup-expiry"))?
            .is_some()
        {
            return Err(conflict("managed backups are retired or expiring"));
        }
        Ok(())
    }

    pub(super) fn backup_artifact(
        &self,
        artifact: &Artifact,
        source: impl FnOnce() -> Result<File>,
    ) -> Result<()> {
        let Some(backup) = &self.backup else {
            return Ok(());
        };
        let _lock = self.backup_lock(backup)?;
        self.backups_retained()?;
        if self.backup_artifact_file(artifact).is_ok() {
            return Ok(());
        }
        if !hash(&artifact.sha256) {
            return Err(invalid("invalid backup artifact digest"));
        }
        let destination = Artifact {
            name: artifact.sha256.clone(),
            ..artifact.clone()
        };
        self.repair_artifact(backup, "artifact-backups", &destination, source()?)
    }

    pub(super) fn backup_artifact_file(&self, artifact: &Artifact) -> Result<File> {
        let backup = self
            .backup
            .as_ref()
            .ok_or_else(|| invalid("no managed backup store is configured"))?;
        self.backups_retained()?;
        self.verified_index_copy(backup, "artifact-backups", artifact)
    }

    /// Scrub a bounded window, restoring missing copies under their committed
    /// hashes. Pending shards and isolated failures do not stop the census.
    pub fn maintain(&self, after: u64, limit: u64) -> Result<MaintenanceWindow> {
        let seal = self.seal()?;
        if after > seal.cutoff.partitions || !(1..=16).contains(&limit) {
            return Err(invalid("invalid maintenance partition window"));
        }
        let last = seal.cutoff.partitions.min(after + limit);
        let scratch = self.clean_scratch();
        let mut partitions = Vec::new();
        for partition in after + 1..=last {
            let result = self.committed(partition)?;
            let mut state = MaintenancePartition {
                partition,
                native: Vec::new(),
                inputs: Vec::new(),
                input_backup: None,
                extraction: Vec::new(),
                backup: None,
                legacy_backup: None,
                extraction_backup: None,
                pending_native: result.is_none(),
                abandoned_native: Vec::new(),
            };
            let shard = self.shard(partition)?;
            for replica in &self.replicas {
                state
                    .inputs
                    .push(self.maintain_input_copy(replica, &shard, false));
                state.abandoned_native.push(MaintenanceStore::result(
                    replica,
                    self.clean_native_attempts(replica, partition),
                    "reconciled",
                ));
            }
            if let Some(backup) = &self.backup {
                state.input_backup = Some(self.maintain_input_copy(backup, &shard, true));
            }
            if let Some(committed) = result {
                for replica in &self.replicas {
                    let current = self.live_native_checkpoint(replica, &committed);
                    let outcome = if current.is_ok() {
                        MaintenanceStore::result(replica, current, "verified")
                    } else {
                        MaintenanceStore::result(
                            replica,
                            self.repair_native(partition, &replica.id).map(|_| ()),
                            "restored",
                        )
                    };
                    state.native.push(outcome);
                }
                #[cfg(feature = "providers")]
                if self
                    .store
                    .get::<serde_json::Value>(&self.partition_key(partition, "extracted"))?
                    .is_some()
                {
                    for replica in &self.replicas {
                        let outcome = self.repair_extraction(partition, &replica.id).map(|_| ());
                        state.extraction.push(MaintenanceStore::result(
                            replica,
                            outcome,
                            "verified_or_restored",
                        ));
                    }
                    if let Some(backup) = &self.backup {
                        state.extraction_backup = Some(MaintenanceStore::result(
                            backup,
                            self.backup_extraction_artifacts(partition),
                            "verified_or_copied",
                        ));
                    }
                }
                if let Some(backup) = &self.backup {
                    state.backup = Some(MaintenanceStore::result(
                        backup,
                        self.backup_native(partition).map(|_| ()),
                        "verified_or_copied",
                    ));
                    if self.config.reclaim_superseded {
                        state.legacy_backup = match self.reclaim_legacy_backup(backup, &committed) {
                            Ok(true) => Some(MaintenanceStore::result(backup, Ok(()), "removed")),
                            Ok(false) => None,
                            Err(error) => Some(MaintenanceStore::result(backup, Err(error), "removed")),
                        };
                    }
                }
            }
            partitions.push(state);
        }
        Ok(MaintenanceWindow {
            partitions,
            next_after: (last < seal.cutoff.partitions).then_some(last),
            scratch_attempts_removed: scratch.as_ref().copied().unwrap_or(0),
            scratch_cleanup_error: scratch.err().map(|error| error.to_string()),
        })
    }

    fn clean_scratch(&self) -> Result<usize> {
        let lane = self.open_compute_lock("doxray-compute.lock")?;
        match lane.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Ok(0),
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        let device = fs::metadata(&self.scratch)?.dev();
        let mut removed = 0;
        for entry in fs::read_dir(&self.scratch)?.take(128) {
            let entry = entry?;
            if [
                ".quorum-worker-",
                ".quorum-task-",
                ".quorum-extract-",
                ".quorum-input-repair-",
                ".backup-generation-",
                ".native-repair-",
            ]
            .iter()
            .any(|prefix| {
                entry.file_name().to_str().is_some_and(|name| {
                    name.strip_prefix(*prefix).is_some_and(|suffix| {
                        let replacement = matches!(
                            *prefix,
                            ".quorum-input-repair-" | ".backup-generation-" | ".native-repair-"
                        );
                        (suffix.len() == 6 || (replacement && suffix.len() == 32))
                            && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
                    })
                })
            }) && expired_attempt(&entry)?
            {
                purge(&entry.path(), device)?;
                removed += 1;
                if removed == 8 {
                    break;
                }
            }
        }
        if removed > 0 {
            sync_directory(&self.scratch)?;
        }
        Ok(removed)
    }

    fn clean_native_attempts(&self, replica: &Replica, partition: u64) -> Result<()> {
        let directory = match self.directory(replica, &format!("published/{partition:08}"), false) {
            Ok(path) => path,
            Err(RunError::Io(error)) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        let mut candidates = Vec::new();
        for entry in fs::read_dir(&directory)?.take(64) {
            let entry = entry?;
            let Some(attempt) = entry
                .file_name()
                .into_string()
                .ok()
                .filter(|name| hash(name))
            else {
                continue;
            };
            if expired_attempt(&entry)? {
                candidates.push(attempt);
            }
        }
        if candidates.is_empty() {
            return Ok(());
        }
        // Observe the owner before the publication. Once an attempt has
        // lost its owner it cannot become live again, and a commit that
        // previously removed its owner is visible to the subsequent read.
        let owner: Option<Owner> = self.store.get(&self.partition_key(partition, "owner"))?;
        let committed = self.committed(partition)?;
        for attempt in candidates
            .into_iter()
            .filter(|attempt| {
                owner.as_ref().is_none_or(|owner| owner.attempt != *attempt)
                    && committed
                        .as_ref()
                        .is_none_or(|result| result.attempt != *attempt)
            })
            .take(8)
        {
            replica.check()?;
            purge(&directory.join(attempt), replica.device)?;
        }
        sync_directory(&directory)?;
        Ok(())
    }

    fn maintain_input_copy(
        &self,
        replica: &Replica,
        shard: &Shard,
        backup: bool,
    ) -> MaintenanceStore {
        let result = self
            .input_locations(replica, shard, backup)
            .and_then(|locations| {
                if locations
                    .iter()
                    .any(|location| self.open_replica(replica, location, shard, None).is_ok())
                {
                    return Ok(());
                }
                self.repair_input_copy(replica, shard, backup)
            });
        MaintenanceStore::result(replica, result, "verified_or_restored")
    }

    fn repair_input_copy(&self, target: &Replica, shard: &Shard, backup: bool) -> Result<()> {
        let _lane = self.compute_lane()?;
        let _lock = if backup {
            Some(self.backup_lock(target)?)
        } else {
            None
        };
        if backup {
            self.backups_retained()?;
        }
        target.check()?;
        let key = self.input_copy_key(shard.partition, target);
        let prior: Option<String> = self.store.get(&key)?;
        if let Some(generation) = &prior
            && hash(generation)
            && self
                .open_replica(
                    target,
                    &input_copy_location(shard.partition, generation),
                    shard,
                    None,
                )
                .is_ok()
        {
            return Ok(());
        }
        let stage = tempfile::Builder::new()
            .prefix(".quorum-input-repair-")
            .rand_bytes(32)
            .tempdir_in(&self.scratch)?;
        let (_hydrated, workspace) = self.hydrate_input(stage.path(), shard)?;
        let generation = digest(stage.path().as_os_str().as_encoded_bytes());
        self.write_replacement(
            target,
            shard.partition,
            ReplacementKind::Input,
            &generation,
            |root| {
                Batch::copy_shard(&workspace, shard, root, 0)?;
                let mut compare = vec![
                    Store::equal(&self.partition_key(shard.partition, "input"), shard)?,
                    match &prior {
                        Some(prior) => Store::equal(&key, &prior)?,
                        None => Store::absent(&key),
                    },
                ];
                if backup {
                    compare.push(Store::absent(&self.key("backup-expiry")));
                }
                Ok(ReplacementCommit {
                    value: (),
                    compare,
                    writes: vec![Store::put(&key, &generation, None)?],
                    published: vec![Store::equal(&key, &generation)?],
                    prior_generation: prior,
                })
            },
        )
    }

    pub(super) fn input_candidates(&self, shard: &Shard) -> Vec<Workspace> {
        let mut output = Vec::new();
        for (replica, backup) in self
            .replicas
            .iter()
            .map(|replica| (replica, false))
            .chain(self.backup.iter().map(|replica| (replica, true)))
        {
            if let Ok(locations) = self.input_locations(replica, shard, backup) {
                for location in locations {
                    if let Ok(workspace) = self.replica_workspace(replica, &location, shard) {
                        output.push(workspace);
                    }
                }
            }
        }
        output
    }

    fn input_copy_key(&self, partition: u64, replica: &Replica) -> String {
        self.partition_key(partition, &format!("input-copy/{}", replica.id))
    }

    fn input_locations(
        &self,
        replica: &Replica,
        shard: &Shard,
        backup: bool,
    ) -> Result<Vec<String>> {
        if backup {
            self.backups_retained()?;
        }
        let mut locations = Vec::with_capacity(2);
        if let Some(generation) = self
            .store
            .get::<String>(&self.input_copy_key(shard.partition, replica))?
        {
            if !hash(&generation) {
                return Err(invalid("invalid input replica generation"));
            }
            locations.push(input_copy_location(shard.partition, &generation));
        }
        if !backup {
            locations.push("input".into());
        }
        Ok(locations)
    }

    fn live_native_checkpoint(&self, replica: &Replica, committed: &PublishedShard) -> Result<()> {
        let pointer = self
            .store
            .get::<NativeRepair>(&self.repair_key(committed.shard.partition, replica))?;
        if let Some(pointer) = &pointer
            && let Ok(workspace) = self.open_native_copy(replica, committed, Some(pointer))
            && workspace.verify_integrity().is_ok()
        {
            return Ok(());
        }
        self.open_native_copy(replica, committed, None)?
            .verify_integrity()?;
        Ok(())
    }

    pub fn change_hold(&self, hold: Hold) -> Result<Hold> {
        self.seal()?;
        if hold.reason.trim().is_empty()
            || hold.reason.len() > 1024
            || hold.reason.chars().any(char::is_control)
        {
            return Err(invalid("legal hold requires a bounded, nonempty reason"));
        }
        let key = self.key("legal-hold");
        let expiry = self.key("backup-expiry");
        let mut compare = vec![self.retained()?];
        if hold.active {
            match self.store.get::<BackupExpiry>(&expiry)? {
                Some(state) if !state.complete => {
                    return Err(conflict("backup expiry is in progress"));
                }
                Some(state) => compare.push(Store::equal(&expiry, &state)?),
                None => compare.push(Store::absent(&expiry)),
            }
        }
        if self
            .store
            .txn(&compare, &[Store::put(&key, &hold, None)?])?
            || self.store.get::<Hold>(&key)?.as_ref() == Some(&hold)
        {
            return Ok(hold);
        }
        Err(conflict("legal hold could not commit"))
    }

    pub fn erase(&self, request: &str) -> Result<Erasure> {
        crate::store::check_key(request)?;
        let key = self.erasure_key();
        let mut erasure = if let Some(erasure) = self.store.get::<Erasure>(&key)? {
            if erasure.request != request
                || erasure.stores != self.store_ids()
                || erasure.backup.as_deref() != self.backup.as_ref().map(|store| store.id.as_str())
            {
                return Err(conflict("erasure request or replica identities differ"));
            }
            erasure
        } else {
            self.seal()?;
            let hold_key = self.key("legal-hold");
            let hold = self.store.get::<Hold>(&hold_key)?;
            if hold.as_ref().is_some_and(|hold| hold.active) {
                return Err(conflict("an active legal hold prevents quorum erasure"));
            }
            let previous = match hold {
                Some(hold) => Store::equal(&hold_key, &hold)?,
                None => Store::absent(&hold_key),
            };
            let erasure = Erasure {
                request: request.into(),
                stores: self.store_ids(),
                backup: self.backup.as_ref().map(|store| store.id.clone()),
                complete: false,
            };
            let committed = self.store.txn(
                &[previous, Store::absent(&key)],
                &[Store::put(&key, &erasure, None)?],
            );
            if !matches!(committed, Ok(true))
                && self.store.get::<Erasure>(&key)?.as_ref() != Some(&erasure)
            {
                return Err(conflict(
                    "erasure could not commit against the current legal hold",
                ));
            }
            erasure
        };
        if erasure.complete {
            return Ok(erasure);
        }
        for replica in self.replicas.iter().chain(self.backup.as_ref()) {
            replica.check()?;
            let namespace = replica.root.join(&self.config.namespace);
            purge(&namespace, replica.device)?;
            sync_directory(&replica.root)?;
            replica.check()?;
        }
        let marker = Store::equal(&key, &erasure)?;
        erasure.complete = true;
        // On retry, either both operations were committed or both must be
        // retried. The safety tombstone never belongs to the deleted range.
        let committed = self.store.txn(
            &[marker],
            &[
                Store::delete_prefix(&self.key("")),
                Store::put(&key, &erasure, None)?,
            ],
        );
        if !matches!(committed, Ok(true))
            && self.store.get::<Erasure>(&key)?.as_ref() != Some(&erasure)
        {
            return Err(conflict("quorum erasure is pending metadata completion"));
        }
        Ok(erasure)
    }

    pub fn backup_native(&self, partition: u64) -> Result<crate::contracts::Snapshot> {
        let seal = self.seal()?;
        self.check_partition(&seal, partition)?;
        let _lane = self.compute_lane()?;
        let backup = self
            .backup
            .as_ref()
            .ok_or_else(|| invalid("no managed backup store is configured"))?;
        let _backup_lock = self.backup_lock(backup)?;
        self.backups_retained()?;
        let committed = self
            .committed(partition)?
            .ok_or_else(|| conflict("native partition has not committed"))?;
        let key = self.partition_key(partition, "backup");
        let registered: Option<crate::contracts::Snapshot> = self.store.get(&key)?;
        if registered.is_some()
            && let Ok((_, snapshot)) = self.open_backup(&committed)
        {
            return Ok(snapshot);
        }
        let workspace = self.native_workspace(&committed, true)?;
        let stage = tempfile::Builder::new()
            .prefix(".backup-generation-")
            .rand_bytes(32)
            .tempdir_in(&self.scratch)?;
        let generation = digest(stage.path().as_os_str().as_encoded_bytes());
        let pointer = self.partition_key(partition, "backup-generation");
        let prior_generation = self.store.get::<String>(&pointer)?;
        self.write_replacement(
            backup,
            partition,
            ReplacementKind::Backup,
            &generation,
            |directory| {
                let snapshot = Batch::copy_shard(&workspace, &committed.shard, directory, 1)?;
                let previous = match &registered {
                    Some(expected) if expected == &snapshot => Store::equal(&key, expected)?,
                    Some(_) => {
                        return Err(invalid(
                            "replacement backup differs from the original snapshot",
                        ));
                    }
                    None => Store::absent(&key),
                };
                Ok(ReplacementCommit {
                    compare: vec![
                        previous,
                        match &prior_generation {
                            Some(prior) => Store::equal(&pointer, &prior)?,
                            None => Store::absent(&pointer),
                        },
                        Store::equal(&self.partition_key(partition, "published"), &committed)?,
                        Store::absent(&self.key("backup-expiry")),
                    ],
                    writes: vec![
                        Store::put(&key, &snapshot, None)?,
                        Store::put(&pointer, &generation, None)?,
                    ],
                    published: vec![
                        Store::equal(&key, &snapshot)?,
                        Store::equal(&pointer, &generation)?,
                    ],
                    value: snapshot,
                    prior_generation,
                })
            },
        )
    }

    pub fn verify_backup(&self, partition: u64) -> Result<crate::contracts::Snapshot> {
        let seal = self.seal()?;
        self.check_partition(&seal, partition)?;
        let committed = self
            .committed(partition)?
            .ok_or_else(|| conflict("native partition has not committed"))?;
        let (_, snapshot) = self.open_backup(&committed)?;
        Ok(snapshot)
    }

    fn reclaim_legacy_backup(&self, backup: &Replica, committed: &PublishedShard) -> Result<bool> {
        let partition = committed.shard.partition;
        let parent = match self.directory(backup, "backups", false) {
            Ok(parent) => parent,
            Err(RunError::Io(error)) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        let location = format!("backups/partition-{partition:08}");
        let path = parent.join(format!("partition-{partition:08}"));
        let retired = parent.join(format!(".retired-partition-{partition:08}"));
        let key = self.partition_key(partition, "retired-legacy-backup");
        let _control = self.backup_lock(backup)?;
        self.backups_retained()?;
        let pointer = self.partition_key(partition, "backup-generation");
        let Some(generation) = self.store.get::<String>(&pointer)? else {
            return Ok(false);
        };
        if !hash(&generation) {
            return Err(invalid("invalid backup generation identity"));
        }
        let readers = self.legacy_backup_reader_lock(backup, partition)?;
        match readers.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => return Ok(false),
            Err(fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        let registered: Option<u64> = self.store.get(&key)?;
        let staged = match fs::symlink_metadata(&retired) {
            Ok(metadata) if metadata.is_dir() && metadata.dev() == backup.device
                && Some(metadata.ino()) == registered => true,
            Ok(_) => return Err(invalid("retired legacy backup lacks a matching ownership record")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        };
        if !staged && !path.try_exists()? {
            if let Some(inode) = registered {
                sync_directory(&parent)?;
                self.store.txn(&[Store::equal(&key, &inode)?], &[Store::delete(&key)])?;
            }
            return Ok(false);
        }
        let expected: crate::contracts::Snapshot = self.store
            .get(&self.partition_key(partition, "backup"))?
            .ok_or_else(|| conflict("partition has no registered backup"))?;
        let inode = if staged {
            registered.expect("validated staged backup")
        } else {
            let inode = self.owned_legacy_backup(backup, &location, committed, &expected)?;
            if registered.is_some_and(|record| record != inode) {
                return Err(invalid("legacy backup identity changed during retirement"));
            }
            inode
        };
        self.check_backup_copy(backup, committed, &expected, &backup_generation(partition, &generation))?;
        let ownership = match registered {
            Some(inode) => Store::equal(&key, &inode)?,
            None => Store::absent(&key),
        };
        if !self.store.txn(
            &[
                self.retained()?,
                Store::absent(&self.key("backup-expiry")),
                Store::equal(&pointer, &generation)?,
                Store::equal(&self.partition_key(partition, "backup"), &expected)?,
                ownership,
            ],
            &[Store::put(&key, &inode, None)?],
        )? {
            return Ok(false);
        }
        // Reclamation can resume after a partial unlink, even if the legacy
        // snapshot's manifests were already removed in the previous attempt.
        if !staged {
            fs::rename(&path, &retired)?;
            sync_directory(&parent)?;
        }
        purge(&retired, backup.device)?;
        sync_directory(&parent)?;
        self.store.txn(&[Store::equal(&key, &inode)?], &[Store::delete(&key)])?;
        Ok(true)
    }

    fn owned_legacy_backup(
        &self,
        backup: &Replica,
        location: &str,
        committed: &PublishedShard,
        expected: &crate::contracts::Snapshot,
    ) -> Result<u64> {
        let path = self.directory(backup, location, false)?;
        let workspace = self.directory(backup, &format!("{location}/snapshot/workspace"), false)?;
        let shard_file = path.join("shard.json");
        let snapshot_file = workspace.join("snapshot.json");
        for file in [&shard_file, &snapshot_file] {
            let metadata = fs::symlink_metadata(file)?;
            if !metadata.is_file() || metadata.dev() != backup.device || metadata.len() > 64 << 10 {
                return Err(invalid("legacy backup ownership metadata is unavailable"));
            }
        }
        if read_json::<Shard>(&shard_file)? != committed.shard
            || &read_json::<crate::contracts::Snapshot>(&snapshot_file)? != expected
        {
            return Err(invalid("legacy backup ownership does not match the registered partition"));
        }
        Ok(fs::symlink_metadata(&path)?.ino())
    }

    pub fn repair_native(&self, partition: u64, replica_id: &str) -> Result<NativeRepair> {
        let seal = self.seal()?;
        self.check_partition(&seal, partition)?;
        let _lane = self.compute_lane()?;
        let target = self
            .replicas
            .iter()
            .find(|replica| replica.id == replica_id)
            .ok_or_else(|| invalid("repair destination must be a configured live replica"))?;
        target.check()?;
        let committed = self
            .committed(partition)?
            .ok_or_else(|| conflict("native partition has not committed"))?;
        let key = self.repair_key(partition, target);
        let prior: Option<NativeRepair> = self.store.get(&key)?;
        if let Some(repair) = &prior
            && let Ok(workspace) = self.open_native_copy(target, &committed, Some(repair))
            && workspace.verify_integrity().is_ok()
        {
            return Ok(NativeRepair {
                partition,
                store: target.id.clone(),
                native_attempt: committed.attempt,
                copy: repair.copy.clone(),
                snapshot: repair.snapshot.clone(),
            });
        }

        let source = self.native_workspace(&committed, true)?;
        let attempt = tempfile::Builder::new()
            .prefix(".native-repair-")
            .rand_bytes(32)
            .tempdir_in(&self.scratch)?;
        let copy = digest(attempt.path().as_os_str().as_encoded_bytes());
        self.write_replacement(
            target,
            partition,
            ReplacementKind::Native,
            &copy,
            |directory| {
                let snapshot = Batch::copy_shard(&source, &committed.shard, directory, 1)?;
                let repair = NativeRepair {
                    partition,
                    store: target.id.clone(),
                    native_attempt: committed.attempt.clone(),
                    copy: copy.clone(),
                    snapshot,
                };
                self.open_native_copy(target, &committed, Some(&repair))?
                    .verify_integrity()?;
                let previous = match &prior {
                    Some(prior) => Store::equal(&key, &prior)?,
                    None => Store::absent(&key),
                };
                Ok(ReplacementCommit {
                    compare: vec![
                        previous,
                        Store::equal(&self.partition_key(partition, "published"), &committed)?,
                    ],
                    writes: vec![Store::put(&key, &repair, None)?],
                    published: vec![Store::equal(&key, &repair)?],
                    value: repair,
                    prior_generation: prior.map(|repair| repair.copy),
                })
            },
        )
    }

    pub(super) fn native_workspace(
        &self,
        committed: &PublishedShard,
        verify_sources: bool,
    ) -> Result<Workspace> {
        for replica in &self.replicas {
            let pointer: Option<NativeRepair> = self
                .store
                .get(&self.repair_key(committed.shard.partition, replica))?;
            for candidate in pointer
                .as_ref()
                .into_iter()
                .map(Some)
                .chain(std::iter::once(None))
            {
                if let Ok(workspace) = self.open_native_copy(replica, committed, candidate)
                    && (!verify_sources || workspace.verify_integrity().is_ok())
                {
                    return Ok(workspace);
                }
            }
        }
        self.open_backup(committed)
            .map(|(workspace, _)| workspace)
            .map_err(|_| conflict("no verified native replica or registered backup is available"))
    }

    fn repair_key(&self, partition: u64, replica: &Replica) -> String {
        self.partition_key(partition, &format!("native-repair/{}", replica.id))
    }

    fn open_native_copy(
        &self,
        replica: &Replica,
        committed: &PublishedShard,
        repair: Option<&NativeRepair>,
    ) -> Result<Workspace> {
        let partition = committed.shard.partition;
        let location = if let Some(repair) = repair {
            if repair.partition != partition
                || repair.store != replica.id
                || repair.native_attempt != committed.attempt
                || !hash(&repair.copy)
            {
                return Err(invalid(
                    "native repair pointer does not match its committed partition",
                ));
            }
            repair_location(partition, &repair.copy)
        } else {
            format!("published/{partition:08}/{}", committed.attempt)
        };
        let workspace = self.open_replica(
            replica,
            &location,
            &committed.shard,
            Some(&committed.publication),
        )?;
        if let Some(repair) = repair
            && read_json::<crate::contracts::Snapshot>(&workspace.root().join("snapshot.json"))?
                != repair.snapshot
        {
            return Err(invalid(
                "native repair snapshot does not match its registered pointer",
            ));
        }
        Ok(workspace)
    }

    fn open_backup(
        &self,
        committed: &PublishedShard,
    ) -> Result<(Workspace, crate::contracts::Snapshot)> {
        self.backups_retained()?;
        let backup = self
            .backup
            .as_ref()
            .ok_or_else(|| invalid("no managed backup store is configured"))?;
        let partition = committed.shard.partition;
        let expected: crate::contracts::Snapshot = self
            .store
            .get(&self.partition_key(partition, "backup"))?
            .ok_or_else(|| conflict("partition has no registered backup"))?;
        let generation = self
            .store
            .get::<String>(&self.partition_key(partition, "backup-generation"))?;
        let open = |location: &str| self.check_backup_copy(backup, committed, &expected, location);
        if let Some(generation) = generation {
            if !hash(&generation) {
                return Err(invalid("invalid backup generation identity"));
            }
            return open(&backup_generation(partition, &generation));
        }
        open("backups")
    }

    fn check_backup_copy(
        &self,
        backup: &Replica,
        committed: &PublishedShard,
        expected: &crate::contracts::Snapshot,
        location: &str,
    ) -> Result<(Workspace, crate::contracts::Snapshot)> {
        let workspace = self.open_replica(
            backup,
            location,
            &committed.shard,
            Some(&committed.publication),
        )?;
        let (receipts, revisions) = workspace.verify_integrity()?;
        let stored: crate::contracts::Snapshot =
            read_json(&workspace.root().join("snapshot.json"))?;
        if receipts != expected.receipt_count
            || revisions != expected.revision_count
            || &stored != expected
        {
            return Err(invalid(
                "managed backup does not match the registered shard publication",
            ));
        }
        Ok((workspace, stored))
    }

    pub(super) fn erasure_key(&self) -> String {
        format!("/doxray/retired-v1/{}", self.config.namespace)
    }

    pub(super) fn retained(&self) -> Result<Value> {
        Ok(Store::absent(&self.erasure_key()))
    }

    pub(super) fn check_retained(&self) -> Result<()> {
        if self.store.get::<Erasure>(&self.erasure_key())?.is_some() {
            return Err(conflict("batch is retired or its erasure is in progress"));
        }
        Ok(())
    }
}

fn backup_generation(partition: u64, generation: &str) -> String {
    format!("backup-generations/{partition:08}/{generation}")
}

fn input_copy_location(partition: u64, generation: &str) -> String {
    format!("input-copies/{partition:08}/{generation}")
}

fn repair_location(partition: u64, copy: &str) -> String {
    format!("native-repairs/{partition:08}/{copy}")
}

fn expired_attempt(entry: &fs::DirEntry) -> Result<bool> {
    let metadata = entry.metadata()?;
    Ok(metadata.is_dir()
        && metadata
            .modified()?
            .elapsed()
            .is_ok_and(|age| age >= Duration::from_secs(3600)))
}

pub(super) fn purge(path: &Path, device: u64) -> Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    if metadata.dev() != device || !metadata.is_dir() {
        return Err(invalid(
            "replica namespace does not belong to its pinned volume",
        ));
    }
    // Do not traverse links or nested mounts, including during resumed erasure.
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            purge(&entry.path(), device)?;
        } else {
            fs::remove_file(entry.path())?;
        }
    }
    sync_directory(path)?;
    fs::remove_dir(path)?;
    Ok(())
}
