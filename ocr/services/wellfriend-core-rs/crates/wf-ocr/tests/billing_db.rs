//! Page purchases against PostgreSQL (architecture §3.1, §3.6, §3.7, §19.5):
//! the tier table and quotes, `billing_not_configured`, idempotent top-up and
//! plan checkouts, the webhook's signature and replay dedupe, a top-up
//! credited once (base + bonus), a plan period granted once, exact refund
//! reversal, the deficit rule, disputes, and events that are not OCR's.
//!
//! The payment provider is a local stand-in (no real provider is called).
//! Skipped without `WF_CORE_TEST_DATABASE_URL`.

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use common::{Auth, Payload, Reply, env_with, unique};
use serde_json::{Value, json};
use wf_foundation::time::now;
use wf_ocr::OcrConfig;
use wf_ocr::billing::config::{PaymentMode, PaymentsConfig};
use wf_ocr::ledger::db as ledger;
use wf_ocr::ledger::{Channel, LedgerError};

const SECRET: &str = "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw";
/// Another endpoint's secret (the Wellfriend checkout's, say).
const OTHER_SECRET: &str = "whsec_c2VjcmV0LW9mLWFub3RoZXItZW5kcG9pbnQtMTIzNA==";
const TOPUP_PRODUCT: &str = "pdt_ocr_topup";
const PLAN_PRODUCT: &str = "pdt_ocr_plan";
const BRAND: &str = "bus_ocr";
const WEBHOOK: &str = "/api/ocr/v1/billing/webhook";

// ---------------------------------------------------------------------------
// The provider stand-in

#[derive(Default)]
struct Provider {
    payments: HashMap<String, Value>,
    subscriptions: HashMap<String, Value>,
    /// Checkout session id → the session as `GET /checkouts/{id}` answers.
    checkouts: HashMap<String, Value>,
    /// (method, path, body) of every request, in order.
    requests: Vec<(String, String, Value)>,
    fail_checkouts: bool,
    sessions: u64,
    /// `PATCH /subscriptions/{id}` with a `status` is refused (a provider
    /// that only cancels at the period end).
    refuse_cancel_now: bool,
    /// `POST /refunds` answers 500.
    fail_refunds: bool,
    /// The status a new refund is answered with (`succeeded` when empty).
    refund_status: String,
}

type Shared = Arc<Mutex<Provider>>;

fn authorized(headers: &HeaderMap) -> bool {
    headers.get("authorization").and_then(|v| v.to_str().ok()) == Some("Bearer sk_test_ocr")
}

async fn checkout(
    State(shared): State<Shared>,
    headers: HeaderMap,
    body: String,
) -> (StatusCode, String) {
    let mut provider = shared.lock().unwrap();
    let body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    provider
        .requests
        .push(("POST".into(), "/checkouts".into(), body));
    if !authorized(&headers) || provider.fail_checkouts {
        return (StatusCode::INTERNAL_SERVER_ERROR, "{}".into());
    }
    provider.sessions += 1;
    let session = unique("cks_");
    (
        StatusCode::OK,
        json!({ "session_id": session, "checkout_url": format!("https://test.checkout.dodopayments.com/session/{session}") })
            .to_string(),
    )
}

async fn payment(State(shared): State<Shared>, Path(id): Path<String>) -> (StatusCode, String) {
    let mut provider = shared.lock().unwrap();
    provider
        .requests
        .push(("GET".into(), format!("/payments/{id}"), Value::Null));
    match provider.payments.get(&id) {
        Some(body) => (StatusCode::OK, body.to_string()),
        None => (StatusCode::NOT_FOUND, "{}".into()),
    }
}

async fn checkout_session(
    State(shared): State<Shared>,
    Path(id): Path<String>,
) -> (StatusCode, String) {
    let mut provider = shared.lock().unwrap();
    provider
        .requests
        .push(("GET".into(), format!("/checkouts/{id}"), Value::Null));
    match provider.checkouts.get(&id) {
        Some(body) => (StatusCode::OK, body.to_string()),
        None => (StatusCode::NOT_FOUND, "{}".into()),
    }
}

async fn subscription(
    State(shared): State<Shared>,
    Path(id): Path<String>,
) -> (StatusCode, String) {
    let mut provider = shared.lock().unwrap();
    provider
        .requests
        .push(("GET".into(), format!("/subscriptions/{id}"), Value::Null));
    match provider.subscriptions.get(&id) {
        Some(body) => (StatusCode::OK, body.to_string()),
        None => (StatusCode::NOT_FOUND, "{}".into()),
    }
}

async fn update_subscription(
    State(shared): State<Shared>,
    Path(id): Path<String>,
    body: String,
) -> (StatusCode, String) {
    let mut provider = shared.lock().unwrap();
    let body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    provider
        .requests
        .push(("PATCH".into(), format!("/subscriptions/{id}"), body.clone()));
    let now = body.get("status").is_some();
    if now && provider.refuse_cancel_now {
        return (StatusCode::UNPROCESSABLE_ENTITY, "{}".into());
    }
    if let Some(stored) = provider.subscriptions.get_mut(&id) {
        if now {
            stored["status"] = body["status"].clone();
        } else {
            stored["cancel_at_next_billing_date"] = json!(true);
        }
    }
    (StatusCode::OK, "{}".into())
}

/// `POST /refunds`: a full refund, listed on the payment from then on.
async fn create_refund(
    State(shared): State<Shared>,
    headers: HeaderMap,
    body: String,
) -> (StatusCode, String) {
    let mut provider = shared.lock().unwrap();
    let body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    provider
        .requests
        .push(("POST".into(), "/refunds".into(), body.clone()));
    if !authorized(&headers) || provider.fail_refunds {
        return (StatusCode::INTERNAL_SERVER_ERROR, "{}".into());
    }
    let payment_id = body["payment_id"].as_str().unwrap_or_default().to_owned();
    let status = match provider.refund_status.as_str() {
        "" => "succeeded".to_owned(),
        other => other.to_owned(),
    };
    let Some(payment) = provider.payments.get_mut(&payment_id) else {
        return (StatusCode::NOT_FOUND, "{}".into());
    };
    let refund = json!({
        "refund_id": unique("rfd_"), "payment_id": payment_id, "status": status,
        "amount": payment["total_amount"], "currency": payment["currency"],
        "metadata": body["metadata"], "reason": body["reason"],
    });
    let mut listed = payment["refunds"].as_array().cloned().unwrap_or_default();
    listed.push(refund.clone());
    payment["refunds"] = Value::Array(listed);
    (StatusCode::OK, refund.to_string())
}

