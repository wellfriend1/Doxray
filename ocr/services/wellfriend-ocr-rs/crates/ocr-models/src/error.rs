//! Model-layer errors. Every provider failure maps to one `ModelErrorKind`;
//! the kind decides retries and maps to a public OCR error code. Details are
//! internal and never contain keys or image bytes.

use std::time::Duration;

use ocr_core::OcrErrorCode;

use crate::ratelimit::RateLimitObservation;
use crate::types::TokenUsage;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ModelErrorKind {
    /// HTTP 429.
    RateLimited,
    /// HTTP 529, or an `overloaded_error` / 503.
    Overloaded,
    /// Other 5xx.
    Server,
    Timeout,
    Network,
    /// 401 / 403, or an unusable key file.
    Auth,
    /// 400 / 422: the request itself is wrong; retrying cannot help.
    BadRequest,
    NotFound,
    /// 413, or a response over the size cap.
    TooLarge,
    /// The output was not valid JSON (or not parseable at all).
    InvalidOutput,
    /// The output was JSON but failed the schema.
    SchemaMismatch,
    /// The circuit breaker is open for this model.
    CircuitOpen,
    /// The job's cost guard refused the call.
    BudgetExceeded,
    /// An image is larger than the route step or model allows.
    ImageTooLarge,
    /// The adapter or model does not support the operation.
    Unsupported,
    /// Misconfiguration: bad route, host not allowed, bad template.
    Config,
    /// The call was deferred to a provider batch (`crate::deferral`); its
    /// result comes later. Never retried or escalated.
    Deferred,
}

impl ModelErrorKind {
    /// Transient failures the engine retries with backoff.
    pub fn transient(self) -> bool {
        matches!(
            self,
            ModelErrorKind::RateLimited
                | ModelErrorKind::Overloaded
                | ModelErrorKind::Server
                | ModelErrorKind::Timeout
                | ModelErrorKind::Network
        )
    }

    /// Failures that halve the AIMD concurrency limit.
    pub fn overload_signal(self) -> bool {
        matches!(
            self,
            ModelErrorKind::RateLimited | ModelErrorKind::Overloaded
        )
    }

    /// Failures that count toward opening the circuit breaker.
    pub fn breaker_failure(self) -> bool {
        matches!(
            self,
            ModelErrorKind::Overloaded
                | ModelErrorKind::Server
                | ModelErrorKind::Timeout
                | ModelErrorKind::Network
        )
    }

    /// Output-shape failures that get one repair retry with the parse error.
    pub fn output_shape(self) -> bool {
        matches!(
            self,
            ModelErrorKind::InvalidOutput | ModelErrorKind::SchemaMismatch
        )
    }

    pub fn code(self) -> OcrErrorCode {
        match self {
            ModelErrorKind::RateLimited
            | ModelErrorKind::Overloaded
            | ModelErrorKind::Server
            | ModelErrorKind::Network
            | ModelErrorKind::Auth
            | ModelErrorKind::CircuitOpen
            | ModelErrorKind::NotFound
            | ModelErrorKind::Unsupported
            | ModelErrorKind::Config
            | ModelErrorKind::Deferred => OcrErrorCode::EngineUnavailable,
            ModelErrorKind::Timeout => OcrErrorCode::EngineTimeout,
            ModelErrorKind::InvalidOutput
            | ModelErrorKind::SchemaMismatch
            | ModelErrorKind::TooLarge => OcrErrorCode::EngineOutputInvalid,
            ModelErrorKind::BadRequest => OcrErrorCode::InternalError,
            ModelErrorKind::BudgetExceeded => OcrErrorCode::CostLimitReached,
            ModelErrorKind::ImageTooLarge => OcrErrorCode::ImageTooLarge,
        }
    }
}

#[derive(Clone, Debug, thiserror::Error)]
#[error("{kind:?}: {detail}")]
pub struct ModelError {
    pub kind: ModelErrorKind,
    /// Internal detail for logs; never shown to users.
    pub detail: String,
    pub status: Option<u16>,
    /// Server-requested wait (`retry-after` / `retry-after-ms`).
    pub retry_after: Option<Duration>,
    /// Usage billed for the failed attempt (e.g. output that failed the schema).
    pub usage: TokenUsage,
    pub cost_micro_usd: u64,
    /// Boxed to keep `Result<_, ModelError>` small.
    pub rate_limit: Option<Box<RateLimitObservation>>,
}

impl ModelError {
    pub fn new(kind: ModelErrorKind, detail: impl Into<String>) -> Self {
        ModelError {
            kind,
            detail: detail.into(),
            status: None,
            retry_after: None,
            usage: TokenUsage::default(),
            cost_micro_usd: 0,
            rate_limit: None,
        }
    }

    pub fn config(detail: impl Into<String>) -> Self {
        Self::new(ModelErrorKind::Config, detail)
    }

    pub fn unsupported(detail: impl Into<String>) -> Self {
        Self::new(ModelErrorKind::Unsupported, detail)
    }

    pub fn invalid_output(detail: impl Into<String>) -> Self {
        Self::new(ModelErrorKind::InvalidOutput, detail)
    }

    pub fn with_status(mut self, status: u16) -> Self {
        self.status = Some(status);
        self
    }

    pub fn with_spend(mut self, usage: TokenUsage, cost_micro_usd: u64) -> Self {
        self.usage = usage;
        self.cost_micro_usd = cost_micro_usd;
        self
    }

    pub fn code(&self) -> OcrErrorCode {
        self.kind.code()
    }

    pub fn transient(&self) -> bool {
        self.kind.transient()
    }
}

pub type ModelResultOf<T> = Result<T, ModelError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_map_to_public_codes_and_retry_classes() {
        assert_eq!(ModelErrorKind::Timeout.code(), OcrErrorCode::EngineTimeout);
        assert_eq!(
            ModelErrorKind::SchemaMismatch.code(),
            OcrErrorCode::EngineOutputInvalid
        );
        assert_eq!(
            ModelErrorKind::BudgetExceeded.code(),
            OcrErrorCode::CostLimitReached
        );
        assert!(
            ModelErrorKind::Overloaded.transient() && ModelErrorKind::Overloaded.overload_signal()
        );
        assert!(!ModelErrorKind::BadRequest.transient());
        assert!(!ModelErrorKind::RateLimited.breaker_failure());
        assert!(ModelErrorKind::Server.breaker_failure());
    }
}
