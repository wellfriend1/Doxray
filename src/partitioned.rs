//! One native run assembled from independently published, bounded shards.

use crate::contracts::{
    Artifact, Census, Receipt, ReportRecord, RunManifest, SourceFormat, SourceRole, Workflow,
    digest,
};
use crate::runtime::{Phase, Runtime, format_cursor, parse_cursor};
use crate::store::{
    BatchMembers, Result, hash_stream, read_json, read_optional_json, rename_bundle,
    sync_directory, write_json_new,
};
use crate::{RunError, Workspace};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

#[cfg(all(unix, feature = "quorum"))]
mod pack;
#[cfg(all(unix, feature = "quorum"))]
pub mod quorum;
#[cfg(feature = "spill")]
pub use crate::business_workflow::spill::Publication as WorkflowPublication;
#[cfg(all(unix, feature = "quorum", feature = "http"))]
pub use quorum::transport::serve as serve_quorum;

const MAX_SHARDS: u64 = 131_072;
const NESTED_DEPTH: u8 = 4;
const NESTED_ENTRIES: u64 = 100_000;

pub struct Batch {
    root: PathBuf,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct Shard {
    pub partition: u64,
    pub first_occurrence: u64,
    pub manifest: RunManifest,
    pub admissions_sha256: String,
}

#[derive(Serialize)]
pub struct Admission {
    pub partition: u64,
    pub global_occurrence: u64,
    pub receipt: Receipt,
}

#[derive(Deserialize, Serialize)]
struct Placement {
    partition: u64,
    first_occurrence: u64,
}

/// The batch lock pins placement; the current workspace lock keeps its
/// bounded, validated journal view coherent across consecutive archive members.
struct ArchiveWriter<'a> {
    batch: &'a Batch,
    head: Cutoff,
    limits: PartitionLimits,
    marked_draft: Option<u64>,
    active: Option<(u64, BatchMembers)>,
    mixed_containers: bool,
}

impl<'a> ArchiveWriter<'a> {
    fn new(batch: &'a Batch, mixed_containers: bool) -> Result<Self> {
        Ok(Self {
            batch,
            head: batch.head()?,
            limits: batch.partition_limits()?,
            marked_draft: read_optional_json(&batch.root.join("automatic-draft.json"))?,
            active: None,
            mixed_containers,
        })
    }

    fn members(&mut self, partition: u64) -> Result<&mut BatchMembers> {
        if self
            .active
            .as_ref()
            .is_none_or(|(active, _)| *active != partition)
        {
            self.active = None;
            self.active = Some((partition, self.batch.workspace(partition)?.batch_members()?));
        }
        Ok(&mut self.active.as_mut().expect("active member writer").1)
    }

    fn admit(
        &mut self,
        delivery: &str,
        parent: u64,
        parent_sha256: &str,
        child: crate::containers::Child,
    ) -> Result<Admission> {
        let slot = self.batch.placement_path(delivery);
        let prior = read_optional_json::<Placement>(&slot)?;
        let placement = match prior {
            Some(prior)
                if prior.partition > self.head.partitions
                    || self
                        .members(prior.partition)?
                        .receipts
                        .iter()
                        .any(|receipt| {
                            receipt.parent.is_none() && receipt.delivery_key == delivery
                        }) =>
            {
                prior
            }
            _ => {
                let draft = self.head.partitions + 1;
                let limits = self.limits;
                let receipts = &self.members(draft)?.receipts;
                let requested = child.payload.as_ref().map_or(0, crate::containers::Payload::len);
                if needs_partition(receipts, limits, 1, requested) {
                    self.active = None;
                    self.batch.register(draft, &self.head)?;
                    self.head = self.batch.head()?;
                }
                let placement = Placement {
                    partition: self.head.partitions + 1,
                    first_occurrence: self.head.occurrences + 1,
                };
                self.members(placement.partition)?;
                if self.marked_draft != Some(placement.partition) {
                    self.batch.mark_draft(placement.partition)?;
                    self.marked_draft = Some(placement.partition);
                }
                crate::store::replace_json(&slot, &placement)?;
                placement
            }
        };
        let mixed_containers = self.mixed_containers;
        let receipt = self.members(placement.partition)?.admit(
            delivery,
            parent,
            parent_sha256,
            child,
            mixed_containers,
        )?;
        Ok(Admission {
            partition: placement.partition,
            global_occurrence: placement.first_occurrence + receipt.occurrence - 1,
            receipt,
        })
    }
}

#[derive(Deserialize, Serialize)]
pub struct ArchiveIntake {
    parent: u64,
    archive_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wire_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verified_declared_entries: Option<u64>,
    census: crate::zipmeta::AuditCensus,
    discovery_complete: bool,
    failure: Option<String>,
    /// Peak bytes staged in the bounded archive spool for this input.
    #[serde(default)]
    spool_high_water_bytes: u64,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PartitionLimits {
    occurrences: usize,
    source_bytes: u64,
}

fn zero(value: &u64) -> bool {
    *value == 0
}

#[derive(Deserialize, Serialize)]
struct ArchiveProgress {
    #[serde(default)]
    parent: u64,
    #[serde(default)]
    archive_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wire_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verified_declared_entries: Option<u64>,
    budget: u64,
    after: u64,
    #[serde(default)]
    checked_structure: bool,
    #[serde(default)]
    visited: crate::zipmeta::AuditCensus,
    #[serde(default)]
    password_lane: Option<bool>,
    #[serde(default)]
    recursive: bool,
    #[serde(default)]
    mixed_containers: bool,
    #[serde(default)]
    wide_container_inventory: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    spooled_root: bool,
    #[serde(default, skip_serializing_if = "zero")]
    spool_high_water_bytes: u64,
    census: Option<crate::zipmeta::AuditCensus>,
    #[serde(default)]
    failure: Option<String>,
}

#[derive(Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Cutoff {
    pub partitions: u64,
    pub occurrences: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_inventory: Option<Artifact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_coverage: Option<ArchiveCoverage>,
}

