//! The browser-form security check (`src/backend/application/security/
//! human-check.ts`, provider adapter `src/backend/integrations/security/
//! human-check.ts`, Cloudflare Turnstile siteverify). Session 1 crates that
//! guard anonymous forms (contact, recruitment) use it as
//! `wf_auth::human_check` (a re-export); it lives in the foundation so the
//! Studio guests of the tools and of OCR (`crate::studio_guest`) are checked
//! by the same verifier sign-up uses.
//!
//! The private Admin exemption is decided by the Next.js forwarder (it alone
//! sees the edge host and proxy secret) and reaches the core as
//! [`PRIVATE_ADMIN_HEADER`], which the forwarder always overwrites.

use std::time::Duration;

use crate::{ApiError, Ctx};
use serde_json::{Value, json};

pub const HUMAN_CHECK_HEADER: &str = "x-wellfriend-human-check";
pub const PRIVATE_ADMIN_HEADER: &str = "x-wellfriend-auth-private-admin";
pub const HUMAN_CHECK_TOKEN_MAX_LENGTH: usize = 2048;
pub const MAX_AGE_SECONDS: f64 = 300.0;
const CLOCK_SKEW_SECONDS: f64 = 60.0;
const SITEVERIFY_URL: &str = "https://challenges.cloudflare.com/turnstile/v0/siteverify";
const VERIFY_TIMEOUT: Duration = Duration::from_millis(5_000);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Off,
    Monitor,
    Enforce,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub mode: Mode,
    pub site_key: Option<String>,
    pub secret_key: Option<String>,
}

fn configured(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// `humanCheckRuntimeConfig()`.
pub fn config() -> Config {
    let mode = match configured("WELLFRIEND_TURNSTILE_MODE")
        .map(|value| value.to_lowercase())
        .as_deref()
    {
        Some("monitor") => Mode::Monitor,
        Some("enforce") => Mode::Enforce,
        _ => Mode::Off,
    };
    Config {
        mode,
        site_key: configured("WELLFRIEND_TURNSTILE_SITE_KEY"),
        secret_key: configured("WELLFRIEND_TURNSTILE_SECRET_KEY"),
    }
}

/// `publicHumanCheckConfig()`.
pub fn public_config() -> Value {
    let config = config();
    match config.mode {
        Mode::Off => json!({ "siteKey": null, "mode": "off" }),
        Mode::Monitor => json!({ "siteKey": config.site_key, "mode": "monitor" }),
        Mode::Enforce => json!({ "siteKey": config.site_key, "mode": "enforce" }),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Skipped,
    Passed,
    Monitored,
    Failed(String),
    Unavailable(String),
}

enum Verified {
    Passed,
    Failed(String),
    Unavailable(String),
}

fn http() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            // RC2-5: a pooled connection belongs to the runtime that opened it.
            .pool_max_idle_per_host(0)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("HTTP client")
    })
}

/// `verifyHumanCheckWithProvider(input)`: one retry reusing the idempotency key.
async fn siteverify(
    secret: &str,
    token: &str,
    remote_ip: Option<&str>,
    idempotency_key: &str,
) -> Result<Value, String> {
    let mut last = "network-error".to_owned();
    for _ in 0..2 {
        let mut form: Vec<(&str, &str)> = vec![("secret", secret), ("response", token)];
        if let Some(ip) = remote_ip {
            form.push(("remoteip", ip));
        }
        form.push(("idempotency_key", idempotency_key));
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(form)
            .finish();
        let response = http()
            .post(SITEVERIFY_URL)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body)
            .timeout(VERIFY_TIMEOUT)
            .send()
            .await;
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                last = if error.is_timeout() {
                    "timeout".into()
                } else {
                    "network-error".into()
                };
                continue;
            }
        };
        if !response.status().is_success() {
            last = format!("http-{}", response.status().as_u16());
            continue;
        }
        let Some(payload) = response
            .bytes()
            .await
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        else {
            last = "invalid-response".into();
            continue;
        };
        if !payload.is_object() {
            last = "invalid-response".into();
            continue;
        }
        if payload.get("success") != Some(&Value::Bool(true))
            && error_codes(&payload)
                .iter()
                .any(|code| code == "internal-error")
        {
            last = "internal-error".into();
            continue;
        }
        return Ok(payload);
    }
    Err(last)
}

