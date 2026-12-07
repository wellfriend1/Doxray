//! Ready-made engines for callers outside this crate (the worker, the CLI),
//! so no stage or service names an adapter (QF-2422: models are reached only
//! through [`Engine`]).

use std::sync::Arc;

use serde_json::Value;

pub use crate::adapters::OpenAiCompatibleConfig as OpenRouterConfig;
use crate::adapters::{
    AnthropicConfig, AnthropicModel, MockModel, MockReply, OpenAiCompatibleModel,
};
use crate::engine::Engine;
use crate::error::ModelError;
use crate::routing::RouteTable;
use crate::scheduler::ResponseCache;
use crate::types::ModelKey;

/// The provider settings (key, workspace, base URL) the worker registers the
/// AI model registry's models with, named here so no caller outside this
/// crate reaches an adapter (QF-2422).
pub type ProviderConfig = AnthropicConfig;

fn finish(
    builder: crate::engine::EngineBuilder,
    cache: Option<Arc<dyn ResponseCache>>,
) -> Result<Engine, ModelError> {
    match cache {
        Some(cache) => builder.cache(cache).build(),
        None => builder.build(),
    }
}

/// The production engine: no model yet. The OCR worker registers the AI
/// model registry's tested models ([`anthropic_model`]) and runs each job on
/// the model Admin switched OCR to when it was admitted (QF-6400: no model
/// id is fixed in code). The key is read from
/// `WELLFRIEND_OCR_ANTHROPIC_API_KEY_FILE`.
pub fn default_from_env(cache: Option<Arc<dyn ResponseCache>>) -> Result<Engine, ModelError> {
    anthropic(AnthropicConfig::from_env()?, cache)
}

/// [`default_from_env`] with the provider settings given.
pub fn anthropic(
    _config: AnthropicConfig,
    cache: Option<Arc<dyn ResponseCache>>,
) -> Result<Engine, ModelError> {
    finish(Engine::builder(), cache)
}

/// One registry model on the Anthropic adapter, ready for
/// [`Engine::register`].
pub fn anthropic_model(
    descriptor: crate::types::ModelDescriptor,
    config: AnthropicConfig,
) -> Result<Arc<dyn crate::model::VisionModel>, ModelError> {
    Ok(Arc::new(AnthropicModel::new(descriptor, config)?))
}

pub fn openrouter_from_env() -> Result<Option<OpenRouterConfig>, ModelError> {
    std::env::var("WELLFRIEND_OCR_OPENROUTER_API_KEY_FILE")
        .ok()
        .filter(|path| !path.trim().is_empty())
        .map(|path| {
            let mut config =
                OpenRouterConfig::with_key_file("https://openrouter.ai/api/v1", &path)?;
            config.openrouter_private_routing = true;
            Ok(config)
        })
        .transpose()
}

pub fn openrouter_model(
    descriptor: crate::types::ModelDescriptor,
    config: OpenRouterConfig,
) -> Result<Arc<dyn crate::model::VisionModel>, ModelError> {
    Ok(Arc::new(OpenAiCompatibleModel::new(descriptor, config)?))
}

/// The deterministic mock (no key, no network) on every role: each call
/// answers `reply` (as JSON) with the given token usage, priced like the
/// production model.
pub fn mock(
    reply: Value,
    input_tokens: u64,
    output_tokens: u64,
    cache: Option<Arc<dyn ResponseCache>>,
) -> Result<Engine, ModelError> {
    let mock = MockModel::haiku_like().with_fallback(move |_, _| {
        Ok(MockReply::json(reply.clone()).with_usage(input_tokens, output_tokens))
    });
    finish(
        Engine::builder()
            .model(Arc::new(mock))
            .routes(RouteTable::default_for(&ModelKey::new(
                ocr_core::routing::MOCK_MODEL_KEY,
            ))),
        cache,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::Secret;

    /// The production engine starts with no model and no routes: nothing
    /// runs until the registry's models are registered; the mock registers
    /// the one staging model.
    #[test]
    fn the_production_engine_starts_without_a_model_and_the_mock_with_its_own() {
        let anthropic = anthropic(AnthropicConfig::new(Secret::new("sk-test")), None).unwrap();
        assert!(anthropic.registered().is_empty());
        assert!(anthropic.routes().is_none());
        let model = anthropic_model(
            crate::types::ModelDescriptor::claude_haiku_5_5(),
            AnthropicConfig::new(Secret::new("sk-test")),
        )
        .unwrap();
        let key = model.descriptor().key.clone();
        assert!(anthropic.register(model.clone()));
        assert!(!anthropic.register(model), "the same descriptor is kept");
        assert!(anthropic.has_model(&key));
        assert_eq!(anthropic.default_routes(&key).unwrap().routes().count(), 12);
        let mock = mock(Value::Null, 1, 1, None).unwrap();
        let keys: Vec<String> = mock
            .registered()
            .iter()
            .map(|d| d.key.to_string())
            .collect();
        assert_eq!(keys, vec![ocr_core::routing::MOCK_MODEL_KEY.to_owned()]);
    }
}
