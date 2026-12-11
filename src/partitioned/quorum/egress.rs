//! Workspace-scoped policy, request reservations, settlements and extraction
//! publication. etcd contains the accounting journal and bounded API receipts.

use std::sync::Mutex;

use serde_json::Value;

use super::*;
use crate::extraction::{self, Format, Plan, Request, Selection};
use crate::providers::{self, Config as Policy, Reservation};
use crate::service::Service;

const JOB: &str = "quorum-extraction-v1";
const MAX_RATE_SLOTS: usize = 128;
const RETRIES: usize = 16;
const SHARED_RECOGNITION_PROFILE: u32 = 21;

#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub struct Authorization {
    scope: String,
    policy_sha256: String,
    plan: Plan,
    max_calls: u64,
    max_calls_per_shard: usize,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    templates: crate::template_library::Catalog,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    reserve_whole_pages: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    strict_layout_bindings: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    field_driven_crops: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    adaptive_ocr_crops: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recognition_profile: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    local_ocr: Option<crate::local_ocr::Profile>,
}

fn authorization_policy_id(
    policy: &Policy,
    reserve_whole_pages: bool,
    strict_layout_bindings: bool,
    field_driven_crops: bool,
    adaptive_ocr_crops: bool,
    recognition_profile: Option<u32>,
) -> Result<String> {
    if let Some(profile) = recognition_profile {
        if !(7..=SHARED_RECOGNITION_PROFILE).contains(&profile) {
            return Err(invalid("unsupported distributed recognition profile"));
        }
        return Ok(digest(serde_json::to_vec(&(
            "doxray-quorum-policy-recognition-profile-v1",
            profile,
            reserve_whole_pages,
            strict_layout_bindings,
            field_driven_crops,
            adaptive_ocr_crops,
            policy,
        ))?));
    }
    if adaptive_ocr_crops {
        return Ok(digest(serde_json::to_vec(&(
            "doxray-quorum-policy-adaptive-ocr-crops-v1",
            reserve_whole_pages,
            strict_layout_bindings,
            field_driven_crops,
            policy,
        ))?));
    }
    if field_driven_crops {
        return Ok(digest(serde_json::to_vec(&(
            "doxray-quorum-policy-field-crops-v1",
            reserve_whole_pages,
            strict_layout_bindings,
            policy,
        ))?));
    }
    if strict_layout_bindings {
        return Ok(digest(serde_json::to_vec(&(
            "doxray-quorum-policy-strict-layout-v1",
            reserve_whole_pages,
            policy,
        ))?));
    }
    if reserve_whole_pages {
        // Older workers reject this policy digest rather than silently using
        // their own recognition ordering against a newer call ledger.
        return Ok(digest(serde_json::to_vec(&(
            "doxray-quorum-policy-whole-page-v1",
            policy,
        ))?));
    }
    Ok(digest(serde_json::to_vec(policy)?))
}