async fn start_provider() -> (String, Shared) {
    let shared = Shared::default();
    let app = Router::new()
        .route("/checkouts", post(checkout))
        .route("/checkouts/{id}", get(checkout_session))
        .route("/payments/{id}", get(payment))
        .route("/refunds", post(create_refund))
        .route(
            "/subscriptions/{id}",
            get(subscription).patch(update_subscription),
        )
        .with_state(shared.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{address}"), shared)
}

fn configured(base_url: &str) -> OcrConfig {
    let mut config = common::config();
    config.payments = PaymentsConfig {
        mode: Some(PaymentMode::Test),
        api_key: Some("sk_test_ocr".into()),
        webhook_secret: Some(SECRET.into()),
        top_up_product: Some(TOPUP_PRODUCT.into()),
        plan_product: Some(PLAN_PRODUCT.into()),
        brand_id: Some(BRAND.into()),
        base_url: base_url.into(),
        ..PaymentsConfig::default()
    };
    config
}

struct Billing {
    env: common::Env,
    provider: Shared,
}

/// A signed-in person, unverified so no free pages muddy the balance.
async fn billing() -> Option<Billing> {
    let (url, provider) = start_provider().await;
    let env = env_with(false, configured(&url)).await?;
    Some(Billing { env, provider })
}

impl Billing {
    fn requests(&self) -> Vec<(String, String, Value)> {
        self.provider.lock().unwrap().requests.clone()
    }

    async fn top_up(&self, usd: i64) -> Value {
        let reply = self
            .env
            .call(
                "POST",
                "/api/ocr/v1/billing/top-ups",
                Auth::Session,
                Some(&unique("buy")),
                Payload::Json(json!({ "amount_usd": usd })),
            )
            .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
        reply.body["top_up"].clone()
    }

    /// The provider's copy of a successful payment for `top_up`.
    fn pay(&self, top_up: &Value, overrides: Value) -> String {
        let payment_id = unique("pay_");
        let mut body = json!({
            "payment_id": payment_id,
            "status": "succeeded",
            "total_amount": top_up["amount_minor"],
            "currency": "USD",
            "brand_id": BRAND,
            "product_cart": [{ "product_id": TOPUP_PRODUCT, "quantity": 1 }],
            "metadata": { "ocr_topup_id": top_up["id"], "ocr_user_id": self.env.user },
            "card_last_four": "4242",
        });
        for (key, value) in overrides.as_object().cloned().unwrap_or_default() {
            body[key] = value;
        }
        self.provider
            .lock()
            .unwrap()
            .payments
            .insert(payment_id.clone(), body);
        payment_id
    }

    async fn deliver(&self, id: &str, kind: &str, data: Value) -> Reply {
        self.deliver_signed(id, kind, data, SECRET, chrono::Utc::now().timestamp())
            .await
    }

    async fn deliver_signed(
        &self,
        id: &str,
        kind: &str,
        data: Value,
        secret: &str,
        at: i64,
    ) -> Reply {
        self.deliver_event(id, kind, data, secret, at, "2026-10-30T10:00:00Z")
            .await
    }

    /// An event the provider says happened at `occurred` (its envelope's
    /// `timestamp`), delivered now.
    async fn deliver_occurred(&self, kind: &str, data: Value, occurred: &str) -> Reply {
        let at = chrono::Utc::now().timestamp();
        self.deliver_event(&unique("msg_"), kind, data, SECRET, at, occurred)
            .await
    }

    async fn deliver_event(
        &self,
        id: &str,
        kind: &str,
        data: Value,
        secret: &str,
        at: i64,
        occurred: &str,
    ) -> Reply {
        let body =
            json!({ "business_id": BRAND, "type": kind, "timestamp": occurred, "data": data })
                .to_string();
        let signature = wf_ocr::webhooks::sign(secret, id, at, &body).unwrap();
        self.env
            .call_raw(
                "POST",
                WEBHOOK,
                &[
                    ("webhook-id", id.to_owned()),
                    ("webhook-timestamp", at.to_string()),
                    ("webhook-signature", signature),
                    ("content-type", "application/json".to_owned()),
                ],
                body,
            )
            .await
    }

    async fn confirm(&self, usd: i64) -> (Value, String) {
        let top_up = self.top_up(usd).await;
        let payment_id = self.pay(&top_up, json!({}));
        let reply = self
            .deliver(&unique("msg_"), "payment.succeeded", json!({ "payment_id": payment_id, "metadata": top_up_metadata(&top_up, &self.env.user) }))
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(reply.body["outcome"], "processed", "{}", reply.body);
        (top_up, payment_id)
    }

    async fn usage(&self) -> Value {
        let reply = self
            .env
            .call(
                "GET",
                "/api/ocr/v1/usage",
                Auth::Session,
                None,
                Payload::Empty,
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        reply.body
    }

    async fn status(&self, top_up: &Value) -> String {
        sqlx::query_scalar(r#"SELECT status FROM "OcrTopUp" WHERE id = $1"#)
            .bind(top_up["id"].as_str().unwrap())
            .fetch_one(&self.env.pool)
            .await
            .unwrap()
    }

    /// (type, bucket source, pages) of every ledger entry, oldest first.
    async fn entries(&self) -> Vec<(String, String, i32)> {
        sqlx::query_as(
            r#"SELECT e.type, b.source, e.pages FROM "OcrLedgerEntry" e JOIN "OcrPageBucket" b ON b.id = e."bucketId"
               WHERE e."userId" = $1 ORDER BY e."createdAt", e.id"#,
        )
        .bind(&self.env.user)
        .fetch_all(&self.env.pool)
        .await
        .unwrap()
    }

    async fn sound(&self) {
        let broken = ledger::reconcile(&self.env.pool, &self.env.user)
            .await
            .unwrap();
        assert!(broken.is_empty(), "{broken:?}");
    }

    async fn spend(&self, pages: i64) {
        let current = now();
        let reservation = ledger::reserve(
            &self.env.pool,
            &self.env.user,
            &unique("job"),
            Channel::Api,
            pages,
            current + chrono::Duration::hours(1),
            current,
        )
        .await
        .unwrap()
        .into_value();
        for page in 1..=pages {
            ledger::commit_page(&self.env.pool, &reservation.id, page, current)
                .await
                .unwrap();
        }
    }
}

fn top_up_metadata(top_up: &Value, user: &str) -> Value {
    json!({ "ocr_topup_id": top_up["id"], "ocr_user_id": user })
}

// ---------------------------------------------------------------------------

#[tokio::test]
async fn unconfigured_billing_answers_billing_not_configured_never_500() {
    let Some(env) = env_with(false, common::config()).await else {
        return;
    };
    let tiers = env
        .call(
            "GET",
            "/api/ocr/v1/billing/tiers",
            Auth::Session,
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(tiers.status, StatusCode::OK, "{}", tiers.body);
    assert_eq!(
        tiers.body["available"],
        json!({ "top_ups": false, "plan": false })
    );
    assert_eq!(tiers.body["min_usd"], 3);
    assert_eq!(tiers.body["max_usd"], 500);
    let picks: Vec<(i64, i64, i64)> = tiers.body["quick_picks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| {
            (
                q["amount_usd"].as_i64().unwrap(),
                q["pages"].as_i64().unwrap(),
                q["bonus_pages"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        picks,
        [
            (3, 3_000, 0),
            (10, 11_000, 1_000),
            (30, 35_000, 5_000),
            (50, 75_000, 25_000)
        ]
    );

    for (method, path, body) in [
        (
            "POST",
            "/api/ocr/v1/billing/top-ups",
            json!({ "amount_usd": 10 }),
        ),
        ("POST", "/api/ocr/v1/billing/plan", json!({})),
    ] {
        let reply = env
            .call(
                method,
                path,
                Auth::Session,
                Some(&unique("k")),
                Payload::Json(body),
            )
            .await;
        assert_eq!(
            reply.status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{path}: {}",
            reply.body
        );
        assert_eq!(reply.body["error"]["code"], "billing_not_configured");
    }
    let webhook = env
        .call_raw(
            "POST",
            WEBHOOK,
            &[("webhook-id", "msg_1".into())],
            "{}".into(),
        )
        .await;
    assert_eq!(
        webhook.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        webhook.body
    );
    assert_eq!(webhook.body["error"]["code"], "billing_not_configured");
    // Amounts are checked first: whole dollars from $3 to $500.
    for amount in [
        json!(2),
        json!(2.5),
        json!("10"),
        json!(501),
        json!(0),
        json!(-3),
    ] {
        let reply = env
            .call(
                "POST",
                "/api/ocr/v1/billing/top-ups",
                Auth::Session,
                Some(&unique("k")),
                Payload::Json(json!({ "amount_usd": amount })),
            )
            .await;
        assert_eq!(
            reply.status,
            StatusCode::BAD_REQUEST,
            "{amount}: {}",
            reply.body
        );
        assert_eq!(reply.body["error"]["param"], "amount_usd");
    }
    // An API key cannot buy pages.
    let (_, key) = env.key("live").await;
    let reply = env
        .call(
            "GET",
            "/api/ocr/v1/billing/top-ups",
            Auth::Key(&key),
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.body);
    let count: i64 = sqlx::query_scalar(r#"SELECT COUNT(*) FROM "OcrTopUp" WHERE "userId" = $1"#)
        .bind(&env.user)
        .fetch_one(&env.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn a_top_up_checkout_is_idempotent_and_carries_only_ocr_metadata() {
    let Some(billing) = billing().await else {
        return;
    };
    let env = &billing.env;
    let path = "/api/ocr/v1/billing/top-ups";
    let missing = env
        .call(
            "POST",
            path,
            Auth::Session,
            None,
            Payload::Json(json!({ "amount_usd": 10 })),
        )
        .await;
    assert_eq!(missing.status, StatusCode::BAD_REQUEST);
    assert_eq!(missing.body["error"]["param"], "Idempotency-Key");

    let key = unique("buy");
    let first = env
        .call(
            "POST",
            path,
            Auth::Session,
            Some(&key),
            Payload::Json(json!({ "amount_usd": 10 })),
        )
        .await;
    assert_eq!(first.status, StatusCode::CREATED, "{}", first.body);
    assert_eq!(first.body["quote"]["pages"], 11_000);
    assert_eq!(first.body["quote"]["bonus_pages"], 1_000);
    assert_eq!(first.body["top_up"]["status"], "pending");
    assert_eq!(
        first.body["top_up"]["tier"],
        json!({ "min_usd": 10, "pages": 11_000 })
    );
    assert!(
        first.body["checkout_url"]
            .as_str()
            .unwrap()
            .starts_with("https://test.checkout.dodopayments.com/")
    );
    let replay = env
        .call(
            "POST",
            path,
            Auth::Session,
            Some(&key),
            Payload::Json(json!({ "amount_usd": 10 })),
        )
        .await;
    assert_eq!(replay.status, StatusCode::CREATED);
    assert_eq!(replay.headers["idempotent-replayed"], "true");
    assert_eq!(replay.body, first.body);
    let conflict = env
        .call(
            "POST",
            path,
            Auth::Session,
            Some(&key),
            Payload::Json(json!({ "amount_usd": 30 })),
        )
        .await;
    assert_eq!(conflict.status, StatusCode::CONFLICT);

    let requests = billing.requests();
    assert_eq!(
        requests.len(),
        1,
        "one checkout for one intent: {requests:?}"
    );
    let (_, _, sent) = &requests[0];
    assert_eq!(
        sent["product_cart"],
        json!([{ "product_id": TOPUP_PRODUCT, "quantity": 1, "amount": 1_000 }])
    );
    assert_eq!(
        sent["metadata"],
        json!({ "ocr_topup_id": first.body["top_up"]["id"], "ocr_user_id": env.user })
    );
    assert_eq!(sent["customer"]["email"], env.email.as_str());
    for key in ["wf_payment_id", "wf_order_id", "wf_sku", "wf_user_id"] {
        assert!(!sent.to_string().contains(key), "{key}");
    }

    // A provider failure opens nothing and keeps nothing; the key can retry.
    billing.provider.lock().unwrap().fail_checkouts = true;
    let key = unique("buy");
    let failed = env
        .call(
            "POST",
            path,
            Auth::Session,
            Some(&key),
            Payload::Json(json!({ "amount_usd": 3 })),
        )
        .await;
    assert_eq!(failed.status, StatusCode::BAD_GATEWAY, "{}", failed.body);
    assert_eq!(failed.body["error"]["code"], "payment_provider_unavailable");
    billing.provider.lock().unwrap().fail_checkouts = false;
    let retried = env
        .call(
            "POST",
            path,
            Auth::Session,
            Some(&key),
            Payload::Json(json!({ "amount_usd": 3 })),
        )
        .await;
    assert_eq!(retried.status, StatusCode::CREATED, "{}", retried.body);

    let history = env
        .call("GET", path, Auth::Session, None, Payload::Empty)
        .await;
    assert_eq!(history.status, StatusCode::OK);
    let statuses: Vec<(i64, &str)> = history.body["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            (
                t["amount_usd"].as_i64().unwrap(),
                t["status"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(statuses, [(3, "pending"), (10, "pending")]);
    let page = env
        .call(
            "GET",
            &format!("{path}?limit=1"),
            Auth::Session,
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(page.body["has_more"], true);
    let next = page.body["next_cursor"].as_str().unwrap();
    let rest = env
        .call(
            "GET",
            &format!("{path}?limit=1&cursor={next}"),
            Auth::Session,
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(rest.body["data"][0]["amount_usd"], 10);
    assert_eq!(rest.body["has_more"], false);
}

#[tokio::test]
async fn the_webhook_accepts_only_the_ocr_signing_secret() {
    let Some(billing) = billing().await else {
        return;
    };
    let data = json!({ "payment_id": "pay_none", "metadata": {} });
    let at = chrono::Utc::now().timestamp();
    let wrong = billing
        .deliver_signed(
            &unique("msg_"),
            "payment.succeeded",
            data.clone(),
            OTHER_SECRET,
            at,
        )
        .await;
    assert_eq!(wrong.status, StatusCode::BAD_REQUEST, "{}", wrong.body);
    let stale = billing
        .deliver_signed(
            &unique("msg_"),
            "payment.succeeded",
            data.clone(),
            SECRET,
            at - 301,
        )
        .await;
    assert_eq!(stale.status, StatusCode::BAD_REQUEST);
    let unsigned = billing
        .env
        .call_raw(
            "POST",
            WEBHOOK,
            &[
                ("webhook-id", "msg_x".into()),
                ("webhook-timestamp", at.to_string()),
            ],
            "{}".into(),
        )
        .await;
    assert_eq!(unsigned.status, StatusCode::BAD_REQUEST);
    let id = unique("msg_");
    let tampered_body = json!({ "type": "payment.succeeded", "data": data }).to_string();
    let signature = wf_ocr::webhooks::sign(SECRET, &id, at, "{}").unwrap();
    let tampered = billing
        .env
        .call_raw(
            "POST",
            WEBHOOK,
            &[
                ("webhook-id", id.clone()),
                ("webhook-timestamp", at.to_string()),
                ("webhook-signature", signature),
            ],
            tampered_body,
        )
        .await;
    assert_eq!(tampered.status, StatusCode::BAD_REQUEST);
    let oversized = billing
        .env
        .call_raw(
            "POST",
            WEBHOOK,
            &[("webhook-id", unique("msg_"))],
            "x".repeat(1024 * 1024 + 1),
        )
        .await;
    assert_eq!(oversized.status, StatusCode::PAYLOAD_TOO_LARGE);
    let rejected: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM "OcrBillingEvent" WHERE "providerEventId" = $1"#,
    )
    .bind(&id)
    .fetch_one(&billing.env.pool)
    .await
    .unwrap();
    assert_eq!(rejected, 0, "a refused delivery is not recorded");
    let good = billing
        .deliver(&unique("msg_"), "payment.succeeded", data)
        .await;
    assert_eq!(good.status, StatusCode::OK, "{}", good.body);
    assert_eq!(good.body["ignored"], true);
    assert!(
        billing.requests().is_empty(),
        "a foreign payment is never fetched"
    );
}

#[tokio::test]
async fn a_confirmed_payment_credits_top_up_and_bonus_once_and_replays_are_deduped() {
    let Some(billing) = billing().await else {
        return;
    };
    let top_up = billing.top_up(10).await;
    let payment_id = billing.pay(&top_up, json!({}));
    let id = unique("msg_");
    let data = json!({ "payment_id": payment_id, "metadata": top_up_metadata(&top_up, &billing.env.user) });
    let first = billing
        .deliver(&id, "payment.succeeded", data.clone())
        .await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    assert_eq!(first.body["outcome"], "processed");
    assert_eq!(billing.status(&top_up).await, "paid");
    let usage = billing.usage().await;
    assert_eq!(
        usage["available"],
        json!({ "api": 11_000, "browser": 11_000 })
    );
    // The same delivery again, and the same payment under a new event id.
    let replay = billing
        .deliver(&id, "payment.succeeded", data.clone())
        .await;
    assert_eq!(replay.body["duplicate"], true, "{}", replay.body);
    let again = billing
        .deliver(&unique("msg_"), "payment.succeeded", data)
        .await;
    assert_eq!(again.body["outcome"], "processed");
    assert_eq!(
        billing.entries().await,
        [
            ("TOPUP".to_owned(), "topup".to_owned(), 10_000),
            ("TOPUP_BONUS".to_owned(), "topup_bonus".to_owned(), 1_000),
        ]
    );
    let fetched = billing
        .requests()
        .iter()
        .filter(|(method, path, _)| method == "GET" && path.starts_with("/payments/"))
        .count();
    assert_eq!(
        fetched, 2,
        "each new event re-fetches the payment; a duplicate does not"
    );
    let event: (String, Option<String>, String) = sqlx::query_as(
        r#"SELECT outcome, "userId", "payloadSha256" FROM "OcrBillingEvent" WHERE "providerEventId" = $1"#,
    )
    .bind(&id)
    .fetch_one(&billing.env.pool)
    .await
    .unwrap();
    assert_eq!(
        (event.0.as_str(), event.1.as_deref()),
        ("processed", Some(billing.env.user.as_str()))
    );
    assert_eq!(event.2.len(), 64);
    billing.sound().await;

    // A failed payment for another top-up marks it failed and credits nothing.
    let failing = billing.top_up(3).await;
    let reply = billing
        .deliver(&unique("msg_"), "payment.failed", json!({ "payment_id": "pay_x", "error_code": "CARD_DECLINED", "metadata": top_up_metadata(&failing, &billing.env.user) }))
        .await;
    assert_eq!(reply.body["outcome"], "processed");
    assert_eq!(billing.status(&failing).await, "failed");
    assert_eq!(billing.entries().await.len(), 2);
}

#[tokio::test]
async fn a_payment_that_does_not_match_its_top_up_is_held_for_review() {
    let Some(billing) = billing().await else {
        return;
    };
    for (overrides, why) in [
        (json!({ "total_amount": 999 }), "amount"),
        (json!({ "currency": "INR" }), "currency"),
        (json!({ "brand_id": "bus_other" }), "brand"),
        (
            json!({ "product_cart": [{ "product_id": "pdt_other", "quantity": 1 }] }),
            "product",
        ),
        (
            json!({ "metadata": { "ocr_topup_id": "someone_else", "ocr_user_id": "x" } }),
            "metadata",
        ),
    ] {
        let top_up = billing.top_up(10).await;
        let payment_id = billing.pay(&top_up, overrides);
        let reply = billing
            .deliver(&unique("msg_"), "payment.succeeded", json!({ "payment_id": payment_id, "metadata": top_up_metadata(&top_up, &billing.env.user) }))
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{why}: {}", reply.body);
        assert_eq!(reply.body["outcome"], "review", "{why}");
        assert_eq!(billing.status(&top_up).await, "pending", "{why}");
    }
    // Not succeeded yet: the provider is asked to deliver again later.
    let top_up = billing.top_up(10).await;
    let payment_id = billing.pay(&top_up, json!({ "status": "processing" }));
    let reply = billing
        .deliver(&unique("msg_"), "payment.succeeded", json!({ "payment_id": payment_id, "metadata": top_up_metadata(&top_up, &billing.env.user) }))
        .await;
    assert_eq!(
        reply.status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "{}",
        reply.body
    );
    assert!(billing.entries().await.is_empty());
}

fn provider_subscription(
    id: &str,
    plan: &str,
    user: &str,
    start: &str,
    end: &str,
    status: &str,
) -> Value {
    json!({
        "subscription_id": id,
        "product_id": PLAN_PRODUCT,
        "status": status,
        "previous_billing_date": start,
        "next_billing_date": end,
        "cancel_at_next_billing_date": false,
        "recurring_pre_tax_amount": 500,
        "currency": "USD",
        "metadata": { "ocr_plan_id": plan, "ocr_user_id": user },
    })
}

#[tokio::test]
async fn a_renewal_grants_one_browser_bucket_per_period_expiring_at_its_end() {
    let Some(billing) = billing().await else {
        return;
    };
    let env = &billing.env;
    let started = env
        .call(
            "POST",
            "/api/ocr/v1/billing/plan",
            Auth::Session,
            Some(&unique("plan")),
            Payload::Json(json!({})),
        )
        .await;
    assert_eq!(started.status, StatusCode::CREATED, "{}", started.body);
    let plan = started.body["plan"]["id"].as_str().unwrap().to_owned();
    let sent = billing.requests()[0].2.clone();
    assert_eq!(
        sent["product_cart"],
        json!([{ "product_id": PLAN_PRODUCT, "quantity": 1 }])
    );
    assert_eq!(
        sent["metadata"],
        json!({ "ocr_plan_id": plan, "ocr_user_id": env.user })
    );

    let current = now();
    let iso = |at: chrono::NaiveDateTime| at.and_utc().to_rfc3339();
    let (start, end) = (
        current - chrono::Duration::days(1),
        current + chrono::Duration::days(29),
    );
    let subscription_id = unique("sub_");
    let metadata = json!({ "ocr_plan_id": plan, "ocr_user_id": env.user });
    billing.provider.lock().unwrap().subscriptions.insert(
        subscription_id.clone(),
        provider_subscription(
            &subscription_id,
            &plan,
            &env.user,
            &iso(start),
            &iso(end),
            "active",
        ),
    );
    let data = json!({ "subscription_id": subscription_id, "metadata": metadata });
    for kind in [
        "subscription.active",
        "subscription.renewed",
        "subscription.updated",
    ] {
        let reply = billing.deliver(&unique("msg_"), kind, data.clone()).await;
        assert_eq!(reply.body["outcome"], "processed", "{kind}: {}", reply.body);
    }
    let buckets: Vec<(String, String, i32, Option<chrono::NaiveDateTime>)> = sqlx::query_as(
        r#"SELECT source, channel, "pagesTotal", "expiresAt" FROM "OcrPageBucket" WHERE "userId" = $1 ORDER BY "createdAt""#,
    )
    .bind(&env.user)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(buckets.len(), 1, "one grant per period: {buckets:?}");
    assert_eq!(
        (buckets[0].0.as_str(), buckets[0].1.as_str(), buckets[0].2),
        ("plan", "browser", 5_000)
    );
    let expires = buckets[0].3.unwrap();
    assert!(
        (expires - end).num_seconds().abs() <= 1,
        "the bucket expires at the period end"
    );
    assert_eq!(
        billing.usage().await["available"],
        json!({ "api": 0, "browser": 5_000 })
    );

    // A second plan cannot start while one is active.
    let second = env
        .call(
            "POST",
            "/api/ocr/v1/billing/plan",
            Auth::Session,
            Some(&unique("plan")),
            Payload::Json(json!({})),
        )
        .await;
    assert_eq!(second.status, StatusCode::CONFLICT);
    assert_eq!(second.body["error"]["code"], "plan_already_active");

    // The next month: a new bucket. A failed renewal (on hold) grants nothing.
    let next_end = end + chrono::Duration::days(30);
    billing.provider.lock().unwrap().subscriptions.insert(
        subscription_id.clone(),
        provider_subscription(
            &subscription_id,
            &plan,
            &env.user,
            &iso(end),
            &iso(next_end),
            "on_hold",
        ),
    );
    let held = billing
        .deliver(&unique("msg_"), "subscription.on_hold", data.clone())
        .await;
    assert_eq!(held.body["outcome"], "processed");
    billing.provider.lock().unwrap().subscriptions.insert(
        subscription_id.clone(),
        provider_subscription(
            &subscription_id,
            &plan,
            &env.user,
            &iso(end),
            &iso(next_end),
            "active",
        ),
    );
    billing
        .deliver(&unique("msg_"), "subscription.renewed", data.clone())
        .await;
    let grants: Vec<String> = sqlx::query_scalar(
        r#"SELECT "sourceRef" FROM "OcrPageBucket" WHERE "userId" = $1 AND source = 'plan' ORDER BY "createdAt""#,
    )
    .bind(&env.user)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(grants.len(), 2, "{grants:?}");

    // Cancel: no renewal, and the provider is told so.
    let cancelled = env
        .call(
            "DELETE",
            "/api/ocr/v1/billing/plan",
            Auth::Session,
            Some(&unique("c")),
            Payload::Empty,
        )
        .await;
    assert_eq!(cancelled.status, StatusCode::OK, "{}", cancelled.body);
    assert_eq!(cancelled.body["plan"]["cancel_at_period_end"], true);
    assert_eq!(cancelled.body["plan"]["next_renewal_at"], Value::Null);
    assert!(
        billing
            .requests()
            .iter()
            .any(|(method, path, body)| method == "PATCH"
                && path == &format!("/subscriptions/{subscription_id}")
                && body["cancel_at_next_billing_date"] == true)
    );
    billing.sound().await;

    // A subscription whose metadata names another plan is held, not granted.
    let foreign_sub = unique("sub_");
    billing.provider.lock().unwrap().subscriptions.insert(
        foreign_sub.clone(),
        provider_subscription(
            &foreign_sub,
            "another_plan",
            &env.user,
            &iso(start),
            &iso(end),
            "active",
        ),
    );
    let reply = billing
        .deliver(
            &unique("msg_"),
            "subscription.active",
            json!({ "subscription_id": foreign_sub, "metadata": metadata }),
        )
        .await;
    assert_eq!(reply.body["outcome"], "review");
}

#[tokio::test]
async fn a_refund_reverses_base_and_bonus_exactly() {
    let Some(billing) = billing().await else {
        return;
    };
    let (top_up, payment_id) = billing.confirm(50).await;
    // Architecture §3.7: $40 of a $50 top-up reverses 40,000 base + 20,000 bonus.
    let refund = |id: &str, amount: i64| json!({ "refund_id": id, "payment_id": payment_id, "amount": amount, "currency": "USD", "status": "succeeded" });
    let (first_refund, second_refund) = (unique("rfd_"), unique("rfd_"));
    let first = billing
        .deliver(
            &unique("msg_"),
            "refund.succeeded",
            refund(&first_refund, 4_000),
        )
        .await;
    assert_eq!(first.body["outcome"], "processed", "{}", first.body);
    // The same refund under another event id reverses nothing more.
    billing
        .deliver(
            &unique("msg_"),
            "refund.succeeded",
            refund(&first_refund, 4_000),
        )
        .await;
    assert_eq!(billing.status(&top_up).await, "paid");
    assert_eq!(billing.usage().await["available"]["api"], 15_000);
    let rest = billing
        .deliver(
            &unique("msg_"),
            "refund.succeeded",
            refund(&second_refund, 1_000),
        )
        .await;
    assert_eq!(rest.body["outcome"], "processed");
    assert_eq!(billing.status(&top_up).await, "refunded");
    let entries = billing.entries().await;
    let reversed: Vec<(&str, i32)> = entries
        .iter()
        .filter(|(kind, _, _)| kind == "REVERSAL")
        .map(|(_, source, pages)| (source.as_str(), *pages))
        .collect();
    assert_eq!(
        reversed,
        [
            ("topup", -40_000),
            ("topup_bonus", -20_000),
            ("topup", -10_000),
            ("topup_bonus", -5_000)
        ]
    );
    let usage = billing.usage().await;
    assert_eq!(usage["available"]["api"], 0);
    assert_eq!(usage["restricted"], false);
    let refunded: (i32, i32, i32) = sqlx::query_as(
        r#"SELECT "refundedMinor", "basePagesReversed", "bonusPagesReversed" FROM "OcrTopUp" WHERE id = $1"#,
    )
    .bind(top_up["id"].as_str().unwrap())
    .fetch_one(&billing.env.pool)
    .await
    .unwrap();
    assert_eq!(refunded, (5_000, 50_000, 25_000));
    billing.sound().await;
}

#[tokio::test]
async fn a_refund_that_arrives_before_its_payment_is_credited_is_reversed_when_it_is() {
    let Some(billing) = billing().await else {
        return;
    };
    let top_up = billing.top_up(10).await;
    let refund_id = unique("rfd_");
    // A quick refund: the provider lists it on the payment, and its own event
    // reaches OCR before the payment's (which waited for a retry).
    let payment_id = billing.pay(
        &top_up,
        json!({ "refunds": [{ "refund_id": refund_id, "amount": 1_000, "currency": "USD", "status": "succeeded" }] }),
    );
    let refund = json!({ "refund_id": refund_id, "payment_id": payment_id, "amount": 1_000, "currency": "USD", "status": "succeeded" });
    let early = billing
        .deliver(&unique("msg_"), "refund.succeeded", refund.clone())
        .await;
    assert_eq!(early.status, StatusCode::OK, "{}", early.body);
    assert_eq!(billing.status(&top_up).await, "pending");
    let paid = billing
        .deliver(&unique("msg_"), "payment.succeeded", json!({ "payment_id": payment_id, "metadata": top_up_metadata(&top_up, &billing.env.user) }))
        .await;
    assert_eq!(paid.body["outcome"], "processed", "{}", paid.body);
    assert_eq!(billing.status(&top_up).await, "refunded");
    assert_eq!(
        billing.usage().await["available"],
        json!({ "api": 0, "browser": 0 }),
        "a refunded top-up leaves no pages"
    );
    // The refund's event again (a redelivery, or a later copy): nothing more.
    let again = billing
        .deliver(&unique("msg_"), "refund.succeeded", refund)
        .await;
    assert_eq!(again.body["outcome"], "processed", "{}", again.body);
    let reversed: Vec<(String, i32)> = billing
        .entries()
        .await
        .into_iter()
        .filter(|(kind, _, _)| kind == "REVERSAL")
        .map(|(_, source, pages)| (source, pages))
        .collect();
    assert_eq!(
        reversed,
        [
            ("topup".to_owned(), -10_000),
            ("topup_bonus".to_owned(), -1_000)
        ]
    );
    billing.sound().await;
}

#[tokio::test]
async fn reversing_used_pages_restricts_the_account_until_the_next_top_up_repays_them() {
    let Some(billing) = billing().await else {
        return;
    };
    let (top_up, payment_id) = billing.confirm(3).await;
    billing.spend(40).await;
    let reply = billing
        .deliver(&unique("msg_"), "refund.succeeded", json!({ "refund_id": unique("rfd_"), "payment_id": payment_id, "amount": null, "currency": "USD", "status": "succeeded" }))
        .await;
    assert_eq!(reply.body["outcome"], "processed", "{}", reply.body);
    assert_eq!(billing.status(&top_up).await, "refunded");
    let usage = billing.usage().await;
    assert_eq!(usage["restricted"], true);
    let topup_bucket = usage["buckets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|bucket| bucket["source"] == "topup")
        .unwrap()
        .clone();
    assert_eq!(
        topup_bucket["pages_available"], -40,
        "the 40 used pages are a deficit"
    );
    billing.sound().await;
    let current = now();
    let refused = ledger::reserve(
        &billing.env.pool,
        &billing.env.user,
        &unique("job"),
        Channel::Api,
        1,
        current + chrono::Duration::hours(1),
        current,
    )
    .await;
    assert!(
        matches!(refused, Err(LedgerError::Restricted)),
        "{refused:?}"
    );

    // The next top-up repays the deficit first.
    billing.confirm(10).await;
    let usage = billing.usage().await;
    assert_eq!(usage["restricted"], false);
    assert_eq!(usage["available"]["api"], 11_000 - 40);
    billing.sound().await;
    billing.spend(1).await;
}

#[tokio::test]
async fn a_dispute_restricts_and_a_lost_dispute_reverses_everything() {
    let Some(billing) = billing().await else {
        return;
    };
    let (top_up, payment_id) = billing.confirm(10).await;
    // Dispute ids are the provider's, unique across every payment.
    let dispute_id = unique("dsp_");
    let dispute = |status: &str| json!({ "dispute_id": dispute_id, "payment_id": payment_id, "amount": "1000", "currency": "USD", "dispute_status": status });
    let opened = billing
        .deliver(&unique("msg_"), "dispute.opened", dispute("dispute_opened"))
        .await;
    assert_eq!(opened.body["outcome"], "processed", "{}", opened.body);
    assert_eq!(billing.status(&top_up).await, "disputed");
    assert_eq!(billing.usage().await["restricted"], true);
    let won = billing
        .deliver(&unique("msg_"), "dispute.won", dispute("dispute_won"))
        .await;
    assert_eq!(won.body["outcome"], "processed");
    assert_eq!(billing.status(&top_up).await, "paid");
    assert_eq!(billing.usage().await["restricted"], false);

    billing.spend(5).await;
    billing
        .deliver(&unique("msg_"), "dispute.opened", dispute("dispute_opened"))
        .await;
    let lost = billing
        .deliver(&unique("msg_"), "dispute.lost", dispute("dispute_lost"))
        .await;
    assert_eq!(lost.body["outcome"], "processed", "{}", lost.body);
    assert_eq!(billing.status(&top_up).await, "charged_back");
    let usage = billing.usage().await;
    assert_eq!(usage["restricted"], true, "5 used pages are owed");
    assert_eq!(usage["available"]["api"], 0);
    let reversed: i32 = billing
        .entries()
        .await
        .iter()
        .filter(|(kind, _, _)| kind == "REVERSAL")
        .map(|(_, _, pages)| *pages)
        .sum();
    assert_eq!(reversed, -11_000, "the whole purchase, base and bonus");
    billing.sound().await;
}

#[tokio::test]
async fn wellfriend_events_reaching_the_ocr_webhook_are_acknowledged_and_ignored() {
    let Some(billing) = billing().await else {
        return;
    };
    // Recorded Wellfriend shapes (`wf_*` metadata, Wellfriend payment ids).
    let wellfriend = json!({ "wf_payment_id": "wf_pay_abc", "wf_order_id": "wf_ord_abc", "wf_user_id": "wf_usr_abc", "wf_sku": "credits_25" });
    let events = [
        (
            "payment.succeeded",
            json!({ "payment_id": "pay_wf_1", "metadata": wellfriend }),
        ),
        (
            "payment.failed",
            json!({ "payment_id": "pay_wf_2", "metadata": wellfriend }),
        ),
        (
            "subscription.active",
            json!({ "subscription_id": "sub_wf_1", "metadata": { "wf_subscription_id": "wf_sub_1" } }),
        ),
        (
            "subscription.renewed",
            json!({ "subscription_id": "sub_wf_1", "metadata": {} }),
        ),
        (
            "refund.succeeded",
            json!({ "refund_id": "rfd_wf_1", "payment_id": "pay_wf_1", "amount": 3000, "currency": "INR", "status": "succeeded" }),
        ),
        (
            "dispute.opened",
            json!({ "dispute_id": "dsp_wf_1", "payment_id": "pay_wf_1", "amount": "3000", "currency": "INR" }),
        ),
        (
            "dispute.lost",
            json!({ "dispute_id": "dsp_wf_1", "payment_id": "pay_wf_1", "amount": "3000", "currency": "INR" }),
        ),
        ("payout.paid", json!({ "payout_id": "po_1", "amount": 100 })),
        ("license_key.created", json!({ "id": "lic_1" })),
    ];
    for (kind, data) in events {
        let id = unique("msg_");
        let reply = billing.deliver(&id, kind, data).await;
        assert_eq!(reply.status, StatusCode::OK, "{kind}: {}", reply.body);
        assert_eq!(reply.body["ignored"], true, "{kind}: {}", reply.body);
        let row: (String, Option<String>) = sqlx::query_as(
            r#"SELECT outcome, "userId" FROM "OcrBillingEvent" WHERE "providerEventId" = $1"#,
        )
        .bind(&id)
        .fetch_one(&billing.env.pool)
        .await
        .unwrap();
        assert_eq!((row.0.as_str(), row.1), ("ignored", None), "{kind}");
    }
    assert!(
        billing.requests().is_empty(),
        "nothing foreign is fetched from the provider"
    );
    assert!(billing.entries().await.is_empty());
    let purchases: i64 = sqlx::query_scalar(
        r#"SELECT (SELECT COUNT(*) FROM "OcrTopUp" WHERE "userId" = $1) + (SELECT COUNT(*) FROM "OcrPlanSubscription" WHERE "userId" = $1)"#,
    )
    .bind(&billing.env.user)
    .fetch_one(&billing.env.pool)
    .await
    .unwrap();
    assert_eq!(purchases, 0);
}

/// A browser job's pages, spent from the plan bucket first.
async fn spend_browser(env: &common::Env, pages: i64) {
    let current = now();
    let reservation = ledger::reserve(
        &env.pool,
        &env.user,
        &unique("job"),
        Channel::Browser,
        pages,
        current + chrono::Duration::hours(1),
        current,
    )
    .await
    .unwrap()
    .into_value();
    for page in 1..=pages {
        ledger::commit_page(&env.pool, &reservation.id, page, current)
            .await
            .unwrap();
    }
}

async fn restricted(env: &common::Env) -> bool {
    sqlx::query_scalar(r#"SELECT restricted FROM "OcrPageAccount" WHERE "userId" = $1"#)
        .bind(&env.user)
        .fetch_one(&env.pool)
        .await
        .unwrap()
}

/// (pagesTotal, pagesUsed, pagesReversed) of the person's plan bucket.
async fn plan_bucket(env: &common::Env) -> (i32, i32, i32) {
    sqlx::query_as(
        r#"SELECT "pagesTotal", "pagesUsed", "pagesReversed" FROM "OcrPageBucket" WHERE "userId" = $1 AND source = 'plan'"#,
    )
    .bind(&env.user)
    .fetch_one(&env.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_refunded_or_charged_back_plan_payment_reverses_its_period_exactly() {
    let Some(billing) = billing().await else {
        return;
    };
    let env = &billing.env;
    let started = env
        .call(
            "POST",
            "/api/ocr/v1/billing/plan",
            Auth::Session,
            Some(&unique("plan")),
            Payload::Json(json!({})),
        )
        .await;
    assert_eq!(started.status, StatusCode::CREATED, "{}", started.body);
    let plan = started.body["plan"]["id"].as_str().unwrap().to_owned();
    let current = now();
    let iso = |at: chrono::NaiveDateTime| at.and_utc().to_rfc3339();
    let (start, end) = (
        current - chrono::Duration::days(1),
        current + chrono::Duration::days(29),
    );
    let subscription_id = unique("sub_");
    let metadata = json!({ "ocr_plan_id": plan, "ocr_user_id": env.user });
    billing.provider.lock().unwrap().subscriptions.insert(
        subscription_id.clone(),
        provider_subscription(
            &subscription_id,
            &plan,
            &env.user,
            &iso(start),
            &iso(end),
            "active",
        ),
    );
    let reply = billing
        .deliver(
            &unique("msg_"),
            "subscription.active",
            json!({ "subscription_id": subscription_id, "metadata": metadata }),
        )
        .await;
    assert_eq!(reply.body["outcome"], "processed", "{}", reply.body);
    // The plan's payment, charged as the period started (a few seconds off).
    let payment_id = unique("pay_");
    billing.provider.lock().unwrap().payments.insert(
        payment_id.clone(),
        json!({
            "payment_id": payment_id, "status": "succeeded", "total_amount": 500, "currency": "USD",
            "brand_id": BRAND, "product_cart": [{ "product_id": PLAN_PRODUCT, "quantity": 1 }],
            "subscription_id": subscription_id, "metadata": metadata,
            "created_at": iso(start + chrono::Duration::seconds(7)),
        }),
    );
    let reply = billing
        .deliver(
            &unique("msg_"),
            "payment.succeeded",
            json!({ "payment_id": payment_id, "metadata": metadata }),
        )
        .await;
    assert_eq!(reply.body["outcome"], "processed", "{}", reply.body);
    let recorded: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM "OcrPlanPayment" WHERE "providerPaymentId" = $1 AND "planId" = $2 AND "userId" = $3"#,
    )
    .bind(&payment_id)
    .bind(&plan)
    .bind(&env.user)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(recorded, 1);
    // 1,200 browser pages used from the 5,000.
    spend_browser(env, 1_200).await;
    assert_eq!(plan_bucket(env).await, (5_000, 1_200, 0));

    // Half the payment refunded: half the period's pages go back, exactly.
    let refund = json!({ "refund_id": unique("rfd_"), "payment_id": payment_id, "amount": 250, "currency": "USD", "status": "succeeded" });
    let reply = billing
        .deliver(&unique("msg_"), "refund.succeeded", refund.clone())
        .await;
    assert_eq!(reply.body["outcome"], "processed", "{}", reply.body);
    assert_eq!(plan_bucket(env).await, (2_500, 1_200, 2_500));
    assert!(!restricted(env).await, "1,300 pages remain");
    // The same refund delivered again (a new event id) reverses nothing more.
    let again = billing
        .deliver(&unique("msg_"), "refund.succeeded", refund)
        .await;
    assert_eq!(again.body["outcome"], "processed");
    assert_eq!(plan_bucket(env).await, (2_500, 1_200, 2_500));

    // A dispute restricts while it is open; lost, every remaining period page
    // is reversed, the used ones become a deficit and the account stays
    // restricted.
    let dispute = json!({ "dispute_id": unique("dsp_"), "payment_id": payment_id, "amount": "250", "currency": "USD" });
    billing
        .deliver(&unique("msg_"), "dispute.opened", dispute.clone())
        .await;
    assert!(restricted(env).await, "an open dispute restricts");
    let lost = billing
        .deliver(&unique("msg_"), "dispute.lost", dispute.clone())
        .await;
    assert_eq!(lost.body["outcome"], "processed", "{}", lost.body);
    assert_eq!(plan_bucket(env).await, (0, 1_200, 5_000));
    assert!(restricted(env).await, "1,200 used pages are owed");
    let status: String =
        sqlx::query_scalar(r#"SELECT status FROM "OcrPlanPayment" WHERE "providerPaymentId" = $1"#)
            .bind(&payment_id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(status, "charged_back");
    // Redelivered, the chargeback reverses nothing more.
    billing
        .deliver(&unique("msg_"), "dispute.lost", dispute)
        .await;
    assert_eq!(plan_bucket(env).await, (0, 1_200, 5_000));
    let reversals: Vec<i32> = sqlx::query_scalar(
        r#"SELECT e.pages FROM "OcrLedgerEntry" e JOIN "OcrPageBucket" b ON b.id = e."bucketId"
           WHERE e."userId" = $1 AND e.type = 'REVERSAL' AND b.source = 'plan' ORDER BY e."createdAt", e.id"#,
    )
    .bind(&env.user)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(reversals, [-2_500, -2_500]);
    billing.sound().await;

    // The next top-up repays the deficit first, as for a top-up chargeback.
    billing.confirm(3).await;
    assert_eq!(plan_bucket(env).await, (1_200, 1_200, 5_000));
    assert!(!restricted(env).await);
    assert_eq!(
        billing.usage().await["available"],
        json!({ "api": 1_800, "browser": 1_800 })
    );
    billing.sound().await;
    // A refund or dispute of a payment OCR never recorded is not OCR's.
    let foreign = billing
        .deliver(
            &unique("msg_"),
            "refund.succeeded",
            json!({ "refund_id": unique("rfd_"), "payment_id": unique("pay_"), "amount": 100, "currency": "USD", "status": "succeeded" }),
        )
        .await;
    assert_eq!(foreign.body["ignored"], true);
}

async fn session(env: &common::Env, top_up: &Value) -> String {
    sqlx::query_scalar(r#"SELECT "providerCheckoutId" FROM "OcrTopUp" WHERE id = $1"#)
        .bind(top_up["id"].as_str().unwrap())
        .fetch_one(&env.pool)
        .await
        .unwrap()
}

async fn backdate(env: &common::Env, top_up: &Value, minutes: i64) {
    sqlx::query(r#"UPDATE "OcrTopUp" SET "createdAt" = $2 WHERE id = $1"#)
        .bind(top_up["id"].as_str().unwrap())
        .bind(now() - chrono::Duration::minutes(minutes))
        .execute(&env.pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn pending_top_ups_are_reconciled_with_the_provider_and_credited_exactly_once() {
    let Some(billing) = billing().await else {
        return;
    };
    let env = &billing.env;
    let mut top_ups = Vec::new();
    for usd in [3, 10, 3, 3] {
        top_ups.push(billing.top_up(usd).await);
    }
    // Paid (its webhook never came), failed, still open, and too new to ask about.
    let (paid, failed, open, fresh) = (&top_ups[0], &top_ups[1], &top_ups[2], &top_ups[3]);
    let paid_id = billing.pay(paid, json!({}));
    let failed_id = billing.pay(
        failed,
        json!({ "status": "failed", "error_code": "card_declined" }),
    );
    {
        let (paid_session, failed_session, open_session) = (
            session(env, paid).await,
            session(env, failed).await,
            session(env, open).await,
        );
        let mut provider = billing.provider.lock().unwrap();
        provider.checkouts.insert(
            paid_session.clone(),
            json!({ "id": paid_session, "payment_id": paid_id, "payment_status": "succeeded" }),
        );
        provider.checkouts.insert(
            failed_session.clone(),
            json!({ "id": failed_session, "payment_id": failed_id, "payment_status": "failed" }),
        );
        provider.checkouts.insert(
            open_session.clone(),
            json!({ "id": open_session, "payment_id": null }),
        );
    }
    for top_up in [paid, failed, open] {
        backdate(env, top_up, 20).await;
    }
    let before = billing.requests().len();
    let report = wf_ocr::billing::reconcile::pending_top_ups_for(
        &env.pool,
        &env.config.payments,
        Some(&env.user),
        now(),
        50,
    )
    .await
    .unwrap();
    assert_eq!(
        (
            report.checked,
            report.credited,
            report.failed,
            report.still_pending,
            report.errors
        ),
        (3, 1, 1, 1, 0),
        "{report:?}"
    );
    assert_eq!(billing.status(paid).await, "paid");
    assert_eq!(billing.status(failed).await, "failed");
    assert_eq!(billing.status(open).await, "pending");
    assert_eq!(billing.status(fresh).await, "pending");
    let asked: Vec<String> = billing.requests()[before..]
        .iter()
        .map(|(method, path, _)| format!("{method} {path}"))
        .collect();
    assert!(
        asked
            .iter()
            .all(|r| r.starts_with("GET /checkouts/") || r.starts_with("GET /payments/")),
        "{asked:?}"
    );
    assert_eq!(billing.usage().await["available"]["api"], 3_000);

    // Asked about at most once an hour.
    let again = wf_ocr::billing::reconcile::pending_top_ups_for(
        &env.pool,
        &env.config.payments,
        Some(&env.user),
        now(),
        50,
    )
    .await
    .unwrap();
    assert_eq!(again.checked, 0);
    // The webhook arriving late credits nothing more.
    let late = billing
        .deliver(
            &unique("msg_"),
            "payment.succeeded",
            json!({ "payment_id": paid_id, "metadata": top_up_metadata(paid, &env.user) }),
        )
        .await;
    assert_eq!(late.body["outcome"], "processed", "{}", late.body);
    let credits: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM "OcrLedgerEntry" WHERE "userId" = $1 AND type IN ('TOPUP','TOPUP_BONUS')"#,
    )
    .bind(&env.user)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(credits, 1, "a $3 top-up has no bonus: one TOPUP, once");
    assert_eq!(billing.usage().await["available"]["api"], 3_000);

    // A checkout left unpaid for a day is failed an hour later.
    backdate(env, open, 25 * 60).await;
    sqlx::query(r#"UPDATE "OcrTopUp" SET "reconciledAt" = $2 WHERE id = $1"#)
        .bind(open["id"].as_str().unwrap())
        .bind(now() - chrono::Duration::minutes(61))
        .execute(&env.pool)
        .await
        .unwrap();
    let later = wf_ocr::billing::reconcile::pending_top_ups_for(
        &env.pool,
        &env.config.payments,
        Some(&env.user),
        now(),
        50,
    )
    .await
    .unwrap();
    assert_eq!((later.checked, later.failed), (1, 1), "{later:?}");
    assert_eq!(billing.status(open).await, "failed");
    let code: Option<String> =
        sqlx::query_scalar(r#"SELECT "failureCode" FROM "OcrTopUp" WHERE id = $1"#)
            .bind(open["id"].as_str().unwrap())
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(code.as_deref(), Some("checkout_expired"));
    billing.sound().await;
    // Without payment settings nothing is asked.
    let off = wf_ocr::billing::reconcile::pending_top_ups(
        &env.pool,
        &PaymentsConfig::default(),
        now(),
        50,
    )
    .await
    .unwrap();
    assert_eq!(off, Default::default());
}

const TOPUP_PRODUCT_INR: &str = "pdt_ocr_topup_inr";

/// Billing with a local price table the owner would supply: INR prices for
/// $3 and $10 only (no per-dollar rate). The numbers are test values.
async fn billing_with_local_prices() -> Option<Billing> {
    let (url, provider) = start_provider().await;
    let mut config = configured(&url);
    config.payments.local_prices = wf_ocr::billing::local_prices::LocalPrices::parse(&format!(
        r#"{{ "currencies": {{ "INR": {{ "product_id": "{TOPUP_PRODUCT_INR}", "prices": {{ "3": 25000, "10": 80000 }} }} }} }}"#
    ))
    .unwrap();
    let env = env_with(false, config).await?;
    Some(Billing { env, provider })
}

#[tokio::test]
async fn a_local_currency_top_up_charges_the_tables_price_and_credits_the_usd_pages() {
    let Some(billing) = billing_with_local_prices().await else {
        return;
    };
    let env = &billing.env;
    let tiers = env
        .call(
            "GET",
            "/api/ocr/v1/billing/tiers",
            Auth::Session,
            None,
            Payload::Empty,
        )
        .await;
    assert_eq!(
        tiers.body["currency"], "USD",
        "USD stays the price of record"
    );
    assert_eq!(
        tiers.body["local_currencies"],
        json!([{ "currency": "INR", "minor_per_usd": null,
            "prices": [
                { "amount_usd": 3, "amount_minor": 25_000 },
                { "amount_usd": 10, "amount_minor": 80_000 },
            ],
            "quick_picks": [
                { "amount_usd": 3, "amount_minor": 25_000 },
                { "amount_usd": 10, "amount_minor": 80_000 },
            ] }])
    );
    let buy = |body: Value| async move {
        env.call(
            "POST",
            "/api/ocr/v1/billing/top-ups",
            Auth::Session,
            Some(&unique("buy")),
            Payload::Json(body),
        )
        .await
    };
    // Amounts and currencies the table does not price are refused, never converted.
    for body in [
        json!({ "amount_usd": 15, "currency": "INR" }),
        json!({ "amount_usd": 10, "currency": "EUR" }),
        json!({ "amount_usd": 10, "currency": 356 }),
    ] {
        let reply = buy(body.clone()).await;
        assert_eq!(
            reply.status,
            StatusCode::BAD_REQUEST,
            "{body}: {}",
            reply.body
        );
        assert_eq!(reply.body["error"]["param"], "currency", "{body}");
    }
    assert!(
        billing
            .requests()
            .iter()
            .all(|(_, path, _)| path != "/checkouts"),
        "no checkout was opened for a refused currency"
    );

    let reply = buy(json!({ "amount_usd": 10, "currency": "inr" })).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
    let top_up = reply.body["top_up"].clone();
    assert_eq!(top_up["currency"], "INR");
    assert_eq!(top_up["amount_minor"], 80_000);
    assert_eq!(top_up["amount_usd"], 10);
    assert_eq!(
        reply.body["quote"]["pages"], 11_000,
        "pages come from the USD amount"
    );
    assert_eq!(
        reply.body["charge"],
        json!({ "currency": "INR", "amount_minor": 80_000 })
    );
    let (_, _, checkout) = billing
        .requests()
        .into_iter()
        .rfind(|(_, path, _)| path == "/checkouts")
        .unwrap();
    assert_eq!(checkout["billing_currency"], "INR");
    assert_eq!(
        checkout["product_cart"],
        json!([{ "product_id": TOPUP_PRODUCT_INR, "quantity": 1, "amount": 80_000 }])
    );
    assert_eq!(checkout["feature_flags"]["allow_currency_selection"], false);
    // USD without a currency is unchanged.
    let usd = billing.top_up(10).await;
    assert_eq!(
        (usd["currency"].as_str(), usd["amount_minor"].as_i64()),
        (Some("USD"), Some(1_000))
    );

    // A payment of the INR price in USD, or on the USD product, is held for review.
    for (overrides, why) in [
        (
            json!({ "currency": "USD", "product_cart": [{ "product_id": TOPUP_PRODUCT_INR, "quantity": 1 }] }),
            "currency",
        ),
        (json!({ "currency": "INR" }), "product"),
    ] {
        let other = buy(json!({ "amount_usd": 3, "currency": "INR" }))
            .await
            .body["top_up"]
            .clone();
        let payment_id = billing.pay(&other, overrides);
        let held = billing
            .deliver(
                &unique("msg_"),
                "payment.succeeded",
                json!({ "payment_id": payment_id, "metadata": top_up_metadata(&other, &env.user) }),
            )
            .await;
        assert_eq!(held.body["outcome"], "review", "{why}: {}", held.body);
        assert_eq!(billing.status(&other).await, "pending", "{why}");
    }

    // The INR payment of the INR product credits exactly the USD amount's pages.
    let payment_id = billing.pay(
        &top_up,
        json!({ "currency": "INR", "product_cart": [{ "product_id": TOPUP_PRODUCT_INR, "quantity": 1 }] }),
    );
    let reply = billing
        .deliver(
            &unique("msg_"),
            "payment.succeeded",
            json!({ "payment_id": payment_id, "metadata": top_up_metadata(&top_up, &env.user) }),
        )
        .await;
    assert_eq!(reply.body["outcome"], "processed", "{}", reply.body);
    assert_eq!(billing.status(&top_up).await, "paid");
    assert_eq!(billing.usage().await["available"]["api"], 11_000);
    let credited: Vec<(String, String, i32)> = billing
        .entries()
        .await
        .into_iter()
        .filter(|(kind, _, _)| kind.starts_with("TOPUP"))
        .collect();
    assert_eq!(
        credited,
        [
            ("TOPUP".to_owned(), "topup".to_owned(), 10_000),
            ("TOPUP_BONUS".to_owned(), "topup_bonus".to_owned(), 1_000)
        ]
    );
    // A refund in INR reverses in proportion to the INR charge: half → half.
    let refund = billing
        .deliver(
            &unique("msg_"),
            "refund.succeeded",
            json!({ "refund_id": unique("rfd_"), "payment_id": payment_id, "amount": 40_000, "currency": "INR", "status": "succeeded" }),
        )
        .await;
    assert_eq!(refund.body["outcome"], "processed", "{}", refund.body);
    assert_eq!(billing.usage().await["available"]["api"], 5_500);
    billing.sound().await;
}

/// Runs the daily ledger reconciliation until `account` has been checked
/// (the test database holds other tests' accounts, checked first or with it).
async fn reconcile_until_checked(
    env: &common::Env,
    account: &str,
    at: chrono::NaiveDateTime,
) -> Vec<(String, Vec<String>)> {
    let mut found = Vec::new();
    for _ in 0..200 {
        let report = wf_ocr::sweepers::reconcile_ledger(&env.state, at)
            .await
            .unwrap();
        found.extend(
            report
                .mismatches
                .into_iter()
                .filter(|(id, _)| id == account),
        );
        let checked: Option<chrono::NaiveDateTime> =
            sqlx::query_scalar(r#"SELECT "reconciledAt" FROM "OcrPageAccount" WHERE id = $1"#)
                .bind(account)
                .fetch_one(&env.pool)
                .await
                .unwrap();
        if checked == Some(at) {
            return found;
        }
        assert!(report.accounts > 0, "an unchecked account is always due");
    }
    panic!("the account was never reconciled");
}

#[tokio::test]
async fn the_daily_ledger_reconciliation_checks_every_account_and_alerts_without_correcting() {
    let Some(billing) = billing().await else {
        return;
    };
    let env = &billing.env;
    billing.confirm(10).await;
    let (account, updated): (String, chrono::NaiveDateTime) =
        sqlx::query_as(r#"SELECT id, "updatedAt" FROM "OcrPageAccount" WHERE "userId" = $1"#)
            .bind(&env.user)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    // A sound ledger: checked, nothing reported, `updatedAt` untouched.
    let first = now();
    assert_eq!(
        reconcile_until_checked(env, &account, first).await,
        Vec::new()
    );
    let after: chrono::NaiveDateTime =
        sqlx::query_scalar(r#"SELECT "updatedAt" FROM "OcrPageAccount" WHERE id = $1"#)
            .bind(&account)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(after, updated);
    // Not due again within the day.
    let soon = first + chrono::Duration::hours(23);
    let again = wf_ocr::sweepers::reconcile_ledger(&env.state, soon)
        .await
        .unwrap();
    assert!(again.mismatches.iter().all(|(id, _)| id != &account));

    // Invariant 4: top-up pages without a confirmed purchase (a pending one).
    let pending = billing.top_up(3).await;
    let key = unique("tamper");
    let credit = ledger::Credit {
        source: wf_ocr::ledger::Source::Topup,
        channel: wf_ocr::ledger::BucketChannel::Both,
        source_ref: pending["id"].as_str().unwrap(),
        pages: 3_000,
        expires_at: None,
        kind: wf_ocr::ledger::EntryType::Topup,
        key: &key,
        reason: None,
    };
    ledger::credit(&env.pool, &env.user, &credit, now())
        .await
        .unwrap();
    // Invariant 2: a bucket counter that disagrees with its entries.
    sqlx::query(
        r#"UPDATE "OcrPageBucket" SET "pagesTotal" = "pagesTotal" + 1
           WHERE "userId" = $1 AND source = 'topup_bonus'"#,
    )
    .bind(&env.user)
    .execute(&env.pool)
    .await
    .unwrap();
    let entries = billing.entries().await;
    let next_day = first + chrono::Duration::hours(25);
    let found = reconcile_until_checked(env, &account, next_day).await;
    assert_eq!(found.len(), 1, "{found:?}");
    let problems = found[0].1.join("\n");
    assert!(
        problems.contains("TOPUP entry")
            && problems.contains("has no confirmed top-up")
            && problems.contains("(pending)"),
        "{problems}"
    );
    assert!(problems.contains("counters"), "{problems}");
    // Alert only: the ledger and the counters are left exactly as found.
    assert_eq!(billing.entries().await, entries);
    let bonus: i32 = sqlx::query_scalar(
        r#"SELECT "pagesTotal" FROM "OcrPageBucket" WHERE "userId" = $1 AND source = 'topup_bonus'"#,
    )
    .bind(&env.user)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(bonus, 1_001);
    // The confirmed $10 top-up is never reported.
    assert!(!problems.contains("(paid)"), "{problems}");
}

/// A started plan (`POST /billing/plan`) whose provider subscription has the
/// period `start..end` and whose first payment, charged as the period
/// started, is recorded (`payment.succeeded`) before any subscription event.
/// Returns (plan id, subscription id, payment id, the subscription event's data).
async fn plan_paid_before_its_period(
    billing: &Billing,
    start: chrono::NaiveDateTime,
    end: chrono::NaiveDateTime,
) -> (String, String, String, Value) {
    let env = &billing.env;
    let started = env
        .call(
            "POST",
            "/api/ocr/v1/billing/plan",
            Auth::Session,
            Some(&unique("plan")),
            Payload::Json(json!({})),
        )
        .await;
    assert_eq!(started.status, StatusCode::CREATED, "{}", started.body);
    let plan = started.body["plan"]["id"].as_str().unwrap().to_owned();
    let iso = |at: chrono::NaiveDateTime| at.and_utc().to_rfc3339();
    let subscription_id = unique("sub_");
    let metadata = json!({ "ocr_plan_id": plan, "ocr_user_id": env.user });
    billing.provider.lock().unwrap().subscriptions.insert(
        subscription_id.clone(),
        provider_subscription(
            &subscription_id,
            &plan,
            &env.user,
            &iso(start),
            &iso(end),
            "active",
        ),
    );
    let payment_id = unique("pay_");
    billing.provider.lock().unwrap().payments.insert(
        payment_id.clone(),
        json!({
            "payment_id": payment_id, "status": "succeeded", "total_amount": 500, "currency": "USD",
            "brand_id": BRAND, "product_cart": [{ "product_id": PLAN_PRODUCT, "quantity": 1 }],
            "subscription_id": subscription_id, "metadata": metadata,
            "created_at": iso(start + chrono::Duration::seconds(5)),
        }),
    );
    let reply = billing
        .deliver(
            &unique("msg_"),
            "payment.succeeded",
            json!({ "payment_id": payment_id, "metadata": metadata }),
        )
        .await;
    assert_eq!(reply.body["outcome"], "processed", "{}", reply.body);
    let data = json!({ "subscription_id": subscription_id, "metadata": metadata });
    (plan, subscription_id, payment_id, data)
}

/// The plan bucket's (pagesTotal, pagesUsed, pagesReversed), if granted.
async fn plan_bucket_if_any(env: &common::Env) -> Option<(i32, i32, i32)> {
    sqlx::query_as(
        r#"SELECT "pagesTotal", "pagesUsed", "pagesReversed" FROM "OcrPageBucket" WHERE "userId" = $1 AND source = 'plan'"#,
    )
    .bind(&env.user)
    .fetch_optional(&env.pool)
    .await
    .unwrap()
}

/// The idempotency keys of the person's plan REVERSAL entries, oldest first.
async fn plan_reversal_keys(env: &common::Env) -> Vec<(String, i32)> {
    sqlx::query_as(
        r#"SELECT e."idempotencyKey", e.pages FROM "OcrLedgerEntry" e JOIN "OcrPageBucket" b ON b.id = e."bucketId"
           WHERE e."userId" = $1 AND e.type = 'REVERSAL' AND b.source = 'plan' ORDER BY e."createdAt", e.id"#,
    )
    .bind(&env.user)
    .fetch_all(&env.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_plan_refund_or_chargeback_recorded_before_its_period_is_granted_is_applied_by_the_grant()
{
    let current = now();
    let (start, end) = (
        current - chrono::Duration::days(1),
        current + chrono::Duration::days(29),
    );

    // A half refund arrives before the period is granted: recorded, nothing
    // to reverse yet, and no review row.
    let Some(first) = billing().await else {
        return;
    };
    let billing = first;
    let env = &billing.env;
    let (_, _, payment_id, data) = plan_paid_before_its_period(&billing, start, end).await;
    let payment_row: String =
        sqlx::query_scalar(r#"SELECT id FROM "OcrPlanPayment" WHERE "providerPaymentId" = $1"#)
            .bind(&payment_id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    let refund_id = unique("rfd_");
    let refund = json!({ "refund_id": refund_id, "payment_id": payment_id, "amount": 250, "currency": "USD", "status": "succeeded" });
    let reply = billing
        .deliver(&unique("msg_"), "refund.succeeded", refund.clone())
        .await;
    assert_eq!(reply.body["outcome"], "processed", "{}", reply.body);
    assert_eq!(plan_bucket_if_any(env).await, None);
    let reviews: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM "OcrBillingEvent" WHERE "userId" = $1 AND outcome = 'review'"#,
    )
    .bind(&env.user)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(reviews, 0, "nothing is held for review");
    let recorded: (i32, i32, Option<String>, Vec<String>) = sqlx::query_as(
        r#"SELECT "refundedMinor", "pagesReversed", "periodRef", "providerRefundIds" FROM "OcrPlanPayment" WHERE id = $1"#,
    )
    .bind(&payment_row)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(recorded, (250, 0, None, vec![refund_id.clone()]));

    // The grant reverses half the period in its own transaction, under the
    // refund path's key; redelivering either event changes nothing.
    let granted = billing
        .deliver(&unique("msg_"), "subscription.active", data.clone())
        .await;
    assert_eq!(granted.body["outcome"], "processed", "{}", granted.body);
    assert_eq!(plan_bucket_if_any(env).await, Some((2_500, 0, 2_500)));
    assert_eq!(
        plan_reversal_keys(env).await,
        [(
            format!("reversal:plan-refund:{payment_row}:{refund_id}"),
            -2_500
        )]
    );
    for (kind, body) in [
        ("subscription.renewed", data.clone()),
        ("refund.succeeded", refund),
    ] {
        let again = billing.deliver(&unique("msg_"), kind, body).await;
        assert_eq!(again.body["outcome"], "processed", "{kind}: {}", again.body);
    }
    assert_eq!(plan_bucket_if_any(env).await, Some((2_500, 0, 2_500)));
    assert_eq!(plan_reversal_keys(env).await.len(), 1);
    assert_eq!(
        billing.usage().await["available"]["browser"],
        2_500,
        "only the unrefunded half is usable"
    );
    // A later chargeback takes back the rest under its own key.
    let dispute = json!({ "dispute_id": unique("dsp_"), "payment_id": payment_id, "amount": "250", "currency": "USD" });
    let lost = billing
        .deliver(&unique("msg_"), "dispute.lost", dispute)
        .await;
    assert_eq!(lost.body["outcome"], "processed", "{}", lost.body);
    assert_eq!(plan_bucket_if_any(env).await, Some((0, 0, 5_000)));
    assert_eq!(
        plan_reversal_keys(env).await[1],
        (format!("reversal:plan-chargeback:{payment_row}"), -2_500)
    );
    assert!(
        !restricted(env).await,
        "nothing was used, so nothing is owed"
    );
    billing.sound().await;

    // A chargeback lost before the period is granted: the grant reverses
    // every page of it at once, and the pages are never usable.
    let Some(second) = self::billing().await else {
        return;
    };
    let billing = second;
    let env = &billing.env;
    let (_, _, payment_id, data) = plan_paid_before_its_period(&billing, start, end).await;
    let dispute = json!({ "dispute_id": unique("dsp_"), "payment_id": payment_id, "amount": "500", "currency": "USD" });
    billing
        .deliver(&unique("msg_"), "dispute.opened", dispute.clone())
        .await;
    assert!(restricted(env).await, "an open dispute restricts");
    let lost = billing
        .deliver(&unique("msg_"), "dispute.lost", dispute)
        .await;
    assert_eq!(lost.body["outcome"], "processed", "{}", lost.body);
    let status: (String, i32, Option<String>) = sqlx::query_as(
        r#"SELECT status, "pagesReversed", "periodRef" FROM "OcrPlanPayment" WHERE "providerPaymentId" = $1"#,
    )
    .bind(&payment_id)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(status, ("charged_back".to_owned(), 0, None));
    assert!(
        !restricted(env).await,
        "a lost dispute with nothing owed lifts the restriction"
    );
    let granted = billing
        .deliver(&unique("msg_"), "subscription.active", data)
        .await;
    assert_eq!(granted.body["outcome"], "processed", "{}", granted.body);
    assert_eq!(plan_bucket_if_any(env).await, Some((0, 0, 5_000)));
    let payment_row: String =
        sqlx::query_scalar(r#"SELECT id FROM "OcrPlanPayment" WHERE "providerPaymentId" = $1"#)
            .bind(&payment_id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(
        plan_reversal_keys(env).await,
        [(format!("reversal:plan-chargeback:{payment_row}"), -5_000)]
    );
    assert_eq!(billing.usage().await["available"]["browser"], 0);
    assert!(!restricted(env).await);
    billing.sound().await;
}

#[tokio::test]
async fn dispute_events_delivered_out_of_order_settle_as_the_last_one_says() {
    let Some(billing) = billing().await else {
        return;
    };
    let (top_up, payment_id) = billing.confirm(10).await;
    let run = unique("");
    let dispute = |id: &str| json!({ "dispute_id": format!("{id}_{run}"), "payment_id": payment_id, "amount": "1000", "currency": "USD" });
    // Won (10:05) reaches OCR before the opening (10:00) it closes.
    let won = billing
        .deliver_occurred("dispute.won", dispute("dsp_a"), "2026-10-30T10:05:00Z")
        .await;
    assert_eq!(won.body["outcome"], "processed", "{}", won.body);
    let opened = billing
        .deliver_occurred("dispute.opened", dispute("dsp_a"), "2026-10-30T10:00:00Z")
        .await;
    assert_eq!(opened.body["outcome"], "processed", "{}", opened.body);
    assert_eq!(billing.status(&top_up).await, "paid");
    assert_eq!(
        billing.usage().await["restricted"],
        false,
        "the dispute was won"
    );
    // Cancelled, then a late `challenged` of the same dispute: still closed.
    billing
        .deliver_occurred(
            "dispute.cancelled",
            dispute("dsp_b"),
            "2026-10-30T11:05:00Z",
        )
        .await;
    billing
        .deliver_occurred(
            "dispute.challenged",
            dispute("dsp_b"),
            "2026-10-30T11:01:00Z",
        )
        .await;
    assert_eq!(billing.status(&top_up).await, "paid");
    assert_eq!(billing.usage().await["restricted"], false);
    // In order, a dispute still restricts while open and lifts when won.
    billing
        .deliver_occurred("dispute.opened", dispute("dsp_c"), "2026-10-30T12:00:00Z")
        .await;
    assert_eq!(billing.status(&top_up).await, "disputed");
    assert_eq!(billing.usage().await["restricted"], true);
    // A second open dispute keeps the account restricted when the first closes.
    billing
        .deliver_occurred("dispute.opened", dispute("dsp_d"), "2026-10-30T12:01:00Z")
        .await;
    billing
        .deliver_occurred("dispute.won", dispute("dsp_c"), "2026-10-30T12:30:00Z")
        .await;
    assert_eq!(billing.status(&top_up).await, "disputed", "dsp_d is open");
    assert_eq!(billing.usage().await["restricted"], true);
    // Lost before its opening arrives: charged back once, and the late
    // opening changes nothing.
    billing
        .deliver_occurred("dispute.lost", dispute("dsp_d"), "2026-10-30T13:00:00Z")
        .await;
    billing
        .deliver_occurred("dispute.opened", dispute("dsp_d"), "2026-10-30T12:01:00Z")
        .await;
    assert_eq!(billing.status(&top_up).await, "charged_back");
    let reversed: i32 = billing
        .entries()
        .await
        .iter()
        .filter(|(kind, _, _)| kind == "REVERSAL")
        .map(|(_, _, pages)| *pages)
        .sum();
    assert_eq!(reversed, -11_000);
    assert_eq!(
        billing.usage().await["restricted"],
        false,
        "nothing was used"
    );
    billing.sound().await;

    // A plan payment: closed before opened leaves it paid and unrestricted.
    let Some(second) = self::billing().await else {
        return;
    };
    let current = now();
    let (_, _, plan_payment, _) = plan_paid_before_its_period(
        &second,
        current - chrono::Duration::days(1),
        current + chrono::Duration::days(29),
    )
    .await;
    let dispute = json!({ "dispute_id": unique("dsp_"), "payment_id": plan_payment, "amount": "500", "currency": "USD" });
    for (kind, at) in [
        ("dispute.expired", "2026-10-30T10:05:00Z"),
        ("dispute.opened", "2026-10-30T10:00:00Z"),
    ] {
        let reply = second.deliver_occurred(kind, dispute.clone(), at).await;
        assert_eq!(reply.body["outcome"], "processed", "{kind}: {}", reply.body);
    }
    let status: String =
        sqlx::query_scalar(r#"SELECT status FROM "OcrPlanPayment" WHERE "providerPaymentId" = $1"#)
            .bind(&plan_payment)
            .fetch_one(&second.env.pool)
            .await
            .unwrap();
    assert_eq!(status, "paid");
    assert!(!restricted(&second.env).await);
}

#[tokio::test]
async fn a_plan_refund_or_lost_dispute_that_arrives_before_its_payment_is_recorded_is_applied_when_it_is()
 {
    let current = now();
    let (start, end) = (
        current - chrono::Duration::days(1),
        current + chrono::Duration::days(29),
    );
    for lost in [false, true] {
        let Some(billing) = billing().await else {
            return;
        };
        let env = &billing.env;
        let started = env
            .call(
                "POST",
                "/api/ocr/v1/billing/plan",
                Auth::Session,
                Some(&unique("plan")),
                Payload::Json(json!({})),
            )
            .await;
        assert_eq!(started.status, StatusCode::CREATED, "{}", started.body);
        let plan = started.body["plan"]["id"].as_str().unwrap().to_owned();
        let iso = |at: chrono::NaiveDateTime| at.and_utc().to_rfc3339();
        let subscription_id = unique("sub_");
        let metadata = json!({ "ocr_plan_id": plan, "ocr_user_id": env.user });
        billing.provider.lock().unwrap().subscriptions.insert(
            subscription_id.clone(),
            provider_subscription(
                &subscription_id,
                &plan,
                &env.user,
                &iso(start),
                &iso(end),
                "active",
            ),
        );
        // The period is granted first.
        let granted = billing
            .deliver(
                &unique("msg_"),
                "subscription.active",
                json!({ "subscription_id": subscription_id, "metadata": metadata }),
            )
            .await;
        assert_eq!(granted.body["outcome"], "processed", "{}", granted.body);
        assert_eq!(plan_bucket_if_any(env).await, Some((5_000, 0, 0)));
        // The provider lists a half refund (or a lost dispute) on the payment,
        // and its own event reaches OCR before the payment's.
        let payment_id = unique("pay_");
        let refund_id = unique("rfd_");
        let dispute_id = unique("dsp_");
        let mut provider_payment = json!({
            "payment_id": payment_id, "status": "succeeded", "total_amount": 500, "currency": "USD",
            "brand_id": BRAND, "product_cart": [{ "product_id": PLAN_PRODUCT, "quantity": 1 }],
            "subscription_id": subscription_id, "metadata": metadata,
            "created_at": iso(start + chrono::Duration::seconds(5)),
        });
        let (kind, early) = if lost {
            provider_payment["disputes"] = json!([{ "dispute_id": dispute_id, "dispute_status": "dispute_lost", "amount": "500", "currency": "USD" }]);
            (
                "dispute.lost",
                json!({ "dispute_id": dispute_id, "payment_id": payment_id, "amount": "500", "currency": "USD" }),
            )
        } else {
            provider_payment["refunds"] = json!([{ "refund_id": refund_id, "amount": 250, "currency": "USD", "status": "succeeded" }]);
            (
                "refund.succeeded",
                json!({ "refund_id": refund_id, "payment_id": payment_id, "amount": 250, "currency": "USD", "status": "succeeded" }),
            )
        };
        billing
            .provider
            .lock()
            .unwrap()
            .payments
            .insert(payment_id.clone(), provider_payment);
        let ignored = billing.deliver(&unique("msg_"), kind, early.clone()).await;
        assert_eq!(ignored.body["ignored"], true, "{}", ignored.body);
        assert_eq!(plan_bucket_if_any(env).await, Some((5_000, 0, 0)));
        let paid = billing
            .deliver(
                &unique("msg_"),
                "payment.succeeded",
                json!({ "payment_id": payment_id, "metadata": metadata }),
            )
            .await;
        assert_eq!(paid.body["outcome"], "processed", "{}", paid.body);
        let row: (String, String, i32) = sqlx::query_as(
            r#"SELECT id, status, "pagesReversed" FROM "OcrPlanPayment" WHERE "providerPaymentId" = $1"#,
        )
        .bind(&payment_id)
        .fetch_one(&env.pool)
        .await
        .unwrap();
        let expected_key = if lost {
            format!("reversal:plan-chargeback:{}", row.0)
        } else {
            format!("reversal:plan-refund:{}:{refund_id}", row.0)
        };
        let pages = if lost { 5_000 } else { 2_500 };
        assert_eq!(
            (row.1.as_str(), row.2),
            (if lost { "charged_back" } else { "paid" }, pages)
        );
        assert_eq!(
            plan_bucket_if_any(env).await,
            Some((5_000 - pages, 0, pages))
        );
        assert_eq!(
            plan_reversal_keys(env).await,
            [(expected_key.clone(), -pages)]
        );
        // The early event delivered again (a redelivery, or a later copy)
        // reverses nothing more, and so does the payment's.
        let again = billing.deliver(&unique("msg_"), kind, early).await;
        assert_eq!(again.body["outcome"], "processed", "{}", again.body);
        let again = billing
            .deliver(
                &unique("msg_"),
                "payment.succeeded",
                json!({ "payment_id": payment_id, "metadata": metadata }),
            )
            .await;
        assert_eq!(again.body["outcome"], "processed", "{}", again.body);
        assert_eq!(plan_reversal_keys(env).await, [(expected_key, -pages)]);
        assert_eq!(billing.usage().await["available"]["browser"], 5_000 - pages);
        assert!(!restricted(env).await, "nothing was used");
        billing.sound().await;
    }
}

#[tokio::test]
async fn one_plan_checkout_per_person_and_a_second_paid_subscription_gets_no_pages() {
    let Some(billing) = billing().await else {
        return;
    };
    // A provider that cancels only at the period end: the duplicate's
    // renewal is cancelled, as before immediate cancellation existed.
    billing.provider.lock().unwrap().refuse_cancel_now = true;
    let env = &billing.env;
    let start = || async {
        env.call(
            "POST",
            "/api/ocr/v1/billing/plan",
            Auth::Session,
            Some(&unique("plan")),
            Payload::Json(json!({})),
        )
        .await
    };
    let checkouts = |billing: &Billing| {
        billing
            .requests()
            .iter()
            .filter(|(method, path, _)| method == "POST" && path == "/checkouts")
            .count()
    };
    // Two tabs at once, each with its own key: one checkout is opened, and
    // the other request is told to retry or answered with the same one.
    let (a, b) = tokio::join!(start(), start());
    let again = start().await;
    let mut opened = Vec::new();
    for reply in [&a, &b, &again] {
        match reply.status {
            StatusCode::CREATED => opened.push((
                reply.body["plan"]["id"].as_str().unwrap().to_owned(),
                reply.body["checkout_url"].as_str().unwrap().to_owned(),
            )),
            StatusCode::CONFLICT => {
                assert_eq!(
                    reply.body["error"]["code"], "idempotency_conflict",
                    "{}",
                    reply.body
                );
            }
            other => panic!("{other}: {}", reply.body),
        }
    }
    assert!(opened.len() >= 2, "{opened:?}");
    assert!(
        opened.windows(2).all(|w| w[0] == w[1]),
        "one plan, one checkout: {opened:?}"
    );
    assert_eq!(checkouts(&billing), 1);
    let plans: Vec<String> = sqlx::query_scalar(
        r#"SELECT id FROM "OcrPlanSubscription" WHERE "userId" = $1 ORDER BY "createdAt""#,
    )
    .bind(&env.user)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(plans, [opened[0].0.clone()]);

    // A checkout past its reuse window is not reused: a second plan row and
    // checkout. If both end up paid, the second subscription gets no pages.
    sqlx::query(r#"UPDATE "OcrPlanSubscription" SET "createdAt" = "createdAt" - interval '25 hours' WHERE id = $1"#)
        .bind(&plans[0])
        .execute(&env.pool)
        .await
        .unwrap();
    let later = start().await;
    assert_eq!(later.status, StatusCode::CREATED, "{}", later.body);
    let second_plan = later.body["plan"]["id"].as_str().unwrap().to_owned();
    assert_ne!(second_plan, plans[0]);
    assert_eq!(checkouts(&billing), 2);
    let current = now();
    let iso = |at: chrono::NaiveDateTime| at.and_utc().to_rfc3339();
    let (period_start, period_end) = (
        current - chrono::Duration::hours(1),
        current + chrono::Duration::days(30),
    );
    let mut subscriptions = Vec::new();
    for plan in [&plans[0], &second_plan] {
        let subscription_id = unique("sub_");
        billing.provider.lock().unwrap().subscriptions.insert(
            subscription_id.clone(),
            provider_subscription(
                &subscription_id,
                plan,
                &env.user,
                &iso(period_start),
                &iso(period_end),
                "active",
            ),
        );
        subscriptions.push((
            subscription_id.clone(),
            json!({ "subscription_id": subscription_id, "metadata": { "ocr_plan_id": plan, "ocr_user_id": env.user } }),
        ));
    }
    let first = billing
        .deliver(
            &unique("msg_"),
            "subscription.active",
            subscriptions[0].1.clone(),
        )
        .await;
    assert_eq!(first.body["outcome"], "processed", "{}", first.body);
    let duplicate = billing
        .deliver(
            &unique("msg_"),
            "subscription.active",
            subscriptions[1].1.clone(),
        )
        .await;
    // No payment of it is recorded yet, so there is nothing to refund and
    // nothing for a person to look at.
    assert_eq!(duplicate.body["outcome"], "processed", "{}", duplicate.body);
    let patches = |billing: &Billing, key: &str| {
        billing
            .requests()
            .iter()
            .filter(|(method, path, body)| {
                method == "PATCH"
                    && path == &format!("/subscriptions/{}", subscriptions[1].0)
                    && body.get(key).is_some()
            })
            .count()
    };
    let cancels = |billing: &Billing| patches(billing, "cancel_at_next_billing_date");
    assert_eq!(
        patches(&billing, "status"),
        1,
        "an immediate cancel is tried first"
    );
    assert_eq!(
        cancels(&billing),
        1,
        "the duplicate's renewal is cancelled at the provider"
    );
    // Its later events change nothing, and the kept plan's still apply.
    let again = billing
        .deliver(
            &unique("msg_"),
            "subscription.renewed",
            subscriptions[1].1.clone(),
        )
        .await;
    assert_eq!(again.body["outcome"], "processed", "{}", again.body);
    assert_eq!(cancels(&billing), 1, "already cancelling: not asked again");
    assert_eq!(patches(&billing, "status"), 1);
    let kept = billing
        .deliver(
            &unique("msg_"),
            "subscription.renewed",
            subscriptions[0].1.clone(),
        )
        .await;
    assert_eq!(kept.body["outcome"], "processed", "{}", kept.body);
    let buckets: Vec<String> = sqlx::query_scalar(
        r#"SELECT "sourceRef" FROM "OcrPageBucket" WHERE "userId" = $1 AND source = 'plan'"#,
    )
    .bind(&env.user)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(buckets.len(), 1, "{buckets:?}");
    assert!(buckets[0].starts_with(&format!("{}:", plans[0])));
    assert_eq!(billing.usage().await["available"]["browser"], 5_000);
    let cancelling: bool = sqlx::query_scalar(
        r#"SELECT "cancelAtPeriodEnd" FROM "OcrPlanSubscription" WHERE id = $1"#,
    )
    .bind(&second_plan)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert!(cancelling);
    billing.sound().await;
}

/// Two plans of one person, each with an active provider subscription for
/// the current period: (plan id, subscription id, its event data) each.
async fn two_plans(billing: &Billing) -> [(String, String, Value); 2] {
    let env = &billing.env;
    let start = || async {
        let reply = env
            .call(
                "POST",
                "/api/ocr/v1/billing/plan",
                Auth::Session,
                Some(&unique("plan")),
                Payload::Json(json!({})),
            )
            .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
        reply.body["plan"]["id"].as_str().unwrap().to_owned()
    };
    let first = start().await;
    // Past its reuse window: the next request opens a second plan.
    sqlx::query(r#"UPDATE "OcrPlanSubscription" SET "createdAt" = "createdAt" - interval '25 hours' WHERE id = $1"#)
        .bind(&first)
        .execute(&env.pool)
        .await
        .unwrap();
    let second = start().await;
    assert_ne!(first, second);
    let current = now();
    let iso = |at: chrono::NaiveDateTime| at.and_utc().to_rfc3339();
    let (period_start, period_end) = (
        current - chrono::Duration::hours(1),
        current + chrono::Duration::days(30),
    );
    [first, second].map(|plan| {
        let subscription_id = unique("sub_");
        billing.provider.lock().unwrap().subscriptions.insert(
            subscription_id.clone(),
            provider_subscription(
                &subscription_id,
                &plan,
                &env.user,
                &iso(period_start),
                &iso(period_end),
                "active",
            ),
        );
        let data = json!({ "subscription_id": subscription_id, "metadata": { "ocr_plan_id": plan, "ocr_user_id": env.user } });
        (plan, subscription_id, data)
    })
}

impl Billing {
    /// A succeeded plan payment at the provider for `plan`'s subscription.
    fn plan_payment(&self, plan: &str, subscription_id: &str) -> String {
        let payment_id = unique("pay_");
        self.provider.lock().unwrap().payments.insert(
            payment_id.clone(),
            json!({
                "payment_id": payment_id, "status": "succeeded", "total_amount": 500, "currency": "USD",
                "brand_id": BRAND, "product_cart": [{ "product_id": PLAN_PRODUCT, "quantity": 1 }],
                "subscription_id": subscription_id,
                "metadata": { "ocr_plan_id": plan, "ocr_user_id": self.env.user },
                "created_at": (now() - chrono::Duration::minutes(59)).and_utc().to_rfc3339(),
            }),
        );
        payment_id
    }

    async fn pay_plan(&self, plan: &str, payment_id: &str) -> Reply {
        let reply = self
            .deliver(
                &unique("msg_"),
                "payment.succeeded",
                json!({ "payment_id": payment_id, "metadata": { "ocr_plan_id": plan, "ocr_user_id": self.env.user } }),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        reply
    }

    /// The `POST /refunds` bodies sent for `payment_id`.
    fn refunds_sent(&self, payment_id: &str) -> Vec<Value> {
        self.requests()
            .into_iter()
            .filter(|(method, path, body)| {
                method == "POST" && path == "/refunds" && body["payment_id"] == payment_id
            })
            .map(|(_, _, body)| body)
            .collect()
    }

    /// (status, refunded minor units, refund ids) of a recorded plan payment.
    async fn plan_payment_row(&self, payment_id: &str) -> (String, i32, Vec<String>) {
        sqlx::query_as(
            r#"SELECT status, "refundedMinor", "providerRefundIds" FROM "OcrPlanPayment" WHERE "providerPaymentId" = $1"#,
        )
        .bind(payment_id)
        .fetch_one(&self.env.pool)
        .await
        .unwrap()
    }
}

#[tokio::test]
async fn a_second_paid_plan_is_cancelled_now_and_its_payment_refunded_once() {
    let Some(billing) = billing().await else {
        return;
    };
    let env = &billing.env;
    let [
        (kept, kept_sub, kept_data),
        (second, second_sub, second_data),
    ] = two_plans(&billing).await;
    // The second plan's first payment is recorded before either plan has a
    // period: nothing is a duplicate yet.
    let first_payment = billing.plan_payment(&second, &second_sub);
    let reply = billing.pay_plan(&second, &first_payment).await;
    assert_eq!(reply.body["outcome"], "processed", "{}", reply.body);
    assert!(billing.refunds_sent(&first_payment).is_empty());
    let reply = billing
        .deliver(&unique("msg_"), "subscription.active", kept_data.clone())
        .await;
    assert_eq!(reply.body["outcome"], "processed", "{}", reply.body);
    // The second subscription: no pages, cancelled now, its payment
    // refunded in full and recorded; nothing is held for a person.
    let duplicate = billing
        .deliver(&unique("msg_"), "subscription.active", second_data.clone())
        .await;
    assert_eq!(duplicate.body["outcome"], "processed", "{}", duplicate.body);
    let cancels: Vec<Value> = billing
        .requests()
        .into_iter()
        .filter(|(method, path, _)| {
            method == "PATCH" && path == &format!("/subscriptions/{second_sub}")
        })
        .map(|(_, _, body)| body)
        .collect();
    assert_eq!(
        cancels,
        [json!({ "status": "cancelled", "cancel_reason": "cancelled_by_merchant" })]
    );
    let sent = billing.refunds_sent(&first_payment);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["metadata"]["ocr_refund_reason"], "duplicate_plan");
    assert_eq!(sent[0]["metadata"]["ocr_user_id"], env.user.as_str());
    assert!(sent[0].get("items").is_none(), "a full refund");
    assert!(
        !sent[0].to_string().contains("wf_"),
        "never a Wellfriend order key: {}",
        sent[0]
    );
    let (status, refunded, refund_ids) = billing.plan_payment_row(&first_payment).await;
    assert_eq!((status.as_str(), refunded), ("refunded", 500));
    assert_eq!(refund_ids.len(), 1);
    assert_eq!(billing.usage().await["available"]["browser"], 5_000);
    // Redelivered (a new event id), and the refund's own event: nothing is
    // sent or reversed again.
    let again = billing
        .deliver(&unique("msg_"), "subscription.active", second_data.clone())
        .await;
    assert_eq!(again.body["outcome"], "processed", "{}", again.body);
    let refund_event = billing
        .deliver(
            &unique("msg_"),
            "refund.succeeded",
            json!({ "refund_id": refund_ids[0], "payment_id": first_payment, "amount": 500, "currency": "USD", "status": "succeeded" }),
        )
        .await;
    assert_eq!(
        refund_event.body["outcome"], "processed",
        "{}",
        refund_event.body
    );
    assert_eq!(billing.refunds_sent(&first_payment).len(), 1);
    assert_eq!(
        billing
            .requests()
            .iter()
            .filter(|(method, path, _)| method == "PATCH"
                && path == &format!("/subscriptions/{second_sub}"))
            .count(),
        1,
        "already cancelled: not asked again"
    );

    // A payment of the second plan recorded after it is known to be a
    // duplicate is refunded when it is recorded. A refund the provider
    // completes later is recorded by its event, and a redelivered payment
    // event does not send another (the provider lists it).
    billing.provider.lock().unwrap().refund_status = "pending".into();
    let late_payment = billing.plan_payment(&second, &second_sub);
    let reply = billing.pay_plan(&second, &late_payment).await;
    assert_eq!(reply.body["outcome"], "processed", "{}", reply.body);
    assert_eq!(billing.refunds_sent(&late_payment).len(), 1);
    let reply = billing.pay_plan(&second, &late_payment).await;
    assert_eq!(reply.body["outcome"], "processed", "{}", reply.body);
    assert_eq!(billing.refunds_sent(&late_payment).len(), 1, "sent once");
    assert_eq!(billing.plan_payment_row(&late_payment).await.0, "paid");
    let listed = billing.provider.lock().unwrap().payments[&late_payment]["refunds"][0].clone();
    let mut done = listed.clone();
    done["status"] = json!("succeeded");
    let reply = billing
        .deliver(&unique("msg_"), "refund.succeeded", done)
        .await;
    assert_eq!(reply.body["outcome"], "processed", "{}", reply.body);
    assert_eq!(
        billing.plan_payment_row(&late_payment).await,
        (
            "refunded".to_owned(),
            500,
            vec![listed["refund_id"].as_str().unwrap().to_owned()]
        )
    );
    // The provider fails that refund later: held for a person.
    let mut failed = listed;
    failed["status"] = json!("failed");
    let reply = billing
        .deliver(&unique("msg_"), "refund.failed", failed)
        .await;
    assert_eq!(reply.body["outcome"], "review", "{}", reply.body);

    // Only a refund call that fails holds the payment for a person.
    billing.provider.lock().unwrap().fail_refunds = true;
    let refused_payment = billing.plan_payment(&second, &second_sub);
    let reply = billing.pay_plan(&second, &refused_payment).await;
    assert_eq!(reply.body["outcome"], "review", "{}", reply.body);
    assert_eq!(
        billing.refunds_sent(&refused_payment).len(),
        1,
        "not retried blindly"
    );
    assert_eq!(billing.plan_payment_row(&refused_payment).await.0, "paid");

    // The kept plan still renews and holds the only plan bucket.
    let kept_again = billing
        .deliver(&unique("msg_"), "subscription.renewed", kept_data)
        .await;
    assert_eq!(
        kept_again.body["outcome"], "processed",
        "{}",
        kept_again.body
    );
    let buckets: Vec<String> = sqlx::query_scalar(
        r#"SELECT "sourceRef" FROM "OcrPageBucket" WHERE "userId" = $1 AND source = 'plan'"#,
    )
    .bind(&env.user)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(buckets.len(), 1, "{buckets:?}");
    assert!(buckets[0].starts_with(&format!("{kept}:")));
    let _ = kept_sub;
    billing.sound().await;
}

/// A top-up bought through an API server hours off its database is
/// reconciled exactly as one bought through a server in sync: its
/// `createdAt` is the database's, so the reconciliation sweeper (on the
/// database's clock) first asks the provider 15 minutes after the purchase
/// and fails the unpaid checkout a day after it. On the previous code the
/// server's own clock was stored: 5 hours behind, the top-up was asked about
/// at once and failed 5 hours early; 5 hours ahead, it went unasked for over
/// 5 hours and was kept open 5 hours too long.
#[tokio::test]
async fn a_top_up_bought_through_a_server_hours_off_is_reconciled_on_the_database_clock() {
    let hours = chrono::Duration::hours;
    let minutes = chrono::Duration::minutes;
    let mut seen = Vec::new();
    // The database's clock minus the API server's (the router runs on the
    // real clock; the test moves the database's).
    for skew in [0, 5, -5] {
        let Some(billing) = billing().await else {
            return;
        };
        let env = &billing.env;
        let bought = now() + hours(skew);
        env.clock.set(&env.pool, bought).await;
        let top_up = billing.top_up(3).await;
        let session = session(env, &top_up).await;
        billing.provider.lock().unwrap().checkouts.insert(
            session.clone(),
            json!({ "id": session, "payment_id": null }),
        );
        let mut passes = Vec::new();
        for at in [
            bought + minutes(14),
            bought + minutes(16),
            bought + hours(23),
            bought + hours(24) + minutes(2),
        ] {
            env.clock.set(&env.pool, at).await;
            let report = wf_ocr::billing::reconcile::pending_top_ups_for(
                &env.pool,
                &env.config.payments,
                Some(&env.user),
                at,
                50,
            )
            .await
            .unwrap();
            passes.push((report.checked, report.still_pending, report.failed));
        }
        env.clock.reset();
        seen.push((skew, passes, billing.status(&top_up).await));
    }
    let in_sync = (
        vec![(0, 0, 0), (1, 1, 0), (1, 1, 0), (1, 0, 1)],
        "failed".to_owned(),
    );
    let expected: Vec<_> = [0, 5, -5]
        .into_iter()
        .map(|skew| (skew, in_sync.0.clone(), in_sync.1.clone()))
        .collect();
    assert_eq!(
        seen, expected,
        "(the database's clock minus the server's, passes, status)"
    );
}
