//! `/api/ocr/v1/billing/**`: page purchases for a signed-in person, and the
//! payment provider's webhook.
//!
//! | Method | Path | |
//! |---|---|---|
//! | GET | `/billing/tiers` | the tier table, limits and what each quick pick buys |
//! | GET, POST | `/billing/top-ups` | history; quote + checkout (`Idempotency-Key`), in USD or a currency of the local price table |
//! | GET, POST, DELETE | `/billing/plan` | the browser plan; start it; cancel at the period end |
//! | POST | `/billing/webhook` | provider → OCR, Standard Webhooks with OCR's own secret |
//!
//! Purchases need a browser session (an API key cannot buy). When the payment
//! settings are missing a checkout answers `503 billing_not_configured`,
//! never a 500.

use std::sync::Arc;

use axum::Extension;
use axum::body::Body;
use axum::extract::Query;
use axum::response::Response;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use wf_foundation::Ctx;
use wf_foundation::http::no_store_json;
use wf_foundation::time::now;

use super::events::{self, Retry};
use super::pricing::{MAX_USD, MIN_USD, Quote, TierTable};
use super::provider::{self, ProviderError};
use super::records::{self, Outcome};
use super::{PLAN_PAGES, PLAN_PRICE_USD, QUICK_PICKS_USD};
use crate::auth::{Caller, Via};
use crate::config::OcrConfig;
use crate::error::{ApiCode, ApiResult, OcrApiError};
use crate::{api, idempotency, webhooks};

const MAX_EVENT_BYTES: usize = 1024 * 1024;

/// A signed-in person (purchases are never made with an API key): the
/// caller and the e-mail address the checkout is prefilled with.
fn buyer(caller: &Caller) -> ApiResult<Option<&str>> {
    match &caller.via {
        Via::Session { email, .. } => Ok(Some(email.as_str()).filter(|e| !e.is_empty())),
        Via::ApiKey { .. } | Via::Guest { .. } => {
            Err(OcrApiError::new(ApiCode::Forbidden).message("Sign in to buy pages."))
        }
    }
}

fn not_configured() -> OcrApiError {
    OcrApiError::new(ApiCode::BillingNotConfigured)
}

fn provider_error(error: ProviderError) -> OcrApiError {
    match error {
        ProviderError::NotConfigured => not_configured(),
        other => OcrApiError::new(ApiCode::PaymentProviderUnavailable).detail(other),
    }
}

async fn tiers(ctx: &Ctx) -> ApiResult<TierTable> {
    records::tier_table(&ctx.state.pool)
        .await?
        .ok_or_else(|| not_configured().detail("no valid top-up tier table"))
}

fn quote_json(quote: &Quote) -> Value {
    json!({
        "amount_usd": quote.usd,
        "pages": quote.pages(),
        "base_pages": quote.base_pages,
        "bonus_pages": quote.bonus_pages,
        "tier": { "min_usd": quote.tier.min_usd, "pages": quote.tier.pages },
    })
}

/// What the checkout charges for `quote` in `currency` (USD when absent),
/// and the top-up product of that currency. Another currency is priced only
/// from the local table (architecture §3.1): never converted, never invented.
fn charge_for(
    payments: &super::config::PaymentsConfig,
    quote: &Quote,
    currency: Option<&str>,
) -> ApiResult<(records::Charge, String)> {
    let refused = |message: String| OcrApiError::invalid(message).with("param", "currency");
    let currency = currency.map(str::trim).filter(|c| !c.is_empty());
    let Some(code) = currency.filter(|c| !c.eq_ignore_ascii_case("USD")) else {
        let product = payments.top_up_product.clone().ok_or_else(not_configured)?;
        return Ok((records::Charge::usd(quote), product));
    };
    let code = code.to_ascii_uppercase();
    let local = payments
        .local_prices
        .currency(&code)
        .ok_or_else(|| refused(format!("Top-ups are not sold in {code}; pay in USD.")))?;
    let amount_minor = local.price(quote.usd).ok_or_else(|| {
        refused(format!(
            "${} has no {code} price; choose another amount or pay in USD.",
            quote.usd
        ))
    })?;
    Ok((
        records::Charge {
            currency: code,
            amount_minor,
        },
        local.product_id.clone(),
    ))
}