#[derive(Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ArchiveCoverage {
    pub archives: u64,
    pub incomplete_archives: u64,
    pub incomplete_nested_archives: u64,
    pub observed_entries: u64,
    pub verified_payloads: u64,
    pub directories: u64,
    pub rejected_entries: u64,
    pub charged_expanded_bytes: u64,
    pub max_spool_high_water_bytes: u64,
    #[serde(default)]
    pub reported_wire_bytes: u64,
    #[serde(default)]
    pub archives_without_wire_count: u64,
    #[serde(default)]
    pub verified_declared_entries: u64,
    #[serde(default)]
    pub archives_without_verified_declaration: u64,
}

impl ArchiveCoverage {
    fn record(&mut self, archive: &ArchiveIntake) {
        let census = &archive.census;
        self.archives += 1;
        self.incomplete_archives += u64::from(!archive.discovery_complete);
        self.incomplete_nested_archives += census.incomplete_nested_archives;
        self.observed_entries += census.entries + census.nested_entries;
        self.verified_payloads += census.verified_payloads + census.nested_verified_payloads;
        self.directories += census.directories + census.nested_directories;
        self.rejected_entries += census.rejected + census.nested_rejected_entries;
        self.charged_expanded_bytes += census.total_charge();
        self.max_spool_high_water_bytes =
            self.max_spool_high_water_bytes.max(archive.spool_high_water_bytes);
        match archive.wire_bytes {
            Some(bytes) => self.reported_wire_bytes += bytes,
            None => self.archives_without_wire_count += 1,
        }
        match archive.verified_declared_entries {
            Some(entries) => self.verified_declared_entries += entries,
            None => self.archives_without_verified_declaration += 1,
        }
    }
}

#[derive(Serialize)]
pub struct PartitionState {
    pub shard: Shard,
    pub status: Phase,
    pub failure: Option<String>,
}

#[derive(Serialize)]
pub struct Window {
    pub partitions: Vec<PartitionState>,
    pub next: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub struct Publication {
    pub schema_version: u32,
    pub cutoff: Cutoff,
    pub index: Artifact,
    pub metrics: BatchMetrics,
}

#[derive(Clone, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct BatchMetrics {
    pub census: Census,
    pub occurrences: u64,
    /// Includes resend and expanded-child bytes; this is not physical disk usage.
    pub occurrence_bytes: u64,
    pub reported_physical_units: u64,
    pub occurrences_without_unit_count: u64,
}

impl BatchMetrics {
    fn record(&mut self, record: &ReportRecord) {
        self.census.record(record.disposition);
        self.occurrences += 1;
        self.occurrence_bytes += record.source.as_ref().map_or(0, |source| source.bytes);
        match record
            .analysis
            .as_ref()
            .and_then(|summary| summary.physical_units)
        {
            Some(units) => self.reported_physical_units += u64::from(units),
            None => self.occurrences_without_unit_count += 1,
        }
    }

    fn merge(&mut self, shard: &Self) {
        self.occurrences += shard.occurrences;
        self.occurrence_bytes += shard.occurrence_bytes;
        self.reported_physical_units += shard.reported_physical_units;
        self.occurrences_without_unit_count += shard.occurrences_without_unit_count;
        self.census.observed += shard.census.observed;
        self.census.accepted += shard.census.accepted;
        self.census.excluded += shard.census.excluded;
        self.census.pending += shard.census.pending;
        self.census.authority += shard.census.authority;
        self.census.containers += shard.census.containers;
        self.census.superseded += shard.census.superseded;
    }
}

impl Batch {
    pub fn configure_partitions(&self, limits: PartitionLimits) -> Result<PartitionLimits> {
        let _lock = self.lock()?;
        if !(64..=crate::store::MAX_RECEIPTS).contains(&limits.occurrences)
            || !(1_000_000_000..=crate::store::MAX_WORKSPACE_BYTES).contains(&limits.source_bytes)
        {
            return Err(invalid(
                "partition work limits are outside the supported envelope",
            ));
        }
        if self.root.join("cutoff.json").try_exists()? {
            return Err(RunError::Conflict(
                "partition limits may only change before the cutoff".into(),
            ));
        }
        crate::store::replace_json(&self.root.join("partition-limits.json"), &limits)?;
        Ok(limits)
    }

    #[cfg(feature = "spill")]
    pub(crate) fn root_path(&self) -> &Path {
        &self.root
    }
    pub fn open(root: &Path) -> Result<Self> {
        fs::create_dir_all(root)?;
        let root = root.canonicalize()?;
        for name in ["shards", "manifest", "deliveries", "archives"] {
            fs::create_dir_all(root.join(name))?;
        }
        sync_directory(&root)?;
        Ok(Self { root })
    }

    pub fn workspace(&self, partition: u64) -> Result<Workspace> {
        if !(1..=MAX_SHARDS).contains(&partition) {
            return Err(invalid("partition is outside the manifest profile"));
        }
        Workspace::open(self.root.join("shards").join(format!("{partition:08}")))
    }

    /// Admit a top-level delivery to the current draft partition, rolling to
    /// the next when its native intake envelope is near capacity.
    pub fn admit(&self, key: &str, path: &Path) -> Result<Admission> {
        crate::store::check_key(key)?;
        if key.starts_with("doxray:archive:") {
            return Err(invalid("delivery key uses a reserved archive prefix"));
        }
        let _lock = self.lock()?;
        let bytes = fs::metadata(path)
            .map(|metadata| metadata.len())
            .unwrap_or(0);
        self.admit_to(key, bytes, |workspace| {
            workspace.admit(key, SourceRole::Document, path)
        })
    }

