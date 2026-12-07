//! Rust expression of `src/lib/errors/{registry,respond}.ts`.
//!
//! Every refusal uses the shared registry (`shared/error-codes.json`), the
//! same flat or developer body, `Cache-Control: no-store` and the
//! `X-Wellfriend-Reference-Id` header. Internal causes are logged, never
//! returned to the client.

use std::collections::HashMap;
use std::sync::OnceLock;

use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Map, Value, json};

pub const ERROR_REFERENCE_HEADER: &str = "X-Wellfriend-Reference-Id";

const REGISTRY_JSON: &str = include_str!("../../../../../shared/error-codes.json");
const RESERVED_FIELDS: [&str; 8] = [
    "code",
    "message",
    "correlationId",
    "referenceId",
    "retryable",
    "suggestedAction",
    "error",
    "ok",
];

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorDefinition {
    pub code: String,
    pub http_status: u16,
    pub safe_message: String,
    pub retryable: bool,
    pub log_level: String,
    pub category: String,
}

#[derive(Deserialize)]
struct Registry {
    entries: Vec<ErrorDefinition>,
}

fn registry() -> &'static HashMap<String, ErrorDefinition> {
    static REGISTRY: OnceLock<HashMap<String, ErrorDefinition>> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let parsed: Registry =
            serde_json::from_str(REGISTRY_JSON).expect("shared/error-codes.json must parse");
        parsed
            .entries
            .into_iter()
            .map(|entry| (entry.code.clone(), entry))
            .collect()
    })
}

pub fn definition(code: &str) -> Option<&'static ErrorDefinition> {
    registry().get(code)
}

/// `genericErrorCodeForStatus` from the TypeScript registry.
pub fn generic_code_for_status(status: u16) -> &'static str {
    match status {
        402 => "PAYMENT_REQUIRED",
        401 => "AUTH_REQUIRED",
        403 => "FORBIDDEN",
        404 => "NOT_FOUND",
        405 => "METHOD_NOT_ALLOWED",
        409 => "CONFLICT",
        410 => "GONE",
        413 => "PAYLOAD_TOO_LARGE",
        415 => "UNSUPPORTED_MEDIA_TYPE",
        428 => "PRECONDITION_REQUIRED",
        429 => "RATE_LIMITED",
        502 => "UPSTREAM_SERVICE_ERROR",
        503 => "SERVICE_UNAVAILABLE",
        s if s >= 500 => "INTERNAL_ERROR",
        400 => "BAD_REQUEST",
        _ => "VALIDATION_ERROR",
    }
}

/// `resolveErrorDefinition`: a known code wins unless its status disagrees
/// with the hint, in which case the generic code for the hinted status is used.
pub fn resolve(code: &str, status_hint: Option<u16>) -> (&'static ErrorDefinition, bool) {
    if let Some(known) = definition(code)
        && status_hint.is_none_or(|hint| hint == known.http_status)
    {
        return (known, false);
    }
    let status = status_hint
        .or_else(|| definition(code).map(|known| known.http_status))
        .unwrap_or(500);
    let fallback = definition(generic_code_for_status(status))
        .expect("the error registry must contain every generic fallback code");
    (fallback, !code.is_empty())
}

