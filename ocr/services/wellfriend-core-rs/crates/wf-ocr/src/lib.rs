//! Wellfriend OCR API (`/api/ocr/v1/**`, docs/ocr/rust-engine-plan.md §3.2,
//! §8; docs/ocr/architecture.md §3, §13, §15, §16).
//!
//! The router is mounted by `wf-core-server`; routes are added here only.
//! Every route is registered whatever the flag, and the flag gate answers
//! each one exactly like the core's unknown-route 404 while
//! `WELLFRIEND_OCR_ENABLED` is off (plan §3.4), so turning OCR off leaves
//! Wellfriend as it was. The one exception is the payments webhook: an event
//! signed with OCR's own secret is acknowledged and ignored, without touching
//! the database (architecture §2.4.3).
//!
//! Isolation (architecture §2.4): this crate depends on `wf-foundation` and
//! the engine's `ocr-core` only, and keys every row on `userId`; it never
//! touches credits, tool quota, payments or tool jobs (`tests/isolation.rs`).
//! Responses name only the engine version (`read-v1`, `extract-v1`).
//!
//! | Method | Path | Auth |
//! |---|---|---|
//! | GET | `/api/ocr/v1/health` | none (`degraded` from the workers' engine status) |
//! | POST | `/api/ocr/v1/detect` | session or key (`jobs:write`) |
//! | GET, POST | `/api/ocr/v1/jobs` | session or key (`jobs:read` / `jobs:write`); POST also a Studio guest (§3.9) |
//! | GET, DELETE | `/api/ocr/v1/jobs/{id}` | session or key (`jobs:read` / `jobs:write`); GET also its guest |
//! | GET | `/api/ocr/v1/jobs/{id}/result` | session or key (`jobs:read`), or its guest |
//! | POST | `/api/ocr/v1/jobs/{id}/cancel` | session or key (`jobs:write`), or its guest |
//! | GET | `/api/ocr/v1/jobs/{id}/pages/{page}/image` | session or key (`jobs:read`) |
//! | PATCH | `/api/ocr/v1/jobs/{id}/documents/{index}/fields` | session or key (`jobs:write`) |
//! | GET, POST | `/api/ocr/v1/templates` | session or key (`jobs:read` / `jobs:write`) |
//! | GET, PATCH, DELETE | `/api/ocr/v1/templates/{id}` | session or key (`jobs:read` / `jobs:write`) |
//! | GET, POST | `/api/ocr/v1/webhooks` | session or key (`webhooks:manage`) |
//! | DELETE | `/api/ocr/v1/webhooks/{id}` | session or key (`webhooks:manage`) |
//! | GET | `/api/ocr/v1/usage` | session or key (`usage:read`), or a guest (guest view) |
//! | GET, PATCH | `/api/ocr/v1/settings` | session only |
//! | GET, POST | `/api/ocr/v1/consent` | session only |
//! | GET, POST | `/api/ocr/v1/keys` | session only |
//! | DELETE | `/api/ocr/v1/keys/{id}` | session only |
//! | GET | `/api/ocr/v1/billing/tiers` | session only |
//! | GET, POST | `/api/ocr/v1/billing/top-ups` | session only |
//! | GET, POST, DELETE | `/api/ocr/v1/billing/plan` | session only |
//! | POST | `/api/ocr/v1/billing/webhook` | the payment provider's signature |

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post};
use axum::{Extension, Router};
use serde_json::json;
use wf_foundation::AppState;
use wf_foundation::errors::{ApiError, reference_id};
use wf_foundation::http::no_store_json;

pub mod ai_models;
pub mod allowance;
pub mod api;
pub mod auth;
pub mod batch;
pub mod billing;
/// QF-3760: the `ocr-pdf` operation's parameters as OCR options (one engine everywhere).
pub mod bridge;
pub mod config;
pub mod consent;
pub mod credits;
pub mod dedupe;
pub mod edits;
pub mod erasure;
pub mod error;
pub mod fairness;
pub mod fetch;
pub mod free_grant;
pub mod idempotency;
pub mod job_list;
pub mod jobs;
pub mod keys;
pub mod ledger;
pub mod lifecycle;
pub mod model_routes;
pub mod monitoring;
pub mod options;
pub mod page_image;
pub mod queue;
pub mod sample;
pub mod schema;
pub mod secrets;
pub mod settings;
pub mod spend;
pub mod store;
pub mod sweepers;
pub mod templates;
pub mod upload;
pub mod usage;
pub mod webhooks;
/// QF-3760: the website job route's OCR jobs (`/api/tools/ocr-pdf/jobs`).
pub mod website;

pub use config::OcrConfig;

/// Every path this crate serves, with its methods (the edge route table
/// `infra/core-rs/edge-rust-api-routes.json` must list exactly these).
pub const ROUTES: [(&str, &[&str]); 21] = [
    ("/api/ocr/v1/health", &["GET"]),
    ("/api/ocr/v1/detect", &["POST"]),
    ("/api/ocr/v1/jobs", &["GET", "POST"]),
    ("/api/ocr/v1/jobs/{id}", &["GET", "DELETE"]),
    ("/api/ocr/v1/jobs/{id}/result", &["GET"]),
    ("/api/ocr/v1/jobs/{id}/cancel", &["POST"]),
    ("/api/ocr/v1/jobs/{id}/pages/{page}/image", &["GET"]),
    ("/api/ocr/v1/jobs/{id}/documents/{index}/fields", &["PATCH"]),
    ("/api/ocr/v1/templates", &["GET", "POST"]),
    ("/api/ocr/v1/templates/{id}", &["GET", "PATCH", "DELETE"]),
    ("/api/ocr/v1/webhooks", &["GET", "POST"]),
    ("/api/ocr/v1/webhooks/{id}", &["DELETE"]),
    ("/api/ocr/v1/usage", &["GET"]),
    ("/api/ocr/v1/settings", &["GET", "PATCH"]),
    ("/api/ocr/v1/consent", &["GET", "POST"]),
    ("/api/ocr/v1/keys", &["GET", "POST"]),
    ("/api/ocr/v1/keys/{id}", &["DELETE"]),
    ("/api/ocr/v1/billing/tiers", &["GET"]),
    ("/api/ocr/v1/billing/top-ups", &["GET", "POST"]),
    ("/api/ocr/v1/billing/plan", &["GET", "POST", "DELETE"]),
    ("/api/ocr/v1/billing/webhook", &["POST"]),
];

