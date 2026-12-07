//! Wellfriend OCR model layer (docs/ocr/rust-engine-plan.md §5): any model
//! at any stage.
//!
//! - [`VisionModel`] is the provider-neutral trait; adapters live in
//!   [`adapters`] (Anthropic, OpenAI-compatible, Gemini, Bedrock, HTTP
//!   template, mock), all on the shared HTTPS client in [`http`].
//! - [`routing::RouteTable`] maps (role, tier, tenant) to a chain of steps.
//! - [`engine::Engine`] runs steps with token buckets, AIMD concurrency, a
//!   circuit breaker, retries, the job cost guard and the response cache.
//!
//! Model keys and provider names are internal; nothing here is shown to
//! users (architecture §7.2 white-label rule).

pub mod adapters;
pub mod call_log;
pub mod deferral;
pub mod engine;
pub mod error;
pub mod fixtures;
pub mod http;
pub mod model;
pub mod output;
pub mod presets;
pub mod ratelimit;
pub mod routing;
pub mod scheduler;
pub mod secrets;
pub mod types;

/// The deterministic mock, re-exported so other crates' tests can register it
/// with [`EngineBuilder::model`] without reaching into [`adapters`] (stages
/// must call models only through [`Engine`]).
pub use adapters::mock::{MockCall, MockModel, MockOutcome, MockReply};
pub use engine::{
    CallContext, Engine, EngineBuilder, EngineConfig, RecordingSleeper, RoleOutcome, ShadowSink,
    Sleeper, TokioSleeper,
};
pub use error::{ModelError, ModelErrorKind};
pub use model::VisionModel;
pub use routing::{
    Route, RouteConfig, RouteError, RouteMode, RouteModels, RoutePlan, RouteStep, RouteTable,
    ShadowSpec,
};
pub use types::*;