fn error_codes(payload: &Value) -> Vec<String> {
    payload
        .get("error-codes")
        .and_then(Value::as_array)
        .map(|codes| {
            codes
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn accepted_hostname(hostname: Option<&Value>, production: bool) -> bool {
    let Some(hostname) = hostname.and_then(Value::as_str) else {
        return false;
    };
    let normalized = hostname.to_lowercase();
    matches!(
        normalized.as_str(),
        "wellfriend.dev" | "documents.wellfriend.dev"
    ) || (!production && matches!(normalized.as_str(), "localhost" | "127.0.0.1"))
}

fn uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

async fn verify_token(ctx: &Ctx, token: &str, action: &str, secret: &str) -> Verified {
    let payload = match siteverify(secret, token, ctx.facts.client_ip.as_deref(), &uuid()).await {
        Ok(payload) => payload,
        Err(reason) => return Verified::Unavailable(reason),
    };
    if payload.get("success") != Some(&Value::Bool(true)) {
        let codes = error_codes(&payload);
        if codes
            .iter()
            .any(|code| code == "missing-input-secret" || code == "invalid-input-secret")
        {
            tracing::error!(
                problem = "verification secret rejected by provider",
                "human_check_configuration"
            );
            return Verified::Unavailable("provider-rejected-secret".into());
        }
        let joined = codes.iter().take(4).cloned().collect::<Vec<_>>().join(",");
        return Verified::Failed(if joined.is_empty() {
            "rejected".into()
        } else {
            joined
        });
    }
    if !accepted_hostname(payload.get("hostname"), ctx.facts.production) {
        return Verified::Failed("hostname-mismatch".into());
    }
    if payload.get("action").and_then(Value::as_str) != Some(action) {
        return Verified::Failed("action-mismatch".into());
    }
    let solved = payload
        .get("challenge_ts")
        .and_then(Value::as_str)
        .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok());
    let Some(solved) = solved else {
        return Verified::Failed("challenge-time-invalid".into());
    };
    let age = (chrono::Utc::now().timestamp_millis() - solved.timestamp_millis()) as f64 / 1000.0;
    if age > MAX_AGE_SECONDS {
        return Verified::Failed("challenge-stale".into());
    }
    if age < -CLOCK_SKEW_SECONDS {
        return Verified::Failed("challenge-time-invalid".into());
    }
    Verified::Passed
}

/// Whether a request skips the check: only when it is off, or for the private
/// Admin. QF-4504: a missing `Origin` header is NOT an exemption; it needs a
/// token like any browser request (scripts simply omit the header).
pub fn exempt(config: &Config, headers: &axum::http::HeaderMap) -> bool {
    config.mode == Mode::Off
        || headers
            .get(PRIVATE_ADMIN_HEADER)
            .and_then(|value| value.to_str().ok())
            == Some("1")
}

/// `evaluateHumanCheck(request, action)`.
pub async fn evaluate(ctx: &Ctx, action: &str) -> Decision {
    let config = config();
    if exempt(&config, &ctx.headers) {
        return Decision::Skipped;
    }
    let enforce = config.mode == Mode::Enforce;
    let fail = |unavailable: bool, reason: &str| {
        tracing::info!(
            action,
            outcome = if unavailable { "unavailable" } else { "failed" },
            reason,
            "human_check_outcome"
        );
        match (enforce, unavailable) {
            (true, false) => Decision::Failed(reason.to_owned()),
            (true, true) => Decision::Unavailable(reason.to_owned()),
            (false, _) => Decision::Monitored,
        }
    };
    let (Some(secret), Some(_)) = (config.secret_key.as_deref(), config.site_key.as_deref()) else {
        return fail(true, "not-configured");
    };
    let token = ctx
        .headers
        .get(HUMAN_CHECK_HEADER)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_owned();
    if token.is_empty() {
        return fail(false, "missing-token");
    }
    if token.encode_utf16().count() > HUMAN_CHECK_TOKEN_MAX_LENGTH {
        return fail(false, "oversize-token");
    }
    match verify_token(ctx, &token, action, secret).await {
        Verified::Passed => Decision::Passed,
        Verified::Failed(reason) => fail(false, &reason),
        Verified::Unavailable(reason) => fail(true, &reason),
    }
}

/// `humanCheckDenial(request, action)`: the refusal, or `None` to proceed.
pub async fn denial(ctx: &Ctx, action: &str) -> Option<ApiError> {
    match evaluate(ctx, action).await {
        Decision::Failed(_) => Some(ctx.error("HUMAN_CHECK_FAILED").context("security check")),
        Decision::Unavailable(_) => Some(
            ctx.error("HUMAN_CHECK_UNAVAILABLE")
                .context("security check")
                .header(
                    axum::http::HeaderName::from_static("retry-after"),
                    axum::http::HeaderValue::from_static("5"),
                ),
        ),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostnames() {
        assert!(accepted_hostname(
            Some(&json!("Documents.Wellfriend.dev")),
            true
        ));
        assert!(!accepted_hostname(Some(&json!("localhost")), true));
        assert!(accepted_hostname(Some(&json!("localhost")), false));
        assert!(!accepted_hostname(None, false));
    }

    /// QF-4504 (security assessment 2026-11-10 WF-58): without an Origin
    /// header a request is still checked when the check is enforced.
    #[test]
    fn a_missing_origin_is_not_an_exemption() {
        let enforce = Config {
            mode: Mode::Enforce,
            site_key: Some("site".into()),
            secret_key: Some("secret".into()),
        };
        let headers = axum::http::HeaderMap::new();
        assert!(!exempt(&enforce, &headers));
        let mut admin = axum::http::HeaderMap::new();
        admin.insert(PRIVATE_ADMIN_HEADER, axum::http::HeaderValue::from_static("1"));
        assert!(exempt(&enforce, &admin));
        let off = Config { mode: Mode::Off, ..enforce };
        assert!(exempt(&off, &headers));
    }
}
