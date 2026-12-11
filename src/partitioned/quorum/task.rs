//! Leased publication for derived work that writes immutable replicas.

use super::maintenance::{DerivedAttempt, derived_attempt_key};
use super::*;

pub(super) struct Lease<'a> {
    coordinator: &'a Coordinator,
    key: String,
    state: Ownership,
}

impl Lease<'_> {
    pub(super) fn attempt(&self) -> Result<String> {
        Ok(current_owner(&self.state)?.0.attempt.clone())
    }

    pub(super) fn checkpoint(&self) -> Result<()> {
        self.coordinator.renew_owner(&self.key, &self.state)
    }
}

impl Coordinator {
    pub(super) fn replicated_task<T: Serialize + DeserializeOwned + PartialEq>(
        &self,
        name: &str,
        compute: impl FnOnce(&Lease<'_>, &Path) -> Result<T>,
    ) -> Result<T> {
        self.check_retained()?;
        let commit = self.key(&format!("{name}/commit"));
        if let Some(done) = self.store.get(&commit)? {
            return Ok(done);
        }
        let _lane = self.compute_lane()?;
        let stage = tempfile::Builder::new()
            .prefix(".quorum-task-")
            .tempdir_in(&self.scratch)?;
        let key = self.key(&format!("{name}/owner"));
        let owner = Owner {
            worker: self.config.worker.clone(),
            attempt: digest(stage.path().as_os_str().as_encoded_bytes()),
            lease: self.store.grant(self.config.lease_seconds)?,
        };
        let attempt_key = self.key(&derived_attempt_key(&owner.attempt));
        let attempt = DerivedAttempt::new(name)?;
        let claimed = self.store.txn(
            &[
                self.retained()?,
                Store::absent(&key),
                Store::absent(&commit),
                Store::absent(&attempt_key),
            ],
            &[
                Store::put(&key, &owner, Some(&owner.lease))?,
                Store::put(&attempt_key, &attempt, None)?,
            ],
        );
        if !matches!(claimed, Ok(true)) && self.store.get::<Owner>(&key)?.as_ref() != Some(&owner) {
            return self
                .store
                .get(&commit)?
                .ok_or_else(|| conflict("derived task is leased or retired"));
        }
        let lease = Lease {
            coordinator: self,
            key,
            state: Mutex::new((owner, Instant::now())),
        };
        let outcome = self.with_heartbeat(
            || lease.checkpoint(),
            || {
                let result = compute(&lease, stage.path())?;
                let state = current_owner(&lease.state)?;
                let written = self.store.txn(
                    &[
                        self.retained()?,
                        Store::equal(&lease.key, &state.0)?,
                        Store::absent(&commit),
                    ],
                    &[
                        Store::put(&commit, &result, None)?,
                        Store::delete(&lease.key),
                        Store::delete(&attempt_key),
                    ],
                );
                if matches!(written, Ok(true))
                    || self.store.get::<T>(&commit)?.as_ref() == Some(&result)
                {
                    return Ok(result);
                }
                Err(conflict("derived task lost its publication fence"))
            },
        );
        if outcome.is_err()
            && let Ok(state) = current_owner(&lease.state)
            && let Ok(predicate) = Store::equal(&lease.key, &state.0)
        {
            let _ = self.store.txn(&[predicate], &[Store::delete(&lease.key)]);
        }
        outcome
    }
}
