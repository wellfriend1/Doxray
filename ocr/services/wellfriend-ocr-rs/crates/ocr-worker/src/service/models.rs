//! The AI model registry on the worker (QF-6400): Admin chooses the models
//! and which one OCR runs on (`wf_ocr::ai_models`); no model id is fixed in
//! code.
//!
//! - **Registration.** Every [`wf_ocr::ai_models::RELOAD_SECONDS`] the
//!   worker reads the registry and the switch; when they changed it
//!   registers every model whose test call passed, enabled or not (a job
//!   pinned to a model Admin has since disabled still finishes on it).
//! - **Each job's model.** A job runs on the model it was admitted on
//!   (`OcrJob.aiModel`); a job admitted before the switch existed runs on
//!   the active model. A model this worker has not registered yet makes it
//!   read the registry at once; still missing (or OCR off for an unpinned
//!   job), the page waits as if the provider were down and is never charged.
//!   Two cases never come back by waiting, so the page fails at once (QF-9310,
//!   released and never charged; [`NoModel::Gone`]): the registry no longer has
//!   the model, or its test call failed. A model whose test call is still
//!   waiting or running keeps waiting.
//! - **Test calls.** A model waiting for its test call is leased by one
//!   worker, which sends one tiny real request through the same adapter,
//!   key and request shape OCR uses (a 1x1 image, a JSON schema, low
//!   effort, thinking off the model's way) and records the outcome; only a
//!   passed model is registered or offered by Admin.

use std::sync::RwLock;

use ocr_models::{
    Effort, ModelDescriptor, ModelKey, PriceMicroUsd, PriceTier, ProviderKind, RateLimits,
    StructuredOutput, ThinkingControl,
};
use wf_ocr::ai_models::{self, AiModel, Registry, ThinkingOff};

use crate::service::worker::Worker;

/// The provider limits a registry model starts with; the engine's limiter
/// adapts to what the provider's rate-limit headers report.
const DEFAULT_LIMITS: RateLimits = RateLimits {
    requests_per_minute: 1_000,
    input_tokens_per_minute: 1_000_000,
    output_tokens_per_minute: 200_000,
    // QF-9221: 16 pages run side by side and a page sends its tiles at once;
    // the limiter halves this on the provider's first 429 or 529.
    max_concurrency: 32,
};

/// The engine descriptor of a registry entry.
pub fn descriptor(model: &AiModel) -> ModelDescriptor {
    let max: Effort = model.thinking_off_max_effort;
    let openrouter = model.provider == ai_models::PROVIDER_OPENROUTER;
    ModelDescriptor {
        key: ModelKey::new(model.key()),
        provider: if openrouter {
            ProviderKind::OpenaiCompatible
        } else {
            ProviderKind::Anthropic
        },
        provider_model: model.provider_model.clone(),
        max_image_long_edge: model.max_image_long_edge,
        max_images_per_request: if openrouter { 16 } else { 100 },
        max_image_bytes: 5 * 1024 * 1024,
        structured_output: StructuredOutput::NativeJsonSchema,
        native_pdf: !openrouter,
        prompt_caching: !openrouter,
        batch: !openrouter,
        supports_effort: true,
        thinking: match model.thinking_off {
            ThinkingOff::Disabled => ThinkingControl::DisableUpTo(max),
            ThinkingOff::BetweenTools => ThinkingControl::BetweenToolsUpTo(max),
            ThinkingOff::Never => ThinkingControl::AlwaysOn,
        },
        context_tokens: model.context_tokens,
        max_output_tokens: model.max_output_tokens,
        price: PriceMicroUsd {
            tiers: model
                .price_tiers
                .iter()
                .map(|tier| PriceTier {
                    up_to_prompt_tokens: tier.up_to_prompt_tokens,
                    input: tier.input,
                    output: tier.output,
                    cache_read: tier.cache_read,
                    cache_write: tier.cache_write,
                })
                .collect(),
            batch_percent: model.batch_percent,
        },
        limits: DEFAULT_LIMITS,
    }
}

