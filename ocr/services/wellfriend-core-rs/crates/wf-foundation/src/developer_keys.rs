//! The environment-bound v2 developer API key (`wf_v2_<env>.<wf_pub_…>.<wf_sec_…>`):
//! parsing the bearer token and checking it against `UserApiKey`, with the
//! holder's organisation re-checked on every request. One check for every
//! service that accepts the key: the platform API (`wf-platform-server`
//! `auth::Authorizer`) and the OCR API (`wf-ocr`, launch/parity), so a key
//! is valid, revoked or scoped the same way everywhere.

use chrono::{DateTime, NaiveDateTime, Utc};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};

/// A checked v2 key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V2Key {
    pub key_id: String,
    pub user_id: String,
    pub organisation_id: String,
    pub workspace_id: String,
    /// `test` or `live`.
    pub environment: &'static str,
    /// `None`: the key was created without scopes (every scope). In a shared
    /// organisation the scopes are capped by the holder's current role.
    pub scopes: Option<Vec<String>>,
    /// The tools the key may run (security assessment 2026-11-10 WF-32):
    /// `None` for every tool (`scopeMode = ALL_TOOLS`).
    pub allowed_tool_ids: Option<Vec<String>>,
    /// The client addresses its linked credential is pinned to; empty for any.
    pub ip_restrictions: Vec<String>,
}

/// Why a v2 key was not accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum V2KeyRefusal {
    /// No valid credential.
    Unauthenticated,
    /// A valid key of a shared organisation whose holder is no longer an
    /// active member, or whose organisation or workspace is inactive.
    OrganisationDenied,
    /// The key could not be checked (database failure): not a verdict on it.
    Unavailable,
    /// A valid key whose holder's API access was switched off, or whose
    /// account is locked, scheduled for deletion or banned from this address
    /// or device (security assessment 2026-11-10 WF-31): `403 API_DISABLED`.
    ApiDisabled,
    /// A valid key used from an address outside its credential's allow-list
    /// (WF-32): `403 API_KEY_IP_RESTRICTED`.
    IpRestricted,
}

fn token_part(text: &str, prefix: &str, min: usize, max: usize) -> bool {
    text.strip_prefix(prefix).is_some_and(|body| {
        (min..=max).contains(&body.len())
            && body
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    })
}

/// The token's environment, publishable key and secret:
/// `^wf_v2_(test|live)\.(wf_pub_[A-Za-z0-9_-]{20,160})\.(wf_sec_[A-Za-z0-9_-]{32,256})$`.
pub fn parse_bearer(token: &str) -> Option<(&'static str, &str, &str)> {
    let rest = token.strip_prefix("wf_v2_")?;
    let (environment, rest) = if let Some(rest) = rest.strip_prefix("test.") {
        ("test", rest)
    } else {
        ("live", rest.strip_prefix("live.")?)
    };
    let (publishable, secret) = rest.split_once('.')?;
    (token_part(publishable, "wf_pub_", 20, 160) && token_part(secret, "wf_sec_", 32, 256))
        .then_some((environment, publishable, secret))
}

/// Whether the token has the v2 key shape (it may still be invalid).
pub fn is_v2_bearer(token: &str) -> bool {
    token.starts_with("wf_v2_")
}

