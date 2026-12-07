//! The payment provider calls OCR makes, with OCR's own key and products.
//!
//! The request shapes mirror the Wellfriend checkout's (`wf-billing`
//! `dodo::api` and `checkout::provider`: `POST /checkouts` with a
//! `product_cart`, `metadata`, `return_url`/`cancel_url`, `GET
//! /payments/{id}`, `GET /checkouts/{id}`, `GET /subscriptions/{id}`, `PATCH /subscriptions/{id}`
//! with `cancel_at_next_billing_date`), but nothing is shared: OCR metadata
//! carries `ocr_topup_id` / `ocr_plan_id` and `ocr_user_id`, never the
//! `wf_payment_id`, `wf_order_id` or `wf_sku` keys of Wellfriend orders
//! (architecture §3.6), so the Wellfriend webhook never links an OCR payment.
//!
//! Reads are retried twice on a transport failure, 408, 429 or 5xx; a
//! checkout or refund is created once (a second unpaid session would only
//! expire; a refund is never re-sent blindly). Like the Wellfriend client
//! (the `dodopayments` SDK, whose `idempotencyHeader` is unset, and its
//! `wf-billing` port), no idempotency header is sent: a refund is made once
//! by its caller ([`super::plan_payments::refund_duplicate`]), which reads
//! the payment's listed refunds before creating one.

use std::sync::OnceLock;
use std::time::Duration;

use serde_json::{Value, json};

use super::config::PaymentsConfig;

const TIMEOUT: Duration = Duration::from_secs(30);
const READ_RETRIES: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProviderError {
    #[error("the payment provider is not configured")]
    NotConfigured,
    #[error("the payment provider answered {status}")]
    Status { status: u16 },
    #[error("the payment provider could not be reached")]
    Transport,
    #[error("the payment provider's answer was not understood: {0}")]
    Body(String),
    #[error("the payment provider returned an untrusted checkout: {0}")]
    Untrusted(&'static str),
}

fn http() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            // No pooled connection outlives the runtime that opened it.
            .pool_max_idle_per_host(0)
            .build()
            .expect("the OCR payments HTTP client builds")
    })
}

/// `encodeURIComponent` of one path segment.
pub fn segment(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

async fn call(
    config: &PaymentsConfig,
    method: reqwest::Method,
    path: &str,
    body: Option<&Value>,
) -> Result<Value, ProviderError> {
    let (true, Some(key)) = (config.api_ready(), config.api_key.as_deref()) else {
        return Err(ProviderError::NotConfigured);
    };
    let url = format!("{}{path}", config.base_url.trim_end_matches('/'));
    let retries = if method == reqwest::Method::GET {
        READ_RETRIES
    } else {
        0
    };
    let mut attempt = 0;
    loop {
        let mut request = http()
            .request(method.clone(), &url)
            .header("accept", "application/json")
            .header("authorization", format!("Bearer {key}"));
        if let Some(body) = body {
            request = request
                .header("content-type", "application/json")
                .body(body.to_string());
        }
        let outcome = match request.send().await {
            Err(_) => Err(ProviderError::Transport),
            Ok(response) => {
                let status = response.status().as_u16();
                if (200..300).contains(&status) {
                    let bytes = response
                        .bytes()
                        .await
                        .map_err(|_| ProviderError::Transport)?;
                    return serde_json::from_slice(&bytes)
                        .map_err(|error| ProviderError::Body(error.to_string()));
                }
                Err(ProviderError::Status { status })
            }
        };
        let retry = match &outcome {
            Err(ProviderError::Transport) => true,
            Err(ProviderError::Status { status }) => matches!(status, 408 | 429) || *status >= 500,
            _ => false,
        };
        if retry && attempt < retries {
            attempt += 1;
            tokio::time::sleep(Duration::from_millis(250 * u64::from(attempt * attempt))).await;
            continue;
        }
        return outcome;
    }
}

/// A hosted checkout session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkout {
    pub session_id: String,
    pub url: String,
}

/// The provider's hosted checkout must be HTTPS on its own domain.
pub fn trusted_checkout_url(url: &str) -> Result<(), ProviderError> {
    let parsed = url::Url::parse(url).map_err(|_| ProviderError::Untrusted("not a URL"))?;
    if parsed.scheme() != "https" {
        return Err(ProviderError::Untrusted("not HTTPS"));
    }
    let host = parsed.host_str().unwrap_or("");
    if host != "dodopayments.com" && !host.ends_with(".dodopayments.com") {
        return Err(ProviderError::Untrusted("an unexpected host"));
    }
    Ok(())
}

