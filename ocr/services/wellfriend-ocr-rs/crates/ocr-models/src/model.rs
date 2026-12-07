//! The `VisionModel` trait (plan §5.1) and helpers every adapter shares.

use std::time::Duration;

use async_trait::async_trait;

use crate::error::{ModelError, ModelErrorKind};
use crate::output;
use crate::ratelimit::RateLimitObservation;
use crate::types::{
    BatchHandle, BatchPoll, CustomId, ModelDescriptor, ModelRequest, ModelResult, StopKind,
    Thinking, ThinkingControl, TokenUsage, millis,
};

/// One model behind one provider. Adapters make exactly one attempt per
/// call; retries, limits, breakers, budgets and caching live in the engine.
#[async_trait]
pub trait VisionModel: Send + Sync {
    fn descriptor(&self) -> &ModelDescriptor;

    async fn run(&self, req: ModelRequest) -> Result<ModelResult, ModelError>;

    /// Submits a provider batch (half-price, asynchronous). Optional.
    async fn submit_batch(
        &self,
        _reqs: Vec<(CustomId, ModelRequest)>,
    ) -> Result<BatchHandle, ModelError> {
        Err(ModelError::unsupported("This model has no batch API."))
    }

    /// Polls a batch; when it has ended, returns every result keyed by custom id.
    async fn poll_batch(&self, _handle: &BatchHandle) -> Result<BatchPoll, ModelError> {
        Err(ModelError::unsupported("This model has no batch API."))
    }
}

/// Checks a request against what the model accepts, before any bytes leave.
pub fn check_request(desc: &ModelDescriptor, req: &ModelRequest) -> Result<(), ModelError> {
    let images: Vec<_> = req.images().collect();
    if images.len() > desc.max_images_per_request as usize {
        return Err(ModelError::new(
            ModelErrorKind::ImageTooLarge,
            "Too many images for this model.",
        ));
    }
    for image in images {
        if image.long_edge() > desc.max_image_long_edge {
            return Err(ModelError::new(
                ModelErrorKind::ImageTooLarge,
                format!(
                    "Image long edge {} exceeds the model limit {}.",
                    image.long_edge(),
                    desc.max_image_long_edge
                ),
            ));
        }
        if image.bytes.len() as u64 > desc.max_image_bytes {
            return Err(ModelError::new(
                ModelErrorKind::ImageTooLarge,
                "Image is larger than the model accepts.",
            ));
        }
    }
    if req.max_output_tokens == 0 || req.max_output_tokens > desc.max_output_tokens {
        return Err(ModelError::config(format!(
            "max_output_tokens {} is outside 1..={} for {}.",
            req.max_output_tokens, desc.max_output_tokens, desc.key
        )));
    }
    check_thinking(desc, req)?;
    Ok(())
}

/// Thinking can be turned off only where the model allows it (the registry
/// entry's thinking control: up to an effort, or never).
pub fn check_thinking(desc: &ModelDescriptor, req: &ModelRequest) -> Result<(), ModelError> {
    match (desc.thinking, req.thinking) {
        (ThinkingControl::AlwaysOn, Thinking::Off) => Err(ModelError::config(format!(
            "{} cannot run with thinking off.",
            desc.key
        ))),
        (
            ThinkingControl::DisableUpTo(max) | ThinkingControl::BetweenToolsUpTo(max),
            Thinking::Off,
        ) if req.effort > max => Err(ModelError::config(format!(
            "{} can turn thinking off only at effort {} or below.",
            desc.key,
            max.as_str()
        ))),
        _ => Ok(()),
    }
}

/// Everything an adapter learned from one response.
pub struct RawReply {
    pub text: String,
    pub stop: StopKind,
    pub usage: TokenUsage,
    pub refusal_category: Option<String>,
    pub latency: Duration,
    pub rate_limit: Option<RateLimitObservation>,
}

/// Builds the result: prices the usage and runs the shared output check.
/// An output failure still carries what the attempt cost.
pub fn assemble(
    desc: &ModelDescriptor,
    req: &ModelRequest,
    reply: RawReply,
    batch: bool,
) -> Result<ModelResult, ModelError> {
    let cost = desc.cost(&reply.usage, batch);
    let output = output::finish(reply.text, reply.stop, req.schema.as_ref()).map_err(|mut e| {
        e.rate_limit = reply.rate_limit.map(Box::new);
        e.with_spend(reply.usage, cost)
    })?;
    Ok(ModelResult {
        output,
        stop: reply.stop,
        usage: reply.usage,
        cost_micro_usd: cost,
        latency_ms: millis(reply.latency),
        model_key: desc.key.clone(),
        refusal_category: reply.refusal_category,
        attempts: 1,
        cached: false,
        rate_limit: reply.rate_limit,
    })
}

/// Reads a JSON number at `value[key]` as u64 (missing = 0).
pub(crate) fn u64_at(value: &serde_json::Value, key: &str) -> u64 {
    value
        .get(key)
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0)
}
