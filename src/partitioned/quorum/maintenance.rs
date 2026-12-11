//! Bounded reconciliation of intermediate publications, driven by quorum
//! commit keys rather than a separate queue that can lose newly added work.

use std::time::{SystemTime, UNIX_EPOCH};

use super::retention::purge;
use super::*;

const DERIVED_ATTEMPTS: &str = "derived-attempts/";
pub(super) const ATTEMPT_GRACE_SECONDS: u64 = 3600;
pub(super) const REPLACEMENT_ATTEMPTS: &str = "replacement-attempts/";

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Lane {
    #[default]
    Pdf,
    #[cfg(feature = "spill")]
    Shuffle,
    Abandoned,
    Replacements,
}

impl Lane {
    fn prefix(self) -> &'static str {
        match self {
            Self::Pdf => "shards/",
            #[cfg(feature = "spill")]
            Self::Shuffle => "shuffle/",
            Self::Abandoned => DERIVED_ATTEMPTS,
            Self::Replacements => REPLACEMENT_ATTEMPTS,
        }
    }

    fn next(self) -> Option<Self> {
        match self {
            #[cfg(feature = "spill")]
            Self::Pdf => Some(Self::Shuffle),
            #[cfg(not(feature = "spill"))]
            Self::Pdf => Some(Self::Abandoned),
            #[cfg(feature = "spill")]
            Self::Shuffle => Some(Self::Abandoned),
            Self::Abandoned => Some(Self::Replacements),
            Self::Replacements => None,
        }
    }
}

#[derive(Deserialize, Serialize)]
pub(super) struct DerivedAttempt {
    task: String,
    started: u64,
}

impl DerivedAttempt {
    pub(super) fn new(task: &str) -> Result<Self> {
        let attempt = Self {
            task: task.into(),
            started: now()?,
        };
        attempt.locations("")?;
        Ok(attempt)
    }

    fn locations(&self, id: &str) -> Result<(String, String, String)> {
        #[cfg(feature = "providers")]
        if let Some(address) = self.task.strip_prefix("extraction-review/") {
            let (partition, revision) = address
                .split_once('/')
                .ok_or_else(|| invalid("invalid extraction review attempt address"))?;
            let partition: u64 = partition
                .parse()
                .map_err(|_| invalid("invalid extraction review partition"))?;
            let revision: u64 = revision
                .parse()
                .map_err(|_| invalid("invalid extraction review revision"))?;
            return Ok((
                format!("shards/{partition:08}/extraction-review-owner"),
                format!("shards/{partition:08}/extraction-reviews/{revision:020}"),
                format!("extraction-reviews/{partition:08}/{id}"),
            ));
        }
        #[cfg(feature = "providers")]
        if let Some(partition) = self.task.strip_prefix("extraction/") {
            let partition: u64 = partition
                .parse()
                .map_err(|_| invalid("invalid extraction attempt partition"))?;
            return Ok((
                format!("shards/{partition:08}/extraction-owner"),
                format!("shards/{partition:08}/extracted"),
                format!("extracted/{partition:08}/{id}"),
            ));
        }
        let directory = if self.task.starts_with("shards/") && self.task.contains("/pdf/") {
            "pdf/window-data"
        } else if cfg!(feature = "spill") && self.task.starts_with("shuffle/") {
            "shuffle/data"
        } else {
            return Err(invalid("unrecognized derived task namespace"));
        };
        Ok((
            format!("{}/owner", self.task),
            format!("{}/commit", self.task),
            format!("{directory}/{id}"),
        ))
    }
}

pub(super) fn derived_attempt_key(attempt: &str) -> String {
    format!("{DERIVED_ATTEMPTS}{attempt}")
}

pub(super) fn now() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|time| time.as_secs())
        .map_err(|_| invalid("host clock is outside the supported range"))
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MaintenanceCursor {
    #[serde(default)]
    lane: Lane,
    after: Option<String>,
}

#[derive(Serialize)]
pub struct DerivedMaintenance {
    pub(super) next: Option<MaintenanceCursor>,
    scanned_keys: usize,
    outcomes: Vec<Outcome>,
}

impl DerivedMaintenance {
    #[cfg(feature = "http")]
    pub(super) fn deferred(&self) -> usize {
        self.outcomes
            .iter()
            .filter(|outcome| outcome.failure.is_some())
            .count()
    }
}

#[derive(Serialize)]
struct Outcome {
    publication: String,
    artifacts: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    failure: Option<String>,
}

impl Coordinator {
    pub fn maintain_derived(
        &self,
        cursor: MaintenanceCursor,
        limit: usize,
    ) -> Result<DerivedMaintenance> {
        self.seal()?;
        if !(1..=8).contains(&limit) {
            return Err(invalid(
                "derived maintenance accepts one to eight tasks per pass",
            ));
        }
        let prefix = self.key(cursor.lane.prefix());
        let after = cursor.after.map(|after| format!("{prefix}{after}"));
        let (keys, more) = self.store.keys_after(&prefix, after.as_deref(), 64)?;
        let mut outcomes = Vec::new();
        let mut scanned_keys = 0;
        for key in &keys {
            scanned_keys += 1;
            let suffix = key.strip_prefix(&prefix).expect("validated range key");
            if let Some(result) = self.maintain_derived_key(cursor.lane, suffix) {
                let (artifacts, failure) = match result {
                    Ok(artifacts) => (artifacts, None),
                    Err(error) => (0, Some(error.to_string())),
                };
                outcomes.push(Outcome {
                    publication: format!("{}{suffix}", cursor.lane.prefix()),
                    artifacts,
                    failure,
                });
                if outcomes.len() == limit {
                    break;
                }
            }
        }
        let next = if more || scanned_keys < keys.len() {
            let after = scanned_keys
                .checked_sub(1)
                .and_then(|index| keys.get(index))
                .and_then(|key| key.strip_prefix(&prefix))
                .map(str::to_owned);
            Some(MaintenanceCursor {
                lane: cursor.lane,
                after,
            })
        } else {
            cursor
                .lane
                .next()
                .map(|lane| MaintenanceCursor { lane, after: None })
        };
        Ok(DerivedMaintenance {
            next,
            scanned_keys,
            outcomes,
        })
    }

