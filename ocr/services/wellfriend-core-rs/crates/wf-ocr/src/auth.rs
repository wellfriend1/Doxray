//! Who is calling: a signed-in browser session (`wf-auth`'s Better Auth
//! session, through [`Ctx::full_auth`]) or an OCR API key
//! (`Authorization: Bearer ocr_live_…` / `ocr_test_…`, architecture §13.1).
//! On the guest routes only ([`crate::api::caller_or_guest`]: `POST /jobs`,
//! `GET /jobs/{id}`, its result and cancel, `GET /usage`), a request with
//! neither is a Studio guest ([`Via::Guest`], architecture §3.9), owned by
//! the internal guest owner and scoped to its guest id.
//!
//! A Wellfriend developer API key (`wf_v2_live.…` / `wf_v2_test.…`, the key
//! of `/api/v2`) is accepted too (launch/parity): it is checked by
//! `wf_foundation::developer_keys`, exactly as the platform API checks it,
//! and its scopes map to OCR scopes ([`v2_ocr_scopes`]); a test-environment
//! key is a test-mode caller. Usage is charged to the key holder's API
//! pages, as an OCR key's is.
//!
//! Keys are `ocr_live_` or `ocr_test_` plus 32 random base62 characters. Only
//! HMAC-SHA256(pepper, key) is stored, with the last four characters for
//! display; the presented key's digest is compared in constant time.

use axum::http::header;
use hmac::{Hmac, Mac};
use rand::Rng;
use sha2::Sha256;
use sqlx::Row;
use wf_foundation::Ctx;
use wf_foundation::request::FullAuthFailure;
use wf_foundation::time::now;

use crate::config::OcrConfig;
use crate::error::{ApiCode, ApiResult, OcrApiError};
use crate::ledger::Channel;

pub const LIVE_PREFIX: &str = "ocr_live_";
pub const TEST_PREFIX: &str = "ocr_test_";
const SECRET_LEN: usize = 32;
const BASE62: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// What a key may do. A key created without scopes has all of them.
pub const SCOPES: [&str; 4] = ["jobs:write", "jobs:read", "usage:read", "webhooks:manage"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyMode {
    Live,
    Test,
}

impl KeyMode {
    pub fn as_str(self) -> &'static str {
        match self {
            KeyMode::Live => "live",
            KeyMode::Test => "test",
        }
    }

    pub fn prefix(self) -> &'static str {
        match self {
            KeyMode::Live => LIVE_PREFIX,
            KeyMode::Test => TEST_PREFIX,
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "live" => Some(KeyMode::Live),
            "test" => Some(KeyMode::Test),
            _ => None,
        }
    }
}

/// A new key: prefix + 32 base62 characters from the OS generator.
pub fn generate_key(mode: KeyMode) -> String {
    let mut rng = rand::rngs::OsRng;
    let secret: String = (0..SECRET_LEN)
        .map(|_| BASE62[rng.gen_range(0..BASE62.len())] as char)
        .collect();
    format!("{}{secret}", mode.prefix())
}

/// The mode of a well-formed key, or `None`.
pub fn parse_key(key: &str) -> Option<KeyMode> {
    let (mode, rest) = if let Some(rest) = key.strip_prefix(LIVE_PREFIX) {
        (KeyMode::Live, rest)
    } else {
        (KeyMode::Test, key.strip_prefix(TEST_PREFIX)?)
    };
    (rest.len() == SECRET_LEN && rest.bytes().all(|b| b.is_ascii_alphanumeric())).then_some(mode)
}

fn mac(pepper: &[u8], key: &str) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(pepper).expect("HMAC takes a key of any length");
    mac.update(key.as_bytes());
    mac
}

/// The stored digest: lowercase hex of HMAC-SHA256(pepper, key).
pub fn key_hmac(pepper: &[u8], key: &str) -> String {
    hex::encode(mac(pepper, key).finalize().into_bytes())
}

