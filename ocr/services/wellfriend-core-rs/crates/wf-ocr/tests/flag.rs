//! `WELLFRIEND_OCR_ENABLED` off (the default): every `/api/ocr/v1` route
//! answers the core's own unknown-route 404 before any authentication, body
//! read or database access — except that an event signed with OCR's own
//! payments secret reaching the billing webhook is acknowledged and ignored
//! (architecture §2.4.3), still without touching the database; on, the
//! routes answer for themselves.

use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use tower::ServiceExt;
use wf_foundation::cache::Cache;
use wf_foundation::config::Config;
use wf_foundation::session::SessionCredentials;
use wf_foundation::state::AppState;
use wf_foundation::transport::{TRANSPORT_HEADER, TransportFacts, TransportKey};
use wf_ocr::OcrConfig;

const SECRET: &[u8] = b"ocr-flag-test-secret-0123456789abcdef0123";

fn state() -> AppState {
    let config = Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        database_url: String::new(),
        database_max_connections: 1,
        redis_url: None,
        credentials: SessionCredentials::new(true, SECRET).unwrap(),
        transport_key: TransportKey::new(SECRET).unwrap(),
        test_mode: true,
    };
    // An unreachable database: a route that touched it would fail, not 404.
    let pool = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(200))
        .connect_lazy("postgresql://ocr-flag@127.0.0.1:1/none")
        .unwrap();
    AppState::from_parts(config, pool, Cache::disabled())
}

fn app(config: OcrConfig) -> (Router, AppState) {
    let state = state();
    (wf_ocr::router_with(config).with_state(state.clone()), state)
}

async fn call(
    app: &Router,
    state: &AppState,
    method: &str,
    path: &str,
) -> (StatusCode, serde_json::Value) {
    call_with(app, state, method, path, &[], "{}").await
}

async fn call_with(
    app: &Router,
    state: &AppState,
    method: &str,
    path: &str,
    headers: &[(&str, String)],
    body: &str,
) -> (StatusCode, serde_json::Value) {
    let facts = TransportFacts {
        public_origin: Some("https://wellfriend.dev".into()),
        client_ip: Some("203.0.113.9".into()),
        method: method.into(),
        path: path.into(),
        production: false,
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(
            TRANSPORT_HEADER,
            state.config.transport_key.sign(&facts, now),
        )
        .header(
            "authorization",
            "Bearer ocr_live_0123456789abcdefghijklmnopqrstuv",
        )
        .header("idempotency-key", "k1")
        .header("content-type", "application/json");
    for (name, value) in headers {
        request = request.header(*name, value);
    }
    let request = request.body(Body::from(body.to_owned())).unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

fn concrete(path: &str) -> String {
    path.replace("{id}", "ocrjob_x").replace("{page}", "1")
}

const PAYMENTS_SECRET: &str = "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw";

/// OCR off, with the payments webhook secret set (as a deployment that has
/// bought pages before would have it).
fn off_with_payments_secret() -> OcrConfig {
    let mut config = OcrConfig::disabled();
    config.payments.webhook_secret = Some(PAYMENTS_SECRET.into());
    config
}

#[tokio::test]
async fn every_route_but_signed_payment_events_is_404_while_the_flag_is_off() {
    for config in [OcrConfig::disabled(), off_with_payments_secret()] {
        let (app, state) = app(config);
        assert_every_route_is_404(&app, &state).await;
    }
    // The configuration read from an empty environment is off too.
    assert!(!OcrConfig::from_lookup(|_| None).enabled);
}

/// Every route, the payments webhook included, for an unsigned request.
async fn assert_every_route_is_404(app: &Router, state: &AppState) {
    for (path, methods) in wf_ocr::ROUTES {
        for method in methods {
            let (status, body) = call(app, state, method, &concrete(path)).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}: {body}");
            assert!(
                body.to_string().contains("NOT_FOUND")
                    || body.to_string().contains("not found")
                    || body.is_object(),
                "{body}"
            );
            assert!(
                !body.to_string().contains("ocr"),
                "the 404 does not reveal OCR: {body}"
            );
        }
    }
}

fn signed(secret: &str, id: &str, at: i64, body: &str) -> Vec<(&'static str, String)> {
    vec![
        ("webhook-id", id.to_owned()),
        ("webhook-timestamp", at.to_string()),
        (
            "webhook-signature",
            wf_ocr::webhooks::sign(secret, id, at, body).unwrap(),
        ),
    ]
}

#[tokio::test]
async fn while_the_flag_is_off_a_signed_payment_event_is_acknowledged_and_ignored() {
    let body = serde_json::json!({
        "type": "payment.succeeded",
        "data": { "payment_id": "pay_1", "metadata": { "ocr_topup_id": "ocrtu_1", "ocr_user_id": "u1" } }
    })
    .to_string();
    let at = chrono::Utc::now().timestamp();
    let webhook = wf_ocr::BILLING_WEBHOOK;
    // Signed with OCR's own secret: 200, ignored. The database is
    // unreachable, so this also shows nothing was read or written.
    let (router, state) = app(off_with_payments_secret());
    let (status, reply) = call_with(
        &router,
        &state,
        "POST",
        webhook,
        &signed(PAYMENTS_SECRET, "msg_1", at, &body),
        &body,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["ignored"], true);
    assert_eq!(reply["outcome"], "ignored");
    // Another endpoint's secret, a stale timestamp, a tampered body, no
    // signature: the same 404 as every other route.
    let other = "whsec_c2VjcmV0LW9mLWFub3RoZXItZW5kcG9pbnQtMTIzNA==";
    for (headers, sent) in [
        (signed(other, "msg_2", at, &body), body.clone()),
        (
            signed(PAYMENTS_SECRET, "msg_3", at - 3_600, &body),
            body.clone(),
        ),
        (
            signed(PAYMENTS_SECRET, "msg_4", at, &body),
            body.replace("pay_1", "pay_2"),
        ),
        (Vec::new(), body.clone()),
    ] {
        let (status, reply) = call_with(&router, &state, "POST", webhook, &headers, &sent).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{reply}");
        assert!(!reply.to_string().contains("ocr"), "{reply}");
    }
    // Without a secret configured nothing can be verified: 404.
    let (unset, state) = app(OcrConfig::disabled());
    let (status, _) = call_with(
        &unset,
        &state,
        "POST",
        webhook,
        &signed(PAYMENTS_SECRET, "msg_5", at, &body),
        &body,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Every other route stays 404 even for a signed request.
    let (router, state) = app(off_with_payments_secret());
    let (status, _) = call_with(
        &router,
        &state,
        "POST",
        "/api/ocr/v1/jobs",
        &signed(PAYMENTS_SECRET, "msg_6", at, &body),
        &body,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn with_the_flag_on_routes_answer_in_the_ocr_envelope() {
    let mut config = OcrConfig::disabled();
    config.enabled = true;
    let (app, state) = app(config);
    let (status, body) = call(&app, &state, "GET", "/api/ocr/v1/health").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["engines"],
        serde_json::json!(["read-v1", "extract-v1"])
    );
    // The engine status cannot be read (no database): degraded, never an error.
    assert_eq!(body["degraded"], true);
    // No pepper configured: a key cannot be checked, and the refusal uses the OCR envelope.
    let (status, body) = call(&app, &state, "GET", "/api/ocr/v1/usage").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"]["code"], "engine_busy");
    assert!(body["error"]["request_id"].is_string());
}