/// `json.Unmarshal(scopes, &[]string)`: `null` is a nil slice and a `null`
/// member is the empty string.
pub fn decode_scopes(value: &Value) -> Option<Option<Vec<String>>> {
    match value {
        Value::Null => Some(None),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => Some(String::new()),
                Value::String(text) => Some(text.clone()),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
            .map(Some),
        _ => None,
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Constant-time equality of two byte strings (the length is not secret):
/// every byte is compared whatever the first difference is (QF-4476). Use it
/// for any secret, token hash, MAC or signature an attacker supplies.
pub fn constant_time_equal(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
}

/// Checks a v2 bearer token (without the `Bearer ` scheme): the key exists
/// for its environment, the secret matches its SHA-256, it is active,
/// unrevoked and unexpired, and its holder is an active member of the key's
/// active organisation and workspace. A database failure is
/// [`V2KeyRefusal::Unavailable`], never `Unauthenticated`.
pub async fn verify(pool: &PgPool, token: &str, now: DateTime<Utc>) -> Result<V2Key, V2KeyRefusal> {
    const REFUSED: V2KeyRefusal = V2KeyRefusal::Unauthenticated;
    let (environment, publishable, secret) = parse_bearer(token).ok_or(REFUSED)?;
    let row = sqlx::query(
        r#"
		SELECT key.id, key."userId", key."publishableKey", key."secretKeyHash", key."organisationId", key."workspaceId",
		       key.environment, key.scopes::jsonb AS scopes, key."isActive", key."expiresAt", key."revokedAt",
		       COALESCE(organisation.kind = 'shared' AND organisation."personalOwnerUserId" IS NULL, FALSE) AS shared,
		       COALESCE(organisation.status = 'active' AND membership.id IS NOT NULL AND workspace.id IS NOT NULL, FALSE) AS tenant_active,
		       membership."membershipRole" AS membership_role,
		       (owner."developerApiDisabledAt" IS NOT NULL OR owner."deletionRequestedAt" IS NOT NULL
		         OR (owner."lockedUntil" IS NOT NULL AND owner."lockedUntil" > (NOW() AT TIME ZONE 'UTC'))) AS api_disabled,
		       key."scopeMode" AS scope_mode, key."allowedToolIds" AS allowed_tool_ids,
		       COALESCE(credential."ipRestrictions"::jsonb, '[]'::jsonb) AS ip_restrictions,
		       EXISTS (
		         WITH RECURSIVE chain(id, parent, depth) AS (
		           SELECT key.id, key."createdByKeyId", 0
		           UNION ALL
		           SELECT ancestor.id, ancestor."createdByKeyId", chain.depth + 1 FROM chain JOIN "UserApiKey" ancestor ON ancestor.id = chain.parent WHERE chain.depth < 16
		         )
		         SELECT 1 FROM chain LEFT JOIN "UserApiKey" ancestor ON ancestor.id = chain.parent
		         WHERE chain.parent IS NOT NULL AND (ancestor.id IS NULL OR ancestor."isActive" = FALSE OR ancestor."revokedAt" IS NOT NULL
		           OR (ancestor."expiresAt" IS NOT NULL AND ancestor."expiresAt" <= (NOW() AT TIME ZONE 'UTC')))
		       ) AS ancestor_ended
		FROM "UserApiKey" key
		JOIN "User" owner ON owner.id=key."userId" AND owner.banned=FALSE AND owner.suspended=FALSE AND owner.deactivated=FALSE
		LEFT JOIN "Organisation" organisation ON organisation.id=key."organisationId"
		LEFT JOIN "Membership" membership ON membership."organisationId"=key."organisationId" AND membership."userId"=key."userId"
		  AND membership.status='active' AND membership."suspendedAt" IS NULL AND membership."removedAt" IS NULL
		LEFT JOIN "Workspace" workspace ON workspace.id=key."workspaceId" AND workspace."organisationId"=organisation.id AND workspace.status='active'
		LEFT JOIN "ScopedApiCredential" credential ON credential."sourceUserApiKeyId"=key.id
		WHERE key."publishableKey"=$1 AND key.environment=$2 AND key."tokenVersion"=2
		LIMIT 1
	"#,
    )
    .bind(publishable)
    .bind(environment)
    .fetch_optional(pool)
    .await
    .map_err(|error| {
        tracing::error!(error = %error, step = "key lookup", "developer API credential check unavailable");
        V2KeyRefusal::Unavailable
    })?
    .ok_or(REFUSED)?;
    let id: String = row.try_get("id").map_err(|_| REFUSED)?;
    let user_id: String = row.try_get("userId").map_err(|_| REFUSED)?;
    let secret_hash: String = row.try_get("secretKeyHash").map_err(|_| REFUSED)?;
    let organisation_id: Option<String> = row.try_get("organisationId").map_err(|_| REFUSED)?;
    let workspace_id: Option<String> = row.try_get("workspaceId").map_err(|_| REFUSED)?;
    let stored_environment: String = row.try_get("environment").map_err(|_| REFUSED)?;
    let scopes_json: Value = row.try_get("scopes").map_err(|_| REFUSED)?;
    let active: bool = row.try_get("isActive").map_err(|_| REFUSED)?;
    let expires_at: Option<NaiveDateTime> = row.try_get("expiresAt").map_err(|_| REFUSED)?;
    let revoked_at: Option<NaiveDateTime> = row.try_get("revokedAt").map_err(|_| REFUSED)?;
    let shared: bool = row.try_get("shared").map_err(|_| REFUSED)?;
    let tenant_active: bool = row.try_get("tenant_active").map_err(|_| REFUSED)?;
    let role: Option<String> = row.try_get("membership_role").map_err(|_| REFUSED)?;
    let api_disabled: bool = row.try_get("api_disabled").map_err(|_| REFUSED)?;
    // Security assessment 2026-11-10 WF-140: a key created through the API
    // ends with every key it descends from.
    let ancestor_ended: bool = row.try_get("ancestor_ended").map_err(|_| REFUSED)?;
    if ancestor_ended {
        return Err(REFUSED);
    }
    let scope_mode: String = row.try_get("scope_mode").map_err(|_| REFUSED)?;
    let allowed_raw: Option<String> = row.try_get("allowed_tool_ids").map_err(|_| REFUSED)?;
    let ip_json: Value = row.try_get("ip_restrictions").map_err(|_| REFUSED)?;
    let scopes = decode_scopes(&scopes_json).ok_or(REFUSED)?;
    let computed = hex(&Sha256::digest(secret.as_bytes()));
    if secret_hash.len() != computed.len()
        || !constant_time_equal(secret_hash.as_bytes(), computed.as_bytes())
    {
        return Err(REFUSED);
    }
    let expired = expires_at.is_some_and(|expires| expires.and_utc() <= now);
    if !active || revoked_at.is_some() || expired || stored_environment != environment {
        return Err(REFUSED);
    }
    let (Some(organisation_id), Some(workspace_id)) = (organisation_id, workspace_id) else {
        return Err(REFUSED);
    };
    // WF-31: the containment switches apply to every existing key at once.
    if api_disabled {
        return Err(V2KeyRefusal::ApiDisabled);
    }
    if !tenant_active {
        return Err(if shared {
            V2KeyRefusal::OrganisationDenied
        } else {
            REFUSED
        });
    }
    let scopes = if shared {
        let role = role.unwrap_or_default();
        scopes.map(|granted| {
            granted
                .into_iter()
                .filter(|scope| crate::policy::role_allows_scope(&role, scope))
                .collect()
        })
    } else {
        scopes
    };
    Ok(V2Key {
        key_id: id,
        user_id,
        organisation_id,
        workspace_id,
        environment,
        scopes,
        allowed_tool_ids: allowed_tools(&scope_mode, allowed_raw.as_deref()),
        ip_restrictions: ip_json
            .as_array()
            .map(|items| items.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default(),
    })
}

/// The stored tool selection as a list: `None` for every tool. A restricted
/// key whose list cannot be read allows no tool (it fails closed).
pub fn allowed_tools(scope_mode: &str, allowed_tool_ids: Option<&str>) -> Option<Vec<String>> {
    if scope_mode == "ALL_TOOLS" {
        return None;
    }
    Some(
        allowed_tool_ids
            .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
            .unwrap_or_default(),
    )
}

/// Whether a key's tool selection allows `tool_id` (WF-32).
pub fn tool_allowed(allowed_tool_ids: Option<&[String]>, tool_id: &str) -> bool {
    allowed_tool_ids.is_none_or(|allowed| allowed.iter().any(|id| id == tool_id))
}

/// Whether the v2 key `key_id` may run `tool_id`: the platform API's
/// principal carries the key id only, so its tool selection is read here.
/// Principals that are not v2 keys (MCP grants, sessions, workflow runs)
/// have no row and are not restricted by this check.
pub async fn key_allows_tool(pool: &PgPool, key_id: &str, tool_id: &str) -> Result<bool, sqlx::Error> {
    let row: Option<(String, Option<String>)> = sqlx::query_as(
        r#"SELECT "scopeMode", "allowedToolIds" FROM "UserApiKey" WHERE id = $1 AND "tokenVersion" = 2"#,
    )
    .bind(key_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.is_none_or(|(mode, raw)| tool_allowed(allowed_tools(&mode, raw.as_deref()).as_deref(), tool_id)))
}

/// Whether `client_ip` is allowed by a credential's address list (WF-32):
/// an empty list allows any address; a non-empty list needs a trusted
/// address that equals one of its entries.
pub fn ip_allowed(restrictions: &[String], client_ip: Option<&str>) -> bool {
    if restrictions.is_empty() {
        return true;
    }
    let Some(client) = client_ip.and_then(|ip| ip.trim().parse::<std::net::IpAddr>().ok()) else {
        return false;
    };
    restrictions
        .iter()
        .filter_map(|entry| entry.trim().parse::<std::net::IpAddr>().ok())
        .any(|allowed| allowed == client)
}

/// The per-request checks of a verified key (WF-31, WF-32): the
/// credential's address allow-list, then the IP and device bans sessions get
/// through `requireApiAuth`. `client_ip` is the address the edge proxy saw.
pub async fn admit_request(
    pool: &PgPool,
    key: &V2Key,
    client_ip: Option<&str>,
    user_agent: Option<&str>,
) -> Result<(), V2KeyRefusal> {
    if !ip_allowed(&key.ip_restrictions, client_ip) {
        return Err(V2KeyRefusal::IpRestricted);
    }
    match crate::moderation::block(pool, &key.user_id, client_ip, user_agent).await {
        Ok(None) => Ok(()),
        Ok(Some(_)) => Err(V2KeyRefusal::ApiDisabled),
        Err(error) => {
            tracing::error!(error = %error, step = "moderation", "developer API credential check unavailable");
            Err(V2KeyRefusal::Unavailable)
        }
    }
}

/// Whether the admin "disable API" switch is on for an account (WF-31): every
/// developer key of that account is refused. Shared so crates that must not
/// read `User` themselves (wf-ocr) still honour it.
pub async fn developer_api_disabled(pool: &sqlx::PgPool, user_id: &str) -> Result<bool, sqlx::Error> {
    Ok(sqlx::query_scalar::<_, bool>(
        r#"SELECT "developerApiDisabledAt" IS NOT NULL FROM "User" WHERE id = $1"#,
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await?
    .unwrap_or(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wf32_tool_and_address_restrictions_are_enforced_helpers() {
        assert_eq!(allowed_tools("ALL_TOOLS", Some("[\"compress-pdf\"]")), None);
        let one = allowed_tools("ONE_TOOL", Some("[\"compress-pdf\"]"));
        assert!(tool_allowed(one.as_deref(), "compress-pdf"));
        assert!(!tool_allowed(one.as_deref(), "unlock-pdf"));
        // An unreadable selection allows nothing.
        assert!(!tool_allowed(allowed_tools("SELECTED_TOOLS", Some("not json")).as_deref(), "compress-pdf"));
        assert!(tool_allowed(None, "anything"));
        let office = vec!["203.0.113.7".to_owned(), "2001:db8::1".to_owned()];
        assert!(ip_allowed(&[], None));
        assert!(ip_allowed(&office, Some("203.0.113.7")));
        assert!(ip_allowed(&office, Some("2001:db8:0::1")));
        assert!(!ip_allowed(&office, Some("198.51.100.1")));
        assert!(!ip_allowed(&office, None), "no trusted address, no admission");
    }

    #[test]
    fn bearer_tokens_parse_as_the_documented_pattern() {
        let publishable = format!("wf_pub_{}", "a".repeat(20));
        let secret = format!("wf_sec_{}", "b_-9".repeat(8));
        let token = format!("wf_v2_live.{publishable}.{secret}");
        assert_eq!(
            parse_bearer(&token),
            Some(("live", publishable.as_str(), secret.as_str()))
        );
        assert_eq!(
            parse_bearer(&token.replace("_live.", "_test.")).map(|parsed| parsed.0),
            Some("test")
        );
        for bad in [
            format!("wf_v2_prod.{publishable}.{secret}"),
            format!("wf_v2_live.wf_pub_short.{secret}"),
            format!("wf_v2_live.{publishable}.wf_sec_short"),
            format!("wf_v2_live.{publishable}.{secret}.extra"),
            format!("wf_v2_live.{publishable}.{secret} "),
            format!("wf_v2_live.{publishable}x!.{secret}"),
            format!(
                "wf_v2_live.{publishable}.{}",
                "wf_sec_".to_owned() + &"c".repeat(257)
            ),
            "ocr_live_0123456789abcdefghijklmnopqrstuv".to_owned(),
        ] {
            assert_eq!(parse_bearer(&bad), None, "{bad}");
        }
        assert!(is_v2_bearer(&token) && !is_v2_bearer("ocr_live_x"));
    }

    #[test]
    fn scopes_decode_as_go_does() {
        assert_eq!(decode_scopes(&Value::Null), Some(None));
        assert_eq!(
            decode_scopes(&serde_json::json!(["a", null])),
            Some(Some(vec!["a".to_owned(), String::new()]))
        );
        assert_eq!(decode_scopes(&serde_json::json!([1])), None);
    }
}