fn native_policy_id(scope: &str, profile: Option<u32>) -> Result<String> {
    if profile.is_none_or(|profile| !(7..=SHARED_RECOGNITION_PROFILE).contains(&profile)) {
        return Err(invalid("unsupported native-only extraction profile"));
    }
    Ok(digest(serde_json::to_vec(&(
        "doxray-quorum-native-only-v1", scope, profile,
    ))?))
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub struct Extraction {
    shard: Shard,
    native_attempt: String,
    attempt: String,
    publication: extraction::Publication,
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
struct ReviewedExtraction {
    attempt: String,
    base_attempt: String,
    request_sha256: String,
    publication: extraction::Publication,
}

#[derive(Clone, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Usage {
    calls: u64,
    charged_micro_usd: u64,
    uncertain_micro_usd: u64,
    #[serde(default, skip_serializing_if = "providers::VisionUsage::is_empty")]
    vision: providers::VisionUsage,
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
struct Call {
    attempt: String,
    reservation: Reservation,
    result: Option<Value>,
}

pub(crate) struct Egress<'a> {
    coordinator: &'a Coordinator,
    shard: Shard,
    authorization: Authorization,
    owner_key: String,
    owner: Mutex<(Owner, Instant)>,
}

impl Coordinator {
    pub fn extraction_scope(&self) -> Result<String> {
        let seal = self.seal()?;
        Ok(digest(serde_json::to_vec(&(
            "doxray-quorum-extraction-v1",
            &self.config.cluster_id,
            &self.config.namespace,
            seal,
        ))?))
    }

    pub fn authorize_extraction(
        &self,
        plan: Plan,
        max_calls: u64,
        max_calls_per_shard: usize,
    ) -> Result<Authorization> {
        plan.validate()?;
        let native_only = max_calls == 0 && max_calls_per_shard == 0;
        if !native_only
            && (!(1..=1_000_000_000).contains(&max_calls)
                || !(1..=128).contains(&max_calls_per_shard))
        {
            return Err(invalid("use two zero limits for native-only extraction, or two positive API limits"));
        }
        let scope = self.extraction_scope()?;
        let policy = if native_only {
            None
        } else {
            let occurrences = self.seal()?.cutoff.occurrences;
            let (_, policy) = self.load_provider_policy()?;
            if scope != policy.scope
                || policy.requests_per_minute > MAX_RATE_SLOTS
                || policy
                    .allowed
                    .values()
                    .flatten()
                    .any(|occurrence| !(1..=occurrences).contains(occurrence))
                || policy.allowed_ranges.values().any(|ranges| {
                    ranges.len() > 1024
                        || ranges
                            .iter()
                            .any(|[first, last]| *first == 0 || first > last || *last > occurrences)
                })
            {
                return Err(invalid(
                    "provider policy does not match the batch scope, cutoff or request-rate profile",
                ));
            }
            Some(policy)
        };
        let templates = self
            .config
            .template_catalog
            .as_ref()
            .map(|path| crate::template_library::pinned_layouts(path, &plan))
            .transpose()?
            .unwrap_or_default();
        let authorization_key = self.key("api/authorization");
        let prior: Option<Authorization> = self.store.get(&authorization_key)?;
        let reserve_whole_pages = prior.as_ref().map_or(plan.recognize, |authorization| {
            authorization.reserve_whole_pages
        });
        let strict_layout_bindings = prior
            .as_ref()
            .map_or(!templates.is_empty(), |authorization| {
                authorization.strict_layout_bindings
            });
        let field_driven_crops = prior.as_ref().map_or(plan.recognize, |authorization| {
            authorization.field_driven_crops
        });
        let adaptive_ocr_crops = prior.as_ref().map_or(plan.recognize, |authorization| {
            authorization.adaptive_ocr_crops
        });
        let recognition_profile = prior
            .as_ref()
            .map_or(Some(SHARED_RECOGNITION_PROFILE), |authorization| {
                authorization.recognition_profile
            });
        let local_ocr = match prior.as_ref() {
            Some(authorization) => authorization.local_ocr.clone(),
            None if plan.recognize => {
                crate::local_ocr::Engine::open(
                    self.config.scratch.clone(), &plan.ocr_languages,
                    recognition_profile.unwrap_or_default(),
                    plan.receipt_layout,
                )?
                    .map(|engine| engine.profile)
            }
            None => None,
        };
        let policy_sha256 = match policy {
            Some(policy) => authorization_policy_id(
                &policy,
                reserve_whole_pages,
                strict_layout_bindings,
                field_driven_crops,
                adaptive_ocr_crops,
                recognition_profile,
            )?,
            None => native_policy_id(&scope, recognition_profile)?,
        };
        let authorization = Authorization {
            scope,
            policy_sha256,
            plan,
            max_calls,
            max_calls_per_shard,
            templates,
            reserve_whole_pages,
            strict_layout_bindings,
            field_driven_crops,
            adaptive_ocr_crops,
            recognition_profile,
            local_ocr,
        };
        self.put_once(&authorization_key, &authorization)?;
        Ok(authorization)
    }

    pub fn revoke_extraction(&self) -> Result<()> {
        self.seal()?;
        self.put_once(&self.key("api/revoked"), &true)
    }

    pub fn extraction_usage(&self) -> Result<Usage> {
        self.seal()?;
        Ok(self.store.get(&self.key("api/usage"))?.unwrap_or_default())
    }

    pub fn extract(&self, partition: u64) -> Result<Extraction> {
        let seal = self.seal()?;
        self.check_partition(&seal, partition)?;
        let published_key = self.partition_key(partition, "extracted");
        if let Some(published) = self.store.get(&published_key)? {
            return Ok(published);
        }
        let _lane = self.compute_lane()?;
        let authorization = self
            .store
            .get::<Authorization>(&self.key("api/authorization"))?
            .ok_or_else(|| conflict("batch has no approved extraction plan and budget"))?;
        if self.store.get::<bool>(&self.key("api/revoked"))?.is_some() {
            return Err(conflict("batch egress was revoked"));
        }
        let native = self
            .committed(partition)?
            .ok_or_else(|| conflict("native partition has not committed"))?;
        let stage = tempfile::Builder::new()
            .prefix(".quorum-extract-")
            .tempdir_in(&self.scratch)?;
        let attempt = digest(stage.path().as_os_str().as_encoded_bytes());
        let attempt_key = self.key(&super::maintenance::derived_attempt_key(&attempt));
        let registered =
            super::maintenance::DerivedAttempt::new(&format!("extraction/{partition}"))?;
        let binding = Egress {
            coordinator: self,
            shard: native.shard.clone(),
            authorization,
            owner_key: self.partition_key(partition, "extraction-owner"),
            owner: Mutex::new((
                Owner {
                    worker: self.config.worker.clone(),
                    attempt: attempt.clone(),
                    lease: self.store.grant(self.config.lease_seconds)?,
                },
                Instant::now(),
            )),
        };
        if binding.authorization.max_calls == 0 {
            if binding.authorization.max_calls_per_shard != 0
                || self.extraction_scope()? != binding.authorization.scope
                || native_policy_id(
                    &binding.authorization.scope, binding.authorization.recognition_profile,
                )? != binding.authorization.policy_sha256
            {
                return Err(conflict("invalid native-only extraction authorization"));
            }
        } else {
            binding.policy()?;
        }
        {
            let state = binding.lock_owner()?;
            let owner = &state.0;
            let acquired = self.store.txn(
                &[
                    Store::absent(&binding.owner_key),
                    Store::absent(&published_key),
                    Store::absent(&self.key("api/revoked")),
                    Store::absent(&attempt_key),
                    self.retained()?,
                ],
                &[
                    Store::put(&binding.owner_key, owner, Some(&owner.lease))?,
                    Store::put(&attempt_key, &registered, None)?,
                ],
            );
            if !matches!(acquired, Ok(true))
                && self.store.get::<Owner>(&binding.owner_key)?.as_ref() != Some(owner)
            {
                return self
                    .store
                    .get(&published_key)?
                    .ok_or_else(|| conflict("extraction partition is busy or revoked"));
            }
        }
        let work = || -> Result<Extraction> {
            let workspace = self.native_workspace(&native, true)?;
            let working = stage.path().join("result");
            workspace.snapshot(&working)?;
            let local = Workspace::open(working.join("workspace"))?;
            if !binding.authorization.templates.is_empty() {
                let templates = local.root().join("workflow-templates");
                fs::create_dir(&templates)?;
                write_json_new(
                    &templates.join("catalog.json"),
                    &binding.authorization.templates,
                )?;
            }
            let mut service = Service::open(&local)?;
            service.egress = Some(&binding);
            let publication = crate::extract_ai::run_with(
                &local,
                &service,
                JOB,
                Request {
                    revision: 1,
                    selection: Selection::Custom {
                        plan: binding.authorization.plan.clone(),
                    },
                    occurrences: None,
                    max_calls: Some(binding.authorization.max_calls_per_shard),
                },
                false,
                |_, _| binding.checkpoint(),
                rename_bundle,
            )?;
            let location = format!("extracted/{partition:08}/{attempt}");
            for replica in &self.replicas {
                binding.checkpoint()?;
                let root = self.directory(replica, &location, true)?;
                Batch::copy_shard(&local, &native.shard, &root, 1)?;
                let verified = Workspace::open(
                    root.join(format!("partition-{partition:08}/snapshot/workspace")),
                )?;
                verify_extraction(&verified, &publication)?;
                replica.check()?;
            }
            let extracted = Extraction {
                shard: native.shard,
                native_attempt: native.attempt,
                attempt,
                publication,
            };
            let state = binding.lock_owner()?;
            let committed = self.store.txn(
                &[
                    Store::equal(&binding.owner_key, &state.0)?,
                    Store::absent(&published_key),
                    self.retained()?,
                ],
                &[
                    Store::put(&published_key, &extracted, None)?,
                    Store::delete(&binding.owner_key),
                    Store::delete(&attempt_key),
                ],
            );
            if matches!(committed, Ok(true))
                || self.store.get::<Extraction>(&published_key)?.as_ref() == Some(&extracted)
            {
                return Ok(extracted);
            }
            Err(conflict("extraction publication lost its lease"))
        };
        let result = self.with_heartbeat(|| binding.checkpoint(), work);
        if result.is_err() {
            let state = binding.lock_owner()?;
            let _ = self.store.txn(
                &[Store::equal(&binding.owner_key, &state.0)?],
                &[Store::delete(&binding.owner_key)],
            );
        }
        result
    }

    pub fn export_extraction(
        &self,
        partition: u64,
        name: &str,
        mut output: impl Write,
    ) -> Result<u64> {
        let (_, mut file) = self.open_extraction(partition, name)?;
        Ok(io::copy(&mut file, &mut output)?)
    }

    pub fn extraction_field(
        &self,
        partition: u64,
        occurrence: u64,
        record: usize,
        field: &str,
    ) -> Result<crate::extraction::FieldLookup> {
        use crate::extraction::{Format, read_field};

        let (shard, file) = self.open_extraction(partition, Format::Json.name())?;
        let local = local_occurrence(&shard, occurrence)?;
        let mut result = read_field(file, local, record, field)?;
        result.partition_occurrence = Some(local);
        result.occurrence = occurrence;
        Ok(result)
    }

    /// Recheck a published OCR layout against the current catalog using the
    /// original quorum-settled receipt. No model call or approval is made.
    pub fn extraction_ocr_layout_status(
        &self,
        partition: u64,
        occurrence: u64,
        record: usize,
    ) -> Result<Value> {
        use crate::template_library::{Cohort, pinned_layouts};

        let (shard, file) = self.open_extraction(partition, extraction::Format::Json.name())?;
        let local = local_occurrence(&shard, occurrence)?;
        let source = extraction::read_source(file, local)?;
        let record_data = source.records.get(record).ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "record is not in the extraction")
        })?;
        let evidence = record_data
            .ocr_layout
            .as_ref()
            .ok_or_else(|| invalid("record has no OCR layout dependency"))?;
        let recipe = record_data
            .layout_recipe()
            .ok_or_else(|| invalid("OCR layout record has no recipe"))?;
        let source_sha256 = &source
            .source
            .as_ref()
            .ok_or_else(|| invalid("OCR layout record has no pinned source"))?
            .sha256;
        let anchors = if evidence.local {
            crate::extract_ai::local_layout_anchors(local, source_sha256, &source.local_ocr, evidence)?
        } else {
            self.retained_layout_anchors(partition, local, source_sha256, evidence)?
        };
        let plan = self.pinned_plan()?;
        let catalog = self
            .config
            .template_catalog
            .as_ref()
            .map(|path| pinned_layouts(path, &plan))
            .transpose()?
            .unwrap_or_default();
        let current = Cohort::build(catalog, &plan)?
            .map(|cohort| cohort.verifies(anchors, recipe, record_data.layout_sha256.as_deref()))
            .transpose()?
            .unwrap_or(false);
        Ok(serde_json::json!({
            "partition": partition,
            "occurrence": occurrence,
            "record": record,
            "recipe": recipe,
            "matches_current_layout": current,
        }))
    }

    fn retained_layout_anchors(
        &self,
        partition: u64,
        occurrence: u64,
        source_sha256: &str,
        evidence: &extraction::OcrLayoutEvidence,
    ) -> Result<Vec<crate::research::templates::Anchor>> {
        let request = scoped_request_key(partition, &evidence.request_key);
        let receipt = self
            .store
            .get::<Call>(&self.key(&format!("api/calls/{request}")))?
            .filter(|call| call.reservation.key_hash == request)
            .and_then(|call| call.result)
            .ok_or_else(|| conflict("settled OCR layout receipt is unavailable"))?;
        crate::extract_ai::verified_layout_anchors(&receipt, occurrence, source_sha256, evidence)
    }

    pub fn review_extraction(
        &self,
        partition: u64,
        mut review: crate::extraction_review::Review,
    ) -> Result<extraction::Publication> {
        use crate::extraction_review::{MAX_REVISIONS, apply_review, validate};
        use super::maintenance::{DerivedAttempt, derived_attempt_key};

        validate(&review)?;
        let base = self.extracted_partition(partition)?;
        let request_sha256 = digest(serde_json::to_vec(&review)?);
        let delivery_key = self.partition_key(partition, &format!("review-deliveries/{}", digest(&review.key)));
        let replay = || -> Result<Option<extraction::Publication>> {
            let prior: Option<ReviewedExtraction> = self.store.get(&delivery_key)?;
            prior.map(|prior| {
                if prior.base_attempt == base.attempt && prior.request_sha256 == request_sha256 {
                    Ok(prior.publication)
                } else {
                    Err(conflict("review key is already bound to another request"))
                }
            }).transpose()
        };
        if let Some(prior) = replay()? {
            return Ok(prior);
        }
        let head_key = self.partition_key(partition, "extraction-review-head");
        let head: Option<u64> = self.store.get(&head_key)?;
        let current = head.unwrap_or(1);
        if current != review.expected_revision || current >= MAX_REVISIONS {
            if let Some(prior) = replay()? {
                return Ok(prior);
            }
            return Err(conflict(&format!("extraction review cannot advance revision {current}")));
        }
        localize_review(&base.shard, &mut review)?;
        let _lane = self.compute_lane()?;
        let revision = current + 1;
        let commit_key = self.extraction_review_key(partition, revision);
        let owner_key = self.partition_key(partition, "extraction-review-owner");
        let stage = tempfile::Builder::new()
            .prefix(".quorum-extraction-review-")
            .tempdir_in(&self.scratch)?;
        let attempt = digest(stage.path().as_os_str().as_encoded_bytes());
        let attempt_key = self.key(&derived_attempt_key(&attempt));
        let registered = DerivedAttempt::new(&format!("extraction-review/{partition}/{revision}"))?;
        let owner = Mutex::new((
            Owner {
                worker: self.config.worker.clone(),
                attempt: attempt.clone(),
                lease: self.store.grant(self.config.lease_seconds)?,
            },
            Instant::now(),
        ));
        let fences = || -> Result<Vec<Value>> {
            Ok(vec![
                match head {
                    Some(head) => Store::equal(&head_key, &head)?,
                    None => Store::absent(&head_key),
                },
                Store::equal(&self.partition_key(partition, "extracted"), &base)?,
                Store::absent(&commit_key),
                Store::absent(&delivery_key),
                self.retained()?,
            ])
        };
        {
            let state = current_owner(&owner)?;
            let mut compare = fences()?;
            compare.push(Store::absent(&owner_key));
            compare.push(Store::absent(&attempt_key));
            let acquired = self.store.txn(
                &compare,
                &[
                    Store::put(&owner_key, &state.0, Some(&state.0.lease))?,
                    Store::put(&attempt_key, &registered, None)?,
                ],
            );
            if !matches!(acquired, Ok(true))
                && self.store.get::<Owner>(&owner_key)?.as_ref() != Some(&state.0)
            {
                return replay()?.ok_or_else(|| conflict("extraction review is busy or changed"));
            }
        }
        let renew = || self.renew_owner(&owner_key, &owner);
        let work = || -> Result<extraction::Publication> {
            let native = self
                .committed(partition)?
                .ok_or_else(|| conflict("native partition has not committed"))?;
            let workspace = self.native_workspace(&native, false)?;
            let file = self.open_extraction_review_artifact(
                partition, current, extraction::Format::Json.name(),
            )?;
            let mut results: extraction::Results = serde_json::from_reader(file)?;
            apply_review(
                &workspace,
                &mut results,
                &review,
                |plan| self.current_layout_catalog(plan),
                |occurrence, sha256, evidence| {
                    self.retained_layout_anchors(partition, occurrence, sha256, evidence)
                },
            )?;
            let bundle = stage.path().join("bundle");
            let publication = crate::extract_ai::publish_with(
                stage.path(), &bundle, base.publication.id.clone(), &results, rename_bundle,
            )?;
            let location = review_location(partition, &attempt);
            for replica in &self.replicas {
                for artifact in &publication.artifacts {
                    renew()?;
                    self.repair_artifact(
                        replica, &location, artifact, File::open(bundle.join(&artifact.name))?,
                    )?;
                }
            }
            let reviewed = ReviewedExtraction {
                attempt,
                base_attempt: base.attempt.clone(),
                request_sha256: request_sha256.clone(),
                publication,
            };
            let state = current_owner(&owner)?;
            let mut compare = fences()?;
            compare.push(Store::equal(&owner_key, &state.0)?);
            let committed = self.store.txn(
                &compare,
                &[
                    Store::put(&commit_key, &reviewed, None)?,
                    Store::put(&delivery_key, &reviewed, None)?,
                    Store::put(&head_key, &revision, None)?,
                    Store::delete(&owner_key),
                    Store::delete(&attempt_key),
                ],
            );
            if matches!(committed, Ok(true)) {
                return Ok(reviewed.publication);
            }
            replay()?.ok_or_else(|| conflict("extraction review publication lost its lease"))
        };
        let result = self.with_heartbeat(renew, work);
        if result.is_err() {
            let state = current_owner(&owner)?;
            let _ = self.store.txn(&[Store::equal(&owner_key, &state.0)?], &[Store::delete(&owner_key)]);
        }
        result
    }

    fn current_layout_catalog(&self, plan: &Plan) -> Result<crate::template_library::Catalog> {
        self.config.template_catalog.as_ref()
            .map(|path| crate::template_library::pinned_layouts(path, plan))
            .transpose()
            .map(Option::unwrap_or_default)
    }

    fn extraction_review_key(&self, partition: u64, revision: u64) -> String {
        self.partition_key(partition, &format!("extraction-reviews/{revision:020}"))
    }

    fn reviewed_extraction(&self, base: &Extraction, revision: u64) -> Result<ReviewedExtraction> {
        let reviewed: ReviewedExtraction = self.store
            .get(&self.extraction_review_key(base.shard.partition, revision))?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "extraction review is not published"))?;
        if reviewed.base_attempt != base.attempt
            || !hash(&reviewed.attempt)
            || reviewed.publication.id != base.publication.id
            || reviewed.publication.revision != base.publication.revision
            || reviewed.publication.extraction_revision != revision
        {
            return Err(invalid("review publication does not match its base extraction"));
        }
        Ok(reviewed)
    }

    pub fn latest_extraction_review(&self, partition: u64) -> Result<extraction::Publication> {
        let base = self.extracted_partition(partition)?;
        let head: Option<u64> = self.store.get(&self.partition_key(partition, "extraction-review-head"))?;
        match head {
            Some(revision) => Ok(self.reviewed_extraction(&base, revision)?.publication),
            None => Ok(base.publication),
        }
    }

    pub fn extraction_outbox(
        &self,
        partition: u64,
        subscriber: &str,
        limit: usize,
    ) -> Result<crate::extraction_review::DeliveryBatch> {
        use crate::extraction_review::{Delivery, DeliveryBatch, MAX_REVISIONS};
        use crate::runtime::{MAX_SUBSCRIBERS, Subscriber, check_page_limit, format_cursor};
        use crate::store::check_key;

        check_key(subscriber)?;
        check_page_limit(limit)?;
        let base = self.extracted_partition(partition)?;
        let scope = self.extraction_outbox_scope(&base)?;
        let subscriber = digest(subscriber);
        let key = self.partition_key(partition, &format!("extraction-subscribers/{subscriber}"));
        let census_key = self.partition_key(partition, "extraction-subscriber-count");
        let current: u64 = self.store
            .get(&self.partition_key(partition, "extraction-review-head"))?
            .unwrap_or(1);
        if !(1..=MAX_REVISIONS).contains(&current) {
            return Err(invalid("extraction outbox has an invalid revision head"));
        }
        for _ in 0..RETRIES {
            self.check_retained()?;
            let prior: Option<Subscriber> = self.store.get(&key)?;
            let mut state = prior.clone().unwrap_or_default();
            let end = state.offer_end(current, limit)?;
            if end == state.acknowledged {
                return Ok(DeliveryBatch { deliveries: Vec::new(), acknowledge: None });
            }
            if state.outstanding.is_none() {
                state.outstanding = Some(end);
                let mut compare = vec![self.retained()?];
                let mut writes = vec![Store::put(&key, &state, None)?];
                match &prior {
                    Some(prior) => compare.push(Store::equal(&key, prior)?),
                    None => {
                        compare.push(Store::absent(&key));
                        let count: Option<usize> = self.store.get(&census_key)?;
                        let next = count.unwrap_or(0).saturating_add(1);
                        if next > MAX_SUBSCRIBERS {
                            return Err(conflict("extraction subscriber limit reached"));
                        }
                        compare.push(match count {
                            Some(count) => Store::equal(&census_key, &count)?,
                            None => Store::absent(&census_key),
                        });
                        writes.push(Store::put(&census_key, &next, None)?);
                    }
                }
                if !matches!(self.store.txn(&compare, &writes), Ok(true))
                    && self.store.get::<Subscriber>(&key)?.as_ref() != Some(&state)
                {
                    continue;
                }
            }
            let deliveries = (state.acknowledged + 1..=end).map(|revision| -> Result<Delivery> {
                let publication = if revision == 1 {
                    base.publication.clone()
                } else {
                    self.reviewed_extraction(&base, revision)?.publication
                };
                Ok(Delivery { id: format!("doxray:{scope}:{revision}"), publication })
            }).collect::<Result<Vec<_>>>()?;
            return Ok(DeliveryBatch {
                deliveries,
                acknowledge: Some(format_cursor("outbox", &format!("{scope}.{subscriber}"), 0, end)),
            });
        }
        Err(conflict("extraction outbox changed concurrently"))
    }

    pub fn acknowledge_extraction(
        &self,
        partition: u64,
        subscriber: &str,
        cursor: &str,
    ) -> Result<u64> {
        use crate::runtime::{Subscriber, parse_cursor};

        crate::store::check_key(subscriber)?;
        let base = self.extracted_partition(partition)?;
        let scope = self.extraction_outbox_scope(&base)?;
        let subscriber = digest(subscriber);
        let end = parse_cursor(cursor, "outbox", &format!("{scope}.{subscriber}"), 0)?;
        let key = self.partition_key(partition, &format!("extraction-subscribers/{subscriber}"));
        for _ in 0..RETRIES {
            self.check_retained()?;
            let prior: Subscriber = self.store.get(&key)?
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "extraction subscriber does not exist"))?;
            let mut state = prior.clone();
            if !state.acknowledge(end)? {
                return Ok(end);
            }
            if matches!(self.store.txn(
                &[self.retained()?, Store::equal(&key, &prior)?],
                &[Store::put(&key, &state, None)?],
            ), Ok(true)) || self.store.get::<Subscriber>(&key)?.as_ref() == Some(&state) {
                return Ok(end);
            }
        }
        Err(conflict("extraction outbox changed concurrently"))
    }

    fn extraction_outbox_scope(&self, base: &Extraction) -> Result<String> {
        Ok(digest(serde_json::to_vec(&(
            "quorum-extraction-outbox-v1", self.extraction_scope()?, base.shard.partition, &base.attempt,
        ))?))
    }

    pub fn export_extraction_review(
        &self,
        partition: u64,
        revision: u64,
        artifact: &str,
        mut output: impl Write,
    ) -> Result<u64> {
        let mut file = self.open_extraction_review_artifact(partition, revision, artifact)?;
        Ok(io::copy(&mut file, &mut output)?)
    }

    pub(super) fn open_extraction_review_artifact(
        &self,
        partition: u64,
        revision: u64,
        name: &str,
    ) -> Result<File> {
        self.open_reviewed_extraction(partition, revision, name).map(|(_, file)| file)
    }

    pub(super) fn open_reviewed_extraction(
        &self,
        partition: u64,
        revision: u64,
        name: &str,
    ) -> Result<(Shard, File)> {
        if !extraction::Format::ALL.into_iter().any(|format| format.name() == name) {
            return Err(invalid("unknown extraction review artifact"));
        }
        if revision == 1 {
            return self.open_extraction(partition, name);
        }
        let base = self.extracted_partition(partition)?;
        let reviewed = self.reviewed_extraction(&base, revision)?;
        let artifact = reviewed.publication.artifacts.iter().find(|artifact| artifact.name == name)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "artifact is not in the review publication"))?;
        let file = self.reviewed_file(partition, &reviewed, artifact)?;
        Ok((base.shard, file))
    }

    fn reviewed_file(&self, partition: u64, reviewed: &ReviewedExtraction, artifact: &Artifact) -> Result<File> {
        for replica in &self.replicas {
            if let Ok(file) = self.reviewed_copy(replica, partition, reviewed, artifact) {
                return Ok(file);
            }
        }
        self.backup_artifact_file(artifact)
            .map_err(|_| conflict("no verified extraction review replica or backup is available"))
    }

    fn reviewed_copy(
        &self,
        replica: &Replica,
        partition: u64,
        reviewed: &ReviewedExtraction,
        artifact: &Artifact,
    ) -> Result<File> {
        use std::io::Seek;

        if !hash(&artifact.sha256)
            || !extraction::Format::ALL.into_iter().any(|format| format.name() == artifact.name)
        {
            return Err(invalid("invalid extraction review artifact identity"));
        }
        let directory = self.directory(replica, &review_location(partition, &reviewed.attempt), false)?;
        let mut file = File::open(directory.join(&artifact.name))?;
        crate::store::verify_reader(&mut file, &artifact.sha256, artifact.bytes, &artifact.name)?;
        file.rewind()?;
        replica.check()?;
        Ok(file)
    }

    pub(super) fn pinned_plan(&self) -> Result<Plan> {
        Ok(self
            .store
            .get::<Authorization>(&self.key("api/authorization"))?
            .ok_or_else(|| conflict("batch has no pinned extraction plan"))?
            .plan)
    }

    pub(super) fn open_extraction(&self, partition: u64, name: &str) -> Result<(Shard, File)> {
        let extracted = self.extracted_partition(partition)?;
        let artifact = extracted
            .publication
            .artifacts
            .iter()
            .find(|artifact| artifact.name == name)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "artifact is not in the extraction publication",
                )
            })?;
        let file = self.extraction_file(&extracted, artifact)?;
        Ok((extracted.shard, file))
    }

    pub fn repair_extraction(&self, partition: u64, replica_id: &str) -> Result<Extraction> {
        let extracted = self.extracted_partition(partition)?;
        let replica = self
            .replicas
            .iter()
            .find(|replica| replica.id == replica_id)
            .ok_or_else(|| invalid("repair destination must be a configured live replica"))?;
        let _lane = self.compute_lane()?;
        for artifact in &extracted.publication.artifacts {
            if self.extraction_copy(replica, &extracted, artifact).is_ok() {
                continue;
            }
            let source = self.extraction_file(&extracted, artifact)?;
            self.repair_artifact(
                replica,
                &extraction_repair_path(&extracted, artifact),
                artifact,
                source,
            )?;
            self.extraction_copy(replica, &extracted, artifact)?;
        }
        let head: Option<u64> = self.store.get(&self.partition_key(partition, "extraction-review-head"))?;
        for revision in 2..=head.unwrap_or(1) {
            let reviewed = self.reviewed_extraction(&extracted, revision)?;
            for artifact in &reviewed.publication.artifacts {
                if self.reviewed_copy(replica, partition, &reviewed, artifact).is_ok() {
                    continue;
                }
                let source = self.reviewed_file(partition, &reviewed, artifact)?;
                self.repair_artifact(replica, &review_location(partition, &reviewed.attempt), artifact, source)?;
            }
        }
        Ok(extracted)
    }

    fn extracted_partition(&self, partition: u64) -> Result<Extraction> {
        let seal = self.seal()?;
        self.check_partition(&seal, partition)?;
        let native = self
            .committed(partition)?
            .ok_or_else(|| conflict("native partition has not committed"))?;
        let extracted: Extraction = self
            .store
            .get(&self.partition_key(partition, "extracted"))?
            .ok_or_else(|| conflict("extraction partition has not committed"))?;
        if !hash(&extracted.attempt)
            || extracted.shard != native.shard
            || extracted.native_attempt != native.attempt
        {
            return Err(invalid(
                "extraction publication is outside its native shard",
            ));
        }
        Ok(extracted)
    }

    fn extraction_file(&self, extracted: &Extraction, artifact: &Artifact) -> Result<File> {
        for replica in &self.replicas {
            if let Ok(file) = self.extraction_copy(replica, extracted, artifact) {
                return Ok(file);
            }
        }
        self.backup_artifact_file(artifact)
            .map_err(|_| conflict("no verified extraction replica or backup is available"))
    }

    pub(super) fn backup_extraction_artifacts(&self, partition: u64) -> Result<()> {
        let extracted = self.extracted_partition(partition)?;
        for artifact in &extracted.publication.artifacts {
            self.backup_artifact(artifact, || self.extraction_file(&extracted, artifact))?;
        }
        let head: Option<u64> = self.store.get(&self.partition_key(partition, "extraction-review-head"))?;
        for revision in 2..=head.unwrap_or(1) {
            let reviewed = self.reviewed_extraction(&extracted, revision)?;
            for artifact in &reviewed.publication.artifacts {
                self.backup_artifact(artifact, || self.reviewed_file(partition, &reviewed, artifact))?;
            }
        }
        Ok(())
    }

    fn extraction_copy(
        &self,
        replica: &Replica,
        extracted: &Extraction,
        artifact: &Artifact,
    ) -> Result<File> {
        use std::io::Seek;

        if !hash(&artifact.sha256)
            || artifact.name.is_empty()
            || artifact.name.starts_with('.')
            || !artifact.name.bytes().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'-' | b'_' | b'.')
            })
        {
            return Err(invalid("invalid extraction artifact identity"));
        }
        let verified = |file: File| -> Result<File> {
            let mut file = file;
            crate::store::verify_reader(
                &mut file,
                &artifact.sha256,
                artifact.bytes,
                &artifact.name,
            )?;
            file.rewind()?;
            Ok(file)
        };
        let partition = extracted.shard.partition;
        let location = format!("extracted/{partition:08}/{}", extracted.attempt);
        let primary = || -> Result<File> {
            let path = self
                .directory(replica, &location, false)?
                .join(format!("partition-{partition:08}/snapshot/workspace"));
            if !path.is_dir()
                || path.canonicalize()? != path
                || fs::metadata(&path)?.dev() != replica.device
            {
                return Err(invalid("extraction replica is missing or on another mount"));
            }
            let workspace = Workspace::open(path)?;
            Batch::verify_admissions(&workspace, &extracted.shard)?;
            let published = extraction::directory(&workspace, JOB)?.join("published");
            verified(File::open(published.join(&artifact.name))?)
        };
        primary().or_else(|_| {
            let directory =
                self.directory(replica, &extraction_repair_path(extracted, artifact), false)?;
            verified(File::open(directory.join(&artifact.name))?)
        })
    }

    fn load_provider_policy(&self) -> Result<(PathBuf, Policy)> {
        let path = self
            .config
            .provider_policy
            .as_ref()
            .filter(|path| path.is_absolute())
            .ok_or_else(|| {
                invalid("configure an absolute provider policy path for quorum extraction")
            })?;
        Ok((path.clone(), providers::load_config(path)?))
    }
}