/// A JSON object body with only the named fields.
async fn object_body(ctx: &Ctx, body: Body, allowed: &[&str]) -> ApiResult<Value> {
    let bytes = crate::upload::read_limited(&ctx.headers, body, 16 * 1024)
        .await
        .map_err(|_| OcrApiError::invalid("The body is too large."))?;
    let input: Value = if bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&bytes)
            .map_err(|_| OcrApiError::invalid("The body is not valid JSON."))?
    };
    let object = input
        .as_object()
        .ok_or_else(|| OcrApiError::invalid("The body must be a JSON object."))?;
    if let Some(unknown) = object.keys().find(|k| !allowed.contains(&k.as_str())) {
        return Err(OcrApiError::invalid(format!("Unknown field {unknown:?}."))
            .with("param", unknown.as_str()));
    }
    Ok(input)
}

/// `GET /billing/tiers`.
pub async fn get_tiers(ctx: Ctx, Extension(config): Extension<Arc<OcrConfig>>) -> Response {
    api::run(&ctx, async {
        let caller = api::caller(&ctx, &config, false).await?;
        if config.credit_billing {
            // QF-3244: no OCR page price, pack or plan is quoted while OCR is billed in credits.
            let _ = &caller;
            return Err(withdrawn());
        }
        buyer(&caller)?;
        let table = records::tier_table(&ctx.state.pool).await?;
        let payments = &config.payments;
        let quick_picks: Vec<Value> = match &table {
            Some(table) => QUICK_PICKS_USD
                .iter()
                .filter_map(|usd| table.quote(*usd).ok())
                .map(|quote| quote_json(&quote))
                .collect(),
            None => Vec::new(),
        };
        Ok(no_store_json(
            200,
            &json!({
                "object": "ocr.billing_tiers",
                "currency": "USD",
                "min_usd": MIN_USD,
                "max_usd": MAX_USD,
                "tiers": table.as_ref().map_or_else(Vec::new, |table| table.tiers().iter().map(|tier| json!({
                    "min_usd": tier.min_usd,
                    "pages": tier.pages,
                })).collect()),
                "quick_picks": quick_picks,
                "plan": { "price_usd": PLAN_PRICE_USD, "pages_per_period": PLAN_PAGES },
                "local_currencies": if table.is_some() && payments.top_ups_ready() {
                    payments.local_prices.tiers_json(&QUICK_PICKS_USD)
                } else {
                    json!([])
                },
                "available": {
                    "top_ups": table.is_some() && payments.top_ups_ready(),
                    "plan": payments.plan_ready(),
                },
            }),
        ))
    })
    .await
}

#[derive(Deserialize)]
pub struct ListQuery {
    limit: Option<String>,
    cursor: Option<String>,
}

/// `GET /billing/top-ups`: newest first, `limit` 1–100 (20), `cursor` the
/// last id of the page before.
pub async fn list_top_ups(
    ctx: Ctx,
    Extension(config): Extension<Arc<OcrConfig>>,
    Query(query): Query<ListQuery>,
) -> Response {
    api::run(&ctx, async {
        let caller = api::caller(&ctx, &config, false).await?;
        buyer(&caller)?;
        let limit = match query.limit.as_deref() {
            None => 20,
            Some(raw) => raw
                .parse::<i64>()
                .ok()
                .filter(|n| (1..=100).contains(n))
                .ok_or_else(|| {
                    OcrApiError::invalid("limit must be 1-100.").with("param", "limit")
                })?,
        };
        let cursor = query.cursor.as_deref().filter(|c| !c.is_empty());
        let mut rows =
            records::list_top_ups(&ctx.state.pool, &caller.user_id, limit + 1, cursor).await?;
        let has_more = rows.len() as i64 > limit;
        rows.truncate(limit as usize);
        Ok(no_store_json(
            200,
            &json!({
                "object": "list",
                "data": rows.iter().map(records::top_up_json).collect::<Vec<_>>(),
                "has_more": has_more,
                "next_cursor": if has_more { rows.last().map(|row| row.id.clone()) } else { None },
            }),
        ))
    })
    .await
}

/// QF-3240: OCR plans and page packs are withdrawn from sale.
fn withdrawn() -> OcrApiError {
    OcrApiError::new(ApiCode::ProductWithdrawn)
}

