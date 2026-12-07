//! Per-request context: verified transport facts, the reference id and
//! the guards every route handler uses before it reads a body or a record.

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method};

use crate::errors::{ApiError, reference_id};
use crate::identity::{AssuranceOptions, CurrentUser, IdentityContext, current_user};
use crate::policy::{PolicyDecision, PolicyInput, evaluate_active_policy};
use crate::state::AppState;
use crate::tenancy::{
    ActiveTenant, ActiveTenantError, OrgSelector, PersonalTenant, TenantSelection,
    active_tenant_of, resolve_active_tenant,
};
use crate::transport::{TRANSPORT_HEADER, TransportFacts};

#[derive(Debug, Clone)]
pub struct Ctx {
    pub state: AppState,
    pub headers: HeaderMap,
    pub method: Method,
    pub path_and_query: String,
    pub reference_id: String,
    pub facts: TransportFacts,
}

impl FromRequestParts<AppState> for Ctx {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let reference = reference_id(&parts.headers);
        let path_and_query = parts
            .uri
            .path_and_query()
            .map_or_else(|| parts.uri.path().to_owned(), |pq| pq.as_str().to_owned());
        let header = parts
            .headers
            .get(TRANSPORT_HEADER)
            .and_then(|value| value.to_str().ok());
        let now_ms = chrono::Utc::now().timestamp_millis();
        let facts = state
            .config
            .transport_key
            .verify(header, parts.method.as_str(), &path_and_query, now_ms)
            .map_err(|error| {
                ApiError::new("FORBIDDEN", reference.clone())
                    .context("core-rs:transport")
                    .cause(error)
            })?;
        Ok(Self {
            state: state.clone(),
            headers: parts.headers.clone(),
            method: parts.method.clone(),
            path_and_query,
            reference_id: reference,
            facts,
        })
    }
}

/// An authenticated caller admitted by `requireApiAuth`.
#[derive(Debug, Clone)]
pub struct ApiUser {
    pub user: CurrentUser,
}

/// `getFullAuth` failure reasons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FullAuthFailure {
    Unauthenticated,
    OtpPending,
    TwoFactorPending,
    LegalPending,
    AccountBlocked,
}

fn normalized_origin(value: &str) -> Option<String> {
    let parsed = url::Url::parse(value).ok()?;
    match parsed.origin() {
        url::Origin::Tuple(..) => Some(parsed.origin().ascii_serialization()),
        url::Origin::Opaque(_) => None,
    }
}

impl Ctx {
    pub fn error(&self, code: &str) -> ApiError {
        ApiError::new(code, self.reference_id.clone())
    }

