//! `createSignedToolPolicyContext(policy)`
//! (`src/backend/integrations/tenancy/signed-policy-context.ts`): the
//! `X-Wellfriend-Policy-Context` payload and signature the tools engine
//! verifies, validated against `toolPolicyContextV1Schema`
//! (`src/platform/policy-context.ts`) first, as the TypeScript `parse` does.
//!
//! RC2-11: this is the only copy; domain crates call it.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::NaiveDateTime;
use hmac::{Hmac, Mac};
use serde_json::json;
use sha2::Sha256;

use crate::js;
use crate::policy::PolicyDecision;
use crate::time::iso;

/// The `CanonicalPolicyDecision` fields the context carries.
#[derive(Debug, Clone, Copy)]
pub struct ToolPolicy<'a> {
    pub subject_type: &'a str,
    pub subject_id: &'a str,
    pub subject_user_id: Option<&'a str>,
    pub organisation_id: Option<&'a str>,
    pub organisation_public_id: Option<&'a str>,
    pub workspace_id: Option<&'a str>,
    pub workspace_public_id: Option<&'a str>,
    pub membership_id: Option<&'a str>,
    pub policy_revision: &'a str,
    pub decision_id: &'a str,
    pub allowed: bool,
    pub reason: &'a str,
    pub policy_version: &'a str,
    pub required_actions: &'a [String],
    pub evaluated_relations: &'a [String],
    pub context_revision: &'a str,
}

impl<'a> From<&'a PolicyDecision> for ToolPolicy<'a> {
    fn from(policy: &'a PolicyDecision) -> Self {
        ToolPolicy {
            subject_type: policy.subject.kind,
            subject_id: &policy.subject.id,
            subject_user_id: policy.subject.user_id.as_deref(),
            organisation_id: policy.tenant.organisation_id.as_deref(),
            organisation_public_id: policy.tenant.organisation_public_id.as_deref(),
            workspace_id: policy.tenant.workspace_id.as_deref(),
            workspace_public_id: policy.tenant.workspace_public_id.as_deref(),
            membership_id: policy.tenant.membership_id.as_deref(),
            policy_revision: &policy.tenant.policy_revision,
            decision_id: &policy.decision.decision_id,
            allowed: policy.decision.allowed,
            reason: &policy.decision.reason,
            policy_version: policy.decision.policy_version,
            required_actions: &policy.decision.required_actions,
            evaluated_relations: &policy.decision.evaluated_relations,
            context_revision: &policy.decision.context_revision,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedPolicyContext {
    pub payload: String,
    pub signature: String,
}

/// Why signing failed: the context does not satisfy the schema (TypeScript
/// throws a `ZodError`) or the secret is too short.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyContextError {
    InvalidContext,
    SecretTooShort,
}

impl PolicyContextError {
    pub fn message(self) -> &'static str {
        match self {
            PolicyContextError::InvalidContext => "Invalid tool policy context.",
            PolicyContextError::SecretTooShort => {
                "WELLFRIEND_POLICY_CONTEXT_SECRET must contain at least 32 characters."
            }
        }
    }
}

impl std::fmt::Display for PolicyContextError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

/// `(WELLFRIEND_POLICY_CONTEXT_SECRET || WELLFRIEND_TOOLS_INTERNAL_TOKEN || "").trim()`.
pub fn secret_from_env() -> String {
    [
        "WELLFRIEND_POLICY_CONTEXT_SECRET",
        "WELLFRIEND_TOOLS_INTERNAL_TOKEN",
    ]
    .into_iter()
    .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
    .map(|value| js::trim(&value).to_owned())
    .unwrap_or_default()
}

fn within(value: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&js::utf16_len(value))
}

fn nullable_id_ok(value: Option<&str>) -> bool {
    value.is_none_or(|id| within(id, 8, 256))
}