/// `POST /checkouts`.
pub async fn create_checkout(
    config: &PaymentsConfig,
    body: &Value,
) -> Result<Checkout, ProviderError> {
    let answer = call(config, reqwest::Method::POST, "/checkouts", Some(body)).await?;
    let text = |key: &str| {
        answer
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    let (session_id, url) = (text("session_id"), text("checkout_url"));
    if session_id.is_empty() {
        return Err(ProviderError::Body("no session_id".into()));
    }
    trusted_checkout_url(&url)?;
    Ok(Checkout { session_id, url })
}

pub async fn retrieve_payment(config: &PaymentsConfig, id: &str) -> Result<Value, ProviderError> {
    call(
        config,
        reqwest::Method::GET,
        &format!("/payments/{}", segment(id)),
        None,
    )
    .await
}

/// `GET /checkouts/{session_id}`: the hosted checkout's state, with the
/// `payment_id` once the person has paid (or tried to).
pub async fn retrieve_checkout_session(
    config: &PaymentsConfig,
    session_id: &str,
) -> Result<Value, ProviderError> {
    call(
        config,
        reqwest::Method::GET,
        &format!("/checkouts/{}", segment(session_id)),
        None,
    )
    .await
}

pub async fn retrieve_subscription(
    config: &PaymentsConfig,
    id: &str,
) -> Result<Value, ProviderError> {
    call(
        config,
        reqwest::Method::GET,
        &format!("/subscriptions/{}", segment(id)),
        None,
    )
    .await
}

/// `PATCH /subscriptions/{id}` `{ cancel_at_next_billing_date: true }`: the
/// plan runs to the end of the paid month and does not renew.
pub async fn cancel_at_period_end(
    config: &PaymentsConfig,
    id: &str,
) -> Result<Value, ProviderError> {
    call(
        config,
        reqwest::Method::PATCH,
        &format!("/subscriptions/{}", segment(id)),
        Some(&json!({ "cancel_at_next_billing_date": true, "cancel_reason": "cancelled_by_customer" })),
    )
    .await
}

/// `PATCH /subscriptions/{id}` `{ status: "cancelled", cancel_reason }`
/// (the SDK's `subscriptions.update`): the subscription ends now instead of
/// at the end of its paid month, for a subscription OCR refunds whole (a
/// second browser plan of the same person).
pub async fn cancel_now(config: &PaymentsConfig, id: &str) -> Result<Value, ProviderError> {
    call(
        config,
        reqwest::Method::PATCH,
        &format!("/subscriptions/{}", segment(id)),
        Some(&json!({ "status": "cancelled", "cancel_reason": "cancelled_by_merchant" })),
    )
    .await
}

/// `POST /refunds` `{ payment_id, reason, metadata }` (the SDK's
/// `refunds.create`, as `wf-billing`'s `dodo::api::create_refund` and
/// `createDodoRefund` send it): a full refund of the payment (no `items`).
/// Sent once, never retried: the caller checks the payment's listed
/// refunds before a second attempt. Answers the provider's refund
/// (`refund_id`, `status`, `amount`, `currency`).
pub async fn create_refund(
    config: &PaymentsConfig,
    payment_id: &str,
    reason: &str,
    metadata: &Value,
) -> Result<Value, ProviderError> {
    let answer = call(
        config,
        reqwest::Method::POST,
        "/refunds",
        Some(&refund_body(payment_id, reason, metadata)),
    )
    .await?;
    if answer
        .get("refund_id")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
    {
        return Err(ProviderError::Body("no refund_id".into()));
    }
    Ok(answer)
}

/// The body of a full refund, in the key order of `wf-billing`'s builder.
pub fn refund_body(payment_id: &str, reason: &str, metadata: &Value) -> Value {
    json!({ "payment_id": payment_id, "reason": reason, "metadata": metadata })
}

fn return_url(config: &PaymentsConfig, kind: &str, id: &str) -> String {
    match url::Url::parse(&config.return_url) {
        Ok(mut url) => {
            url.query_pairs_mut()
                .append_pair("checkout", kind)
                .append_pair("id", id);
            url.to_string()
        }
        Err(_) => config.return_url.clone(),
    }
}

fn customer(email: Option<&str>) -> Option<Value> {
    email
        .map(str::trim)
        .filter(|email| !email.is_empty())
        .map(|email| json!({ "email": email }))
}

/// The checkout of one top-up: the OCR top-up product of the charge's
/// currency (pay what you want: the USD product, or the local table's
/// product) at the charged amount, with OCR metadata only.
pub fn top_up_checkout_body(
    config: &PaymentsConfig,
    top_up_id: &str,
    user_id: &str,
    product_id: &str,
    charge: &super::records::Charge,
    email: Option<&str>,
) -> Value {
    let back = return_url(config, "top_up", top_up_id);
    let mut body = json!({
        "product_cart": [{ "product_id": product_id, "quantity": 1, "amount": charge.amount_minor }],
        "billing_currency": charge.currency,
        "feature_flags": { "allow_currency_selection": false, "allow_discount_code": false, "redirect_immediately": true },
        "metadata": { "ocr_topup_id": top_up_id, "ocr_user_id": user_id },
        "return_url": back,
        "cancel_url": back,
        "short_link": false,
    });
    if let Some(customer) = customer(email) {
        body["customer"] = customer;
    }
    body
}

/// The checkout that starts a browser plan subscription.
pub fn plan_checkout_body(
    config: &PaymentsConfig,
    plan_id: &str,
    user_id: &str,
    email: Option<&str>,
) -> Value {
    let back = return_url(config, "plan", plan_id);
    let mut body = json!({
        "product_cart": [{ "product_id": config.plan_product, "quantity": 1 }],
        "billing_currency": "USD",
        "feature_flags": { "allow_currency_selection": false, "allow_discount_code": false, "redirect_immediately": true },
        "metadata": { "ocr_plan_id": plan_id, "ocr_user_id": user_id },
        "subscription_data": { "trial_period_days": 0 },
        "return_url": back,
        "cancel_url": back,
        "short_link": false,
    });
    if let Some(customer) = customer(email) {
        body["customer"] = customer;
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> PaymentsConfig {
        PaymentsConfig {
            top_up_product: Some("pdt_ocr_topup".into()),
            plan_product: Some("pdt_ocr_plan".into()),
            ..PaymentsConfig::default()
        }
    }

    #[test]
    fn checkout_bodies_carry_ocr_metadata_and_never_wellfriend_order_keys() {
        let config = config();
        let charge = super::super::records::Charge {
            currency: "USD".into(),
            amount_minor: 1_000,
        };
        let top_up = top_up_checkout_body(
            &config,
            "tu_1",
            "user_1",
            "pdt_ocr_topup",
            &charge,
            Some("a@example.test"),
        );
        assert_eq!(top_up["product_cart"][0]["product_id"], "pdt_ocr_topup");
        assert_eq!(top_up["product_cart"][0]["amount"], 1_000);
        assert_eq!(top_up["billing_currency"], "USD");
        let local = top_up_checkout_body(
            &config,
            "tu_2",
            "user_1",
            "pdt_ocr_topup_inr",
            &super::super::records::Charge {
                currency: "INR".into(),
                amount_minor: 83_000,
            },
            None,
        );
        assert_eq!(local["product_cart"][0]["product_id"], "pdt_ocr_topup_inr");
        assert_eq!(local["product_cart"][0]["amount"], 83_000);
        assert_eq!(local["billing_currency"], "INR");
        assert_eq!(local["feature_flags"]["allow_currency_selection"], false);
        assert_eq!(
            top_up["metadata"],
            json!({ "ocr_topup_id": "tu_1", "ocr_user_id": "user_1" })
        );
        assert_eq!(
            top_up["return_url"],
            "https://wellfriend.dev/dashboard/ocr/usage?checkout=top_up&id=tu_1"
        );
        let plan = plan_checkout_body(&config, "pl_1", "user_1", None);
        assert_eq!(
            plan["metadata"],
            json!({ "ocr_plan_id": "pl_1", "ocr_user_id": "user_1" })
        );
        assert!(plan.get("customer").is_none());
        for body in [&top_up, &plan] {
            let text = body.to_string();
            for key in [
                "wf_payment_id",
                "wf_order_id",
                "wf_sku",
                "wf_user_id",
                "wf_subscription_id",
            ] {
                assert!(!text.contains(key), "{key}");
            }
        }
    }

    #[test]
    fn only_the_providers_https_checkout_is_trusted() {
        assert!(trusted_checkout_url("https://test.checkout.dodopayments.com/session/x").is_ok());
        assert!(trusted_checkout_url("https://dodopayments.com/x").is_ok());
        assert!(trusted_checkout_url("http://test.checkout.dodopayments.com/x").is_err());
        assert!(trusted_checkout_url("https://dodopayments.com.evil.example/x").is_err());
        assert!(trusted_checkout_url("not a url").is_err());
        assert_eq!(segment("pay_a/b c"), "pay_a%2Fb%20c");
    }

    /// The refund body is `wf-billing`'s `create_refund` without `items` (a
    /// full refund), in the same key order, with OCR metadata only.
    #[test]
    fn a_refund_is_the_wellfriend_full_refund_request_with_ocr_metadata() {
        let body = refund_body(
            "pay_1",
            "why",
            &json!({ "ocr_plan_payment_id": "ocrplanpay_1", "ocr_refund_reason": "duplicate_plan" }),
        );
        assert_eq!(
            body.to_string(),
            r#"{"payment_id":"pay_1","reason":"why","metadata":{"ocr_plan_payment_id":"ocrplanpay_1","ocr_refund_reason":"duplicate_plan"}}"#
        );
    }

    #[tokio::test]
    async fn an_unconfigured_provider_is_never_called() {
        assert_eq!(
            retrieve_payment(&PaymentsConfig::default(), "pay_1").await,
            Err(ProviderError::NotConfigured)
        );
        assert_eq!(
            create_refund(&PaymentsConfig::default(), "pay_1", "why", &json!({})).await,
            Err(ProviderError::NotConfigured)
        );
    }
}