/// `POST /billing/top-ups` `{ "amount_usd": 10, "currency"?: "INR" }`: the
/// quote, a pending top-up and the provider's hosted checkout. The pages come
/// from the USD amount; another currency charges the local table's fixed
/// price of that amount. Pages arrive only when the payment webhook confirms
/// it.
pub async fn create_top_up(
    ctx: Ctx,
    Extension(config): Extension<Arc<OcrConfig>>,
    body: Body,
) -> Response {
    api::run(&ctx, async {
        let caller = api::caller(&ctx, &config, true).await?;
        if config.credit_billing {
            let _ = &caller;
            return Err(withdrawn());
        }
        let email = buyer(&caller)?;
        let key = idempotency::require_key(&ctx.headers)?;
        let input = object_body(&ctx, body, &["amount_usd", "currency"]).await?;
        let range = || {
            OcrApiError::invalid(format!(
                "amount_usd must be a whole number of dollars from {MIN_USD} to {MAX_USD}."
            ))
            .with("param", "amount_usd")
        };
        let usd = input
            .get("amount_usd")
            .and_then(Value::as_i64)
            .filter(|usd| (MIN_USD..=MAX_USD).contains(usd))
            .ok_or_else(range)?;
        let payments = &config.payments;
        let (true, Some(mode)) = (payments.top_ups_ready(), payments.mode) else {
            return Err(not_configured());
        };
        let quote = tiers(&ctx).await?.quote(usd).map_err(|_| range())?;
        let currency = match input.get("currency") {
            None | Some(Value::Null) => None,
            Some(Value::String(code)) => Some(code.as_str()),
            Some(_) => {
                return Err(OcrApiError::invalid("currency must be a currency code.")
                    .with("param", "currency"));
            }
        };
        let (charge, product) = charge_for(payments, &quote, currency)?;
        let pool = &ctx.state.pool;
        let current = now();
        let scope = "POST /api/ocr/v1/billing/top-ups";
        let fingerprint = idempotency::fingerprint(&[
            scope.as_bytes(),
            idempotency::canonical_json(&input).as_bytes(),
        ]);
        let claim =
            match idempotency::begin(pool, &caller.user_id, &key, scope, &fingerprint).await? {
                idempotency::Begin::Replay { status, body, .. } => {
                    return Ok(idempotency::replay_response(status, &body));
                }
                idempotency::Begin::Proceed(claim) => claim,
            };
        let result: ApiResult<Response> = async {
            let top_up =
                records::insert_top_up(pool, &caller.user_id, &key, &quote, &charge, mode).await?;
            if top_up.usd_amount != quote.usd
                || top_up.currency != charge.currency
                || top_up.amount_minor != charge.amount_minor
                || top_up.provider_checkout_id.is_some()
            {
                return Err(OcrApiError::new(ApiCode::IdempotencyConflict));
            }
            let body = provider::top_up_checkout_body(
                payments,
                &top_up.id,
                &caller.user_id,
                &product,
                &charge,
                email,
            );
            let checkout = match provider::create_checkout(payments, &body).await {
                Ok(checkout) => checkout,
                Err(error) => {
                    records::discard_unopened_top_up(pool, &top_up.id).await;
                    return Err(provider_error(error));
                }
            };
            records::set_top_up_checkout(pool, &top_up.id, &checkout.session_id, current).await?;
            let response = json!({
                "object": "ocr.top_up_checkout",
                "top_up": records::top_up_json(&top_up),
                "quote": quote_json(&quote),
                "charge": { "currency": charge.currency, "amount_minor": charge.amount_minor },
                "checkout_url": checkout.url,
            });
            idempotency::complete(pool, &claim, 201, &response, Some(&top_up.id)).await?;
            Ok(no_store_json(201, &response))
        }
        .await;
        if result.is_err() {
            idempotency::abandon(pool, &claim).await;
        }
        result
    })
    .await
}

fn plan_body(plan: Option<&records::PlanRow>, config: &OcrConfig) -> Value {
    json!({
        "object": "ocr.plan_state",
        "plan": plan.map(records::plan_json),
        "price_usd": PLAN_PRICE_USD,
        "pages_per_period": PLAN_PAGES,
        "available": config.payments.plan_ready(),
    })
}

/// `GET /billing/plan`: the current browser plan, or `null`.
pub async fn get_plan(ctx: Ctx, Extension(config): Extension<Arc<OcrConfig>>) -> Response {
    api::run(&ctx, async {
        let caller = api::caller(&ctx, &config, false).await?;
        buyer(&caller)?;
        let plan = records::current_plan(&ctx.state.pool, &caller.user_id).await?;
        Ok(no_store_json(200, &plan_body(plan.as_ref(), &config)))
    })
    .await
}

