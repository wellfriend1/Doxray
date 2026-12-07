//! The OCR error envelope (architecture §13.4):
//!
//! ```json
//! { "error": { "code": "insufficient_pages", "message": "…", "request_id": "…", "pages_needed": 12, "pages_available": 3 } }
//! ```
//!
//! Engine and page codes are the strings of [`ocr_core::OcrErrorCode`]; the
//! API-only codes (keys, balance, idempotency, rate limits) are [`ApiCode`]'s
//! own. No code or message ever names a model or provider.

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use ocr_core::OcrErrorCode;
use serde_json::{Map, Value, json};

/// Every public error code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApiCode {
    /// A file, page or engine failure from the shared catalogue.
    Engine(OcrErrorCode),
    InvalidRequest,
    InvalidApiKey,
    Forbidden,
    InsufficientPages,
    AccountRestricted,
    JobNotFound,
    NotFound,
    IdempotencyConflict,
    ResultNotReady,
    ResultExpired,
    /// A custom schema (or template) the extractor cannot use (architecture §9.4).
    SchemaInvalid,
    RateLimited,
    EngineBusy,
    /// Page purchases are not set up on this server (no payment key or product).
    BillingNotConfigured,
    /// The payment provider could not be reached or refused the checkout.
    PaymentProviderUnavailable,
    /// A browser plan is already active (or waiting for its first payment).
    PlanAlreadyActive,
    /// A browser job before the OCR AI-processing agreement in force was
    /// accepted (architecture §14.4, [`crate::consent`]).
    ConsentRequired,
    /// A guest's job that is not free (§3.9): over 15 pages, or the guest's
    /// or its network's free runs used; a guest has no other way to pay.
    SignUpRequired,
    /// A guest's job without a passed human check (§3.9).
    HumanCheckRequired,
    /// QF-3240: the account's credits do not cover the job's OCR price.
    InsufficientCredits,
    /// QF-3240: OCR plans and page packs are no longer sold.
    ProductWithdrawn,
    /// The account has not accepted (or withdrew) the AI processing
    /// agreement of the Terms of Service and Privacy Policy: the same code
    /// and status as the tools service's AI-mode gate (QF-2591).
    AiProcessingNotEnabled,
}

impl ApiCode {
    pub fn as_str(self) -> &'static str {
        match self {
            ApiCode::Engine(code) => code.as_str(),
            ApiCode::InvalidRequest => "invalid_request",
            ApiCode::InvalidApiKey => "invalid_api_key",
            ApiCode::Forbidden => "forbidden",
            ApiCode::InsufficientPages => "insufficient_pages",
            ApiCode::AccountRestricted => "account_restricted",
            ApiCode::JobNotFound => "job_not_found",
            ApiCode::NotFound => "not_found",
            ApiCode::IdempotencyConflict => "idempotency_conflict",
            ApiCode::ResultNotReady => "result_not_ready",
            ApiCode::ResultExpired => "result_expired",
            ApiCode::SchemaInvalid => "schema_invalid",
            ApiCode::RateLimited => "rate_limited",
            ApiCode::EngineBusy => "engine_busy",
            ApiCode::BillingNotConfigured => "billing_not_configured",
            ApiCode::PaymentProviderUnavailable => "payment_provider_unavailable",
            ApiCode::PlanAlreadyActive => "plan_already_active",
            ApiCode::ConsentRequired => "consent_required",
            ApiCode::SignUpRequired => "sign_up_required",
            ApiCode::HumanCheckRequired => "human_check_required",
            ApiCode::InsufficientCredits => "insufficient_credits",
            ApiCode::ProductWithdrawn => "ocr_product_withdrawn",
            ApiCode::AiProcessingNotEnabled => "AI_PROCESSING_NOT_ENABLED",
        }
    }

    pub fn status(self) -> StatusCode {
        match self {
            ApiCode::Engine(code) => engine_status(code),
            ApiCode::InvalidRequest => StatusCode::BAD_REQUEST,
            ApiCode::InvalidApiKey => StatusCode::UNAUTHORIZED,
            ApiCode::Forbidden | ApiCode::AiProcessingNotEnabled => StatusCode::FORBIDDEN,
            ApiCode::InsufficientPages
            | ApiCode::AccountRestricted
            | ApiCode::SignUpRequired
            | ApiCode::InsufficientCredits => StatusCode::PAYMENT_REQUIRED,
            ApiCode::ProductWithdrawn => StatusCode::GONE,
            ApiCode::HumanCheckRequired => StatusCode::FORBIDDEN,
            ApiCode::JobNotFound | ApiCode::NotFound => StatusCode::NOT_FOUND,
            ApiCode::IdempotencyConflict
            | ApiCode::ResultNotReady
            | ApiCode::PlanAlreadyActive
            | ApiCode::ConsentRequired => StatusCode::CONFLICT,
            ApiCode::ResultExpired => StatusCode::GONE,
            ApiCode::SchemaInvalid => StatusCode::UNPROCESSABLE_ENTITY,
            ApiCode::RateLimited => StatusCode::TOO_MANY_REQUESTS,
            ApiCode::EngineBusy | ApiCode::BillingNotConfigured => StatusCode::SERVICE_UNAVAILABLE,
            ApiCode::PaymentProviderUnavailable => StatusCode::BAD_GATEWAY,
        }
    }

    fn default_message(self) -> &'static str {
        match self {
            ApiCode::Engine(code) => engine_message(code),
            ApiCode::InvalidRequest => "The request is not valid.",
            ApiCode::InvalidApiKey => "The API key is missing, wrong or revoked.",
            ApiCode::Forbidden => "This key or session cannot do that.",
            ApiCode::InsufficientPages => "Your balance does not cover this job.",
            ApiCode::AccountRestricted => "Your balance is negative. Add credits to continue.",
            ApiCode::JobNotFound => "This job could not be found.",
            ApiCode::NotFound => "The requested item could not be found.",
            ApiCode::IdempotencyConflict => {
                "This Idempotency-Key was used with a different request."
            }
            ApiCode::ResultNotReady => "The job has not finished yet.",
            ApiCode::ResultExpired => "These results have expired and were deleted. Run OCR again.",
            ApiCode::SchemaInvalid => "The schema cannot be used.",
            ApiCode::RateLimited => "Too many requests. Try again shortly.",
            ApiCode::EngineBusy => "OCR is busy right now. Try again shortly.",
            ApiCode::BillingNotConfigured => "Buying pages is not available yet.",
            ApiCode::PaymentProviderUnavailable => {
                "The payment page could not be opened; nothing was charged. Retry shortly."
            }
            ApiCode::PlanAlreadyActive => "A browser plan is already active on this account.",
            ApiCode::ConsentRequired => {
                "Accept the Wellfriend OCR processing agreement in the browser before starting a job."
            }
            ApiCode::SignUpRequired => "This job needs an account. Sign up for free to run it.",
            ApiCode::HumanCheckRequired => "Complete the security check and try again.",
            ApiCode::InsufficientCredits => {
                "Not enough credits for this job. OCR is billed in credits from your plan, like every tool."
            }
            ApiCode::ProductWithdrawn => {
                "OCR has no plan or page pack: it is billed in credits from your plan, like every tool."
            }
            ApiCode::AiProcessingNotEnabled => {
                "OCR runs in AI mode. Accept the updated Terms of Service and Privacy Policy, which include AI processing, at /legal/accept to use OCR."
            }
        }
    }
}