fn reference_pattern(value: &str) -> bool {
    (8..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `errorReferenceId`: the caller's reference (or request id) when it is
/// well formed, otherwise a fresh UUID.
pub fn reference_id(headers: &HeaderMap) -> String {
    let candidate = headers
        .get(ERROR_REFERENCE_HEADER)
        .or_else(|| headers.get("X-Request-Id"))
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .unwrap_or("");
    if reference_pattern(candidate) {
        candidate.to_owned()
    } else {
        uuid::Uuid::new_v4().to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    Flat,
    Developer,
}

/// A typed refusal. It renders exactly like `respondWithError`.
///
/// QF-5885: the fields live behind one box, so `Result<T, ApiError>` stays a
/// pointer wide on its error side (clippy `result_large_err`: the fields
/// alone are over 200 bytes, and every route returns this type). Fields are
/// read and written through `Deref`/`DerefMut` exactly as before.
pub struct ApiError(Box<ApiErrorFields>);

/// The fields of an [`ApiError`].
#[derive(Debug)]
pub struct ApiErrorFields {
    pub code: String,
    pub status_hint: Option<u16>,
    pub reference_id: String,
    pub suggested_action: Option<String>,
    pub extra: Map<String, Value>,
    pub profile: Profile,
    pub context: Option<&'static str>,
    pub cause: Option<String>,
    pub headers: Vec<(header::HeaderName, HeaderValue)>,
}

impl std::ops::Deref for ApiError {
    type Target = ApiErrorFields;
    fn deref(&self) -> &ApiErrorFields {
        &self.0
    }
}

impl std::ops::DerefMut for ApiError {
    fn deref_mut(&mut self) -> &mut ApiErrorFields {
        &mut self.0
    }
}

impl std::fmt::Debug for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl ApiError {
    pub fn new(code: impl Into<String>, reference_id: impl Into<String>) -> Self {
        Self(Box::new(ApiErrorFields {
            code: code.into(),
            status_hint: None,
            reference_id: reference_id.into(),
            suggested_action: None,
            extra: Map::new(),
            profile: Profile::Flat,
            context: None,
            cause: None,
            headers: Vec::new(),
        }))
    }

    /// The fields, moved out of the box.
    pub fn into_fields(self) -> ApiErrorFields {
        *self.0
    }

    /// `respondWithLegacyError(legacyBody, { status }, { referenceId })`: the
    /// code, suggested action and extra fields of a legacy `{ error, code }`
    /// body. A nested `error` object answers with the developer profile; a
    /// 5xx without an explicit cause logs the legacy message as its cause.
    pub fn legacy(reference_id: impl Into<String>, body: &Value, status: Option<u16>) -> Self {
        let flat = body.as_object();
        let nested = flat
            .and_then(|map| map.get("error"))
            .and_then(Value::as_object);
        let text = |key: &str| {
            nested
                .and_then(|map| map.get(key))
                .and_then(Value::as_str)
                .or_else(|| flat.and_then(|map| map.get(key)).and_then(Value::as_str))
        };
        let code = text("code").unwrap_or_default().to_owned();
        let message = nested
            .and_then(|map| map.get("message"))
            .and_then(Value::as_str)
            .or_else(|| {
                flat.and_then(|map| map.get("message"))
                    .and_then(Value::as_str)
            })
            .or_else(|| {
                flat.and_then(|map| map.get("error"))
                    .and_then(Value::as_str)
            })
            .unwrap_or_default()
            .to_owned();
        let mut error = Self::new(code, reference_id);
        error.status_hint = status;
        if let Some(action) = text("suggestedAction") {
            error.suggested_action = Some(action.to_owned());
        }
        if nested.is_some() {
            error.profile = Profile::Developer;
        }
        for (key, value) in nested.or(flat).into_iter().flatten() {
            if !RESERVED_FIELDS.contains(&key.as_str()) {
                error.extra.insert(key.clone(), value.clone());
            }
        }
        if status.is_some_and(|status| status >= 500) {
            error.cause = Some(if message.is_empty() {
                "Legacy route returned an unexpected error.".to_owned()
            } else {
                message
            });
        }
        error
    }

    pub fn status(mut self, status: u16) -> Self {
        self.status_hint = Some(status);
        self
    }

    pub fn context(mut self, context: &'static str) -> Self {
        self.context = Some(context);
        self
    }

    pub fn cause(mut self, cause: impl std::fmt::Display) -> Self {
        self.cause = Some(cause.to_string());
        self
    }

    pub fn suggested_action(mut self, action: impl Into<String>) -> Self {
        self.suggested_action = Some(action.into());
        self
    }

    pub fn extra(mut self, key: &str, value: Value) -> Self {
        if !RESERVED_FIELDS.contains(&key) {
            self.extra.insert(key.to_owned(), value);
        }
        self
    }

    pub fn developer(mut self) -> Self {
        self.profile = Profile::Developer;
        self
    }

    pub fn header(mut self, name: header::HeaderName, value: HeaderValue) -> Self {
        self.headers.push((name, value));
        self
    }

    pub fn definition(&self) -> &'static ErrorDefinition {
        resolve(&self.code, self.status_hint).0
    }

    pub fn http_status(&self) -> u16 {
        self.definition().http_status
    }

    /// The exact JSON body `respondWithError` would emit.
    pub fn body(&self) -> Value {
        let definition = self.definition();
        let suggested = safe_suggested_action(self.suggested_action.as_deref())
            .or_else(|| default_suggested_action(definition).map(str::to_owned));
        let mut error = Map::new();
        error.insert("code".into(), json!(definition.code));
        error.insert("message".into(), json!(definition.safe_message));
        error.insert("correlationId".into(), json!(self.reference_id));
        error.insert("referenceId".into(), json!(self.reference_id));
        error.insert("retryable".into(), json!(definition.retryable));
        if let Some(action) = suggested {
            error.insert("suggestedAction".into(), json!(action));
        }
        for (key, value) in &self.extra {
            error.insert(key.clone(), value.clone());
        }
        // Batch 17 (QF-3721): a route's own code that the registry does not
        // carry answers with the generic code for its status, as before, and
        // names the route's code as `reasonCode`, so the page can say why in
        // words (shared/error-messages/admin-work.json). Only a code-shaped
        // value is named; a cause never is.
        if self.profile == Profile::Flat
            && self.code != definition.code
            && is_code(&self.code)
            && !error.contains_key("reasonCode")
        {
            error.insert("reasonCode".into(), json!(self.code));
        }
        match self.profile {
            Profile::Developer => json!({ "error": Value::Object(error) }),
            Profile::Flat => {
                let mut body = Map::new();
                body.insert("ok".into(), json!(false));
                for (key, value) in error {
                    body.insert(key, value);
                }
                body.insert("error".into(), json!(definition.safe_message));
                Value::Object(body)
            }
        }
    }
}

/// `^[A-Z][A-Z0-9_]{2,63}$`: an error code, never free text.
fn is_code(value: &str) -> bool {
    (3..=64).contains(&value.len())
        && value.as_bytes()[0].is_ascii_uppercase()
        && value
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

fn safe_suggested_action(value: Option<&str>) -> Option<String> {
    let normalized = value?.split_whitespace().collect::<Vec<_>>().join(" ");
    (!normalized.is_empty() && normalized.encode_utf16().count() <= 280).then_some(normalized)
}

fn default_suggested_action(definition: &ErrorDefinition) -> Option<&'static str> {
    if definition.retryable {
        return Some("Try again. If the problem continues, give support the correlation ID.");
    }
    match definition.code.as_str() {
        "AUTH_REQUIRED" | "PRECONDITION_REQUIRED" => {
            Some("Sign in again, then retry the operation.")
        }
        "FORBIDDEN" => Some("Ask your workspace admin to check your access, or contact Support with the correlation ID."),
        "NOT_FOUND" | "GONE" => Some("Check the reference and refresh the record."),
        _ if definition.category == "validation" => {
            Some("Check the submitted values and try again.")
        }
        _ => None,
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.code, self.reference_id)
    }
}

impl std::error::Error for ApiError {}

impl IntoResponse for ApiError {
    fn into_response(mut self) -> Response {
        let (definition, drifted) = resolve(&self.code, self.status_hint);
        let level = definition.log_level.as_str();
        macro_rules! log_at {
            ($macro:ident) => {
                tracing::$macro!(
                    event = "application_error",
                    reference_id = %self.reference_id,
                    code = %definition.code,
                    requested_code = drifted.then_some(self.code.as_str()),
                    http_status = definition.http_status,
                    category = %definition.category,
                    retryable = definition.retryable,
                    context = self.context,
                    cause = self.cause.as_deref(),
                    "application_error"
                )
            };
        }
        match level {
            "error" => log_at!(error),
            "warn" => log_at!(warn),
            _ => log_at!(info),
        }
        let status = StatusCode::from_u16(definition.http_status)
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut response = (status, axum::Json(self.body())).into_response();
        // r52 (QF-3781): the error reference store reads the refusal from here
        // (`error_events::capture`), with the reason the client never sees.
        response
            .extensions_mut()
            .insert(crate::error_events::ErrorDetail {
                code: definition.code.clone(),
                reason_code: drifted.then(|| self.code.clone()).filter(|code| is_code(code)),
                message: definition.safe_message.clone(),
                reason: self.cause.clone(),
                context: self.context.map(str::to_owned),
            });
        let headers = response.headers_mut();
        for (name, value) in std::mem::take(&mut self.headers) {
            headers.append(name, value);
        }
        let keeps_no_store = headers
            .get(header::CACHE_CONTROL)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| {
                value
                    .split(',')
                    .any(|d| d.trim().eq_ignore_ascii_case("no-store"))
            });
        if !keeps_no_store {
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        }
        if let Ok(value) = HeaderValue::from_str(&self.reference_id) {
            headers.insert(ERROR_REFERENCE_HEADER, value);
        }
        response
    }
}

