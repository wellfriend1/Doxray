//! Test and staging fixtures: a reference model descriptor and route table.
//!
//! Production never picks a model from code (QF-6400): the OCR worker
//! registers the models of the AI model registry (`wf_ocr::ai_models`,
//! edited from Admin) and runs the one Admin switched OCR to. These fixtures
//! exist for tests, the staging mock ([`crate::adapters::mock::MockModel`]
//! copies the reference limits and prices) and the local CLI; the
//! code-quality guard keeps every other caller out.

use crate::routing::RouteTable;
use crate::types::{
    Effort, ModelDescriptor, ModelKey, PriceMicroUsd, PriceTier, ProviderKind, RateLimits,
    StructuredOutput, ThinkingControl,
};

/// The reference model's key.
pub const HAIKU_KEY: &str = "anthropic/claude-haiku-5-5";

/// The default route table on the reference model.
pub fn haiku_routes() -> RouteTable {
    RouteTable::default_for(&ModelKey::new(HAIKU_KEY))
}

impl ModelDescriptor {
    /// Claude Haiku 5.5 on the Anthropic API: 1M context, 128K output,
    /// $0.10 / $0.50 per MTok up to 100K prompt tokens and $0.50 / $2.50
    /// above (the whole call moves tier). Cache reads at 0.1x and cache
    /// writes at 1.25x the input price; batch at half price.
    pub fn claude_haiku_5_5() -> Self {
        ModelDescriptor {
            key: ModelKey::new(HAIKU_KEY),
            provider: ProviderKind::Anthropic,
            provider_model: "claude-haiku-5-5".into(),
            max_image_long_edge: 1568,
            max_images_per_request: 100,
            max_image_bytes: 5 * 1024 * 1024,
            structured_output: StructuredOutput::NativeJsonSchema,
            native_pdf: true,
            prompt_caching: true,
            batch: true,
            supports_effort: true,
            thinking: ThinkingControl::DisableUpTo(Effort::High),
            context_tokens: 1_000_000,
            max_output_tokens: 128_000,
            price: PriceMicroUsd {
                tiers: vec![
                    PriceTier {
                        up_to_prompt_tokens: Some(100_000),
                        input: 100_000,
                        output: 500_000,
                        cache_read: 10_000,
                        cache_write: 125_000,
                    },
                    PriceTier {
                        up_to_prompt_tokens: None,
                        input: 500_000,
                        output: 2_500_000,
                        cache_read: 50_000,
                        cache_write: 625_000,
                    },
                ],
                batch_percent: 50,
            },
            limits: RateLimits {
                requests_per_minute: 1_000,
                input_tokens_per_minute: 1_000_000,
                output_tokens_per_minute: 200_000,
                max_concurrency: 16,
            },
        }
    }
}