/// Why a piece of work has no model to run on right now (QF-9310).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoModel {
    /// It can come without anyone acting: OCR is off for unpinned work, the
    /// registry could not be read, or the model's test call has not finished.
    /// The page waits as if the provider were down and is never charged.
    Wait(String),
    /// It will not come until Admin acts: the model the work was admitted on
    /// is no longer in the registry, or its test call failed. Waiting would
    /// hold the job's pages and reservation until the 48-hour limit, so the
    /// page fails at once, released and never charged.
    Gone(String),
}

impl NoModel {
    pub fn detail(&self) -> &str {
        match self {
            NoModel::Wait(detail) | NoModel::Gone(detail) => detail,
        }
    }

    pub fn into_detail(self) -> String {
        match self {
            NoModel::Wait(detail) | NoModel::Gone(detail) => detail,
        }
    }
}

/// What a freshly read registry says about a model a job is pinned to and this
/// worker has not registered: `None` while it may still become runnable (its
/// test call is waiting or running), `Some(reason)` when it never will
/// without Admin acting (QF-9310). A disabled model that passed its test is
/// registered, so it never reaches this.
pub fn pinned_model_gone(registry: &Registry, key: &str) -> Option<String> {
    match registry.by_key(key) {
        None => Some(format!("model {key} is no longer in the AI model registry")),
        Some(model) if model.probe_status == ai_models::ProbeStatus::Failed => {
            Some(format!("model {key} failed its test call"))
        }
        Some(_) => None,
    }
}

/// The registry this worker read last, and its revision.
#[derive(Default)]
pub struct ModelState {
    read: RwLock<Option<(String, Registry)>>,
}

impl ModelState {
    fn active_key(&self) -> Option<Option<String>> {
        self.read
            .read()
            .unwrap()
            .as_ref()
            .map(|(_, registry)| registry.active_ocr().map(AiModel::key))
    }
}

impl Worker {
    /// Reads the registry and the switch and, when they changed (or
    /// `force`), registers every tested model. Returns whether anything
    /// changed; `false` too when the registry could not be read (whatever
    /// is registered keeps running) or the engine runs no registry.
    pub async fn reload_models(&self, force: bool) -> bool {
        if !self.engine.uses_registry() {
            return false;
        }
        let registry = match ai_models::load(self.pool()).await {
            Ok(registry) => registry,
            Err(error) => {
                tracing::warn!(target: "ocr_models", error = %error, "the AI model registry could not be read; the registered models keep running");
                return false;
            }
        };
        let revision = registry.revision();
        let same = self
            .models
            .read
            .read()
            .unwrap()
            .as_ref()
            .is_some_and(|(last, _)| *last == revision);
        if same && !force {
            return false;
        }
        let mut registered = Vec::new();
        for model in registry.models.iter().filter(|m| m.tested()) {
            match self.engine.register_model(descriptor(model)) {
                Ok(_) => registered.push(model.key()),
                Err(error) => {
                    tracing::error!(target: "ocr_models", model = %model.key(), error = %error, "a tested model could not be registered")
                }
            }
        }
        let active = registry.active_ocr().map(AiModel::key);
        tracing::info!(target: "ocr_models", revision = %revision, active = active.as_deref().unwrap_or("off"), registered = ?registered, "AI model registry read");
        *self.models.read.write().unwrap() = Some((revision, registry));
        !same
    }