fn extraction_repair_path(extracted: &Extraction, artifact: &Artifact) -> String {
    format!(
        "extraction-repairs/{}/{}",
        extracted.attempt, artifact.sha256
    )
}

impl Egress<'_> {
    pub(crate) fn check_local_ocr(&self, profile: Option<&crate::local_ocr::Profile>) -> Result<()> {
        if self.authorization.local_ocr.as_ref() != profile {
            return Err(conflict("worker Tesseract installation differs from the authorized OCR profile"));
        }
        Ok(())
    }

    pub(crate) fn recognition_profile(&self) -> u32 {
        if let Some(profile) = self.authorization.recognition_profile {
            profile
        } else if self.authorization.adaptive_ocr_crops {
            3
        } else if self.authorization.field_driven_crops {
            2
        } else {
            u32::from(self.authorization.reserve_whole_pages)
        }
    }

    pub(crate) fn strict_layout_bindings(&self) -> bool {
        self.authorization.strict_layout_bindings
    }

    pub(crate) fn policy(&self) -> Result<(PathBuf, Policy)> {
        if self.authorization.max_calls == 0 || self.authorization.max_calls_per_shard == 0 {
            return Err(conflict("batch extraction does not authorize any API calls"));
        }
        let (path, policy) = self.coordinator.load_provider_policy()?;
        if policy.scope != self.authorization.scope
            || authorization_policy_id(
                &policy,
                self.authorization.reserve_whole_pages,
                self.authorization.strict_layout_bindings,
                self.authorization.field_driven_crops,
                self.authorization.adaptive_ocr_crops,
                self.authorization.recognition_profile,
            )? != self.authorization.policy_sha256
        {
            return Err(conflict(
                "provider policy differs from the approved batch policy",
            ));
        }
        Ok((path, policy))
    }

    pub(crate) fn request_key(&self, key: &str) -> String {
        scoped_request_key(self.shard.partition, key)
    }

    pub(crate) fn local_occurrences(&self, global: &[u64], ranges: &[[u64; 2]]) -> Vec<u64> {
        (1..=self.shard.manifest.cutoff)
            .filter(|local| {
                let occurrence = self.shard.first_occurrence + local - 1;
                global.contains(&occurrence)
                    || ranges
                        .iter()
                        .any(|[first, last]| (*first..=*last).contains(&occurrence))
            })
            .collect()
    }

    pub(crate) fn replay(&self, reservation: &Reservation) -> Result<Option<Value>> {
        let key = self
            .coordinator
            .key(&format!("api/calls/{}", reservation.key_hash));
        let Some(prior) = self.coordinator.store.get::<Call>(&key)? else {
            return Ok(None);
        };
        if prior.reservation.fingerprint != reservation.fingerprint {
            return Err(conflict(
                "API request key was already bound to a different request",
            ));
        }
        prior
            .result
            .map(Some)
            .ok_or_else(|| conflict("the prior API request may have reached the provider"))
    }

    pub(crate) fn reserve(&self, policy: &Policy, reservation: &Reservation) -> Result<()> {
        let coordinator = self.coordinator;
        let store = &coordinator.store;
        self.policy()?;
        self.checkpoint()?;
        let request_key = coordinator.key(&format!("api/calls/{}", reservation.key_hash));
        let usage_key = coordinator.key("api/usage");
        let request = Call {
            attempt: self.lock_owner()?.0.attempt.clone(),
            reservation: reservation.clone(),
            result: None,
        };
        for _ in 0..RETRIES {
            let prior: Option<Usage> = store.get(&usage_key)?;
            let mut usage = prior.clone().unwrap_or_default();
            let occupied = usage
                .charged_micro_usd
                .checked_add(usage.uncertain_micro_usd)
                .and_then(|total| total.checked_add(reservation.reserved_micro_usd))
                .ok_or_else(|| conflict("API spend ledger overflowed"))?;
            if usage.calls >= self.authorization.max_calls || occupied > policy.budget_micro_usd {
                return Err(conflict("batch API budget is exhausted"));
            }
            usage.calls += 1;
            usage.uncertain_micro_usd += reservation.reserved_micro_usd;
            let active = (0..policy.requests_per_minute)
                .find_map(|slot| {
                    let key = coordinator.key(&format!("api/rate/{slot}"));
                    match store.get::<String>(&key) {
                        Ok(None) => Some(Ok(key)),
                        Ok(Some(_)) => None,
                        Err(error) => Some(Err(error)),
                    }
                })
                .transpose()?
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::WouldBlock, "awaiting_provider_rate")
                })?;
            // The cooldown is server-timed. Leave headroom for delivery delay
            // before the successful transaction response reaches a worker.
            let lease = store.grant(120)?;
            self.checkpoint()?;
            let state = self.lock_owner()?;
            let owner = &state.0;
            let updated = store.txn(
                &[
                    Store::equal(&self.owner_key, owner)?,
                    Store::absent(&coordinator.key("api/revoked")),
                    Store::absent(&request_key),
                    Store::absent(&active),
                    coordinator.retained()?,
                    usage_compare(&usage_key, prior.as_ref())?,
                ],
                &[
                    Store::put(&usage_key, &usage, None)?,
                    Store::put(&request_key, &request, None)?,
                    Store::put(&active, &reservation.key_hash, Some(&lease))?,
                ],
            );
            if matches!(updated, Ok(true)) {
                return Ok(());
            }
            if let Some(existing) = store.get::<Call>(&request_key)? {
                if existing == request
                    && store.get::<Owner>(&self.owner_key)?.as_ref() == Some(owner)
                    && store
                        .get::<bool>(&coordinator.key("api/revoked"))?
                        .is_none()
                {
                    coordinator.check_retained()?;
                    return Ok(());
                }
                return Err(conflict(
                    "another attempt already reserved this API request",
                ));
            }
            if !matches!(updated, Ok(false))
                || store.get::<Owner>(&self.owner_key)?.as_ref() != Some(owner)
                || store
                    .get::<bool>(&coordinator.key("api/revoked"))?
                    .is_some()
            {
                return Err(conflict(
                    "batch lost the lease or quorum required for provider egress",
                ));
            }
        }
        Err(io::Error::new(io::ErrorKind::WouldBlock, "awaiting_provider_ledger").into())
    }

    pub(crate) fn settle(&self, key: &str, value: &Value, charge: Option<u64>) -> Result<()> {
        let coordinator = self.coordinator;
        let store = &coordinator.store;
        let key = coordinator.key(&format!("api/calls/{key}"));
        let usage_key = coordinator.key("api/usage");
        for _ in 0..RETRIES {
            let prior: Call = store
                .get(&key)?
                .ok_or_else(|| conflict("missing API reservation"))?;
            if let Some(result) = &prior.result {
                return if result == value {
                    Ok(())
                } else {
                    Err(conflict("the API reservation was already settled"))
                };
            }
            if prior.attempt != self.lock_owner()?.0.attempt {
                return Err(conflict("API reservation belongs to another attempt"));
            }
            let old_usage: Usage = store
                .get(&usage_key)?
                .ok_or_else(|| conflict("missing batch spend ledger"))?;
            let mut usage = old_usage.clone();
            usage.vision.include_receipt(value)?;
            if let Some(charge) = charge {
                usage.uncertain_micro_usd = usage
                    .uncertain_micro_usd
                    .checked_sub(prior.reservation.reserved_micro_usd)
                    .ok_or_else(|| conflict("invalid API spend ledger"))?;
                usage.charged_micro_usd = usage
                    .charged_micro_usd
                    .checked_add(charge)
                    .ok_or_else(|| conflict("API spend ledger overflowed"))?;
            }
            let next = Call {
                result: Some(value.clone()),
                ..prior
            };
            let compare = Call {
                result: None,
                attempt: next.attempt.clone(),
                reservation: next.reservation.clone(),
            };
            if store.txn(
                &[
                    Store::equal(&key, &compare)?,
                    Store::equal(&usage_key, &old_usage)?,
                    coordinator.retained()?,
                ],
                &[
                    Store::put(&key, &next, None)?,
                    Store::put(&usage_key, &usage, None)?,
                ],
            )? {
                return Ok(());
            }
        }
        Err(conflict(
            "the API charge remains reserved; settlement could not commit",
        ))
    }

    fn lock_owner(&self) -> Result<std::sync::MutexGuard<'_, (Owner, Instant)>> {
        current_owner(&self.owner)
    }

    fn checkpoint(&self) -> Result<()> {
        self.coordinator.renew_owner(&self.owner_key, &self.owner)
    }
}