    pub fn identity(&self) -> IdentityContext<'_> {
        IdentityContext {
            pool: &self.state.pool,
            cache: &self.state.cache,
            credentials: &self.state.config.credentials,
        }
    }

    /// `isSameOriginRequest(request, { allowMissingOrigin: !isProductionRuntime() })`.
    pub fn same_origin_mutation(&self) -> bool {
        let Some(origin) = self
            .headers
            .get(axum::http::header::ORIGIN)
            .and_then(|v| v.to_str().ok())
        else {
            return !self.facts.production;
        };
        if origin.is_empty() {
            return !self.facts.production;
        }
        match (&self.facts.public_origin, normalized_origin(origin)) {
            (Some(expected), Some(actual)) => *expected == actual,
            _ => false,
        }
    }

    /// `getCurrentUser(options)`.
    pub async fn current_user(
        &self,
        options: AssuranceOptions,
    ) -> Result<Option<CurrentUser>, ApiError> {
        let user = current_user(&self.identity(), &self.headers, options)
            .await
            .map_err(|error| {
                self.error("INTERNAL_ERROR")
                    .context("core-rs:identity")
                    .cause(error)
            })?;
        // r52 (QF-3781): a refusal of this request names who made it.
        if let Some(user) = &user {
            crate::error_events::note_actor(
                crate::error_events::ActorKind::User,
                &user.id,
                Some(&user.customer_id),
            );
        }
        Ok(user)
    }

    /// QF-4616 (security assessment 2026-11-10 WF-189): the signed-in user
    /// with the same legal-acceptance and IP/device moderation checks as
    /// [`Self::require_api_auth`], for routes that also serve guests or pages
    /// (`None` when nobody is signed in). A user who still has to accept the
    /// current terms gets `LEGAL_ACCEPTANCE_REQUIRED`; a moderated address or
    /// device `ACCOUNT_BLOCKED`.
    pub async fn admitted_user(&self) -> Result<Option<CurrentUser>, ApiError> {
        let Some(user) = self.current_user(AssuranceOptions::default()).await? else {
            return Ok(None);
        };
        if !self
            .has_required_legal_acceptance(&user)
            .await
            .map_err(|e| self.error("INTERNAL_ERROR").cause(e))?
        {
            return Err(self.error("LEGAL_ACCEPTANCE_REQUIRED").status(428));
        }
        if self
            .moderation_block_for_current_request(&user.id)
            .await
            .map_err(|e| self.error("INTERNAL_ERROR").cause(e))?
            .is_some()
        {
            return Err(self.error("ACCOUNT_BLOCKED").status(403));
        }
        Ok(Some(user))
    }

    /// `getFullAuth()`.
    pub async fn full_auth(&self) -> Result<Result<CurrentUser, FullAuthFailure>, ApiError> {
        let options = AssuranceOptions {
            allow_pending_login_otp: true,
            allow_pending_two_factor: true,
        };
        let Some(user) = self.current_user(options).await? else {
            return Ok(Err(FullAuthFailure::Unauthenticated));
        };
        if user.login_otp_pending {
            return Ok(Err(FullAuthFailure::OtpPending));
        }
        if user.two_factor_pending {
            return Ok(Err(FullAuthFailure::TwoFactorPending));
        }
        if !self
            .has_required_legal_acceptance(&user)
            .await
            .map_err(|e| self.error("INTERNAL_ERROR").cause(e))?
        {
            return Ok(Err(FullAuthFailure::LegalPending));
        }
        if user.banned || user.suspended {
            return Ok(Err(FullAuthFailure::AccountBlocked));
        }
        let locked = user.deactivated
            || user.deletion_requested_at.is_some()
            || user
                .locked_until
                .is_some_and(|until| until > crate::time::now());
        if locked
            || self
                .moderation_block_for_current_request(&user.id)
                .await
                .map_err(|e| self.error("INTERNAL_ERROR").cause(e))?
                .is_some()
        {
            return Ok(Err(FullAuthFailure::AccountBlocked));
        }
        Ok(Ok(user))
    }

    /// `requireApiAuth()`: the same refusal codes and statuses.
    pub async fn require_api_auth(&self) -> Result<ApiUser, ApiError> {
        match self.full_auth().await? {
            Ok(user) => Ok(ApiUser { user }),
            Err(FullAuthFailure::LegalPending) => {
                Err(self.error("LEGAL_ACCEPTANCE_REQUIRED").status(428))
            }
            Err(FullAuthFailure::AccountBlocked) => Err(self.error("ACCOUNT_BLOCKED").status(403)),
            Err(FullAuthFailure::OtpPending) => Err(self.error("LOGIN_OTP_REQUIRED").status(401)),
            Err(FullAuthFailure::TwoFactorPending) => {
                Err(self.error("TWO_FACTOR_REQUIRED").status(401))
            }
            Err(FullAuthFailure::Unauthenticated) => Err(self.error("").status(401)),
        }
    }

    /// `hasRequiredLegalAcceptance(user)`.
    async fn has_required_legal_acceptance(&self, user: &CurrentUser) -> Result<bool, sqlx::Error> {
        crate::legal::has_required_acceptance(
            &self.state.pool,
            &user.id,
            crate::legal::StoredAgreements {
                terms_agreed_at: user.terms_agreed_at,
                terms_version: user.terms_version.as_deref(),
                privacy_agreed_at: user.privacy_agreed_at,
                privacy_version: user.privacy_version.as_deref(),
            },
        )
        .await
    }

    /// `getModerationBlockForCurrentRequest(userId)`: the trusted client
    /// address (no lookup without one) and this request's user agent.
    pub async fn moderation_block_for_current_request(
        &self,
        user_id: &str,
    ) -> Result<Option<crate::moderation::ModerationBlock>, sqlx::Error> {
        let user_agent = crate::moderation::user_agent(&self.headers);
        crate::moderation::block(
            &self.state.pool,
            user_id,
            self.facts.client_ip.as_deref(),
            user_agent.as_deref(),
        )
        .await
    }

    /// `getModerationBlockForRequest(userId, request)`: as above, with
    /// `clientIpFromRequest`'s `"unknown"` when there is no trusted address.
    pub async fn moderation_block_for_request(
        &self,
        user_id: &str,
    ) -> Result<Option<crate::moderation::ModerationBlock>, sqlx::Error> {
        let user_agent = crate::moderation::user_agent(&self.headers);
        crate::moderation::block(
            &self.state.pool,
            user_id,
            Some(self.facts.client_ip.as_deref().unwrap_or("unknown")),
            user_agent.as_deref(),
        )
        .await
    }

    /// The signed-in session behind this request, read-only (no activity,
    /// grant or tenancy writes); `None` without a valid, unexpired session.
    pub async fn session_record(
        &self,
    ) -> Result<Option<crate::identity::SessionRecord>, sqlx::Error> {
        let Ok(token) = self.state.config.credentials.token(&self.headers) else {
            return Ok(None);
        };
        crate::identity::read_session(&self.state.pool, &token).await
    }

    pub async fn document_context(
        &self,
        action: &str,
    ) -> Result<Option<DocumentContext>, ApiError> {
        let Some(user) = self.admitted_user().await? else {
            return Ok(None);
        };
        self.policy_context(user, action).await
    }

    /// The tenant + policy half of `dashboardDocumentContext`, for an
    /// already-admitted user, in this request's active tenant (design §2):
    /// the personal tenant without a `wf_org` selector (exactly the old
    /// path), else the selected organisation, whose membership and
    /// organisation must be active and whose role decides. A stale selector
    /// makes the context unavailable.
    pub async fn policy_context(
        &self,
        user: CurrentUser,
        action: &str,
    ) -> Result<Option<DocumentContext>, ApiError> {
        let pool = &self.state.pool;
        let internal = |e: sqlx::Error| {
            self.error("INTERNAL_ERROR")
                .context("core-rs:policy")
                .cause(e)
        };
        let user = user.with_tenant_selection(TenantSelection::from_headers(&self.headers));
        let active = match active_tenant_of(pool, &user).await {
            Ok(Some(active)) => active,
            Ok(None) | Err(ActiveTenantError::AccessDenied) => return Ok(None),
            // QF-9190: a suspended organisation is said so, not "unavailable".
            Err(ActiveTenantError::Suspended) => return Err(self.organisation_suspended()),
            Err(ActiveTenantError::Database(error)) => return Err(internal(error)),
        };
        let policy =
            evaluate_active_policy(pool, PolicyInput::active(&user, action, &active), &active)
                .await
                .map_err(internal)?;
        if !policy.allowed() {
            return Ok(None);
        }
        Ok(Some(DocumentContext {
            user,
            tenant: active.tenant.clone(),
            active,
            policy,
        }))
    }

    /// QF-9190: `ORGANISATION_SUSPENDED` (403), the one refusal of every
    /// org-scoped request in a suspended or closed organisation.
    pub fn organisation_suspended(&self) -> ApiError {
        self.error(crate::tenancy::ORGANISATION_SUSPENDED)
            .status(403)
            .context("core-rs:active-tenant")
    }

    /// The `wf_org` organisation selector of a browser session (design §2):
    /// `None` without exactly one well-formed cookie.
    pub fn organisation_selector(&self) -> Option<OrgSelector> {
        OrgSelector::from_cookie_headers(&self.headers)
    }

    /// The active tenant `user` acts in for this request (design §2): its
    /// [`TenantSelection`] resolved, or `ORGANISATION_ACCESS_DENIED` (403) for
    /// a selection the user may not act in. `Ok(None)` is an account without
    /// a personal tenant, as before.
    pub async fn tenant_of(&self, user: &CurrentUser) -> Result<Option<ActiveTenant>, ApiError> {
        match active_tenant_of(&self.state.pool, user).await {
            Ok(tenant) => Ok(tenant),
            Err(ActiveTenantError::AccessDenied) => Err(self
                .error("ORGANISATION_ACCESS_DENIED")
                .status(403)
                .context("core-rs:active-tenant")),
            Err(ActiveTenantError::Suspended) => Err(self.organisation_suspended()),
            Err(ActiveTenantError::Database(error)) => Err(self
                .error("INTERNAL_ERROR")
                .context("core-rs:active-tenant")
                .cause(error)),
        }
    }

    /// The request's active tenant for `user_id` (design §2): the personal
    /// tenant without a selector, else the selected organisation or
    /// `ORGANISATION_ACCESS_DENIED`.
    pub async fn active_tenant(&self, user_id: &str) -> Result<Option<ActiveTenant>, ApiError> {
        match resolve_active_tenant(
            &self.state.pool,
            user_id,
            self.organisation_selector().as_ref(),
        )
        .await
        {
            Ok(tenant) => Ok(tenant),
            Err(ActiveTenantError::AccessDenied) => Err(self
                .error("ORGANISATION_ACCESS_DENIED")
                .context("core-rs:active-tenant")),
            Err(ActiveTenantError::Suspended) => Err(self.organisation_suspended()),
            Err(ActiveTenantError::Database(error)) => Err(self
                .error("INTERNAL_ERROR")
                .context("core-rs:active-tenant")
                .cause(error)),
        }
    }
}

#[derive(Debug, Clone)]
pub struct DocumentContext {
    pub user: CurrentUser,
    /// The active tenant's `PersonalTenant` fields (the personal tenant
    /// without a selector), for the existing readers.
    pub tenant: PersonalTenant,
    /// The active tenant with its kind, primary owner and billing subject.
    pub active: ActiveTenant,
    pub policy: PolicyDecision,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins_normalise_like_the_url_constructor() {
        assert_eq!(
            normalized_origin("https://Documents.Wellfriend.dev:443").as_deref(),
            Some("https://documents.wellfriend.dev")
        );
        assert_eq!(normalized_origin("null"), None);
        assert_eq!(
            normalized_origin("http://localhost:3000/").as_deref(),
            Some("http://localhost:3000")
        );
    }
}