pub type ApiResult<T> = Result<T, ApiError>;

#[cfg(test)]
mod tests {
    use super::*;

    /// QF-5885: the error side of every route result is one pointer wide.
    #[test]
    fn api_error_is_one_box_wide() {
        assert_eq!(
            std::mem::size_of::<ApiError>(),
            std::mem::size_of::<usize>()
        );
        assert!(std::mem::size_of::<ApiResult<()>>() <= 2 * std::mem::size_of::<usize>());
        let mut error = ApiError::new("FORBIDDEN", "ref_12345678").header(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private"),
        );
        error.extra.insert("field".into(), json!(1));
        assert_eq!(error.code, "FORBIDDEN");
        let response = error.into_response();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(response.headers().get(header::CACHE_CONTROL).is_some());
    }

    #[test]
    fn known_code_keeps_its_definition() {
        let (definition, drifted) = resolve("FORBIDDEN", None);
        assert_eq!(definition.http_status, 403);
        assert!(!drifted);
    }

    #[test]
    fn mismatched_hint_falls_back_to_the_generic_code() {
        let (definition, drifted) = resolve("FORBIDDEN", Some(404));
        assert_eq!(definition.code, "NOT_FOUND");
        assert!(drifted);
    }

    #[test]
    fn unknown_code_without_hint_is_an_internal_error() {
        let (definition, drifted) = resolve("NOT_A_REGISTERED_CODE", None);
        assert_eq!(definition.code, "INTERNAL_ERROR");
        assert!(drifted);
    }