    fn maintain_derived_key(&self, lane: Lane, suffix: &str) -> Option<Result<usize>> {
        let parts: Vec<_> = suffix.split('/').collect();
        match lane {
            Lane::Pdf => {
                let [partition, "pdf", occurrence, "window", window, "commit"] = parts.as_slice()
                else {
                    return None;
                };
                Some(
                    self.maintain_pdf_window(
                        partition.parse().ok()?,
                        occurrence.parse().ok()?,
                        window.parse().ok()?,
                    )
                    .map(|_| 1),
                )
            }
            #[cfg(feature = "spill")]
            Lane::Shuffle => self.maintain_shuffle_key(&parts),
            Lane::Abandoned => Some(self.clean_derived_attempt(suffix)),
            Lane::Replacements => Some(self.clean_replacement(suffix)),
        }
    }

    fn clean_derived_attempt(&self, id: &str) -> Result<usize> {
        if !hash(id) {
            return Err(invalid("invalid derived attempt identifier"));
        }
        let key = self.key(&derived_attempt_key(id));
        let Some(attempt) = self.store.get::<DerivedAttempt>(&key)? else {
            return Ok(0);
        };
        if now()?.saturating_sub(attempt.started) < ATTEMPT_GRACE_SECONDS {
            return Ok(0);
        }
        let (owner_key, commit_key, location) = attempt.locations(id)?;
        let owner: Option<Owner> = self.store.get(&self.key(&owner_key))?;
        if owner.is_some_and(|owner| owner.attempt == id) {
            return Ok(0);
        }
        // Losing the lease is irreversible for this attempt. Check the commit
        // after the owner read in case publication removed the owner.
        let commit: Option<serde_json::Value> = self.store.get(&self.key(&commit_key))?;
        if let Some(commit) = commit {
            let published = commit["attempt"]
                .as_str()
                .filter(|value| hash(value))
                .ok_or_else(|| invalid("derived commit lacks a valid attempt identifier"))?;
            if published == id {
                return Ok(0);
            }
        }
        self.check_retained()?;
        let mut removed = 0;
        let mut recent = false;
        for replica in &self.replicas {
            match self.clean_attempt_directory(replica, &location)? {
                Some(true) => removed += 1,
                None => recent = true,
                Some(false) => {}
            }
        }
        if !recent {
            self.store
                .txn(&[Store::equal(&key, &attempt)?], &[Store::delete(&key)])?;
        }
        Ok(removed)
    }

    /// `None` leaves a recent directory registered for another maintenance pass.
    pub(super) fn clean_attempt_directory(
        &self,
        replica: &Replica,
        location: &str,
    ) -> Result<Option<bool>> {
        let (parent_location, _) = location.rsplit_once('/').expect("replica attempt parent");
        let directory = match self.directory(replica, location, false) {
            Ok(directory) => directory,
            Err(RunError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                // On replay the unlink may already be visible but the parent
                // fsync that made it durable may not have completed.
                match self.directory(replica, parent_location, false) {
                    Ok(parent) => sync_directory(&parent)?,
                    Err(RunError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
                return Ok(Some(false));
            }
            Err(error) => return Err(error),
        };
        let old = fs::symlink_metadata(&directory)?
            .modified()?
            .elapsed()
            .is_ok_and(|age| age.as_secs() >= ATTEMPT_GRACE_SECONDS);
        if !old {
            return Ok(None);
        }
        replica.check()?;
        purge(&directory, replica.device)?;
        sync_directory(directory.parent().expect("replica attempt parent"))?;
        Ok(Some(true))
    }

    #[cfg(feature = "spill")]
    fn maintain_shuffle_key(&self, parts: &[&str]) -> Option<Result<usize>> {
        use super::shuffle::ShuffleMaintenance;

        let request = match parts {
            [node, "map", side @ ("left" | "right"), producer, "commit"] => {
                ShuffleMaintenance::Map {
                    node: (*node).into(),
                    right: *side == "right",
                    producer: producer.parse().ok()?,
                }
            }
            [node, "piece" | "sort", bucket, piece, "commit"] => ShuffleMaintenance::Piece {
                node: (*node).into(),
                bucket: bucket.parse().ok()?,
                piece: piece.parse().ok()?,
            },
            [node, "reduce", bucket, "commit"] => ShuffleMaintenance::Bucket {
                node: (*node).into(),
                bucket: bucket.parse().ok()?,
            },
            ["root", "commit"] => ShuffleMaintenance::Root,
            _ => return None,
        };
        Some(
            self.maintain_shuffle(request)
                .map(|artifacts| artifacts.len()),
        )
    }
}
