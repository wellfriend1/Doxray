//! Provider adapters (plan §5.2). Each one makes a single attempt per call
//! through the shared [`crate::http::HttpClient`]; the engine adds retries,
//! limits and budgets on top.

pub mod anthropic;
pub mod bedrock;
pub mod gemini;
pub mod http_template;
pub mod mock;
pub mod openai_compatible;
pub mod openai_responses;
pub mod openrouter_decisions;
pub mod sigv4;

pub use anthropic::{AnthropicConfig, AnthropicModel};
pub use bedrock::{BedrockConfig, BedrockModel};
pub use gemini::{GeminiConfig, GeminiModel};
pub use http_template::{HttpTemplateConfig, HttpTemplateModel, TemplateAuth, UsagePointers};
pub use mock::{MockCall, MockModel, MockOutcome, MockReply};
pub use openai_compatible::{OpenAiCompatibleConfig, OpenAiCompatibleModel};
pub use sigv4::AwsCredentials;
