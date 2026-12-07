//! The model-layer contract (docs/ocr/rust-engine-plan.md §5.1): requests,
//! results, descriptors, prices and batch handles. Every stage talks to a
//! model through these types and never through a provider's wire format.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::ratelimit::RateLimitObservation;

pub use ocr_core::routing::{Effort, ModelKey, QualityTier, Role, SpendClass, Thinking};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    Anthropic,
    OpenaiCompatible,
    Gemini,
    Bedrock,
    HttpTemplate,
    Mock,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ImageMediaType {
    #[serde(rename = "image/jpeg")]
    Jpeg,
    #[serde(rename = "image/png")]
    Png,
}

impl ImageMediaType {
    pub fn as_mime(self) -> &'static str {
        match self {
            ImageMediaType::Jpeg => "image/jpeg",
            ImageMediaType::Png => "image/png",
        }
    }
    /// Short format name used by Bedrock (`jpeg` / `png`).
    pub fn short(self) -> &'static str {
        match self {
            ImageMediaType::Jpeg => "jpeg",
            ImageMediaType::Png => "png",
        }
    }
}

/// An encoded page image or crop. Bytes are shared and never printed:
/// `Debug` shows only the size and a hash prefix.
#[derive(Clone, PartialEq, Eq)]
pub struct ImagePart {
    pub media_type: ImageMediaType,
    pub bytes: Arc<[u8]>,
    pub width: u32,
    pub height: u32,
}

impl ImagePart {
    pub fn new(
        media_type: ImageMediaType,
        bytes: impl Into<Arc<[u8]>>,
        width: u32,
        height: u32,
    ) -> Self {
        ImagePart {
            media_type,
            bytes: bytes.into(),
            width,
            height,
        }
    }
    pub fn long_edge(&self) -> u32 {
        self.width.max(self.height)
    }
    pub fn sha256(&self) -> String {
        ocr_core::sha256_hex(&self.bytes)
    }
    pub fn base64(&self) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(&self.bytes)
    }
}

impl fmt::Debug for ImagePart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let hash = self.sha256();
        write!(
            f,
            "ImagePart({}, {}x{}, {} bytes, sha256 {}…)",
            self.media_type.as_mime(),
            self.width,
            self.height,
            self.bytes.len(),
            &hash[..12]
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContentPart {
    Text(String),
    Image(ImagePart),
}

/// The JSON schema a structured-output role must satisfy.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OutputSchema {
    /// Short identifier (`[a-zA-Z0-9_-]{1,64}`), required by some providers.
    pub name: String,
    pub schema: Value,
}

/// Caching hints. `system_prompt` marks the system prompt for provider-side
/// prompt caching; `response_cache` allows the engine's response cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheHints {
    pub system_prompt: bool,
    pub response_cache: bool,
}

impl Default for CacheHints {
    fn default() -> Self {
        CacheHints {
            system_prompt: true,
            response_cache: true,
        }
    }
}

/// One model call. Page content goes only in `content`, never in `system`
/// (plan §10: documents are data, never instructions).
#[derive(Clone, Debug, PartialEq)]
pub struct ModelRequest {
    pub role: Role,
    pub system: String,
    /// `OcrPromptVersion` id of `system` (and of any fixed user text).
    pub prompt_version: String,
    pub content: Vec<ContentPart>,
    pub schema: Option<OutputSchema>,
    pub max_output_tokens: u32,
    pub effort: Effort,
    pub thinking: Thinking,
    pub cache: CacheHints,
}

impl ModelRequest {
    pub fn new(role: Role, system: impl Into<String>, prompt_version: impl Into<String>) -> Self {
        ModelRequest {
            role,
            system: system.into(),
            prompt_version: prompt_version.into(),
            content: Vec::new(),
            schema: None,
            max_output_tokens: 4_000,
            effort: Effort::Low,
            thinking: Thinking::Off,
            cache: CacheHints::default(),
        }
    }

    pub fn text(mut self, text: impl Into<String>) -> Self {
        self.content.push(ContentPart::Text(text.into()));
        self
    }

    pub fn image(mut self, image: ImagePart) -> Self {
        self.content.push(ContentPart::Image(image));
        self
    }

    pub fn with_schema(mut self, name: impl Into<String>, schema: Value) -> Self {
        self.schema = Some(OutputSchema {
            name: name.into(),
            schema,
        });
        self
    }