    #[test]
    fn flat_body_matches_the_typescript_order_and_alias() {
        let error = ApiError::new("FORBIDDEN", "ref_12345678")
            .extra("ok", json!(true))
            .extra("field", json!(1));
        let body = error.body();
        let keys: Vec<_> = body.as_object().unwrap().keys().cloned().collect();
        assert_eq!(
            keys,
            [
                "ok",
                "code",
                "message",
                "correlationId",
                "referenceId",
                "retryable",
                "suggestedAction",
                "field",
                "error"
            ]
        );
        assert_eq!(body["ok"], json!(false));
        assert_eq!(body["error"], body["message"]);
    }

    #[test]
    fn a_route_code_outside_the_registry_is_named_as_the_reason_code() {
        let body = ApiError::new("TICKET_MERGE_STALE", "ref_12345678")
            .status(409)
            .body();
        assert_eq!(body["code"], json!("CONFLICT"));
        assert_eq!(body["reasonCode"], json!("TICKET_MERGE_STALE"));
        let known = ApiError::new("FORBIDDEN", "ref_12345678").body();
        assert!(known.get("reasonCode").is_none());
        let text = ApiError::new("duplicate key value", "ref_12345678")
            .status(409)
            .body();
        assert!(text.get("reasonCode").is_none(), "free text is never named");
    }

    #[test]
    fn developer_body_is_nested() {
        let body = ApiError::new("NOT_FOUND", "ref_12345678")
            .developer()
            .body();
        assert_eq!(body["error"]["code"], json!("NOT_FOUND"));
        assert!(body.get("ok").is_none());
    }

    #[test]
    fn reference_id_validation() {
        let mut headers = HeaderMap::new();
        headers.insert("X-Request-Id", HeaderValue::from_static("  request_1234  "));
        assert_eq!(reference_id(&headers), "request_1234");
        headers.insert(ERROR_REFERENCE_HEADER, HeaderValue::from_static("short"));
        assert_eq!(reference_id(&headers).len(), 36);
    }
}