    /// The model a job (or a template build) runs on: `pinned` (the model
    /// it was admitted on), else the model OCR is switched to. `Ok(None)`
    /// for an engine with routes of its own (the staging mock, tests).
    /// `Err(NoModel::Wait)` (the page waits and is retried; nothing is
    /// charged): OCR is off and the job has no model, or its model's test
    /// call has not passed yet. `Err(NoModel::Gone)` (QF-9310): the model is
    /// gone from the registry or failed its test call, so the page fails at
    /// once instead of waiting for the job's 48-hour limit.
    pub async fn job_model(&self, pinned: Option<&str>) -> Result<Option<ModelKey>, NoModel> {
        if !self.engine.uses_registry() {
            return Ok(None);
        }
        if self.models.active_key().is_none() {
            self.reload_models(true).await;
        }
        let key = match pinned {
            Some(key) => key.to_owned(),
            None => match self.models.active_key().flatten() {
                Some(key) => key,
                None => {
                    return Err(NoModel::Wait(
                        "OCR is switched off and this work has no model of its own".into(),
                    ));
                }
            },
        };
        if !self.engine.has_model(&key) {
            self.reload_models(true).await;
            if !self.engine.has_model(&key) {
                let detail = format!(
                    "model {key} is not registered (missing from the registry, or its test call has not passed)"
                );
                // Read the registry itself, not the cache: a failed read is a wait, never a verdict.
                return Err(match ai_models::load(self.pool()).await {
                    Ok(registry) => match pinned_model_gone(&registry, &key) {
                        Some(reason) => NoModel::Gone(reason),
                        None => NoModel::Wait(detail),
                    },
                    Err(_) => NoModel::Wait(detail),
                });
            }
        }
        Ok(Some(ModelKey::new(key)))
    }

    /// The AI budget of one page on `model` (the registry entry's, else the
    /// worker's `WELLFRIEND_OCR_PAGE_BUDGET_MICRO_USD`).
    pub fn page_budget(&self, model: Option<&ModelKey>) -> u64 {
        model
            .and_then(|key| {
                self.models
                    .read
                    .read()
                    .unwrap()
                    .as_ref()
                    .and_then(|(_, registry)| {
                        registry
                            .by_key(key.as_str())
                            .and_then(|m| m.page_budget_micro_usd)
                    })
            })
            .unwrap_or(self.settings.page_budget_micro_usd)
    }