    fn admit_to(
        &self,
        key: &str,
        requested: u64,
        admit: impl FnOnce(&Workspace) -> Result<Receipt>,
    ) -> Result<Admission> {
        let slot = self.placement_path(key);
        let mut head = self.head()?;
        let previous = match read_optional_json::<Placement>(&slot)? {
            Some(placement) if placement.partition <= head.partitions => {
                // A crash can leave a placement but no receipt. If another
                // caller sealed that shard, an unadmitted key can move.
                let workspace = self.workspace(placement.partition)?;
                workspace
                    .receipts()?
                    .iter()
                    .any(|receipt| receipt.parent.is_none() && receipt.delivery_key == key)
                    .then_some(placement)
            }
            placement => placement,
        };
        let placement = match previous {
            Some(placement) => placement,
            None => {
                if self.root.join("cutoff.json").try_exists()? {
                    return Err(RunError::Conflict("batch is already sealed".into()));
                }
                let draft = self.workspace(head.partitions + 1)?;
                let receipts = draft.receipts()?;
                if needs_partition(&receipts, self.partition_limits()?, 64, requested) {
                    self.register(head.partitions + 1, &head)?;
                    head = self.head()?;
                }
                let placement = Placement {
                    partition: head.partitions + 1,
                    first_occurrence: head.occurrences + 1,
                };
                // Validate the destination before creating the idempotency
                // record. A crash after this write replays the same shard.
                self.workspace(placement.partition)?;
                self.mark_draft(placement.partition)?;
                crate::store::replace_json(&slot, &placement)?;
                placement
            }
        };
        let workspace = self.workspace(placement.partition)?;
        let receipt = admit(&workspace)?;
        Ok(Admission {
            partition: placement.partition,
            global_occurrence: placement.first_occurrence + receipt.occurrence - 1,
            receipt,
        })
    }

    fn placement_path(&self, key: &str) -> PathBuf {
        self.root
            .join("deliveries")
            .join(format!("{}.json", digest(key)))
    }

    fn mark_draft(&self, partition: u64) -> Result<()> {
        crate::store::replace_json(&self.root.join("automatic-draft.json"), &partition)
    }

    fn partition_limits(&self) -> Result<PartitionLimits> {
        Ok(
            read_optional_json(&self.root.join("partition-limits.json"))?.unwrap_or(
                PartitionLimits {
                    occurrences: crate::store::MAX_RECEIPTS,
                    source_bytes: crate::store::MAX_WORKSPACE_BYTES,
                },
            ),
        )
    }

    pub fn admit_archive(&self, key: &str, path: &Path, budget: u64) -> Result<ArchiveIntake> {
        self.admit_archive_with_profile(key, path, budget, true)
    }

    pub fn admit_container(&self, key: &str, path: &Path, budget: u64) -> Result<ArchiveIntake> {
        self.admit_archive_with_profile(key, path, budget, false)
    }