fn scoped_request_key(partition: u64, key: &str) -> String {
    digest(format!("quorum-api-v1:{partition}:{key}"))
}

fn review_location(partition: u64, attempt: &str) -> String {
    format!("extraction-reviews/{partition:08}/{attempt}")
}

fn localize_review(shard: &Shard, review: &mut crate::extraction_review::Review) -> Result<()> {
    for change in &mut review.changes {
        change.occurrence = local_occurrence(shard, change.occurrence)?;
    }
    for stitch in &mut review.stitches {
        stitch.occurrence = local_occurrence(shard, stitch.occurrence)?;
    }
    for boundary in &mut review.boundaries {
        boundary.occurrence = local_occurrence(shard, boundary.occurrence)?;
    }
    for link in &mut review.links {
        link.left.0 = local_occurrence(shard, link.left.0)?;
        link.right.0 = local_occurrence(shard, link.right.0)?;
    }
    Ok(())
}

fn local_occurrence(shard: &Shard, occurrence: u64) -> Result<u64> {
    occurrence
        .checked_sub(shard.first_occurrence)
        .filter(|offset| *offset < shard.manifest.cutoff)
        .map(|offset| offset + 1)
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "occurrence is outside the partition").into()
        })
}

fn usage_compare(key: &str, usage: Option<&Usage>) -> Result<Value> {
    match usage {
        Some(usage) => Store::equal(key, usage),
        None => Ok(Store::absent(key)),
    }
}

fn verify_extraction(workspace: &Workspace, expected: &extraction::Publication) -> Result<()> {
    let prior = read_json::<extraction::Publication>(
        &extraction::directory(workspace, JOB)?.join("published/publication.json"),
    )?;
    if &prior != expected
        || !prior
            .artifacts
            .iter()
            .any(|item| item.name == Format::Json.name())
    {
        return Err(invalid(
            "extraction replica manifest differs from the quorum result",
        ));
    }
    for item in &prior.artifacts {
        extraction::artifact(workspace, JOB, &item.name)?;
    }
    Ok(())
}