    pub fn images(&self) -> impl Iterator<Item = &ImagePart> {
        self.content.iter().filter_map(|p| match p {
            ContentPart::Image(i) => Some(i),
            ContentPart::Text(_) => None,
        })
    }

    /// All text parts joined by blank lines.
    pub fn joined_text(&self) -> String {
        self.content
            .iter()
            .filter_map(|p| match p {
                ContentPart::Text(t) => Some(t.as_str()),
                ContentPart::Image(_) => None,
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// Deterministic bytes that identify the request: images appear as their
    /// SHA-256, so the bytes are small and safe to hash or store.
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let content: Vec<Value> = self
            .content
            .iter()
            .map(|p| match p {
                ContentPart::Text(t) => json!({"text": t}),
                ContentPart::Image(i) => json!({
                    "image": {"media_type": i.media_type.as_mime(), "sha256": i.sha256(), "w": i.width, "h": i.height}
                }),
            })
            .collect();
        let value = json!({
            "role": self.role,
            "system": self.system,
            "prompt_version": self.prompt_version,
            "content": content,
            "schema": self.schema.as_ref().map(|s| json!({"name": s.name, "schema": s.schema})),
            "max_output_tokens": self.max_output_tokens,
            "effort": self.effort,
            "thinking": self.thinking,
        });
        serde_json::to_vec(&value).unwrap_or_default()
    }

    /// Lowercase hex SHA-256 of [`Self::canonical_bytes`].
    pub fn hash(&self) -> String {
        ocr_core::sha256_hex(&self.canonical_bytes())
    }

    /// Rough input-token estimate used for rate-limit reservations and the
    /// cost guard before a call: about four characters per token, and
    /// `w * h / 750` per image (the Claude vision sizing rule, a fair upper
    /// estimate for other providers too).
    pub fn estimate_input_tokens(&self) -> u64 {
        let chars = self.system.chars().count() + self.joined_text().chars().count();
        let text = (chars as u64).div_ceil(4);
        let images: u64 = self
            .images()
            .map(|i| (u64::from(i.width) * u64::from(i.height)).div_ceil(750))
            .sum();
        text + images + 16
    }
}

/// The model's answer: free text (Page Markdown) or a schema-checked value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "value")]
pub enum ModelOutput {
    Text(String),
    Json(Value),
}

impl ModelOutput {
    pub fn as_text(&self) -> Option<&str> {
        match self {
            ModelOutput::Text(t) => Some(t),
            ModelOutput::Json(_) => None,
        }
    }
    pub fn as_json(&self) -> Option<&Value> {
        match self {
            ModelOutput::Json(v) => Some(v),
            ModelOutput::Text(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopKind {
    Complete,
    Truncated,
    Refused,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
}

impl TokenUsage {
    /// Every prompt token, cached or not: what the price tier is chosen by.
    pub fn prompt_tokens(&self) -> u64 {
        self.input_tokens + self.cache_read_tokens + self.cache_write_tokens
    }
    pub fn add(&mut self, other: &TokenUsage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cache_read_tokens += other.cache_read_tokens;
        self.cache_write_tokens += other.cache_write_tokens;
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelResult {
    pub output: ModelOutput,
    pub stop: StopKind,
    /// Billed usage. When the engine retried, this is the sum over attempts.
    pub usage: TokenUsage,
    /// From the descriptor's price table; internal only.
    pub cost_micro_usd: u64,
    pub latency_ms: u64,
    pub model_key: ModelKey,
    /// Provider refusal category when `stop == Refused`, if one was given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal_category: Option<String>,
    /// Attempts the engine made (1 when no retry was needed).
    #[serde(default = "one")]
    pub attempts: u32,
    /// True when served from the response cache (then the call cost nothing).
    #[serde(default)]
    pub cached: bool,
    /// Rate-limit headers seen on the response; consumed by the scheduler.
    #[serde(skip)]
    pub rate_limit: Option<RateLimitObservation>,
}

fn one() -> u32 {
    1
}

/// How a provider enforces output shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StructuredOutput {
    NativeJsonSchema,
    JsonMode,
    PromptOnly,
}

/// One price band, in micro-USD per million tokens. The band applies to the
/// whole call when its prompt size (all input tokens, cached or not) is at
/// most `up_to_prompt_tokens` (`None` = no upper bound).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PriceTier {
    pub up_to_prompt_tokens: Option<u64>,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PriceMicroUsd {
    /// Ordered by `up_to_prompt_tokens`, last one unbounded.
    pub tiers: Vec<PriceTier>,
    /// Percentage of the normal price charged on the batch path (50 = half).
    pub batch_percent: u32,
}

impl PriceMicroUsd {
    pub fn tier_for(&self, prompt_tokens: u64) -> Option<&PriceTier> {
        self.tiers
            .iter()
            .find(|t| {
                t.up_to_prompt_tokens
                    .is_none_or(|limit| prompt_tokens <= limit)
            })
            .or(self.tiers.last())
    }

    /// Cost of one call in micro-USD, rounded up.
    pub fn cost(&self, usage: &TokenUsage, batch: bool) -> u64 {
        let Some(tier) = self.tier_for(usage.prompt_tokens()) else {
            return 0;
        };
        let micro_mtok: u128 = u128::from(usage.input_tokens) * u128::from(tier.input)
            + u128::from(usage.output_tokens) * u128::from(tier.output)
            + u128::from(usage.cache_read_tokens) * u128::from(tier.cache_read)
            + u128::from(usage.cache_write_tokens) * u128::from(tier.cache_write);
        let percent = if batch {
            u128::from(self.batch_percent)
        } else {
            100
        };
        let scaled = micro_mtok * percent;
        let divisor = 1_000_000u128 * 100;
        u64::try_from(scaled.div_ceil(divisor)).unwrap_or(u64::MAX)
    }

    /// Worst-case cost for a call: `input` prompt tokens and `max_output` output tokens.
    pub fn estimate(&self, input: u64, max_output: u64) -> u64 {
        self.cost(
            &TokenUsage {
                input_tokens: input,
                output_tokens: max_output,
                ..TokenUsage::default()
            },
            false,
        )
    }
}

/// Provider limits for one model, as configured (and later learned from headers).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RateLimits {
    pub requests_per_minute: u64,
    pub input_tokens_per_minute: u64,
    pub output_tokens_per_minute: u64,
    pub max_concurrency: u32,
}

/// Whether and when thinking can be turned off.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "max_effort")]
pub enum ThinkingControl {
    /// The model does not think; `Thinking::Adaptive` is ignored.
    None,
    /// Thinking is always on; routes asking for `off` are invalid.
    AlwaysOn,
    /// Thinking can be disabled (`{"type":"disabled"}`) only at this effort
    /// or below.
    DisableUpTo(Effort),
    /// Thinking is turned off with `{"type":"between_tools"}` (the model
    /// refuses `disabled`), only at this effort or below.
    BetweenToolsUpTo(Effort),
}

impl ThinkingControl {
    /// Whether the model can run a step with thinking off at all.
    pub fn can_turn_off(self) -> bool {
        !matches!(self, ThinkingControl::AlwaysOn)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelDescriptor {
    pub key: ModelKey,
    pub provider: ProviderKind,
    /// The provider's model id on the wire (from the AI model registry).
    pub provider_model: String,
    pub max_image_long_edge: u32,
    pub max_images_per_request: u32,
    pub max_image_bytes: u64,
    pub structured_output: StructuredOutput,
    pub native_pdf: bool,
    pub prompt_caching: bool,
    pub batch: bool,
    pub supports_effort: bool,
    pub thinking: ThinkingControl,
    pub context_tokens: u64,
    pub max_output_tokens: u32,
    pub price: PriceMicroUsd,
    pub limits: RateLimits,
}

impl ModelDescriptor {
    /// A neutral descriptor for adapters configured at runtime; callers
    /// override the fields that matter.
    pub fn generic(
        key: impl Into<String>,
        provider: ProviderKind,
        provider_model: impl Into<String>,
    ) -> Self {
        ModelDescriptor {
            key: ModelKey::new(key),
            provider,
            provider_model: provider_model.into(),
            max_image_long_edge: 1568,
            max_images_per_request: 16,
            max_image_bytes: 5 * 1024 * 1024,
            structured_output: StructuredOutput::PromptOnly,
            native_pdf: false,
            prompt_caching: false,
            batch: false,
            supports_effort: false,
            thinking: ThinkingControl::None,
            context_tokens: 128_000,
            max_output_tokens: 8_192,
            price: PriceMicroUsd {
                tiers: vec![PriceTier {
                    up_to_prompt_tokens: None,
                    input: 0,
                    output: 0,
                    cache_read: 0,
                    cache_write: 0,
                }],
                batch_percent: 100,
            },
            limits: RateLimits {
                requests_per_minute: 60,
                input_tokens_per_minute: 100_000,
                output_tokens_per_minute: 20_000,
                max_concurrency: 4,
            },
        }
    }

    pub fn cost(&self, usage: &TokenUsage, batch: bool) -> u64 {
        self.price.cost(usage, batch)
    }
}

pub type CustomId = String;

/// A submitted provider batch. Serializable so the worker can persist it and
/// resume polling after a restart. `schemas` keeps the output schema of each
/// structured request, so results are checked when they arrive.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BatchHandle {
    pub id: String,
    pub provider: ProviderKind,
    pub model_key: ModelKey,
    pub submitted: Vec<CustomId>,
    #[serde(default)]
    pub schemas: BTreeMap<CustomId, Value>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchCounts {
    pub processing: u64,
    pub succeeded: u64,
    pub errored: u64,
    pub canceled: u64,
    pub expired: u64,
}

#[derive(Debug)]
pub struct BatchItem {
    pub custom_id: CustomId,
    pub outcome: Result<ModelResult, crate::ModelError>,
}

#[derive(Debug)]
pub enum BatchPoll {
    InProgress(BatchCounts),
    /// Results keyed by custom id; the provider's order is not kept.
    Ended(BTreeMap<CustomId, Result<ModelResult, crate::ModelError>>),
}

/// Bounds the latency field.
pub(crate) fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn haiku_price_moves_the_whole_call_to_the_upper_tier_above_100k() {
        let d = ModelDescriptor::claude_haiku_5_5();
        let small = TokenUsage {
            input_tokens: 100_000,
            output_tokens: 1_000,
            ..Default::default()
        };
        // 100_000 * 0.10 / 1e6 USD = 0.01 USD = 10_000 micro; 1_000 * 0.50 / 1e6 = 500 micro.
        assert_eq!(d.cost(&small, false), 10_500);
        let large = TokenUsage {
            input_tokens: 100_001,
            output_tokens: 1_000,
            ..Default::default()
        };
        assert_eq!(d.cost(&large, false), 50_001 + 2_500);
        // Cached prompt tokens count toward the tier.
        let cached = TokenUsage {
            input_tokens: 1_000,
            cache_read_tokens: 100_000,
            output_tokens: 0,
            cache_write_tokens: 0,
        };
        assert_eq!(
            d.price.tier_for(cached.prompt_tokens()).unwrap().input,
            500_000
        );
        assert_eq!(d.cost(&small, true), 5_250);
    }

    #[test]
    fn cost_rounds_up_to_a_whole_micro_usd() {
        let d = ModelDescriptor::claude_haiku_5_5();
        assert_eq!(
            d.cost(
                &TokenUsage {
                    input_tokens: 1,
                    ..Default::default()
                },
                false
            ),
            1
        );
        assert_eq!(d.cost(&TokenUsage::default(), false), 0);
    }

    #[test]
    fn image_debug_never_prints_bytes() {
        let img = ImagePart::new(ImageMediaType::Png, vec![1u8, 2, 3, 4], 10, 20);
        let shown = format!("{img:?}");
        assert!(shown.contains("4 bytes") && shown.contains("10x20"));
        let req = ModelRequest::new(Role::Transcribe, "sys", "v1").image(img);
        assert!(!format!("{req:?}").contains("[1, 2, 3, 4]"));
    }

    #[test]
    fn request_hash_is_stable_and_sensitive_to_content() {
        let a = ModelRequest::new(Role::Transcribe, "sys", "v1").text("hello");
        let b = ModelRequest::new(Role::Transcribe, "sys", "v1").text("hello");
        let c = ModelRequest::new(Role::Transcribe, "sys", "v1").text("hellp");
        assert_eq!(a.hash(), b.hash());
        assert_ne!(a.hash(), c.hash());
        let d = ModelRequest::new(Role::Transcribe, "sys", "v2").text("hello");
        assert_ne!(a.hash(), d.hash());
    }
}