/// `toolPolicyContextV1Schema` (with `policyDecisionV1Schema`).
fn valid(policy: &ToolPolicy<'_>) -> bool {
    let subject = ["user", "service_account", "api_key"].contains(&policy.subject_type)
        && within(policy.subject_id, 1, 256)
        && nullable_id_ok(policy.subject_user_id);
    let tenant = [
        policy.organisation_id,
        policy.organisation_public_id,
        policy.workspace_id,
        policy.workspace_public_id,
        policy.membership_id,
    ]
    .into_iter()
    .all(nullable_id_ok)
        && within(policy.policy_revision, 1, 256);
    // `prefixedId("pdec")`: `^pdec_[A-Za-z0-9_-]{8,}$`.
    let decision_id = policy
        .decision_id
        .strip_prefix("pdec_")
        .is_some_and(|rest| {
            rest.len() >= 8
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        });
    let decision = decision_id
        && within(policy.reason, 1, 160)
        && policy.policy_version == "pol_v1"
        && policy.required_actions.iter().all(|a| within(a, 1, 160))
        && policy.evaluated_relations.iter().all(|r| within(r, 1, 256))
        && within(policy.context_revision, 1, 256);
    subject && tenant && decision
}

/// `createSignedToolPolicyContext(policy, now)` with the given secret.
pub fn sign(
    policy: &ToolPolicy<'_>,
    secret: &str,
    now: NaiveDateTime,
) -> Result<SignedPolicyContext, PolicyContextError> {
    if !valid(policy) {
        return Err(PolicyContextError::InvalidContext);
    }
    let context = json!({
        "schema_version": "tool_policy_context_v1",
        "issued_at": iso(now),
        "expires_at": iso(now + chrono::Duration::milliseconds(60_000)),
        "action": "document.process",
        "subject": {
            "type": policy.subject_type,
            "id": policy.subject_id,
            "user_id": policy.subject_user_id,
        },
        "tenant": {
            "organisation_id": policy.organisation_id,
            "organisation_public_id": policy.organisation_public_id,
            "workspace_id": policy.workspace_id,
            "workspace_public_id": policy.workspace_public_id,
            "membership_id": policy.membership_id,
            "membership_revision": policy.policy_revision,
        },
        "decision": {
            "decision_id": policy.decision_id,
            "allowed": policy.allowed,
            "reason": policy.reason,
            "policy_version": policy.policy_version,
            "required_actions": policy.required_actions,
            "evaluated_relations": policy.evaluated_relations,
            "context_revision": policy.context_revision,
        },
    });
    if js::utf16_len(secret) < 32 {
        return Err(PolicyContextError::SecretTooShort);
    }
    let payload = URL_SAFE_NO_PAD.encode(js::stringify(&context).as_bytes());
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("hmac accepts any key");
    mac.update(payload.as_bytes());
    Ok(SignedPolicyContext {
        payload,
        signature: URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy<'a>(actions: &'a [String], relations: &'a [String]) -> ToolPolicy<'a> {
        ToolPolicy {
            subject_type: "user",
            subject_id: "user_1",
            subject_user_id: Some("user_0001"),
            organisation_id: None,
            organisation_public_id: None,
            workspace_id: Some("ws_000001"),
            workspace_public_id: None,
            membership_id: None,
            policy_revision: "rev-1",
            decision_id: "pdec_abcdefgh",
            allowed: true,
            reason: "allowed",
            policy_version: "pol_v1",
            required_actions: actions,
            evaluated_relations: relations,
            context_revision: "ctx-1",
        }
    }

    #[test]
    fn signs_a_valid_context_and_rejects_an_invalid_one() {
        let secret = "s".repeat(32);
        let at = chrono::DateTime::from_timestamp(1_700_000_000, 0)
            .unwrap()
            .naive_utc();
        let signed = sign(&policy(&[], &["owner".into()]), &secret, at).unwrap();
        let decoded = String::from_utf8(URL_SAFE_NO_PAD.decode(&signed.payload).unwrap()).unwrap();
        assert!(decoded.starts_with(
            r#"{"schema_version":"tool_policy_context_v1","issued_at":"2023-11-14T22:13:20.000Z","expires_at":"2023-11-14T22:14:20.000Z""#
        ));
        assert!(decoded.contains(r#""tenant":{"organisation_id":null,"#));
        let mut short = policy(&[], &[]);
        short.decision_id = "pdec_short";
        assert_eq!(
            sign(&short, &secret, at),
            Err(PolicyContextError::InvalidContext)
        );
        assert_eq!(
            sign(&policy(&[], &[]), "short", at),
            Err(PolicyContextError::SecretTooShort)
        );
    }
}
