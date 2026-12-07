//! `getCurrentUser()` (`src/lib/auth.ts`) for the Rust service.
//!
//! The order of checks is the TypeScript order:
//! 1. exactly one valid Better Auth credential and an unexpired session row;
//! 2. a usable, non-reserved email;
//! 3. fresh account admission (`readAccountAdmission`), including the
//!    database deletion guard, and the same email on the account;
//! 4. subscription expiry synchronisation when it is due;
//! 5. a public user id (assigned if missing);
//! 6. the activity update, the session assurance gates, baseline role grants
//!    and personal tenancy repair;
//! 7. the current plan admission (`readTimedPlanAccess`).
//!
//! Better Auth's sliding-session refresh (`updateAge`) and cookie rewriting
//! remain with the Next.js session owner: this service never sets cookies.

use chrono::NaiveDateTime;
use serde::Serialize;
use sqlx::{PgPool, Row};

use crate::cache::Cache;
use crate::ids::{is_valid_public_user_id, public_user_id};
use crate::plan::{
    PlanError, read_timed_plan_access, should_sync_subscription_state, sync_subscription_state,
};
use crate::session::SessionCredentials;
use crate::tenancy::{TenantSelection, ensure_personal_tenant};
use crate::time::now;

const RESERVED_AUTH_DOMAIN_SUFFIX: &str = "@wellfriend.dev";
const CUSTOMER_AUTH_EXCEPTIONS: [&str; 2] = ["support@wellfriend.dev", "admin@wellfriend.dev"];
const PERSONAL_TENANCY_CACHE_TTL_SECONDS: u64 = 60 * 60 * 24;
const ACTIVITY_THROTTLE_SECONDS: u64 = 300;
const MAX_PUBLIC_USER_ID_ATTEMPTS: usize = 12;

pub fn normalize_email(email: &str) -> String {
    email.trim().to_lowercase()
}

/// `isReservedWorkEmail`.
pub fn is_reserved_work_email(email: &str) -> bool {
    let email = normalize_email(email);
    email.ends_with(RESERVED_AUTH_DOMAIN_SUFFIX)
        && !CUSTOMER_AUTH_EXCEPTIONS.contains(&email.as_str())
}

#[derive(Debug, Clone, Copy, Default)]
pub struct AssuranceOptions {
    pub allow_pending_login_otp: bool,
    pub allow_pending_two_factor: bool,
}

/// The fields of the Prisma `User` that product code reads. Plan fields are
/// the admitted values (`readTimedPlanAccess`), never the stored snapshot.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CurrentUser {
    pub id: String,
    pub customer_id: String,
    pub public_user_id: String,
    pub email: String,
    pub name: Option<String>,
    pub username: Option<String>,
    pub display_username: Option<String>,
    pub image: Option<String>,
    pub avatar_url: Option<String>,
    pub role: String,
    pub plan: String,
    pub developer_plan: String,
    pub developer_tier: String,
    pub email_verified: bool,
    pub banned: bool,
    pub suspended: bool,
    pub created_at: NaiveDateTime,
    pub login_otp_required: bool,
    pub two_factor_enabled: bool,
    pub terms_agreed_at: Option<NaiveDateTime>,
    pub terms_version: Option<String>,
    pub privacy_agreed_at: Option<NaiveDateTime>,
    pub privacy_version: Option<String>,
    pub locked_until: Option<NaiveDateTime>,
    pub deactivated: bool,
    pub deletion_requested_at: Option<NaiveDateTime>,
    #[serde(skip)]
    pub session_id: String,
    #[serde(skip)]
    pub login_otp_pending: bool,
    #[serde(skip)]
    pub two_factor_pending: bool,
    /// The tenant this principal acts in (design §2): the `wf_org` selector
    /// of a browser session, an API key's or grant's organisation, or the
    /// object a stored principal acts for. Never serialised or cached.
    #[serde(skip)]
    pub tenant_selection: TenantSelection,
}

impl CurrentUser {
    /// The same principal acting in `selection`.
    pub fn with_tenant_selection(mut self, selection: TenantSelection) -> Self {
        self.tenant_selection = selection;
        self
    }
}