/// Constant-time check of a presented key against a stored digest.
pub fn verify_key(pepper: &[u8], key: &str, stored_hex: &str) -> bool {
    match hex::decode(stored_hex) {
        Ok(stored) => mac(pepper, key).verify_slice(&stored).is_ok(),
        Err(_) => false,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Via {
    Session {
        email: String,
        email_verified: bool,
        /// On a developer plan (D1, D2 or D3, purchased or a timed grant:
        /// the session's `wf_foundation::plan::PlanAccess`): browser uploads
        /// keep the API's cap ([`crate::allowance::browser_upload_cap`]).
        developer_plan: bool,
    },
    ApiKey {
        key_id: String,
        mode: KeyMode,
        scopes: Vec<String>,
    },
    /// A visitor who is not signed in (`wf_foundation::studio_guest`): the
    /// caller's `user_id` is the internal guest owner.
    Guest {
        guest_id: String,
        network_key: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caller {
    pub user_id: String,
    pub via: Via,
    /// The shared organisation the caller acts in (r54, QF-4155): a browser
    /// session's `wf_org` selection or an organisation key's organisation.
    /// Its jobs are charged to the organisation and listed only there;
    /// `None` is the personal tenant.
    pub organisation_id: Option<String>,
}

impl Caller {
    /// Browser sessions spend browser pages; API keys spend API pages.
    pub fn channel(&self) -> Channel {
        match self.via {
            Via::Session { .. } | Via::Guest { .. } => Channel::Browser,
            Via::ApiKey { .. } => Channel::Api,
        }
    }

    /// A guest caller: `(guest id, network key)`.
    pub fn guest(&self) -> Option<(&str, &str)> {
        match &self.via {
            Via::Guest {
                guest_id,
                network_key,
            } => Some((guest_id, network_key)),
            _ => None,
        }
    }

    /// Whose idempotency keys these are: the person's, or the guest's (every
    /// guest shares the guest owner's user id).
    pub fn idempotency_scope(&self) -> &str {
        match &self.via {
            Via::Guest { guest_id, .. } => guest_id,
            _ => &self.user_id,
        }
    }

    /// The largest upload this caller may send to an endpoint whose API cap
    /// is `api_max`: a browser session on no developer plan is capped at
    /// the FREE plan's limit ([`crate::allowance::browser_upload_cap`]); keys keep the API's.
    pub fn max_upload_bytes(&self, api_max: usize) -> usize {
        match self.via {
            Via::Session { developer_plan, .. } => {
                crate::allowance::browser_upload_cap(api_max, developer_plan)
            }
            Via::Guest { .. } => crate::allowance::browser_upload_cap(api_max, false),
            Via::ApiKey { .. } => api_max,
        }
    }

    /// `ocr_test_` keys get fixed sample results and are never charged.
    pub fn test_mode(&self) -> bool {
        matches!(
            self.via,
            Via::ApiKey {
                mode: KeyMode::Test,
                ..
            }
        )
    }

    pub fn api_key_id(&self) -> Option<&str> {
        match &self.via {
            Via::ApiKey { key_id, .. } => Some(key_id),
            Via::Session { .. } | Via::Guest { .. } => None,
        }
    }

    /// The rate-limit identity: the key, or the person for a session.
    pub fn rate_identity(&self) -> String {
        match &self.via {
            Via::ApiKey { key_id, .. } => format!("key:{key_id}"),
            Via::Session { .. } => format!("user:{}", self.user_id),
            Via::Guest { guest_id, .. } => format!("guest:{guest_id}"),
        }
    }

    pub fn require_scope(&self, scope: &str) -> ApiResult<()> {
        match &self.via {
            Via::Session { .. } | Via::Guest { .. } => Ok(()),
            Via::ApiKey { scopes, .. } if scopes.iter().any(|s| s == scope) => Ok(()),
            Via::ApiKey { .. } => Err(OcrApiError::new(ApiCode::Forbidden)
                .message(format!("This API key lacks the {scope} scope."))),
        }
    }

    /// Keys are managed only by a signed-in person, never with a key.
    pub fn require_session(&self) -> ApiResult<()> {
        match self.via {
            Via::Session { .. } => Ok(()),
            Via::ApiKey { .. } => {
                Err(OcrApiError::new(ApiCode::Forbidden).message("Sign in to manage API keys."))
            }
            Via::Guest { .. } => {
                Err(OcrApiError::new(ApiCode::Forbidden).message("Sign in to do that."))
            }
        }
    }
}

/// The bearer token, when an `Authorization` header is present.
fn bearer(ctx: &Ctx) -> Option<Result<String, ()>> {
    let value = ctx.headers.get(header::AUTHORIZATION)?;
    let text = value.to_str().map_err(|_| ());
    Some(text.and_then(|text| {
        let (scheme, token) = text.trim().split_once(' ').ok_or(())?;
        if scheme.eq_ignore_ascii_case("bearer") && !token.trim().is_empty() {
            Ok(token.trim().to_owned())
        } else {
            Err(())
        }
    }))
}

/// Authenticates the request. An `Authorization` header means an API key and
/// nothing else; without one the browser session is used.
pub async fn authenticate(ctx: &Ctx, config: &OcrConfig) -> ApiResult<Caller> {
    match bearer(ctx) {
        Some(token) => {
            let token = token.map_err(|_| OcrApiError::new(ApiCode::InvalidApiKey))?;
            authenticate_key(ctx, config, &token).await
        }
        None => authenticate_session(ctx).await,
    }
}

/// The shared organisation a session's `wf_org` selection names, when the
/// user is an active member there; a stale selection is refused rather than
/// charged personally; no selection (or the personal organisation) is `None`.
async fn session_organisation(ctx: &Ctx, user_id: &str) -> ApiResult<Option<String>> {
    let Some(selector) = ctx.organisation_selector() else {
        return Ok(None);
    };
    match wf_foundation::tenancy::resolve_active_tenant(&ctx.state.pool, user_id, Some(&selector)).await {
        Ok(Some(tenant)) if tenant.is_shared() => Ok(Some(tenant.organisation_id.clone())),
        Ok(_) => Ok(None),
        Err(wf_foundation::tenancy::ActiveTenantError::AccessDenied) => Err(OcrApiError::new(ApiCode::Forbidden)
            .message("You are no longer an active member of this organisation. Switch to Personal or another organisation.")
            .with("reason", "ORGANISATION_ACCESS_DENIED")),
        Err(wf_foundation::tenancy::ActiveTenantError::Suspended) => Err(OcrApiError::new(ApiCode::Forbidden)
            .message(wf_foundation::tenancy::ORGANISATION_SUSPENDED_MESSAGE)
            .with("reason", wf_foundation::tenancy::ORGANISATION_SUSPENDED)),
        Err(wf_foundation::tenancy::ActiveTenantError::Database(error)) => Err(error.into()),
    }
}

/// An organisation key's organisation when it is a shared one (r54).
async fn key_organisation(ctx: &Ctx, organisation_id: &str) -> ApiResult<Option<String>> {
    Ok(wf_foundation::tenancy::shared_organisation_id(
        &ctx.state.pool,
        &wf_foundation::tenancy::OrgSelector::OrganisationId(organisation_id.to_owned()),
    )
    .await?)
}

async fn authenticate_session(ctx: &Ctx) -> ApiResult<Caller> {
    let user = ctx
        .full_auth()
        .await
        .map_err(|error| OcrApiError::internal(format!("identity: {}", error.code)))?;
    match user {
        Ok(user) => {
            // r54 (QF-4155): the session's organisation, when it selects a
            // shared one it is an active member of; a live seat there is D3.
            let organisation_id = session_organisation(ctx, &user.id).await?;
            let seated = match organisation_id.as_deref() {
                Some(organisation) => wf_foundation::team_plan::seat_in_organisation(
                    &mut *ctx.state.pool.acquire().await?,
                    Some(organisation),
                    &user.id,
                )
                .await?
                .is_some(),
                None => false,
            };
            Ok(Caller {
                user_id: user.id,
                via: Via::Session {
                    email: user.email,
                    email_verified: user.email_verified,
                    developer_plan: seated
                        || wf_foundation::plan::developer_plan_rank(&user.developer_plan) > 0,
                },
                organisation_id,
            })
        }
        Err(FullAuthFailure::Unauthenticated) => Err(OcrApiError::new(ApiCode::InvalidApiKey)
            .message("Sign in, or send an API key as a Bearer token.")),
        Err(_) => {
            Err(OcrApiError::new(ApiCode::Forbidden)
                .message("This account cannot use OCR right now."))
        }
    }
}

/// The OCR scopes a v2 developer key carries: `jobs:write` with
/// `documents.process`, `jobs:read` with `documents.read`, `usage:read` with
/// `usage.read` and `webhooks:manage` with `webhooks.write`; a key created
/// without scopes has all of them.
pub fn v2_ocr_scopes(granted: Option<&[String]>) -> Vec<String> {
    const MAPPING: [(&str, &str); 4] = [
        ("jobs:write", "documents.process"),
        ("jobs:read", "documents.read"),
        ("usage:read", "usage.read"),
        ("webhooks:manage", "webhooks.write"),
    ];
    MAPPING
        .iter()
        .filter(|(_, v2)| granted.is_none_or(|granted| granted.iter().any(|scope| scope == v2)))
        .map(|(ocr, _)| (*ocr).to_owned())
        .collect()
}

/// Whether the account behind a key may no longer use Wellfriend.
async fn owner_blocked(ctx: &Ctx, user_id: &str) -> ApiResult<bool> {
    let owner = wf_foundation::identity::stored_user(&ctx.state.pool, user_id).await?;
    Ok(match &owner {
        None => true,
        Some(user) => {
            user.banned
                || user.suspended
                || user.deactivated
                || user.deletion_requested_at.is_some()
                || user.locked_until.is_some_and(|until| until > now())
                // WF-31: the admin "disable API" switch refuses every key
                // (read through the shared identity seam, not by wf-ocr SQL).
                || wf_foundation::developer_keys::developer_api_disabled(&ctx.state.pool, user_id).await?
        }
    })
}

/// A v2 developer key (launch/parity).
async fn authenticate_v2_key(ctx: &Ctx, token: &str) -> ApiResult<Caller> {
    use wf_foundation::developer_keys::{self, V2KeyRefusal};
    let key = match developer_keys::verify(&ctx.state.pool, token, chrono::Utc::now()).await {
        Ok(key) => key,
        Err(V2KeyRefusal::Unavailable) => {
            return Err(OcrApiError::new(ApiCode::EngineBusy)
                .message("API keys cannot be checked right now. Retry shortly.")
                .detail("v2 key check unavailable"));
        }
        Err(V2KeyRefusal::Unauthenticated | V2KeyRefusal::OrganisationDenied) => {
            return Err(OcrApiError::new(ApiCode::InvalidApiKey));
        }
        Err(V2KeyRefusal::ApiDisabled | V2KeyRefusal::IpRestricted) => {
            return Err(OcrApiError::new(ApiCode::Forbidden)
                .message("This API key cannot be used for this account or address."));
        }
    };
    if owner_blocked(ctx, &key.user_id).await? {
        return Err(OcrApiError::new(ApiCode::InvalidApiKey));
    }
    // WF-31, WF-32: the key's address list, the IP and device bans, and its tool selection.
    let user_agent = wf_foundation::moderation::user_agent(&ctx.headers);
    match developer_keys::admit_request(&ctx.state.pool, &key, ctx.facts.client_ip.as_deref(), user_agent.as_deref()).await {
        Ok(()) => {}
        Err(V2KeyRefusal::Unavailable) => {
            return Err(OcrApiError::new(ApiCode::EngineBusy)
                .message("API keys cannot be checked right now. Retry shortly.")
                .detail("v2 key check unavailable"));
        }
        Err(_) => {
            return Err(OcrApiError::new(ApiCode::Forbidden)
                .message("This API key cannot be used for this account or address."));
        }
    }
    if !developer_keys::tool_allowed(key.allowed_tool_ids.as_deref(), "ocr-pdf") {
        return Err(OcrApiError::new(ApiCode::Forbidden).message("This API key is not allowed to run OCR."));
    }
    let organisation_id = key_organisation(ctx, &key.organisation_id).await?;
    Ok(Caller {
        user_id: key.user_id,
        organisation_id,
        via: Via::ApiKey {
            key_id: format!("v2:{}", key.key_id),
            mode: if key.environment == "test" {
                KeyMode::Test
            } else {
                KeyMode::Live
            },
            scopes: v2_ocr_scopes(key.scopes.as_deref()),
        },
    })
}

async fn authenticate_key(ctx: &Ctx, config: &OcrConfig, token: &str) -> ApiResult<Caller> {
    if wf_foundation::developer_keys::is_v2_bearer(token) {
        return authenticate_v2_key(ctx, token).await;
    }
    let invalid = || OcrApiError::new(ApiCode::InvalidApiKey);
    let mode = parse_key(token).ok_or_else(invalid)?;
    let pepper = config.api_key_pepper.as_deref().ok_or_else(|| {
        OcrApiError::new(ApiCode::EngineBusy)
            .message("API keys are not available right now.")
            .detail("no pepper")
    })?;
    let digest = key_hmac(pepper, token);
    let pool = &ctx.state.pool;
    // Whether "last used" is a minute old is read on the database's clock,
    // the one it is stamped with below, so API servers whose clocks disagree
    // neither rewrite it on every request nor leave it unwritten.
    let row = sqlx::query(&format!(
        r#"SELECT id, "userId", mode, scopes, "keyHmac", "revokedAt",
                  ("lastUsedAt" IS NULL OR "lastUsedAt" <= {} - interval '60 seconds') AS "useStale"
           FROM "OcrApiKey" WHERE "keyHmac" = $1"#,
        crate::queue::DB_NOW
    ))
    .bind(&digest)
    .fetch_optional(pool)
    .await?
    .ok_or_else(invalid)?;
    let stored: String = row.get("keyHmac");
    if !verify_key(pepper, token, &stored) {
        return Err(invalid());
    }
    let revoked: Option<chrono::NaiveDateTime> = row.get("revokedAt");
    if revoked.is_some() || row.get::<String, _>("mode") != mode.as_str() {
        return Err(invalid());
    }
    let user_id: String = row.get("userId");
    let key_id: String = row.get("id");
    // The owner must still be able to use Wellfriend.
    if owner_blocked(ctx, &user_id).await? {
        return Err(invalid());
    }
    if row.get::<bool, _>("useStale") {
        sqlx::query(&format!(
            r#"UPDATE "OcrApiKey" SET "lastUsedAt" = {} WHERE id = $1"#,
            crate::queue::DB_NOW
        ))
        .bind(&key_id)
        .execute(pool)
        .await?;
    }
    Ok(Caller {
        user_id,
        via: Via::ApiKey {
            key_id,
            mode,
            scopes: row.get("scopes"),
        },
        // A legacy OCR key belongs to the personal tenant.
        organisation_id: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn developer_key_scopes_map_to_ocr_scopes() {
        assert_eq!(v2_ocr_scopes(None), SCOPES.to_vec());
        let granted: Vec<String> = ["documents.read", "documents.process"]
            .map(str::to_owned)
            .to_vec();
        assert_eq!(v2_ocr_scopes(Some(&granted)), ["jobs:write", "jobs:read"]);
        assert!(v2_ocr_scopes(Some(&["links.read".to_owned()])).is_empty());
    }

    #[test]
    fn keys_have_the_documented_shape() {
        let live = generate_key(KeyMode::Live);
        assert!(live.starts_with("ocr_live_") && live.len() == 9 + 32);
        assert_eq!(parse_key(&live), Some(KeyMode::Live));
        let test = generate_key(KeyMode::Test);
        assert_eq!(parse_key(&test), Some(KeyMode::Test));
        assert_ne!(generate_key(KeyMode::Live), live, "random");
        for bad in [
            "",
            "ocr_live_",
            "ocr_live_short",
            "wf_sec_0123456789abcdefghijklmnopqrstuv",
            "ocr_prod_0123456789abcdefghijklmnopqrstuv",
        ] {
            assert_eq!(parse_key(bad), None, "{bad}");
        }
        assert_eq!(parse_key(&format!("{live}x")), None);
        assert_eq!(parse_key(&format!("ocr_live_{}", "-".repeat(32))), None);
    }

    #[test]
    fn digests_depend_on_the_pepper_and_verify_in_constant_time() {
        let key = generate_key(KeyMode::Live);
        let digest = key_hmac(b"pepper-one-0123456789abcdef0123456789", &key);
        assert_eq!(digest.len(), 64);
        assert_ne!(
            digest,
            key_hmac(b"pepper-two-0123456789abcdef0123456789", &key)
        );
        assert!(verify_key(
            b"pepper-one-0123456789abcdef0123456789",
            &key,
            &digest
        ));
        assert!(!verify_key(
            b"pepper-two-0123456789abcdef0123456789",
            &key,
            &digest
        ));
        assert!(!verify_key(
            b"pepper-one-0123456789abcdef0123456789",
            &key,
            "zz"
        ));
        assert!(
            !digest.contains(&key[9..]),
            "the digest never holds the key"
        );
    }

    #[test]
    fn sessions_spend_browser_pages_and_keys_api_pages() {
        let session = Caller {
            user_id: "u".into(),
            via: Via::Session {
                email: "a@b.c".into(),
                email_verified: true,
                developer_plan: false,
            },
            organisation_id: None,
        };
        let key = Caller {
            user_id: "u".into(),
            via: Via::ApiKey {
                key_id: "k".into(),
                mode: KeyMode::Test,
                scopes: vec!["jobs:read".into()],
            },
            organisation_id: None,
        };
        assert_eq!(session.channel(), Channel::Browser);
        assert_eq!(key.channel(), Channel::Api);
        assert!(key.test_mode() && !session.test_mode());
        assert!(key.require_scope("jobs:read").is_ok());
        assert_eq!(
            key.require_scope("jobs:write").unwrap_err().code,
            ApiCode::Forbidden
        );
        assert!(session.require_session().is_ok() && key.require_session().is_err());
        // Browser uploads are capped at the FREE plan's limit without a developer plan; keys keep the API's cap.
        let big = 300 * 1024 * 1024;
        assert_eq!(session.max_upload_bytes(big), 100 * 1024 * 1024);
        assert_eq!(key.max_upload_bytes(big), big);
        let developer = Caller {
            user_id: "u".into(),
            via: Via::Session {
                email: "a@b.c".into(),
                email_verified: true,
                developer_plan: true,
            },
            organisation_id: None,
        };
        assert_eq!(developer.max_upload_bytes(big), big);
        let guest = Caller {
            user_id: wf_foundation::studio_guest::GUEST_OWNER_USER_ID.into(),
            via: Via::Guest {
                guest_id: "sg_abcdefghijklmnopqrstuvwxyz".into(),
                network_key: "0".repeat(64),
            },
            organisation_id: None,
        };
        assert_eq!(guest.channel(), Channel::Browser);
        assert_eq!(guest.max_upload_bytes(big), 100 * 1024 * 1024);
        assert!(!guest.test_mode() && guest.api_key_id().is_none());
        assert!(guest.require_session().is_err());
        assert_eq!(guest.idempotency_scope(), "sg_abcdefghijklmnopqrstuvwxyz");
        assert_eq!(session.idempotency_scope(), "u");
        assert_eq!(guest.rate_identity(), "guest:sg_abcdefghijklmnopqrstuvwxyz");
    }
}
