//! QF-4452: revoking a connector grant at its provider (shared by the
//! session runtime, account erasure and, since security assessment
//! 2026-11-10 WF-253, the platform API's disconnect)
//! (`revokeConnectorGrantAtProvider`), shared by the account page's
//! disconnect (`DELETE /api/document-platform/connectors/{accountId}`) and
//! account erasure (`wf_runtime_workers::account_erasure`), so a grant the
//! customer disconnects is ended at Google or Slack as well as here.

use serde_json::Value;

/// `revokeConnectorGrantAtProvider(provider, secret)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Revocation {
    Revoked,
    AlreadyInvalid,
    Unsupported,
}

/// The registry's fixed revocation endpoint (`provider-registry.ts`).
pub fn revocation_endpoint(provider: &str) -> Option<&'static str> {
    match provider {
        "GMAIL" | "GOOGLE_DRIVE" => Some("https://oauth2.googleapis.com/revoke"),
        "SLACK" => Some("https://slack.com/api/auth.revoke"),
        _ => None,
    }
}

/// QF-4910 (security assessment 2026-11-10 WF-208): why a revocation did not
/// complete. `Refused` is a definitive answer from the provider (it gives the
/// same answer on every retry); `Transient` may succeed later.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RevokeFailure {
    Transient(String),
    Refused(String),
}

impl RevokeFailure {
    pub fn code(&self) -> &str {
        match self {
            RevokeFailure::Transient(code) | RevokeFailure::Refused(code) => code,
        }
    }
}

/// Slack errors that mean the token no longer works, so there is nothing left to revoke.
const SLACK_ALREADY_INVALID: [&str; 6] = [
    "invalid_auth",
    "token_revoked",
    "account_inactive",
    "not_authed",
    "token_expired",
    "user_removed_from_team",
];
/// Slack errors that are worth retrying.
const SLACK_TRANSIENT: [&str; 5] = [
    "ratelimited",
    "internal_error",
    "fatal_error",
    "service_unavailable",
    "request_timeout",
];

fn http_failure(status: u16) -> RevokeFailure {
    let code = format!("CONNECTOR_REVOKE_HTTP_{status}");
    if status == 429 || status >= 500 {
        RevokeFailure::Transient(code)
    } else {
        RevokeFailure::Refused(code)
    }
}

/// Slack `auth.revoke`: classify one answer.
pub fn classify_slack(status: u16, body: &[u8]) -> Result<Revocation, RevokeFailure> {
    if !(200..300).contains(&status) {
        return Err(http_failure(status));
    }
    let body: Value = serde_json::from_slice(body)
        .map_err(|error| RevokeFailure::Transient(error.to_string()))?;
    if crate::js::truthy(body.get("ok")) && crate::js::truthy(body.get("revoked")) {
        return Ok(Revocation::Revoked);
    }
    let error = body.get("error").and_then(Value::as_str).unwrap_or("");
    if SLACK_ALREADY_INVALID.contains(&error) {
        return Ok(Revocation::AlreadyInvalid);
    }
    if SLACK_TRANSIENT.contains(&error) {
        return Err(RevokeFailure::Transient("CONNECTOR_REVOKE_REJECTED".into()));
    }
    Err(RevokeFailure::Refused("CONNECTOR_REVOKE_REJECTED".into()))
}

/// Google `oauth2/revoke`: classify one answer.
pub fn classify_google(status: u16) -> Result<Revocation, RevokeFailure> {
    if (200..300).contains(&status) {
        return Ok(Revocation::Revoked);
    }
    if status == 400 {
        return Ok(Revocation::AlreadyInvalid);
    }
    Err(http_failure(status))
}

/// The grant behind `access_token`/`refresh_token` ended at the provider,
/// waiting at most `timeout`.
pub async fn revoke_at_provider(
    provider: &str,
    access_token: &str,
    refresh_token: Option<&str>,
    timeout: std::time::Duration,
) -> Result<Revocation, String> {
    revoke_at_provider_classified(provider, access_token, refresh_token, timeout)
        .await
        .map_err(|failure| failure.code().to_owned())
}

/// As `revoke_at_provider`, telling a definitive refusal from a transient failure.
pub async fn revoke_at_provider_classified(
    provider: &str,
    access_token: &str,
    refresh_token: Option<&str>,
    timeout: std::time::Duration,
) -> Result<Revocation, RevokeFailure> {
    let Some(endpoint) = revocation_endpoint(provider) else {
        return Ok(Revocation::Unsupported);
    };
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .build()
        .map_err(|error| RevokeFailure::Transient(error.to_string()))?;
    let failed = |error: reqwest::Error| RevokeFailure::Transient(error.to_string());
    if provider == "SLACK" {
        let response = client
            .post(endpoint)
            .header("Authorization", format!("Bearer {access_token}"))
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(failed)?;
        let status = response.status().as_u16();
        let bytes = response.bytes().await.map_err(failed)?;
        return classify_slack(status, &bytes);
    }
    // Google: revoking the refresh token ends the whole grant.
    let token = refresh_token.unwrap_or(access_token);
    // new URLSearchParams({ token }).toString()
    let form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("token", token)
        .finish();
    let response = client
        .post(endpoint)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .body(form)
        .send()
        .await
        .map_err(failed)?;
    classify_google(response.status().as_u16())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slack_expired_and_removed_tokens_are_already_invalid() {
        for error in ["token_expired", "user_removed_from_team", "invalid_auth"] {
            let body = format!(r#"{{"ok":false,"error":"{error}"}}"#);
            assert_eq!(
                classify_slack(200, body.as_bytes()),
                Ok(Revocation::AlreadyInvalid),
                "{error}"
            );
        }
    }

    #[test]
    fn slack_unknown_refusal_is_definitive_and_rate_limits_are_transient() {
        assert_eq!(
            classify_slack(200, br#"{"ok":false,"error":"missing_scope"}"#),
            Err(RevokeFailure::Refused("CONNECTOR_REVOKE_REJECTED".into()))
        );
        assert!(matches!(
            classify_slack(200, br#"{"ok":false,"error":"ratelimited"}"#),
            Err(RevokeFailure::Transient(_))
        ));
        assert!(matches!(classify_slack(429, b""), Err(RevokeFailure::Transient(_))));
        assert!(matches!(classify_slack(503, b""), Err(RevokeFailure::Transient(_))));
        assert_eq!(
            classify_slack(403, b""),
            Err(RevokeFailure::Refused("CONNECTOR_REVOKE_HTTP_403".into()))
        );
        assert_eq!(
            classify_slack(200, br#"{"ok":true,"revoked":true}"#),
            Ok(Revocation::Revoked)
        );
    }

    #[test]
    fn google_answers_are_classified() {
        assert_eq!(classify_google(200), Ok(Revocation::Revoked));
        assert_eq!(classify_google(400), Ok(Revocation::AlreadyInvalid));
        assert_eq!(
            classify_google(401),
            Err(RevokeFailure::Refused("CONNECTOR_REVOKE_HTTP_401".into()))
        );
        assert!(matches!(classify_google(500), Err(RevokeFailure::Transient(_))));
    }
}