#[derive(Debug, thiserror::Error)]
pub enum IdentityError {
    #[error("database unavailable")]
    Database(#[from] sqlx::Error),
    #[error(transparent)]
    Plan(#[from] PlanError),
    #[error("Existing Wellfriend user ID has an invalid format.")]
    InvalidPublicUserId,
    #[error("Unable to assign a Wellfriend user ID.")]
    PublicUserIdExhausted,
}

pub struct IdentityContext<'a> {
    pub pool: &'a PgPool,
    pub cache: &'a Cache,
    pub credentials: &'a SessionCredentials,
}

/// A stored `User` row as a policy subject: the row `refreshAuthorizationUser`
/// returns (`prisma.user.findUnique`), with the stored plan, as TypeScript
/// passes it to `evaluateUserPolicy` (which reads the id, role, plan, tier and
/// the banned and suspended flags). The other stored columns are filled from
/// the row; the session fields are empty. Every Rust caller that evaluates
/// policy for a stored user (a link owner, an embed host, an ingestion or
/// document-AI owner) reads it here (RC2-11).
pub async fn stored_user(pool: &PgPool, user_id: &str) -> Result<Option<CurrentUser>, sqlx::Error> {
    let Some(row) = sqlx::query(
        r#"SELECT id, "customerId", "publicUserId", email, name, username, "displayUsername", image, "avatarUrl",
                  role, plan::text AS plan, "developerPlan", "developerTier", "emailVerified", banned, suspended,
                  "createdAt", "loginOtpRequired", "twoFactorEnabled", "termsAgreedAt", "termsVersion",
                  "privacyAgreedAt", "privacyVersion", "lockedUntil", deactivated, "deletionRequestedAt"
           FROM "User" WHERE id = $1"#,
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };
    let developer_plan: Option<String> = row.get("developerPlan");
    let developer_tier: String = row.get("developerTier");
    Ok(Some(CurrentUser {
        id: row.get("id"),
        customer_id: row.get("customerId"),
        public_user_id: row
            .get::<Option<String>, _>("publicUserId")
            .unwrap_or_default(),
        email: row.get("email"),
        name: row.get("name"),
        username: row.get("username"),
        display_username: row.get("displayUsername"),
        image: row.get("image"),
        avatar_url: row.get("avatarUrl"),
        role: row.get("role"),
        plan: row.get("plan"),
        // `tier: user.developerPlan ?? user.developerTier`.
        developer_plan: developer_plan.unwrap_or_else(|| developer_tier.clone()),
        developer_tier,
        email_verified: row.get("emailVerified"),
        banned: row.get("banned"),
        suspended: row.get("suspended"),
        created_at: row.get("createdAt"),
        login_otp_required: row.get("loginOtpRequired"),
        two_factor_enabled: row.get("twoFactorEnabled"),
        terms_agreed_at: row.get("termsAgreedAt"),
        terms_version: row.get("termsVersion"),
        privacy_agreed_at: row.get("privacyAgreedAt"),
        privacy_version: row.get("privacyVersion"),
        locked_until: row.get("lockedUntil"),
        deactivated: row.get("deactivated"),
        deletion_requested_at: row.get("deletionRequestedAt"),
        session_id: String::new(),
        login_otp_pending: false,
        two_factor_pending: false,
        tenant_selection: TenantSelection::Object,
    }))
}

/// `readAccountAdmission(userId)`.
pub async fn read_account_admission(
    pool: &PgPool,
    user_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    let Some(row) = sqlx::query(
        r#"SELECT email, banned, suspended, "lockedUntil", deactivated, "deletionRequestedAt" FROM "User" WHERE id = $1"#,
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };
    let revoked = row.get::<bool, _>("deactivated")
        || row
            .get::<Option<NaiveDateTime>, _>("deletionRequestedAt")
            .is_some();
    let secondary_blocked = if revoked {
        false
    } else {
        sqlx::query_scalar::<_, Option<bool>>(
            "SELECT wellfriend_user_deletion_blocked($1) AS blocked",
        )
        .bind(user_id)
        .fetch_one(pool)
        .await?
        .unwrap_or(false)
    };
    let locked = row
        .get::<Option<NaiveDateTime>, _>("lockedUntil")
        .is_some_and(|until| until > now());
    let allowed = !secondary_blocked
        && !revoked
        && !row.get::<bool, _>("banned")
        && !row.get::<bool, _>("suspended")
        && !locked;
    Ok(allowed.then(|| row.get("email")))
}

/// A valid (unexpired) `session` row and its user's e-mail.
#[derive(Debug, Clone)]
pub struct SessionRecord {
    pub session_id: String,
    pub user_id: String,
    pub created_at: NaiveDateTime,
    pub otp_verified_at: Option<NaiveDateTime>,
    pub admin_email_otp_verified_at: Option<NaiveDateTime>,
    pub two_factor_verified_at: Option<NaiveDateTime>,
    pub email: String,
}

/// The session a token names, read-only; `None` when it is missing or expired.
pub async fn read_session(
    pool: &PgPool,
    token: &str,
) -> Result<Option<SessionRecord>, sqlx::Error> {
    let row = sqlx::query(
        r#"SELECT s.id, s."userId", s."expiresAt", s."createdAt", s."otpVerifiedAt", s."adminEmailOtpVerifiedAt",
                  s."twoFactorVerifiedAt", u.email
           FROM "session" s JOIN "User" u ON u.id = s."userId" WHERE s.token = $1"#,
    )
    .bind(crate::session::stored_token(token))
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(|row| {
        let expires_at: NaiveDateTime = row.get("expiresAt");
        (expires_at > now()).then(|| SessionRecord {
            session_id: row.get("id"),
            user_id: row.get("userId"),
            created_at: row.get("createdAt"),
            otp_verified_at: row.get("otpVerifiedAt"),
            admin_email_otp_verified_at: row.get("adminEmailOtpVerifiedAt"),
            two_factor_verified_at: row.get("twoFactorVerifiedAt"),
            email: row.get("email"),
        })
    }))
}

