//! Weighted native dispatch for sealed workspaces, with optional shared accounting.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use super::*;
use crate::store::replace_json;

const MAX_WORKSPACES: usize = 16;
const SEARCH_WINDOW: u64 = 16;
const MIN_SERVICE_MICROS: u64 = 1_000;
const COLD_NATIVE_MILLIS: u64 = 32;
const MAX_ETA_PARTITIONS: u64 = 4_096;
const MAX_DRAIN_ITERATIONS: u64 = 4_096;
const MAX_DRAIN_FAILURES: usize = 8;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Schedule {
    workspaces: Vec<WorkspaceSchedule>,
    #[serde(default)]
    shared_group: Option<String>,
    #[serde(default)]
    shared_cost: SharedCost,
    /// Sequential claims per invocation. Above one this is a worker drain
    /// loop; the default preserves the single-claim contract.
    #[serde(default = "one")]
    iterations: u64,
}

fn one() -> u64 {
    1
}

#[derive(Clone, Copy, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum SharedCost {
    #[default]
    Claims,
    MeasuredNative,
}

impl SharedCost {
    fn claims(&self) -> bool {
        *self == Self::Claims
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceSchedule {
    config: PathBuf,
    weight: u8,
}

struct WorkspaceWorker {
    coordinator: Coordinator,
    weight: u8,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DispatchState {
    cluster_id: String,
    floor: u64,
    workspaces: BTreeMap<String, WorkspaceProgress>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceProgress {
    after: u64,
    service: u64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SharedState {
    weights: BTreeMap<String, u8>,
    progress: DispatchState,
    #[serde(default, skip_serializing_if = "SharedCost::claims")]
    cost: SharedCost,
}

pub(super) struct SharedClaim<'a> {
    key: &'a str,
    prior: Option<&'a SharedState>,
    state: &'a SharedState,
    workspace: &'a str,
    weight: u8,
}

pub(super) struct SharedDebit {
    pub(super) compare: serde_json::Value,
    pub(super) charge: serde_json::Value,
    pub(super) predicted_native_millis: Option<u64>,
}

impl SharedClaim<'_> {
    pub(super) fn uses_timing(&self) -> bool {
        self.state.cost == SharedCost::MeasuredNative
    }

    pub(super) fn debit(
        &self,
        estimate: Option<&WorkEstimate>,
        profile: Option<&WorkProfile>,
    ) -> Result<SharedDebit> {
        let predicted_native_millis = self.uses_timing().then(|| {
            estimate
                .zip(profile)
                .and_then(|(estimate, profile)| estimate.median_for(profile))
                .unwrap_or(COLD_NATIVE_MILLIS)
        });
        let elapsed = predicted_native_millis
            .map(Duration::from_millis)
            .unwrap_or_else(|| Duration::from_micros(MIN_SERVICE_MICROS));
        let mut charged = self.state.clone();
        charged.progress.charge(self.workspace, elapsed, self.weight);
        let compare = match self.prior {
            Some(prior) => Store::equal(self.key, prior)?,
            None => Store::absent(self.key),
        };
        Ok(SharedDebit {
            compare,
            charge: Store::put(self.key, &charged, None)?,
            predicted_native_millis,
        })
    }
}

impl DispatchState {
    fn order(&mut self, ids: impl Iterator<Item = String>) -> Vec<String> {
        let ids: BTreeSet<_> = ids.collect();
        self.workspaces.retain(|id, _| ids.contains(id));
        let mut order: Vec<_> = ids
            .into_iter()
            .map(|id| {
                let progress = self.workspaces.entry(id.clone()).or_default();
                progress.service = progress.service.max(self.floor);
                (progress.service, id)
            })
            .collect();
        order.sort_unstable();
        order.into_iter().map(|(_, id)| id).collect()
    }

    fn charge(&mut self, id: &str, elapsed: Duration, weight: u8) {
        let progress = self.workspaces.get_mut(id).expect("scheduled workspace");
        self.floor = self.floor.max(progress.service);
        let micros = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        let debit = micros.max(MIN_SERVICE_MICROS).div_ceil(u64::from(weight));
        progress.service = progress.service.saturating_add(debit);
    }
}

#[derive(Serialize)]
pub struct Dispatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    published: Option<PublishedShard>,
    #[serde(skip_serializing_if = "Option::is_none")]
    elapsed_millis: Option<u128>,
    #[serde(skip_serializing_if = "Option::is_none")]
    predicted_native_millis: Option<u64>,
    checked: Vec<WorkspaceCheck>,
}

#[derive(Serialize)]
struct WorkspaceCheck {
    workspace: String,
    next_after: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    deferred: Vec<DeferredPartition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    failure: Option<String>,
}

type ScheduleParts = (
    BTreeMap<String, WorkspaceWorker>,
    Option<String>,
    SharedCost,
    u64,
);

fn open_schedule(config: &Path) -> Result<ScheduleParts> {
    if fs::metadata(config)?.len() > 64 << 10 {
        return Err(invalid("worker schedule exceeds its size limit"));
    }
    let schedule: Schedule = read_json(config)?;
    if !(1..=MAX_WORKSPACES).contains(&schedule.workspaces.len()) {
        return Err(invalid(
            "worker schedule requires one to sixteen workspaces",
        ));
    }
    if !(1..=MAX_DRAIN_ITERATIONS).contains(&schedule.iterations) {
        return Err(invalid(
            "worker schedule iterations must be between 1 and 4096",
        ));
    }
    if schedule.shared_group.as_ref().is_some_and(|group| !component(group)) {
        return Err(invalid("invalid shared dispatcher group"));
    }
    if schedule.shared_group.is_none() && !schedule.shared_cost.claims() {
        return Err(invalid("measured shared dispatch requires a shared group"));
    }
    let base = config.canonicalize()?;
    let base = base.parent().expect("schedule parent");
    let mut workspaces = BTreeMap::new();
    for entry in schedule.workspaces {
        if !(1..=32).contains(&entry.weight) {
            return Err(invalid("workspace compute weight must be between 1 and 32"));
        }
        let coordinator = Coordinator::open(&base.join(entry.config))?;
        let id = coordinator.config.namespace.clone();
        if workspaces
            .insert(
                id,
                WorkspaceWorker {
                    coordinator,
                    weight: entry.weight,
                },
            )
            .is_some()
        {
            return Err(invalid("worker schedule repeats a workspace namespace"));
        }
    }
    let reference = schedule_reference(&workspaces);
    if workspaces.values().any(|worker| {
        let coordinator = &worker.coordinator;
        coordinator.scratch != reference.scratch
            || coordinator.config.cluster_id != reference.config.cluster_id
    }) {
        return Err(invalid(
            "scheduled workspaces must use one worker scratch root and quorum cluster",
        ));
    }
    let shared_key = schedule.shared_group.map(|group| format!("/doxray-dispatch/v1/{group}"));
    Ok((
        workspaces,
        shared_key,
        schedule.shared_cost,
        schedule.iterations,
    ))
}

fn schedule_reference(workspaces: &BTreeMap<String, WorkspaceWorker>) -> &Coordinator {
    &workspaces.first_key_value().expect("nonempty schedule").1.coordinator
}

fn schedule_weights(workspaces: &BTreeMap<String, WorkspaceWorker>) -> BTreeMap<String, u8> {
    workspaces.iter().map(|(id, worker)| (id.clone(), worker.weight)).collect()
}

fn check_shared_schedule(
    prior: &SharedState,
    weights: &BTreeMap<String, u8>,
    cluster_id: &str,
    cost: SharedCost,
) -> Result<()> {
    if &prior.weights != weights || prior.progress.cluster_id != cluster_id {
        return Err(conflict("shared dispatch group has different pinned workspaces or weights"));
    }
    if prior.cost != cost {
        return Err(conflict("shared dispatch group has a different pinned cost policy"));
    }
    Ok(())
}

/// One bounded claim attempt across the scheduled workspaces.
fn attempt(
    workspaces: &BTreeMap<String, WorkspaceWorker>,
    shared_key: Option<&str>,
    prior: Option<&SharedState>,
    fallback: Option<&SharedState>,
    state: &mut DispatchState,
) -> Result<Dispatch> {
    let mut output = Dispatch {
        workspace: None,
        published: None,
        elapsed_millis: None,
        predicted_native_millis: None,
        checked: Vec::new(),
    };
    // Ordering seeds a joining workspace at the current floor. Keep that in a
    // working copy: the compare-and-swap must still target the stored value.
    let mut ordered = shared_key.map(|_| {
        let mut base = prior.or(fallback).expect("shared dispatch base").clone();
        base.progress.order(workspaces.keys().cloned());
        base
    });
    let order = match &mut ordered {
        Some(shared) => shared.progress.order(workspaces.keys().cloned()),
        None => state.order(workspaces.keys().cloned()),
    };
    for workspace in order {
        let worker = &workspaces[&workspace];
        let shared_claim = shared_key.map(|key| SharedClaim {
            key,
            // The compare must target the stored value; a fresh group is absent.
            prior,
            state: ordered.as_ref().expect("ordered shared dispatch base"),
            workspace: &workspace,
            weight: worker.weight,
        });
        let progress = state.workspaces.entry(workspace.clone()).or_default();
        let started = Instant::now();
        match worker.coordinator.work_next_with(
            progress.after,
            SEARCH_WINDOW,
            shared_claim.as_ref(),
        ) {
            Ok(window) => {
                let schedule_changed = window.deferred.iter().any(|entry| {
                    matches!(entry.reason, CapacityWait::SharedScheduleChanged)
                });
                progress.after = window.next_after.unwrap_or(0);
                output.checked.push(WorkspaceCheck {
                    workspace: workspace.clone(),
                    next_after: window.next_after,
                    deferred: window.deferred,
                    failure: None,
                });
                if let Some(published) = window.published {
                    let elapsed = started.elapsed();
                    if shared_key.is_none() {
                        state.charge(&workspace, elapsed, worker.weight);
                    }
                    output.workspace = Some(workspace);
                    output.published = Some(published);
                    output.elapsed_millis = Some(elapsed.as_millis());
                    output.predicted_native_millis = window.predicted_native_millis;
                    break;
                }
                if schedule_changed {
                    break;
                }
            }
            Err(error) => output.checked.push(WorkspaceCheck {
                workspace,
                next_after: (progress.after != 0).then_some(progress.after),
                deferred: Vec::new(),
                failure: Some(error.to_string()),
            }),
        }
    }
    Ok(output)
}

fn initial_shared(
    workspaces: &BTreeMap<String, WorkspaceWorker>,
    state: &DispatchState,
    cost: SharedCost,
) -> SharedState {
    SharedState {
        weights: schedule_weights(workspaces),
        cost,
        progress: DispatchState {
            cluster_id: state.cluster_id.clone(),
            ..DispatchState::default()
        },
    }
}

/// Run one native partition. A journal outside the quorum namespace remembers
/// weighted service across invocations; etcd remains the authority on claims.
///
/// A schedule with `iterations` above one runs a bounded drain loop in this
/// process: the compute lock is held once and each claim re-reads the shared
/// floor. It returns claim counts and timings instead of a single claim.
pub fn dispatch(config: &Path) -> Result<Value> {
    let (workspaces, shared_key, cost, iterations) = open_schedule(config)?;
    let reference = schedule_reference(&workspaces);
    let lock = reference.open_compute_lock("doxray-workspace-schedule.lock")?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => {
            return Err(conflict("workspace dispatcher is busy"));
        }
        Err(fs::TryLockError::Error(error)) => return Err(error.into()),
    }
    let journal = match &shared_key {
        Some(key) => reference
            .scratch
            .join(format!("doxray-dispatch-{}.json", digest(key))),
        None => reference.scratch.join("doxray-workspace-schedule-v1.json"),
    };
    let mut state =
        read_optional_json::<DispatchState>(&journal)?.unwrap_or_else(|| DispatchState {
            cluster_id: reference.config.cluster_id.clone(),
            ..DispatchState::default()
        });
    if state.cluster_id != reference.config.cluster_id || state.workspaces.len() > MAX_WORKSPACES {
        return Err(invalid(
            "workspace scheduling journal does not match this worker cluster",
        ));
    }
    state.workspaces.retain(|id, _| workspaces.contains_key(id));
    let weights = schedule_weights(&workspaces);
    let mut prior: Option<SharedState> = match &shared_key {
        Some(key) => reference.store.get(key)?,
        None => None,
    };
    if let Some(current) = &prior {
        check_shared_schedule(current, &weights, &state.cluster_id, cost)?;
    }
    let fallback = shared_key
        .as_ref()
        .map(|_| initial_shared(&workspaces, &state, cost));

    if iterations == 1 {
        let output = attempt(
            &workspaces,
            shared_key.as_deref(),
            prior.as_ref(),
            fallback.as_ref(),
            &mut state,
        )?;
        replace_json(&journal, &state)?;
        return Ok(serde_json::to_value(output)?);
    }

    let started = Instant::now();
    let mut claim_log = Vec::new();
    let mut partitions = Vec::new();
    let mut per_workspace = BTreeMap::new();
    let mut deferred = 0_u64;
    let mut failures: Vec<String> = Vec::new();
    let mut stopped = "iteration_limit";
    for _ in 0..iterations {
        // Another worker may have advanced the floor since the last claim.
        if let Some(key) = &shared_key {
            prior = reference.store.get(key)?;
            if let Some(current) = &prior {
                check_shared_schedule(current, &weights, &state.cluster_id, cost)?;
            }
        }
        let output = attempt(
            &workspaces,
            shared_key.as_deref(),
            prior.as_ref(),
            fallback.as_ref(),
            &mut state,
        )?;
        deferred += output
            .checked
            .iter()
            .map(|check| check.deferred.len() as u64)
            .sum::<u64>();
        let mut changed = false;
        for check in &output.checked {
            if let Some(failure) = &check.failure
                && failures.len() < MAX_DRAIN_FAILURES
                && !failures.contains(failure)
            {
                failures.push(failure.clone());
            }
            changed |= check
                .deferred
                .iter()
                .any(|entry| matches!(entry.reason, CapacityWait::SharedScheduleChanged));
        }
        if let Some(shard) = &output.published {
            let partition = shard.shard.partition;
            partitions.push(partition);
            claim_log.push(json!({
                "workspace": output.workspace,
                "partition": partition,
                "elapsed_millis": output.elapsed_millis,
                "predicted_native_millis": output.predicted_native_millis,
            }));
            *per_workspace
                .entry(output.workspace.clone().unwrap_or_default())
                .or_insert(0_u64) += 1;
            replace_json(&journal, &state)?;
            continue;
        }
        replace_json(&journal, &state)?;
        if changed {
            continue;
        }
        stopped = if failures.is_empty() {
            "exhausted"
        } else {
            "stalled"
        };
        break;
    }
    Ok(serde_json::to_value(json!({
        "claims": claim_log.len(),
        "workspaces": per_workspace,
        "partitions": partitions,
        "claim_log": claim_log,
        "elapsed_millis": started.elapsed().as_millis(),
        "deferred": deferred,
        "failures": failures,
        "stopped": stopped,
    }))?)
}

#[derive(Serialize)]
pub struct QueueEta {
    snapshot_revision: i64,
    assumed_native_slots: u64,
    total_partitions: u64,
    unscanned_partitions: u64,
    workspaces: BTreeMap<String, QueueWorkspace>,
    #[serde(skip_serializing_if = "Option::is_none")]
    native_drain_millis: Option<DrainEstimate>,
}

#[derive(Default, Serialize)]
struct QueueWorkspace {
    sealed_partitions: u64,
    published_partitions: u64,
    leased_partitions: u64,
    ready_partitions: u64,
    first_ready_partition: Option<u64>,
    timed_samples: usize,
    estimated_partitions: u64,
    unestimated_partitions: u64,
    typical_serial_millis: u64,
    tail_serial_millis: u64,
    typical_stage_millis: NativeTiming,
    #[serde(skip)]
    longest_typical_millis: u64,
    #[serde(skip)]
    longest_tail_millis: u64,
}

#[derive(Serialize)]
struct DrainEstimate {
    typical_millis: u64,
    tail_scenario_millis: u64,
}

/// Read the scheduled native queues at one etcd revision without acquiring a
/// dispatch lock, taking leases, or changing the dispatch journals.
pub fn queue_eta(config: &Path, native_slots: u64) -> Result<QueueEta> {
    if !(1..=256).contains(&native_slots) {
        return Err(invalid("queue ETA requires one to 256 assumed native slots"));
    }
    let (workspaces, shared_key, cost, _) = open_schedule(config)?;
    let reference = schedule_reference(&workspaces);
    let cluster_id = &reference.config.cluster_id;
    let revision_key = shared_key.clone().unwrap_or_else(|| reference.key("seal"));
    let revision = reference.store.read_revision(&revision_key)?;
    if let Some(key) = shared_key {
        let prior: Vec<Option<SharedState>> = reference.store.get_many_at(&[key], Some(revision))?;
        if let Some(prior) = &prior[0] {
            check_shared_schedule(prior, &schedule_weights(&workspaces), cluster_id, cost)?;
        }
    }
    let mut seals = BTreeMap::new();
    let mut total_partitions = 0;
    for (id, worker) in &workspaces {
        let coordinator = &worker.coordinator;
        let [seal, retired]: [_; 2] = coordinator.store.get_many_at::<serde_json::Value>(
            &[coordinator.key("seal"), coordinator.erasure_key()], Some(revision),
        )?.try_into().map_err(|_| invalid("missing queue snapshot metadata"))?;
        if retired.is_some() {
            return Err(conflict("batch is retired or its erasure is in progress"));
        }
        let seal = Seal::deserialize(seal.ok_or_else(|| conflict("quorum batch has no sealed cutoff"))?)?;
        coordinator.validate_seal(&seal)?;
        total_partitions += seal.cutoff.partitions;
        seals.insert(id.as_str(), seal);
    }
    let mut result = QueueEta {
        snapshot_revision: revision,
        assumed_native_slots: native_slots,
        total_partitions,
        unscanned_partitions: total_partitions,
        workspaces: BTreeMap::new(),
        native_drain_millis: None,
    };
    if total_partitions > MAX_ETA_PARTITIONS {
        return Ok(result);
    }
    for (id, worker) in &workspaces {
        let coordinator = &worker.coordinator;
        let seal = &seals[id.as_str()];
        result.workspaces.insert(id.clone(), queue_workspace(coordinator, seal, revision)?);
    }
    for worker in workspaces.values() {
        worker.coordinator.check_retained()?;
    }
    result.unscanned_partitions = 0;
    if result.workspaces.values().all(|queue| queue.unestimated_partitions == 0) {
        result.native_drain_millis = Some(drain(result.workspaces.values(), native_slots));
    }
    Ok(result)
}

fn queue_workspace(coordinator: &Coordinator, seal: &Seal, revision: i64) -> Result<QueueWorkspace> {
    let mut queue = QueueWorkspace { sealed_partitions: seal.cutoff.partitions, ..Default::default() };
    let mut classes = [Vec::new(), Vec::new()];
    let mut unfinished = [0_u64; 2];
    for after in (0..seal.cutoff.partitions).step_by(128) {
        let mut window = coordinator.status_rows_at(seal, after, 128, Some(revision))?;
        coordinator.read_native_timings(&mut window.partitions, Some(revision))?;
        for row in window.partitions {
            let class = row.work.as_ref().map(|profile| usize::from(profile.light()));
            match row.status {
                "published" => {
                    queue.published_partitions += 1;
                    if let Some((class, timing)) = class.zip(row.timing) {
                        classes[class].push(timing);
                    }
                    continue;
                }
                "leased" => queue.leased_partitions += 1,
                "ready" => {
                    queue.ready_partitions += 1;
                    queue.first_ready_partition.get_or_insert(row.partition);
                }
                _ => unreachable!("native status has three states"),
            }
            if let Some(class) = class {
                unfinished[class] += 1;
            } else {
                queue.unestimated_partitions += 1;
            }
        }
    }
    for (samples, count) in classes.iter_mut().zip(unfinished) {
        queue.timed_samples += samples.len();
        if count == 0 {
            continue;
        }
        if samples.len() < super::timing::MIN_SAMPLES {
            queue.unestimated_partitions += count;
            continue;
        }
        samples.sort_unstable_by_key(|timing| (
            timing.total(), timing.hydrate_millis, timing.analyze_millis, timing.replicate_millis,
        ));
        let typical = samples[samples.len().div_ceil(2) - 1];
        let tail = samples[(samples.len() * 9).div_ceil(10) - 1];
        queue.estimated_partitions += count;
        queue.typical_serial_millis = add_service(queue.typical_serial_millis, typical.total(), count);
        queue.tail_serial_millis = add_service(queue.tail_serial_millis, tail.total(), count);
        queue.longest_typical_millis = queue.longest_typical_millis.max(typical.total());
        queue.longest_tail_millis = queue.longest_tail_millis.max(tail.total());
        let stages = &mut queue.typical_stage_millis;
        stages.hydrate_millis = add_service(stages.hydrate_millis, typical.hydrate_millis, count);
        stages.analyze_millis = add_service(stages.analyze_millis, typical.analyze_millis, count);
        stages.replicate_millis = add_service(stages.replicate_millis, typical.replicate_millis, count);
    }
    Ok(queue)
}

fn add_service(prior: u64, per_partition: u64, count: u64) -> u64 {
    prior.saturating_add(per_partition.saturating_mul(count))
}

fn drain<'a>(workspaces: impl Iterator<Item = &'a QueueWorkspace>, slots: u64) -> DrainEstimate {
    let (mut typical, mut tail, mut longest_typical, mut longest_tail) = (0_u64, 0_u64, 0, 0);
    for queue in workspaces {
        typical = typical.saturating_add(queue.typical_serial_millis);
        tail = tail.saturating_add(queue.tail_serial_millis);
        longest_typical = longest_typical.max(queue.longest_typical_millis);
        longest_tail = longest_tail.max(queue.longest_tail_millis);
    }
    DrainEstimate {
        typical_millis: typical.div_ceil(slots).max(longest_typical),
        tail_scenario_millis: (tail - longest_tail).div_ceil(slots).saturating_add(longest_tail),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_drain_does_not_divide_an_indivisible_partition_across_slots() {
        let queues = [
            QueueWorkspace {
                typical_serial_millis: 60,
                tail_serial_millis: 80,
                longest_typical_millis: 60,
                longest_tail_millis: 80,
                ..Default::default()
            },
            QueueWorkspace {
                typical_serial_millis: 20,
                tail_serial_millis: 30,
                longest_typical_millis: 10,
                longest_tail_millis: 15,
                ..Default::default()
            },
        ];
        let serial = drain(queues.iter(), 1);
        assert_eq!((serial.typical_millis, serial.tail_scenario_millis), (80, 110));
        let concurrent = drain(queues.iter(), 4);
        assert_eq!((concurrent.typical_millis, concurrent.tail_scenario_millis), (60, 88));
    }

    #[test]
    fn measured_service_respects_weights_and_new_workspaces_join_at_the_current_floor() {
        let ids = || ["one".to_owned(), "three".to_owned()].into_iter();
        let mut state = DispatchState::default();
        let mut counts = BTreeMap::new();
        for _ in 0..40 {
            let chosen = state.order(ids()).remove(0);
            let weight = if chosen == "one" { 1 } else { 3 };
            state.charge(&chosen, Duration::from_millis(3), weight);
            *counts.entry(chosen).or_insert(0) += 1;
        }
        assert_eq!(counts["one"], 10);
        assert_eq!(counts["three"], 30);
        let order = state.order(ids().chain(["new".into()]));
        assert!(order.iter().any(|entry| entry == "new"));
        assert_eq!(state.workspaces["new"].service, state.floor);
    }
}