/// Provider and model names that must never reach a response.
pub const FORBIDDEN_NAMES: [&str; 11] = [
    "anthropic",
    "claude",
    "openai",
    "gpt-",
    "gemini",
    "bedrock",
    "haiku",
    "sonnet",
    "opus",
    "mistral",
    "llama",
];

/// The router with the process configuration (`WELLFRIEND_OCR_*`).
pub fn router() -> Router<AppState> {
    router_with(OcrConfig::from_env())
}

pub fn router_with(config: OcrConfig) -> Router<AppState> {
    let config = Arc::new(config);
    Router::new()
        .route("/api/ocr/v1/health", get(health))
        .route("/api/ocr/v1/detect", post(jobs::detect))
        .route("/api/ocr/v1/jobs", get(job_list::list).post(jobs::create))
        .route("/api/ocr/v1/jobs/{id}", get(jobs::get).delete(jobs::delete))
        .route("/api/ocr/v1/jobs/{id}/result", get(jobs::result))
        .route("/api/ocr/v1/jobs/{id}/cancel", post(jobs::cancel))
        .route(
            "/api/ocr/v1/jobs/{id}/pages/{page}/image",
            get(page_image::get),
        )
        .route(
            "/api/ocr/v1/jobs/{id}/documents/{index}/fields",
            patch(edits::patch),
        )
        .route(
            "/api/ocr/v1/templates",
            get(templates::list).post(templates::create),
        )
        .route(
            "/api/ocr/v1/templates/{id}",
            get(templates::get)
                .patch(templates::update)
                .delete(templates::delete),
        )
        .route(
            "/api/ocr/v1/webhooks",
            get(webhooks::list).post(webhooks::create),
        )
        .route("/api/ocr/v1/webhooks/{id}", delete(webhooks::delete))
        .route("/api/ocr/v1/usage", get(usage::get))
        .route(
            "/api/ocr/v1/settings",
            get(settings::get).patch(settings::patch),
        )
        .route("/api/ocr/v1/consent", get(consent::get).post(consent::post))
        .route("/api/ocr/v1/keys", get(keys::list).post(keys::create))
        .route("/api/ocr/v1/keys/{id}", delete(keys::revoke))
        .route("/api/ocr/v1/billing/tiers", get(billing::routes::get_tiers))
        .route(
            "/api/ocr/v1/billing/top-ups",
            get(billing::routes::list_top_ups).post(billing::routes::create_top_up),
        )
        .route(
            "/api/ocr/v1/billing/plan",
            get(billing::routes::get_plan)
                .post(billing::routes::start_plan)
                .delete(billing::routes::cancel_plan),
        )
        .route(
            "/api/ocr/v1/billing/webhook",
            post(billing::routes::webhook),
        )
        .route_layer(middleware::from_fn_with_state(config.clone(), gate))
        .layer(Extension(config))
}

/// The payment provider's webhook, the one route that answers while OCR is
/// off (architecture §2.4.3).
pub const BILLING_WEBHOOK: &str = "/api/ocr/v1/billing/webhook";

/// `WELLFRIEND_OCR_ENABLED` off: the core's own unknown-route answer — except
/// that an event signed with OCR's own payments secret reaching
/// [`BILLING_WEBHOOK`] is acknowledged and ignored
/// ([`billing::routes::webhook_while_off`]), so the provider stops
/// redelivering it. An unsigned or wrongly signed request there gets the
/// same 404 as every other route.
async fn gate(State(config): State<Arc<OcrConfig>>, request: Request, next: Next) -> Response {
    if !config.enabled {
        let not_found =
            ApiError::new("NOT_FOUND", reference_id(request.headers())).context("core-rs:route");
        if request.method() == axum::http::Method::POST && request.uri().path() == BILLING_WEBHOOK {
            let (parts, body) = request.into_parts();
            if let Some(acknowledged) =
                billing::routes::webhook_while_off(&config, &parts.headers, body).await
            {
                return acknowledged;
            }
        }
        return not_found.into_response();
    }
    next.run(request).await
}

/// The deployment smoke test's probe (architecture §2.4.6) and the browser's
/// status banner (§15.4). No sign-in; it names the engine versions only.
/// `degraded` is true while a worker reports an open circuit breaker or a
/// paused queue ([`monitoring::engine_degraded`]), or when the status cannot
/// be read: jobs still queue and finish later, but slower.
async fn health(State(state): State<AppState>) -> Response {
    let degraded = monitoring::engine_degraded(&state.pool)
        .await
        .unwrap_or(true);
    no_store_json(
        200,
        &json!({ "ok": true, "service": "wellfriend-ocr", "engines": ["read-v1", "extract-v1"], "degraded": degraded }),
    )
}