/// `POST /billing/plan`: a checkout for the $5/month browser plan.
pub async fn start_plan(
    ctx: Ctx,
    Extension(config): Extension<Arc<OcrConfig>>,
    body: Body,
) -> Response {
    api::run(&ctx, async {
        let caller = api::caller(&ctx, &config, true).await?;
        if config.credit_billing {
            let _ = &caller;
            return Err(withdrawn());
        }
        let email = buyer(&caller)?;
        let key = idempotency::require_key(&ctx.headers)?;
        let input = object_body(&ctx, body, &[]).await?;
        let payments = &config.payments;
        let (true, Some(mode)) = (payments.plan_ready(), payments.mode) else {
            return Err(not_configured());
        };
        let pool = &ctx.state.pool;
        let current = now();
        let scope = "POST /api/ocr/v1/billing/plan";
        let fingerprint = idempotency::fingerprint(&[
            scope.as_bytes(),
            idempotency::canonical_json(&input).as_bytes(),
        ]);
        let claim =
            match idempotency::begin(pool, &caller.user_id, &key, scope, &fingerprint).await? {
                idempotency::Begin::Replay { status, body, .. } => {
                    return Ok(idempotency::replay_response(status, &body));
                }
                idempotency::Begin::Proceed(claim) => claim,
            };
        let result: ApiResult<Response> = async {
            // One open plan checkout per person (a second, concurrent one
            // could be paid too: two subscriptions).
            let plan =
                match records::open_plan_checkout(pool, &caller.user_id, &key, mode, PLAN_PAGES)
                    .await?
                {
                    records::PlanCheckout::Create(plan) => plan,
                    records::PlanCheckout::Reuse(plan, url) => {
                        let mut response = plan_body(Some(&plan), &config);
                        response["object"] = json!("ocr.plan_checkout");
                        response["checkout_url"] = json!(url);
                        idempotency::complete(pool, &claim, 201, &response, Some(&plan.id)).await?;
                        return Ok(no_store_json(201, &response));
                    }
                    records::PlanCheckout::Opening => {
                        let mut busy = OcrApiError::new(ApiCode::IdempotencyConflict)
                            .message("Your browser plan checkout is being opened; retry shortly.");
                        busy.retry_after = Some(5);
                        return Err(busy);
                    }
                    records::PlanCheckout::Active => {
                        return Err(OcrApiError::new(ApiCode::PlanAlreadyActive));
                    }
                };
            let body = provider::plan_checkout_body(payments, &plan.id, &caller.user_id, email);
            let checkout = match provider::create_checkout(payments, &body).await {
                Ok(checkout) => checkout,
                Err(error) => {
                    records::discard_unopened_plan(pool, &plan.id).await;
                    return Err(provider_error(error));
                }
            };
            records::set_plan_checkout(
                pool,
                &plan.id,
                &checkout.session_id,
                &checkout.url,
                current,
            )
            .await?;
            let mut response = plan_body(Some(&plan), &config);
            response["object"] = json!("ocr.plan_checkout");
            response["checkout_url"] = json!(checkout.url);
            idempotency::complete(pool, &claim, 201, &response, Some(&plan.id)).await?;
            Ok(no_store_json(201, &response))
        }
        .await;
        if result.is_err() {
            idempotency::abandon(pool, &claim).await;
        }
        result
    })
    .await
}

/// `DELETE /billing/plan`: no renewal; the paid month's pages stay usable
/// until the period ends (architecture §19.5).
pub async fn cancel_plan(ctx: Ctx, Extension(config): Extension<Arc<OcrConfig>>) -> Response {
    api::run(&ctx, async {
        let caller = api::caller(&ctx, &config, true).await?;
        buyer(&caller)?;
        idempotency::require_key(&ctx.headers)?;
        let pool = &ctx.state.pool;
        let plan = records::current_plan(pool, &caller.user_id)
            .await?
            .filter(|plan| matches!(plan.status.as_str(), "active" | "on_hold" | "pending"))
            .ok_or_else(|| {
                OcrApiError::new(ApiCode::NotFound).message("There is no browser plan to cancel.")
            })?;
        if plan.cancel_at_period_end {
            return Ok(no_store_json(200, &plan_body(Some(&plan), &config)));
        }
        if let Some(subscription) = plan.provider_subscription_id.as_deref() {
            provider::cancel_at_period_end(&config.payments, subscription)
                .await
                .map_err(provider_error)?;
        }
        let plan = records::mark_plan_cancelling(pool, &plan.id, now()).await?;
        Ok(no_store_json(200, &plan_body(Some(&plan), &config)))
    })
    .await
}