    fn admit_archive_with_profile(
        &self,
        key: &str,
        path: &Path,
        budget: u64,
        zip_only: bool,
    ) -> Result<ArchiveIntake> {
        crate::store::check_key(key)?;
        if key.starts_with("doxray:archive:") || !(1..=(2_u64 << 40)).contains(&budget) {
            return Err(invalid(
                "invalid archive intake key or expanded-byte allowance",
            ));
        }
        let _lock = self.lock()?;
        let job = digest(key);
        let checkpoint = self.root.join("archives").join(format!("{job}.json"));
        let mut state =
            read_optional_json::<ArchiveProgress>(&checkpoint)?.unwrap_or(ArchiveProgress {
                parent: 0,
                archive_sha256: String::new(),
                wire_bytes: None,
                verified_declared_entries: None,
                budget,
                after: 0,
                checked_structure: false,
                visited: crate::zipmeta::AuditCensus::default(),
                password_lane: None,
                recursive: true,
                mixed_containers: true,
                wide_container_inventory: !zip_only,
                spooled_root: !zip_only && budget > 32 << 20,
                spool_high_water_bytes: 0,
                census: None,
                failure: None,
            });
        if state.budget != budget {
            return Err(RunError::Conflict(
                "archive replay differs from its pinned expansion budget".into(),
            ));
        }
        let requested = fs::metadata(path)?.len();
        if state.parent == 0 {
            if self.root.join("cutoff.json").try_exists()? {
                return Err(RunError::Conflict("batch is already sealed".into()));
            }
            // Pin intent before admitting the parent. After a crash, seal
            // still sees incomplete traversal even if receipt commit won.
            crate::store::replace_json(&checkpoint, &state)?;
        }
        let intake = self.admit_to(key, requested, |workspace| {
            workspace.admit_batch_archive(key, path, zip_only)
        })?;
        let source = intake
            .receipt
            .source
            .as_ref()
            .ok_or_else(|| invalid("archive source was not durably admitted"))?;
        if state.parent == 0 {
            state.parent = intake.global_occurrence;
            state.archive_sha256 = source.sha256.clone();
        }
        if state.parent != intake.global_occurrence
            || state.archive_sha256 != source.sha256
            || state.wire_bytes.is_some_and(|bytes| bytes != source.bytes)
            || state.budget != budget
        {
            return Err(RunError::Conflict(
                "archive replay differs from its pinned source or expansion budget".into(),
            ));
        }
        state.wire_bytes = Some(source.bytes);
        if let Some(census) = state.census.take() {
            let discovery_complete =
                state.failure.is_none() && census.incomplete_nested_archives == 0;
            return Ok(ArchiveIntake {
                parent: state.parent,
                archive_sha256: state.archive_sha256,
                wire_bytes: state.wire_bytes,
                verified_declared_entries: state.verified_declared_entries,
                census,
                discovery_complete,
                failure: state.failure,
                spool_high_water_bytes: state.spool_high_water_bytes,
            });
        }
        if self.root.join("cutoff.json").try_exists()? {
            return Err(RunError::Conflict(
                "the archive cannot add children after the batch cutoff".into(),
            ));
        }
        crate::store::replace_json(&checkpoint, &state)?;
        let parent = self.workspace(intake.partition)?;
        let (receipt, object) = parent.open_source(intake.receipt.occurrence)?;
        if receipt.source.as_ref() != Some(source) {
            return Err(invalid("archive object no longer matches its admission"));
        }
        if source.format != SourceFormat::Zip {
            let mut writer = ArchiveWriter::new(self, state.mixed_containers)?;
            let scan = if state.wide_container_inventory {
                crate::containers::discover_batch_root(
                    source.format,
                    &object,
                    budget,
                    NESTED_ENTRIES,
                    state.spooled_root.then_some(self.root.as_path()),
                )?
            } else {
                crate::containers::discover_nested(source.format, &object, budget, NESTED_ENTRIES)?
            };
            state.spool_high_water_bytes = state.spool_high_water_bytes.max(scan.spool_high_water);
            let (census, finding) = self.admit_bounded_members(
                &mut writer,
                &job,
                &intake,
                scan,
                budget,
                NESTED_ENTRIES,
                0,
            )?;
            state.failure = finding.map(|finding| format!("{}: {}", finding.code, finding.detail));
            state.census = Some(census);
            crate::store::replace_json(&checkpoint, &state)?;
            return self.archive_status(key);
        }

        let password =
            crate::source_password::read("DOXRAY_ZIP_PASSWORD_DIR", parent.root(), &source.sha256)?;
        let password_enabled = password.is_some();
        if state
            .password_lane
            .is_some_and(|enabled| enabled != password_enabled)
        {
            return Err(RunError::Conflict(
                "archive replay differs from its pinned password mode".into(),
            ));
        }
        if state.password_lane.is_none() {
            if password_enabled && state.after != 0 {
                return Err(RunError::Conflict(
                    "previously admitted archive members did not pin a password mode".into(),
                ));
            }
            state.password_lane = Some(password_enabled);
            crate::store::replace_json(&checkpoint, &state)?;
        }
        if !state.checked_structure {
            match crate::zipmeta::validate_structure(File::open(&object)?) {
                Ok(entries) => {
                    state.checked_structure = true;
                    state.verified_declared_entries = Some(entries);
                }
                Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                    state.failure = Some(error.to_string());
                    state.census = Some(state.visited.clone());
                    crate::store::replace_json(&checkpoint, &state)?;
                    return self.archive_status(key);
                }
                Err(error) => return Err(error.into()),
            }
            crate::store::replace_json(&checkpoint, &state)?;
        }
        // Older progress files recorded positions without a prefix census.
        // Stable delivery keys make a one-time replay of those entries safe.
        let after = if state.after == state.visited.entries {
            state.after
        } else {
            0
        };
        let mut admission_error = None;
        let mut visited = state.visited.clone();
        let mut writer = ArchiveWriter::new(self, state.mixed_containers)?;
        let scan = crate::zipmeta::admit_all(
            File::open(&object)?,
            budget,
            100_000,
            after,
            &mut visited,
            password.as_deref(),
            |ordinal, progress, child| {
                let result = (|| -> Result<()> {
                    let delivery = format!("doxray:archive:{job}:{ordinal}");
                    let member =
                        writer.admit(&delivery, state.parent, &state.archive_sha256, child)?;
                    if state.recursive {
                        let remaining_bytes = budget - progress.total_charge();
                        let remaining_entries =
                            NESTED_ENTRIES.saturating_sub(progress.nested_entries);
                        progress.include_nested(self.expand_nested(
                            &mut writer,
                            &job,
                            member,
                            remaining_bytes,
                            remaining_entries,
                            1,
                        )?);
                    }
                    if ordinal.saturating_sub(state.after) >= 32 {
                        state.after = ordinal;
                        state.visited = progress.clone();
                        crate::store::replace_json(&checkpoint, &state)?;
                    }
                    Ok(())
                })();
                if let Err(error) = result {
                    admission_error = Some(error);
                    return Err(io::Error::other("archive member admission failed"));
                }
                Ok(())
            },
        );
        if let Some(error) = admission_error {
            return Err(error);
        }
        // An invalid central directory has no certified complete census. Keep
        // the admitted outcomes and publish a separate incomplete finding.
        match scan {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                state.failure.get_or_insert_with(|| format!("zip_structure_incomplete: {error}"));
                state.verified_declared_entries = None;
            }
            Err(error) => return Err(error.into()),
        }
        let discovery_complete = state.failure.is_none() && visited.incomplete_nested_archives == 0;
        state.census = Some(visited);
        crate::store::replace_json(&checkpoint, &state)?;
        Ok(ArchiveIntake {
            parent: state.parent,
            archive_sha256: state.archive_sha256,
            wire_bytes: state.wire_bytes,
            verified_declared_entries: state.verified_declared_entries,
            census: state.census.expect("a complete traversal has a census"),
            discovery_complete,
            failure: state.failure,
            spool_high_water_bytes: state.spool_high_water_bytes,
        })
    }

    fn admit_bounded_members(
        &self,
        writer: &mut ArchiveWriter<'_>,
        job: &str,
        parent: &Admission,
        scan: crate::containers::NestedScan,
        budget: u64,
        entry_limit: u64,
        depth: u8,
    ) -> Result<(
        crate::zipmeta::AuditCensus,
        Option<crate::contracts::Finding>,
    )> {
        let mut census = crate::zipmeta::AuditCensus {
            charged_expanded_bytes: scan.charged_bytes,
            entries: scan.entries,
            directories: scan.directories,
            rejected: scan.entries - scan.directories,
            ..Default::default()
        };
        let source = parent
            .receipt
            .source
            .as_ref()
            .ok_or_else(|| invalid("archive parent has no verified source"))?;
        for (index, child) in scan.discovery.children.into_iter().enumerate() {
            if let Some(payload) = &child.payload {
                census.verified_payloads += 1;
                census.verified_expanded_bytes += payload.len();
                census.rejected -= 1;
            }
            let delivery = format!(
                "doxray:archive:{job}:{}:{}",
                parent.global_occurrence,
                index + 1
            );
            let item = writer.admit(&delivery, parent.global_occurrence, &source.sha256, child)?;
            census.include_nested(self.expand_nested(
                writer,
                job,
                item,
                budget - census.total_charge(),
                entry_limit - census.entries - census.nested_entries,
                depth + 1,
            )?);
        }
        Ok((census, scan.discovery.finding))
    }

    fn expand_nested(
        &self,
        writer: &mut ArchiveWriter<'_>,
        job: &str,
        admission: Admission,
        budget: u64,
        entry_limit: u64,
        depth: u8,
    ) -> Result<crate::zipmeta::AuditCensus> {
        let mut census = crate::zipmeta::AuditCensus::default();
        let Some(source) = admission.receipt.source.as_ref() else {
            return Ok(census);
        };
        if !source.format.is_container() {
            return Ok(census);
        }
        let is_zip = source.format == SourceFormat::Zip;
        if (!is_zip && !writer.mixed_containers) || depth > NESTED_DEPTH || entry_limit == 0 {
            census.incomplete_nested_archives = 1;
            return Ok(census);
        }
        // Read the nested source through the ordinary verifier without
        // reacquiring the active workspace's admission lock.
        writer.active = None;
        let workspace = self.workspace(admission.partition)?;
        let (receipt, path) = workspace.open_source(admission.receipt.occurrence)?;
        if receipt.source.as_ref() != Some(source) {
            return Err(invalid("nested archive object differs from its admission"));
        }
        if !is_zip {
            let scan =
                crate::containers::discover_nested(source.format, &path, budget, entry_limit)?;
            let (mut census, finding) = self.admit_bounded_members(
                writer,
                job,
                &admission,
                scan,
                budget,
                entry_limit,
                depth,
            )?;
            census.incomplete_nested_archives += u64::from(finding.is_some());
            return Ok(census);
        }
        let direct_entries =
            match crate::zipmeta::validate_nested_structure(File::open(&path)?, entry_limit) {
                Ok(entries) => entries,
                Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                    census.incomplete_nested_archives = 1;
                    return Ok(census);
                }
                Err(error) => return Err(error.into()),
            };
        let mut failed = None;
        let result = crate::zipmeta::admit_all(
            File::open(&path)?,
            budget,
            entry_limit,
            0,
            &mut census,
            None,
            |ordinal, current, child| {
                let delivery = format!(
                    "doxray:archive:{job}:{}:{ordinal}",
                    admission.global_occurrence
                );
                let admit = (|| -> Result<()> {
                    let item = writer.admit(
                        &delivery,
                        admission.global_occurrence,
                        &source.sha256,
                        child,
                    )?;
                    let remaining_bytes = budget - current.total_charge();
                    // Reserve space for every direct central directory slot
                    // before assigning the shared entry allowance to children.
                    let remaining_entries = entry_limit - direct_entries - current.nested_entries;
                    current.include_nested(self.expand_nested(
                        writer,
                        job,
                        item,
                        remaining_bytes,
                        remaining_entries,
                        depth + 1,
                    )?);
                    Ok(())
                })();
                if let Err(error) = admit {
                    failed = Some(error);
                    return Err(io::Error::other("nested archive member admission failed"));
                }
                Ok(())
            },
        );
        if let Some(error) = failed {
            return Err(error);
        }
        result?;
        Ok(census)
    }

    pub fn archive_status(&self, key: &str) -> Result<ArchiveIntake> {
        crate::store::check_key(key)?;
        let archive: ArchiveProgress = read_json(
            &self
                .root
                .join("archives")
                .join(format!("{}.json", digest(key))),
        )?;
        let discovery_complete = archive
            .census
            .as_ref()
            .is_some_and(|census| census.incomplete_nested_archives == 0)
            && archive.failure.is_none();
        Ok(ArchiveIntake {
            parent: archive.parent,
            archive_sha256: archive.archive_sha256,
            wire_bytes: archive.wire_bytes,
            verified_declared_entries: archive.verified_declared_entries,
            census: archive.census.unwrap_or(archive.visited),
            discovery_complete,
            failure: archive.failure,
            spool_high_water_bytes: archive.spool_high_water_bytes,
        })
    }

    /// Register partitions in sequence; durable shard metadata is authoritative
    /// if a crash occurs before the small head index is advanced.
    pub fn append(&self, partition: u64) -> Result<Shard> {
        let _lock = self.lock()?;
        let state = self.head()?;
        if partition > 0 && partition <= state.partitions {
            return self.shard(partition);
        }
        if self.root.join("cutoff.json").try_exists()?
            || state.partitions.checked_add(1) != Some(partition)
        {
            return Err(RunError::Conflict(
                "batch is sealed or partitions are not contiguous".into(),
            ));
        }
        self.register(partition, &state)
    }

    fn register(&self, partition: u64, state: &Cutoff) -> Result<Shard> {
        let workspace = self.workspace(partition)?;
        let manifest = workspace.seal_with(Some(Workflow::DocumentAnalysis))?;
        let entry = Shard {
            partition,
            first_occurrence: state
                .occurrences
                .checked_add(1)
                .ok_or_else(|| invalid("occurrence ID overflow"))?,
            admissions_sha256: Self::admissions_digest(&workspace, manifest.cutoff)?,
            manifest,
        };
        write_json_new(&self.shard_file(partition), &entry)?;
        self.head()?;
        Ok(entry)
    }

    pub fn seal(&self) -> Result<Cutoff> {
        let _lock = self.lock()?;
        let path = self.root.join("cutoff.json");
        if let Some(cutoff) = read_optional_json(&path)? {
            return Ok(cutoff);
        }
        let archive = self.seal_archive_inventory()?;
        let mut cutoff = self.head()?;
        let active = read_optional_json::<u64>(&self.root.join("automatic-draft.json"))?;
        if let Some(active) = active.filter(|active| *active == cutoff.partitions + 1)
            && !self.workspace(active)?.receipts()?.is_empty()
        {
            self.register(active, &cutoff)?;
            cutoff = self.head()?;
        }
        if cutoff.partitions == 0 {
            return Err(invalid("batch has no registered partitions"));
        }
        if let Some((inventory, coverage)) = archive {
            cutoff.archive_inventory = Some(inventory);
            cutoff.archive_coverage = Some(coverage);
        }
        write_json_new(&path, &cutoff)?;
        Ok(cutoff)
    }

    fn seal_archive_inventory(&self) -> Result<Option<(Artifact, ArchiveCoverage)>> {
        let file = tempfile::NamedTempFile::new_in(&self.root)?;
        let mut index = BufWriter::new(file.reopen()?);
        let mut coverage = ArchiveCoverage::default();
        for entry in fs::read_dir(self.root.join("archives"))? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
                continue;
            }
            let progress: ArchiveProgress = read_json(&path)?;
            let Some(census) = progress.census else {
                return Err(RunError::Conflict(
                    "an archive's member traversal is incomplete".into(),
                ));
            };
            let discovery_complete =
                progress.failure.is_none() && census.incomplete_nested_archives == 0;
            let outcome = ArchiveIntake {
                parent: progress.parent,
                archive_sha256: progress.archive_sha256,
                wire_bytes: progress.wire_bytes,
                verified_declared_entries: progress.verified_declared_entries,
                census,
                discovery_complete,
                failure: progress.failure,
                spool_high_water_bytes: progress.spool_high_water_bytes,
            };
            serde_json::to_writer(&mut index, &outcome)?;
            index.write_all(b"\n")?;
            coverage.record(&outcome);
        }
        if coverage.archives == 0 {
            return Ok(None);
        }
        index.flush()?;
        drop(index);
        file.as_file().sync_all()?;
        let (sha256, bytes) = hash_stream(file.reopen()?)?;
        let name = "archive-inventory.jsonl";
        file.persist(self.root.join(name))
            .map_err(|error| error.error)?;
        sync_directory(&self.root)?;
        Ok(Some((
            Artifact {
                name: name.into(),
                sha256,
                bytes,
            },
            coverage,
        )))
    }

    pub fn archive_index(&self, mut out: impl Write) -> Result<u64> {
        let cutoff: Cutoff = read_json(&self.root.join("cutoff.json"))?;
        Ok(io::copy(&mut self.open_archive_index(&cutoff)?, &mut out)?)
    }

    fn open_archive_index(&self, cutoff: &Cutoff) -> Result<File> {
        use std::io::Seek;

        let artifact = cutoff
            .archive_inventory
            .as_ref()
            .ok_or_else(|| invalid("batch has no sealed ZIP inventory"))?;
        if artifact.name != "archive-inventory.jsonl" {
            return Err(invalid("invalid archive inventory artifact name"));
        }
        let mut file = File::open(self.root.join(&artifact.name))?;
        crate::store::verify_reader(&mut file, &artifact.sha256, artifact.bytes, &artifact.name)?;
        file.rewind()?;
        Ok(file)
    }

    pub fn work(&self, partition: u64) -> Result<PartitionState> {
        let (_, entry) = self.sealed_shard(partition)?;
        let workspace = self.workspace(partition)?;
        Self::verify_admissions(&workspace, &entry)?;
        let runtime = Runtime::open(&workspace)?;
        runtime.start("partition-native-v1")?;
        let status = runtime.work()?;
        Ok(PartitionState {
            shard: entry,
            status: status.phase,
            failure: status.failure,
        })
    }

    /// Execute a pinned extraction plan in a shard's own workspace and API
    /// ledger. The caller authorizes the shard's scope independently.
    #[cfg(feature = "providers")]
    pub fn extract(
        &self,
        partition: u64,
        job: &str,
        request: crate::extraction_jobs::JobRequest,
    ) -> Result<crate::extraction_jobs::Status> {
        let (_, shard) = self.sealed_shard(partition)?;
        let workspace = self.workspace(partition)?;
        Self::verify_admissions(&workspace, &shard)?;
        Self::submit_extraction(&workspace, job, request)
    }

    /// Publish the native result and then extract under the same sealed shard.
    #[cfg(feature = "providers")]
    pub fn work_and_extract(
        &self,
        partition: u64,
        job: &str,
        request: crate::extraction_jobs::JobRequest,
    ) -> Result<(u128, crate::extraction_jobs::Status)> {
        let started = std::time::Instant::now();
        let (_, shard) = self.sealed_shard(partition)?;
        let workspace = self.workspace(partition)?;
        Self::verify_admissions(&workspace, &shard)?;
        let native = {
            let runtime = Runtime::open(&workspace)?;
            runtime.start("partition-native-v1")?;
            runtime.work()?
        };
        if native.phase != Phase::Published {
            return Err(RunError::Conflict("native partition is not published".into()));
        }
        let native_ns = started.elapsed().as_nanos();
        Ok((native_ns, Self::submit_extraction(&workspace, job, request)?))
    }

    #[cfg(feature = "providers")]
    fn submit_extraction(
        workspace: &Workspace,
        job: &str,
        request: crate::extraction_jobs::JobRequest,
    ) -> Result<crate::extraction_jobs::Status> {
        let managed = crate::extraction_jobs::Job::open(workspace, job)?;
        managed.submit(request)?;
        managed.work()
    }

    pub fn status(&self, cursor: Option<&str>, limit: usize) -> Result<Window> {
        let cutoff: Cutoff = read_json(&self.root.join("cutoff.json"))?;
        let scope = self.scope()?;
        let after = cursor
            .map(|value| parse_cursor(value, "partitioned", &scope, cutoff.partitions))
            .transpose()?
            .unwrap_or(0);
        if after > cutoff.partitions || !(1..=256).contains(&limit) {
            return Err(invalid("invalid partition window"));
        }
        let end = cutoff.partitions.min(after + limit as u64);
        let mut partitions = Vec::new();
        for partition in after + 1..=end {
            let shard = self.shard(partition)?;
            let workspace = self.workspace(partition)?;
            let status = Runtime::open(&workspace)?.status()?;
            partitions.push(PartitionState {
                shard,
                status: status.phase,
                failure: status.failure,
            });
        }
        let next = (end < cutoff.partitions)
            .then(|| format_cursor("partitioned", &scope, cutoff.partitions, end));
        Ok(Window { partitions, next })
    }

    pub fn stream_records(&self, partition: u64, mut output: impl Write) -> Result<u64> {
        let (_, shard) = self.sealed_shard(partition)?;
        let workspace = self.workspace(partition)?;
        Ok(Self::write_records(&workspace, &shard, &mut output)?.occurrences)
    }

    pub fn stream_exceptions(&self, partition: u64, output: impl Write) -> Result<u64> {
        let (_, shard) = self.sealed_shard(partition)?;
        let workspace = self.workspace(partition)?;
        let (_, emitted) =
            Self::write_record_selection(&workspace, &shard, output, ReportRecord::is_exception)?;
        Ok(emitted)
    }

    fn write_records(
        workspace: &Workspace,
        shard: &Shard,
        output: impl Write,
    ) -> Result<BatchMetrics> {
        Ok(Self::write_record_selection(workspace, shard, output, |_| true)?.0)
    }

    fn write_record_selection(
        workspace: &Workspace,
        shard: &Shard,
        mut output: impl Write,
        include: impl Fn(&ReportRecord) -> bool,
    ) -> Result<(BatchMetrics, u64)> {
        let partition = shard.partition;
        Self::verify_admissions(workspace, shard)?;
        let (_, records) = workspace.open_artifact(1, "records.jsonl")?;
        let input = serde_json::Deserializer::from_reader(BufReader::new(records))
            .into_iter::<ReportRecord>();
        let mut metrics = BatchMetrics::default();
        let mut emitted = 0;
        for record in input {
            let record = record?;
            metrics.record(&record);
            if record.occurrence != metrics.occurrences
                || metrics.occurrences > shard.manifest.cutoff
            {
                return Err(invalid(
                    "published shard record order does not match the manifest",
                ));
            }
            if !include(&record) {
                continue;
            }
            serde_json::to_writer(
                &mut output,
                &serde_json::json!({
                    "partition": partition,
                    "global_occurrence": shard.first_occurrence + metrics.occurrences - 1,
                    "global_parent": record.archive_origin.as_ref().map(|origin| origin.batch_parent)
                        .or_else(|| record.parent.as_ref().map(|parent| shard.first_occurrence + parent.occurrence - 1)),
                    "record": record,
                }),
            )?;
            output.write_all(b"\n")?;
            emitted += 1;
        }
        if metrics.occurrences != shard.manifest.cutoff {
            return Err(invalid("published shard is incomplete"));
        }
        Ok((metrics, emitted))
    }

    pub fn publish(&self) -> Result<Publication> {
        let _lock = self.lock()?;
        let target = self.root.join("published");
        let prior = target.join("publication.json");
        if prior.try_exists()? {
            let publication: Publication = read_json(&prior)?;
            crate::store::verify_file(
                &target.join("partitions.jsonl"),
                &publication.index.sha256,
                publication.index.bytes,
            )?;
            return Ok(publication);
        }
        let cutoff: Cutoff = read_json(&self.root.join("cutoff.json"))?;
        let stage = tempfile::Builder::new()
            .prefix(".partition-index-")
            .tempdir_in(&self.root)?;
        let path = stage.path().join("partitions.jsonl");
        let mut index = BufWriter::new(
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?,
        );
        let mut metrics = BatchMetrics::default();
        for partition in 1..=cutoff.partitions {
            let shard = self.shard(partition)?;
            let workspace = self.workspace(partition)?;
            // publication verifies all artifact hashes before recording this
            // partition in the final index.
            let publication = workspace.publication(1)?;
            let shard_metrics = Self::write_records(&workspace, &shard, io::sink())?;
            metrics.merge(&shard_metrics);
            serde_json::to_writer(
                &mut index,
                &serde_json::json!({
                    "shard":shard, "publication":publication, "metrics":shard_metrics,
                }),
            )?;
            index.write_all(b"\n")?;
        }
        index.flush()?;
        index.get_ref().sync_all()?;
        let (sha256, bytes) = hash_stream(File::open(path)?)?;
        let publication = Publication {
            schema_version: 1,
            cutoff,
            index: Artifact {
                name: "partitions.jsonl".into(),
                sha256,
                bytes,
            },
            metrics,
        };
        write_json_new(&stage.path().join("publication.json"), &publication)?;
        sync_directory(stage.path())?;
        rename_bundle(stage.path(), &target)?;
        Ok(publication)
    }

    #[cfg(feature = "spill")]
    pub fn reduce(
        &self,
        job: &str,
        revision: u64,
        scratch: &Path,
        scratch_bytes: u64,
        destination: &Path,
    ) -> Result<WorkflowPublication> {
        let cutoff = read_json(&self.root.join("cutoff.json"))?;
        crate::business_workflow::spill::reduce(
            self,
            cutoff,
            job,
            revision,
            scratch,
            scratch_bytes,
            destination,
        )
    }

    /// Export a verified shard snapshot to another host-managed storage root.
    /// A completed replica is immutable and can be verified after a retry.
    pub fn replicate(
        &self,
        partition: u64,
        destination: &Path,
    ) -> Result<crate::contracts::Snapshot> {
        let (_, shard) = self.sealed_shard(partition)?;
        let workspace = self.workspace(partition)?;
        fs::create_dir_all(destination)?;
        let destination = destination.canonicalize()?;
        if destination.starts_with(&self.root) {
            return Err(invalid("replica storage must be outside the batch"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if fs::metadata(&destination)?.dev() == fs::metadata(&self.root)?.dev() {
                return Err(invalid("replica must be on a separate filesystem"));
            }
        }
        Self::copy_shard(&workspace, &shard, &destination, 1)
    }

    fn copy_shard(
        workspace: &Workspace,
        shard: &Shard,
        destination: &Path,
        revision: u64,
    ) -> Result<crate::contracts::Snapshot> {
        let partition = shard.partition;
        Self::verify_admissions(workspace, shard)?;
        let publication = (revision > 0)
            .then(|| workspace.publication(revision))
            .transpose()?;
        let target = destination.join(format!("partition-{partition:08}"));
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(destination.join(format!("partition-{partition:08}.lock")))?;
        lock.lock()?;
        if target.try_exists()? {
            let existing: Shard = read_json(&target.join("shard.json"))?;
            if existing.manifest != shard.manifest
                || existing.first_occurrence != shard.first_occurrence
                || existing.partition != partition
            {
                return Err(RunError::Conflict(
                    "replica location is bound to another shard".into(),
                ));
            }
            let replica = Workspace::open(target.join("snapshot/workspace"))?;
            Self::verify_admissions(&replica, shard)?;
            #[cfg(all(unix, feature = "quorum"))]
            let (receipts, revisions) = if revision == 0 && pack::exists(&replica)? {
                (pack::verify(&replica)?, 0)
            } else {
                replica.verify_integrity()?
            };
            #[cfg(not(all(unix, feature = "quorum")))]
            let (receipts, revisions) = replica.verify_integrity()?;
            if receipts as u64 != shard.manifest.cutoff || revisions != revision {
                return Err(invalid("replica census has changed"));
            }
            let snapshot: crate::contracts::Snapshot =
                read_json(&replica.root().join("snapshot.json"))?;
            if let Some(publication) = publication
                && replica.publication(revision)? != publication
            {
                return Err(invalid("source and replica publication hashes differ"));
            }
            return Ok(snapshot);
        }
        let stage = tempfile::Builder::new()
            .prefix(".replica-")
            .tempdir_in(&destination)?;
        let snapshot = workspace.snapshot(&stage.path().join("snapshot"))?;
        if snapshot.revision_count != revision
            || snapshot.receipt_count as u64 != shard.manifest.cutoff
        {
            return Err(invalid(
                "replica does not match the expected shard revision",
            ));
        }
        #[cfg(all(unix, feature = "quorum"))]
        if revision == 0 {
            let replica = Workspace::open(stage.path().join("snapshot/workspace"))?;
            pack::create(&replica)?;
        }
        write_json_new(&stage.path().join("shard.json"), &shard)?;
        sync_directory(stage.path())?;
        rename_bundle(stage.path(), &target)?;
        Ok(snapshot)
    }

    fn shard_file(&self, partition: u64) -> PathBuf {
        self.root
            .join("manifest")
            .join(format!("{partition:08}.json"))
    }

    fn admissions_digest(workspace: &Workspace, cutoff: u64) -> Result<String> {
        let receipts = workspace.receipts()?;
        let receipts = receipts
            .get(..usize::try_from(cutoff).map_err(|_| invalid("invalid cutoff"))?)
            .ok_or_else(|| invalid("admission receipt census is below the shard cutoff"))?;
        Ok(digest(serde_json::to_vec(receipts)?))
    }

    pub(crate) fn verify_admissions(workspace: &Workspace, shard: &Shard) -> Result<()> {
        if read_json::<RunManifest>(&workspace.root().join("manifest.json"))? != shard.manifest
            || Self::admissions_digest(workspace, shard.manifest.cutoff)? != shard.admissions_sha256
        {
            return Err(invalid("shard input does not match its sealed admissions"));
        }
        Ok(())
    }

    fn shard(&self, partition: u64) -> Result<Shard> {
        let entry: Shard = read_json(&self.shard_file(partition))?;
        if entry.partition != partition || entry.manifest.cutoff == 0 || !entry.manifest.supported()
        {
            return Err(invalid("partition manifest is inconsistent"));
        }
        Ok(entry)
    }

    pub(crate) fn sealed_shard(&self, partition: u64) -> Result<(Cutoff, Shard)> {
        let cutoff: Cutoff = read_json(&self.root.join("cutoff.json"))?;
        if partition == 0 || partition > cutoff.partitions {
            return Err(invalid("partition is outside the sealed cutoff"));
        }
        let shard = self.shard(partition)?;
        Ok((cutoff, shard))
    }

    fn head(&self) -> Result<Cutoff> {
        let path = self.root.join("head.json");
        let mut head: Cutoff = read_optional_json(&path)?.unwrap_or_default();
        let initial = head.partitions;
        while head.partitions < MAX_SHARDS && self.shard_file(head.partitions + 1).try_exists()? {
            let next = self.shard(head.partitions + 1)?;
            if next.first_occurrence != head.occurrences + 1 {
                return Err(invalid("partition offsets are inconsistent"));
            }
            head.partitions += 1;
            head.occurrences += next.manifest.cutoff;
        }
        if head.partitions != initial {
            crate::store::replace_json(&path, &head)?;
        }
        Ok(head)
    }

    fn scope(&self) -> Result<String> {
        let lock = self.lock()?;
        let path = self.root.join("cursor-scope.json");
        let scope = match read_optional_json(&path)? {
            Some(scope) => scope,
            None => {
                let nonce = tempfile::Builder::new()
                    .prefix(".scope-")
                    .tempfile_in(&self.root)?;
                let value = digest(nonce.path().as_os_str().to_string_lossy().as_bytes());
                write_json_new(&path, &value)?;
                value
            }
        };
        drop(lock);
        Ok(scope)
    }

    fn lock(&self) -> Result<File> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.root.join("batch.lock"))?;
        file.lock()?;
        Ok(file)
    }
}

fn needs_partition(
    receipts: &[Receipt],
    limits: PartitionLimits,
    additional_occurrences: usize,
    requested: u64,
) -> bool {
    let bytes: u64 = receipts
        .iter()
        .filter_map(|item| item.source.as_ref().map(|source| source.bytes))
        .sum();
    !receipts.is_empty()
        && (receipts.len().saturating_add(additional_occurrences) > limits.occurrences
            || bytes.saturating_add(requested).saturating_add(64 << 20) > limits.source_bytes)
}

fn invalid(message: &str) -> RunError {
    RunError::Invalid(message.into())
}