async fn ensure_public_user_id(
    pool: &PgPool,
    cache: &Cache,
    user_id: &str,
    current: Option<String>,
) -> Result<String, IdentityError> {
    match current {
        Some(value) if is_valid_public_user_id(&value) => return Ok(value),
        Some(_) => return Err(IdentityError::InvalidPublicUserId),
        None => {}
    }
    for _ in 0..MAX_PUBLIC_USER_ID_ATTEMPTS {
        let candidate = public_user_id();
        let taken: bool = sqlx::query_scalar(
            r#"SELECT EXISTS (SELECT 1 FROM "User" WHERE "publicUserId" = $1)
                   OR EXISTS (SELECT 1 FROM "UserIdentityReservation" WHERE "publicUserId" = $1)"#,
        )
        .bind(&candidate)
        .fetch_one(pool)
        .await?;
        if taken {
            continue;
        }
        let updated = sqlx::query(r#"UPDATE "User" SET "publicUserId" = $2, "updatedAt" = $3 WHERE id = $1 AND "publicUserId" IS NULL"#)
            .bind(user_id)
            .bind(&candidate)
            .bind(now())
            .execute(pool)
            .await;
        match updated {
            Ok(result) if result.rows_affected() == 1 => {
                cache.clear_user(user_id).await;
                return Ok(candidate);
            }
            Ok(_) => {
                let current: Option<Option<String>> =
                    sqlx::query_scalar(r#"SELECT "publicUserId" FROM "User" WHERE id = $1"#)
                        .bind(user_id)
                        .fetch_optional(pool)
                        .await?;
                match current.flatten() {
                    Some(value) if is_valid_public_user_id(&value) => return Ok(value),
                    Some(_) => return Err(IdentityError::InvalidPublicUserId),
                    None => {}
                }
            }
            Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some("23505") => {
                continue;
            }
            Err(error) => return Err(error.into()),
        }
    }
    Err(IdentityError::PublicUserIdExhausted)
}

/// Resolves the signed-in user, or `Ok(None)` where TypeScript returns `null`.
pub async fn current_user(
    context: &IdentityContext<'_>,
    headers: &axum::http::HeaderMap,
    options: AssuranceOptions,
) -> Result<Option<CurrentUser>, IdentityError> {
    let Ok(token) = context.credentials.token(headers) else {
        return Ok(None);
    };
    let Some(session) = read_session(context.pool, &token).await? else {
        return Ok(None);
    };
    let email = normalize_email(&session.email);
    if email.is_empty() || is_reserved_work_email(&email) {
        return Ok(None);
    }
    match read_account_admission(context.pool, &session.user_id).await? {
        Some(account_email) if normalize_email(&account_email) == email => {}
        _ => return Ok(None),
    }

    let read_user = || async {
        sqlx::query(
            r#"SELECT id, "customerId", "publicUserId", email, name, username, "displayUsername", image, "avatarUrl",
                      role, plan::text AS plan, "planExpiresAt", "subscriptionStatus", "subscriptionGraceEndsAt",
                      "emailVerified", "loginOtpRequired", "twoFactorEnabled", banned, suspended, "createdAt",
                      "termsAgreedAt", "termsVersion", "privacyAgreedAt", "privacyVersion", "lockedUntil",
                      deactivated, "deletionRequestedAt"
               FROM "User" WHERE id = $1"#,
        )
        .bind(&session.user_id)
        .fetch_optional(context.pool)
        .await
    };
    let Some(mut row) = read_user().await? else {
        return Ok(None);
    };
    let at = now();
    if should_sync_subscription_state(
        row.get::<String, _>("plan").as_str(),
        row.get("planExpiresAt"),
        row.get::<String, _>("subscriptionStatus").as_str(),
        row.get("subscriptionGraceEndsAt"),
        at,
    ) {
        if let Err(error) =
            sync_subscription_state(context.pool, context.cache, &session.user_id, at).await
        {
            tracing::error!(error = %error, "[subscription] Failed to sync current user subscription state");
        }
        let Some(fresh) = read_user().await? else {
            return Ok(None);
        };
        row = fresh;
    }
    let public_user_id = ensure_public_user_id(
        context.pool,
        context.cache,
        &session.user_id,
        row.get("publicUserId"),
    )
    .await?;

    // TypeScript refreshes activity when its five-minute profile cache misses.
    // Rust never writes that cache, so it throttles with its own key.
    let activity_key = format!("wf-core:user-active:{}", session.user_id);
    let ts_cached = context
        .cache
        .exists(&format!("user:{}", session.user_id))
        .await
        .unwrap_or(false);
    let throttled = context.cache.exists(&activity_key).await.unwrap_or(false);
    if !ts_cached && !throttled {
        sqlx::query(r#"UPDATE "User" SET "lastActiveAt" = $2, "updatedAt" = $2 WHERE id = $1"#)
            .bind(&session.user_id)
            .bind(now())
            .execute(context.pool)
            .await?;
        context
            .cache
            .set_ex(&activity_key, "1", ACTIVITY_THROTTLE_SECONDS)
            .await;
    }

    // QF-7010: one verified factor for regular accounts, both for the owner.
    let pending = crate::sign_in_factors::pending_factors(crate::sign_in_factors::FactorState {
        email: row.get::<&str, _>("email"),
        login_otp_required: row.get("loginOtpRequired"),
        two_factor_enabled: row.get("twoFactorEnabled"),
        otp_verified: session.otp_verified_at.is_some(),
        two_factor_verified: session.two_factor_verified_at.is_some(),
    });
    let (login_otp_pending, two_factor_pending) = (pending.login_otp, pending.two_factor);
    if (!options.allow_pending_login_otp && login_otp_pending)
        || (!options.allow_pending_two_factor && two_factor_pending)
    {
        return Ok(None);
    }
    let role: String = row.get("role");
    crate::rbac::ensure_baseline_grants(context.pool, &session.user_id, &role).await;
    ensure_authenticated_tenancy(context, &session.user_id).await;

    let access = read_timed_plan_access(context.pool, &session.user_id, now()).await?;
    Ok(Some(CurrentUser {
        id: row.get("id"),
        customer_id: row.get("customerId"),
        public_user_id,
        email: row.get("email"),
        name: row.get("name"),
        username: row.get("username"),
        display_username: row.get("displayUsername"),
        image: row.get("image"),
        avatar_url: row.get("avatarUrl"),
        role,
        plan: access.customer_plan,
        developer_tier: access.developer_plan.clone(),
        developer_plan: access.developer_plan,
        email_verified: row.get("emailVerified"),
        banned: row.get("banned"),
        suspended: row.get("suspended"),
        created_at: row.get("createdAt"),
        login_otp_required: row.get("loginOtpRequired"),
        two_factor_enabled: row.get("twoFactorEnabled"),
        terms_agreed_at: row.get("termsAgreedAt"),
        terms_version: row.get("termsVersion"),
        privacy_agreed_at: row.get("privacyAgreedAt"),
        privacy_version: row.get("privacyVersion"),
        locked_until: row.get("lockedUntil"),
        deactivated: row.get("deactivated"),
        deletion_requested_at: row.get("deletionRequestedAt"),
        session_id: session.session_id,
        login_otp_pending,
        two_factor_pending,
        tenant_selection: TenantSelection::from_headers(headers),
    }))
}

/// `ensureAuthenticatedUserTenancy`: shares the TypeScript readiness key (a
/// plain `"1"`), so a repair by either runtime is visible to the other.
async fn ensure_authenticated_tenancy(context: &IdentityContext<'_>, user_id: &str) {
    let key = format!("personal-tenancy:ready:{user_id}");
    if context.cache.exists(&key).await == Some(true) {
        return;
    }
    match ensure_personal_tenant(context.pool, user_id).await {
        Ok(_) => {
            context
                .cache
                .set_ex(&key, "1", PERSONAL_TENANCY_CACHE_TTL_SECONDS)
                .await
        }
        Err(error) => {
            tracing::error!(error = %error, "[tenancy] Failed to ensure authenticated personal tenancy")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_emails() {
        assert!(is_reserved_work_email(" Someone@Wellfriend.dev "));
        assert!(!is_reserved_work_email("support@wellfriend.dev"));
        assert!(!is_reserved_work_email("someone@example.com"));
    }
}
