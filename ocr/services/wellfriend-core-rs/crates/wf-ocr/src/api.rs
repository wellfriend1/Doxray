//! Shared handler plumbing: the error envelope with the request id, sign-in,
//! the free grant on a signed-in visit ([`crate::free_grant`]), and the per-address and per-key rate
//! limits (architecture §13.5) through the core's Redis limiter
//! (`Cache::throttle`, keys under `ocr:`; Redis is never authoritative for
//! pages, and an unavailable limiter lets the request through).
//!
//! The guest routes (architecture §3.9) admit a Studio guest through
//! [`caller_or_guest`]; every other route keeps [`caller`], which never
//! does.

use std::future::Future;

use axum::http::{HeaderValue, header};
use axum::response::Response;
use wf_foundation::Ctx;
use wf_foundation::studio_guest;
use wf_foundation::time::now;

use crate::auth::{self, Caller, Via};
use crate::config::OcrConfig;
use crate::error::{ApiCode, ApiResult, OcrApiError};
use crate::free_grant;

/// Runs a handler body and renders any error in the OCR envelope.
pub async fn run<F>(ctx: &Ctx, work: F) -> Response
where
    F: Future<Output = ApiResult<Response>>,
{
    match work.await {
        Ok(response) => response,
        Err(error) => error.into_response_with(Some(&ctx.reference_id)),
    }
}

/// Counts one request against `key`'s budget per minute (fails open: the
/// per-address read budget).
pub async fn throttle(ctx: &Ctx, key: &str, limit: i64) -> ApiResult<()> {
    throttle_with(ctx, key, limit, false).await
}

/// QF-4621 (WF-191): the write budget spends engine time and pages, so it
/// fails closed while Redis is unavailable.
pub async fn throttle_closed(ctx: &Ctx, key: &str, limit: i64) -> ApiResult<()> {
    throttle_with(ctx, key, limit, true).await
}

async fn throttle_with(ctx: &Ctx, key: &str, limit: i64, fail_closed: bool) -> ApiResult<()> {
    if let Ok(result) = ctx.state.cache.throttle(key, limit, 60, fail_closed).await
        && !result.allowed
    {
        let mut error = OcrApiError::new(ApiCode::RateLimited);
        error.retry_after = Some(result.retry_after.max(1) as u64);
        return Err(error);
    }
    Ok(())
}

/// The authenticated caller of this request. `write` counts the request
/// against the caller's write budget.
pub async fn caller(ctx: &Ctx, config: &OcrConfig, write: bool) -> ApiResult<Caller> {
    if let Some(ip) = ctx.facts.client_ip.as_deref() {
        throttle(
            ctx,
            &format!("ocr:ip:{ip}"),
            config.limits.requests_per_ip_minute,
        )
        .await?;
    }
    let caller = auth::authenticate(ctx, config).await?;
    if write {
        throttle_closed(
            ctx,
            &format!("ocr:write:{}", caller.rate_identity()),
            config.limits.writes_per_minute,
        )
        .await?;
    }
    if let Via::Session {
        email,
        email_verified,
        ..
    } = &caller.via
    {
        free_grant::on_visit(
            &ctx.state.pool,
            config,
            &caller.user_id,
            email,
            *email_verified,
            now(),
        )
        .await
        .map_err(|error| OcrApiError::internal(format!("free grant: {error}")))?;
    }
    Ok(caller)
}

/// A caller of a guest route, and the guest cookie to set when the guest is
/// new.
pub struct GuestAware {
    pub caller: Caller,
    pub set_cookie: Option<String>,
}

impl GuestAware {
    /// `response` with the new guest's cookie.
    pub fn respond(&self, mut response: Response) -> Response {
        if let Some(cookie) = self
            .set_cookie
            .as_deref()
            .and_then(|cookie| HeaderValue::from_str(cookie).ok())
        {
            response.headers_mut().append(header::SET_COOKIE, cookie);
        }
        response
    }
}

/// [`caller`] on the guest routes: a request with a session or an API key
/// is that caller exactly as on every other route; a request with neither
/// (and no `Authorization` header at all) is the Studio guest its
/// `wf_studio_guest` cookie names, or a new one.
pub async fn caller_or_guest(ctx: &Ctx, config: &OcrConfig, write: bool) -> ApiResult<GuestAware> {
    let signed_in = ctx.headers.contains_key(header::AUTHORIZATION)
        || !matches!(
            ctx.full_auth().await,
            Ok(Err(
                wf_foundation::request::FullAuthFailure::Unauthenticated
            ))
        );
    if signed_in {
        return caller(ctx, config, write).await.map(|caller| GuestAware {
            caller,
            set_cookie: None,
        });
    }
    if let Some(ip) = ctx.facts.client_ip.as_deref() {
        throttle(
            ctx,
            &format!("ocr:ip:{ip}"),
            config.limits.requests_per_ip_minute,
        )
        .await?;
    }
    let guest = studio_guest::resolve(ctx).map_err(|_| {
        OcrApiError::new(ApiCode::EngineBusy)
            .message("OCR without signing in is unavailable right now. Sign in, or retry shortly.")
            .detail("no trusted client address")
    })?;
    let caller = Caller {
        user_id: studio_guest::GUEST_OWNER_USER_ID.to_owned(),
        via: Via::Guest {
            guest_id: guest.id,
            network_key: guest.network_key,
        },
        organisation_id: None,
    };
    if write {
        throttle_closed(
            ctx,
            &format!("ocr:write:{}", caller.rate_identity()),
            config.limits.writes_per_minute,
        )
        .await?;
    }
    Ok(GuestAware {
        caller,
        set_cookie: guest.set_cookie,
    })
}

/// A guest's human check before a job (`wf_foundation::studio_guest`): a
/// pass remembered in the last hour, or a valid `X-Wellfriend-Human-Check`
/// token now.
pub async fn require_human(ctx: &Ctx, guest_id: &str) -> ApiResult<()> {
    match studio_guest::human_check(ctx, guest_id).await? {
        studio_guest::HumanCheck::Passed => Ok(()),
        studio_guest::HumanCheck::Required => Err(OcrApiError::new(ApiCode::HumanCheckRequired)),
        studio_guest::HumanCheck::Unavailable => Err(OcrApiError::new(ApiCode::EngineBusy)
            .message("The security check is unavailable. Try again shortly.")),
    }
}