/// `POST /billing/webhook`: the provider's events, verified with OCR's own
/// signing secret, recorded once per event id and applied
/// ([`events::handle`]). Events that are not OCR's are acknowledged and
/// ignored; a failure answers 5xx so the provider delivers the event again.
pub async fn webhook(
    ctx: Ctx,
    Extension(config): Extension<Arc<OcrConfig>>,
    body: Body,
) -> Response {
    api::run(&ctx, async {
        if let Some(ip) = ctx.facts.client_ip.as_deref() {
            api::throttle(&ctx, &format!("ocr:billing-webhook:{ip}"), 600).await?;
        }
        let Some(secret) = config.payments.webhook_secret.as_deref() else {
            return Err(not_configured());
        };
        let raw = crate::upload::read_limited(&ctx.headers, body, MAX_EVENT_BYTES)
            .await
            .map_err(|_| {
                OcrApiError::new(ApiCode::Engine(ocr_core::OcrErrorCode::FileTooLarge))
                    .message("The event is larger than 1 MB.")
            })?;
        let event_id = ctx
            .headers
            .get("webhook-id")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let Some(event) = signed_event(secret, &ctx.headers, &raw) else {
            return Err(OcrApiError::invalid("The event signature is not valid."));
        };
        let event_type = event.get("type").and_then(Value::as_str).unwrap_or("");
        let data = event.get("data").cloned().unwrap_or(Value::Null);
        let pool = &ctx.state.pool;
        let current = now();
        // When the provider says the event happened (orders disputes).
        let occurred_at = events::date(&event, "timestamp").unwrap_or(current);
        let digest = hex::encode(Sha256::digest(&raw));
        if let Some(outcome) =
            records::record_event(pool, &event_id, event_type, &digest, current).await?
        {
            return Ok(no_store_json(
                200,
                &json!({ "ok": true, "duplicate": true, "outcome": outcome }),
            ));
        }
        match events::handle(
            pool,
            &config.payments,
            &event_id,
            event_type,
            &data,
            occurred_at,
            current,
        )
        .await
        {
            Ok(handled) => {
                records::finish_event(
                    pool,
                    &event_id,
                    handled.outcome,
                    handled.reason.as_deref(),
                    &handled.subject,
                    now(),
                )
                .await?;
                Ok(no_store_json(
                    200,
                    &json!({
                        "ok": true,
                        "outcome": handled.outcome.as_str(),
                        "ignored": handled.outcome == Outcome::Ignored,
                    }),
                ))
            }
            Err(retry) => {
                let reason = retry.to_string();
                records::finish_event(
                    pool,
                    &event_id,
                    Outcome::Failed,
                    Some(&reason.chars().take(200).collect::<String>()),
                    &records::Subject::default(),
                    now(),
                )
                .await?;
                Err(match retry {
                    Retry::NotConfigured => not_configured(),
                    Retry::Later(detail) => OcrApiError::internal(detail),
                })
            }
        }
    })
    .await
}

/// Whether a request carries a provider event signed with OCR's own secret
/// (`webhook-id`, `webhook-timestamp`, `webhook-signature`, five minutes'
/// tolerance), and the event it carries.
fn signed_event(secret: &str, headers: &axum::http::HeaderMap, raw: &[u8]) -> Option<Value> {
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned()
    };
    let (event_id, signature) = (header("webhook-id"), header("webhook-signature"));
    let timestamp = header("webhook-timestamp").trim().parse::<i64>().ok()?;
    let text = std::str::from_utf8(raw).ok().filter(|t| !t.is_empty())?;
    if event_id.is_empty()
        || !webhooks::verify(
            secret,
            &event_id,
            timestamp,
            text,
            &signature,
            chrono::Utc::now().timestamp(),
        )
    {
        return None;
    }
    serde_json::from_str(text).ok()
}

/// The payments webhook while `WELLFRIEND_OCR_ENABLED` is off (architecture
/// §2.4.3): an event signed with OCR's own secret is acknowledged and
/// ignored (`200`, `ignored: true`), so the provider stops redelivering it,
/// and nothing is read from or written to the database. Anything else — no
/// secret configured, no or a wrong signature, an oversized body — gets
/// `None`, and the flag gate answers the core's unknown-route 404 as for
/// every other OCR route.
pub async fn webhook_while_off(
    config: &OcrConfig,
    headers: &axum::http::HeaderMap,
    body: Body,
) -> Option<Response> {
    let secret = config.payments.webhook_secret.as_deref()?;
    let raw = crate::upload::read_limited(headers, body, MAX_EVENT_BYTES)
        .await
        .ok()?;
    let event = signed_event(secret, headers, &raw)?;
    let event_type = event.get("type").and_then(Value::as_str).unwrap_or("");
    tracing::info!(
        event_type,
        "an OCR payment event arrived while OCR is off; acknowledged and ignored"
    );
    Some(no_store_json(
        200,
        &json!({ "ok": true, "outcome": "ignored", "ignored": true, "reason": "ocr_disabled" }),
    ))
}