    /// Makes one waiting test call, when a model waits for one. Returns
    /// whether one was made.
    pub async fn probe_models(&self) -> bool {
        if !self.engine.uses_registry() {
            return false;
        }
        let leased = match ai_models::lease_probe(self.pool(), &self.settings.worker_id).await {
            Ok(leased) => leased,
            Err(error) => {
                tracing::warn!(target: "ocr_models", error = %error, "model test calls could not be leased");
                return false;
            }
        };
        let Some(model) = leased else {
            return false;
        };
        let outcome = self.engine.probe_model(descriptor(&model)).await;
        let (passed, detail) = match &outcome {
            Ok(detail) => (true, detail.as_str()),
            Err(detail) => (false, detail.as_str()),
        };
        match ai_models::finish_probe(
            self.pool(),
            &model,
            &self.settings.worker_id,
            passed,
            detail,
        )
        .await
        {
            Ok(true) => {
                tracing::info!(target: "ocr_models", model = %model.key(), passed, detail = %detail, "model test call recorded")
            }
            Ok(false) => {
                tracing::info!(target: "ocr_models", model = %model.key(), "the model changed during its test call; it is tested again")
            }
            Err(error) => {
                tracing::error!(target: "ocr_models", model = %model.key(), error = %error, "model test call not recorded")
            }
        }
        if passed {
            self.reload_models(true).await;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wf_ocr::ai_models::{PriceTier as Band, ProbeStatus};

    fn entry(thinking_off: ThinkingOff) -> AiModel {
        let at = chrono::DateTime::from_timestamp(0, 0).unwrap().naive_utc();
        AiModel {
            id: "aimodel_x".into(),
            provider: ai_models::PROVIDER_ANTHROPIC.into(),
            provider_model: "registry-model".into(),
            display_name: "Registry".into(),
            enabled: true,
            thinking_off,
            thinking_off_max_effort: Effort::High,
            max_output_tokens: 64_000,
            max_image_long_edge: 1568,
            context_tokens: 200_000,
            price_tiers: vec![
                Band {
                    up_to_prompt_tokens: Some(100_000),
                    input: 1,
                    output: 2,
                    cache_read: 3,
                    cache_write: 4,
                },
                Band {
                    up_to_prompt_tokens: None,
                    input: 5,
                    output: 6,
                    cache_read: 7,
                    cache_write: 8,
                },
            ],
            batch_percent: 50,
            page_budget_micro_usd: None,
            probe_status: ProbeStatus::Passed,
            probe_detail: None,
            probe_requested_at: at,
            probed_at: None,
            created_by: "o".into(),
            updated_by: "o".into(),
            created_at: at,
            updated_at: at,
        }
    }

    /// QF-9310: a job pinned to a model that is not in the registry, or whose
    /// test call failed, fails at once; one still waiting for its test call
    /// (or a tested one, which a worker registers) is not a verdict.
    #[test]
    fn a_job_pinned_to_a_model_that_cannot_come_back_fails_at_once() {
        let mut passed = entry(ThinkingOff::Disabled);
        passed.probe_status = ProbeStatus::Passed;
        let mut failed = entry(ThinkingOff::Disabled);
        failed.provider_model = "failed-model".into();
        failed.probe_status = ProbeStatus::Failed;
        let mut pending = entry(ThinkingOff::Disabled);
        pending.provider_model = "pending-model".into();
        pending.probe_status = ProbeStatus::Pending;
        let mut testing = entry(ThinkingOff::Disabled);
        testing.provider_model = "testing-model".into();
        testing.probe_status = ProbeStatus::Testing;
        let registry = Registry { models: vec![passed, failed, pending, testing], ocr: None };
        assert!(pinned_model_gone(&registry, "anthropic/missing-model").unwrap().contains("no longer in the AI model registry"));
        assert!(pinned_model_gone(&registry, "anthropic/failed-model").unwrap().contains("failed its test call"));
        assert_eq!(pinned_model_gone(&registry, "anthropic/pending-model"), None);
        assert_eq!(pinned_model_gone(&registry, "anthropic/testing-model"), None);
        assert_eq!(pinned_model_gone(&registry, "anthropic/registry-model"), None);
    }

    #[test]
    fn openrouter_registry_models_use_the_chat_adapter_without_native_batch() {
        let mut model = entry(ThinkingOff::Disabled);
        model.provider = ai_models::PROVIDER_OPENROUTER.into();
        model.provider_model = "publisher/vision-model".into();
        let descriptor = descriptor(&model);
        assert_eq!(descriptor.provider, ProviderKind::OpenaiCompatible);
        assert_eq!(descriptor.provider_model, "publisher/vision-model");
        assert_eq!(descriptor.key.as_str(), "openrouter/publisher/vision-model");
        assert_eq!(descriptor.max_images_per_request, 16);
        assert!(!descriptor.batch);
    }

    /// The descriptor carries the registry's id, prices, limits and
    /// thinking control; nothing about the model comes from code.
    #[test]
    fn a_registry_entry_becomes_the_engine_descriptor() {
        let d = descriptor(&entry(ThinkingOff::BetweenTools));
        assert_eq!(d.key.as_str(), "anthropic/registry-model");
        assert_eq!(d.provider_model, "registry-model");
        assert_eq!(d.thinking, ThinkingControl::BetweenToolsUpTo(Effort::High));
        assert_eq!((d.max_output_tokens, d.context_tokens), (64_000, 200_000));
        assert_eq!(d.price.tiers.len(), 2);
        assert_eq!(d.price.tiers[1].cache_write, 8);
        assert_eq!(d.price.batch_percent, 50);
        assert_eq!(
            descriptor(&entry(ThinkingOff::Disabled)).thinking,
            ThinkingControl::DisableUpTo(Effort::High)
        );
        assert_eq!(
            descriptor(&entry(ThinkingOff::Never)).thinking,
            ThinkingControl::AlwaysOn
        );
    }
}