/// HTTP status of an engine or file code.
pub fn engine_status(code: OcrErrorCode) -> StatusCode {
    match code {
        OcrErrorCode::UnsupportedFileType
        | OcrErrorCode::FileEncrypted
        | OcrErrorCode::FileCorrupt
        | OcrErrorCode::ArchiveRejected => StatusCode::BAD_REQUEST,
        OcrErrorCode::FileTooLarge | OcrErrorCode::TooManyPages | OcrErrorCode::ImageTooLarge => {
            StatusCode::PAYLOAD_TOO_LARGE
        }
        OcrErrorCode::ContentRefused => StatusCode::UNPROCESSABLE_ENTITY,
        OcrErrorCode::CostLimitReached => StatusCode::PAYMENT_REQUIRED,
        OcrErrorCode::EngineUnavailable | OcrErrorCode::EngineTimeout => {
            StatusCode::SERVICE_UNAVAILABLE
        }
        OcrErrorCode::EngineOutputInvalid | OcrErrorCode::InternalError => {
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}

fn engine_message(code: OcrErrorCode) -> &'static str {
    match code {
        OcrErrorCode::UnsupportedFileType => "This file type is not supported.",
        OcrErrorCode::FileTooLarge => "The file is too large.",
        OcrErrorCode::TooManyPages => "The file has too many pages.",
        OcrErrorCode::FileEncrypted => "The file needs a password, or the password is wrong.",
        OcrErrorCode::FileCorrupt => "The file could not be read.",
        OcrErrorCode::ArchiveRejected => "The archive was rejected.",
        OcrErrorCode::ImageTooLarge => "An image in the file is too large.",
        OcrErrorCode::ContentRefused => "The content could not be processed.",
        OcrErrorCode::EngineUnavailable => "OCR is temporarily unavailable. Try again later.",
        OcrErrorCode::EngineTimeout => "OCR took too long on this file. Try again later.",
        OcrErrorCode::EngineOutputInvalid => "OCR could not produce a result for this file.",
        OcrErrorCode::CostLimitReached => "The job reached its processing limit.",
        OcrErrorCode::InternalError => "The request could not be completed. Try again.",
    }
}

/// An error answered in the OCR envelope.
#[derive(Debug, Clone)]
pub struct OcrApiError {
    pub code: ApiCode,
    pub message: String,
    /// Extra envelope fields (boxed: keeps every `Result` small).
    pub extra: Box<Map<String, Value>>,
    pub retry_after: Option<u64>,
    /// Internal detail for the log; never sent.
    pub detail: Option<String>,
}

pub type ApiResult<T> = Result<T, OcrApiError>;

impl OcrApiError {
    pub fn new(code: ApiCode) -> Self {
        OcrApiError {
            code,
            message: code.default_message().to_owned(),
            extra: Box::default(),
            retry_after: None,
            detail: None,
        }
    }

    pub fn message(mut self, message: impl Into<String>) -> Self {
        self.message = message.into();
        self
    }

    pub fn with(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.extra.insert(key.to_owned(), value.into());
        self
    }

    pub fn detail(mut self, detail: impl std::fmt::Display) -> Self {
        self.detail = Some(detail.to_string());
        self
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        OcrApiError::new(ApiCode::InvalidRequest).message(message)
    }

    pub fn internal(detail: impl std::fmt::Display) -> Self {
        OcrApiError::new(ApiCode::Engine(OcrErrorCode::InternalError)).detail(detail)
    }

    pub fn status(&self) -> StatusCode {
        self.code.status()
    }

    /// The envelope body, with `request_id` when one is known.
    pub fn body(&self, request_id: Option<&str>) -> Value {
        let mut error = Map::new();
        error.insert("code".into(), json!(self.code.as_str()));
        error.insert("message".into(), json!(self.message));
        if let Some(id) = request_id {
            error.insert("request_id".into(), json!(id));
        }
        if let Some(seconds) = self.retry_after {
            error.insert("retry_after".into(), json!(seconds));
        }
        for (key, value) in self.extra.iter() {
            error.insert(key.clone(), value.clone());
        }
        json!({ "error": error })
    }

    pub fn into_response_with(self, request_id: Option<&str>) -> Response {
        if self.status().is_server_error() {
            tracing::error!(
                code = self.code.as_str(),
                detail = self.detail.as_deref().unwrap_or(""),
                "ocr api error"
            );
        }
        let mut response = (self.status(), axum::Json(self.body(request_id))).into_response();
        let headers = response.headers_mut();
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        if let Some(seconds) = self.retry_after {
            headers.insert(header::RETRY_AFTER, HeaderValue::from(seconds));
        }
        response
    }
}

impl IntoResponse for OcrApiError {
    fn into_response(self) -> Response {
        self.into_response_with(None)
    }
}

impl From<sqlx::Error> for OcrApiError {
    fn from(error: sqlx::Error) -> Self {
        OcrApiError::internal(format!("database: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_envelope_carries_code_message_request_id_and_extras() {
        let error = OcrApiError::new(ApiCode::InsufficientPages)
            .with("pages_needed", 12)
            .with("pages_available", 3);
        let body = error.body(Some("req_1"));
        assert_eq!(body["error"]["code"], "insufficient_pages");
        assert_eq!(body["error"]["request_id"], "req_1");
        assert_eq!(body["error"]["pages_needed"], 12);
        assert_eq!(error.status(), StatusCode::PAYMENT_REQUIRED);
    }

    #[test]
    fn engine_codes_use_the_shared_catalogue_strings() {
        for code in [
            OcrErrorCode::UnsupportedFileType,
            OcrErrorCode::FileEncrypted,
            OcrErrorCode::FileTooLarge,
        ] {
            assert_eq!(ApiCode::Engine(code).as_str(), code.as_str());
        }
        assert_eq!(
            ApiCode::Engine(OcrErrorCode::FileTooLarge).status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
        assert_eq!(ApiCode::RateLimited.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(ApiCode::ResultExpired.status(), StatusCode::GONE);
    }

    #[test]
    fn rate_limited_sets_retry_after() {
        let mut error = OcrApiError::new(ApiCode::RateLimited);
        error.retry_after = Some(7);
        assert_eq!(error.body(None)["error"]["retry_after"], 7);
        let response = error.into_response();
        assert_eq!(response.headers()[header::RETRY_AFTER], "7");
    }

    #[test]
    fn no_message_names_a_vendor() {
        let all = [
            ApiCode::InvalidRequest,
            ApiCode::InvalidApiKey,
            ApiCode::Forbidden,
            ApiCode::InsufficientPages,
            ApiCode::AccountRestricted,
            ApiCode::JobNotFound,
            ApiCode::NotFound,
            ApiCode::IdempotencyConflict,
            ApiCode::ResultNotReady,
            ApiCode::ResultExpired,
            ApiCode::RateLimited,
            ApiCode::EngineBusy,
            ApiCode::BillingNotConfigured,
            ApiCode::PaymentProviderUnavailable,
            ApiCode::PlanAlreadyActive,
            ApiCode::ConsentRequired,
            ApiCode::SignUpRequired,
            ApiCode::HumanCheckRequired,
            ApiCode::InsufficientCredits,
            ApiCode::ProductWithdrawn,
            ApiCode::Engine(OcrErrorCode::EngineUnavailable),
            ApiCode::Engine(OcrErrorCode::EngineOutputInvalid),
        ];
        for code in all {
            let text = format!("{} {}", code.as_str(), code.default_message()).to_lowercase();
            for vendor in crate::FORBIDDEN_NAMES {
                assert!(!text.contains(vendor), "{text}");
            }
        }
    }
}
