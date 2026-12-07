//! OCR webhooks (architecture §13.3): the person's own endpoints and secrets
//! (`OcrWebhookEndpoint`, never the document platform's), signed in the
//! Standard Webhooks format Wellfriend's platform webhooks already use:
//!
//! ```text
//! webhook-id: ocrmsg_…
//! webhook-timestamp: <unix seconds>
//! webhook-signature: v1,<base64 HMAC-SHA256(secret, "{id}.{timestamp}.{body}")>
//! ```
//!
//! Deliveries are recorded (`OcrWebhookDelivery`) and retried 5 times over
//! about 24 hours (5 min, 30 min, 2 h, 6 h, 15 h). Destinations must be public
//! HTTPS: checked when an endpoint is saved and again, with the resolved
//! address pinned, at every send; redirects are not followed.

use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::Path;
use axum::response::Response;
use axum::{Extension, body::Body};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::NaiveDateTime;
use hmac::{Hmac, Mac};
use rand::RngCore;
use serde_json::{Value, json};
use sha2::Sha256;
use sqlx::{PgConnection, PgPool, Row};
use wf_foundation::http::no_store_json;
use wf_foundation::ids::row_id;
use wf_foundation::time::{iso, iso_opt, now};
use wf_foundation::url_safety::{Lookup, futures_lookup, resolve_public_hostname};
use wf_foundation::{AppState, Ctx};

use crate::config::OcrConfig;
use crate::error::{ApiCode, ApiResult, OcrApiError};
use crate::lifecycle::JobRow;
use crate::secrets::{self, Sealed};
use crate::{api, idempotency};

pub const EVENTS: [&str; 3] = ["ocr.job.completed", "ocr.job.failed", "ocr.page.completed"];
pub const MAX_ENDPOINTS: i64 = 10;
/// Minutes before each retry; after the last one the delivery has failed.
pub const BACKOFF_MINUTES: [i64; 5] = [5, 30, 120, 360, 900];
/// Receivers reject timestamps older than this (Standard Webhooks).
pub const TOLERANCE_SECONDS: i64 = 5 * 60;
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// The most one send may take, the destination's DNS check included.
const SEND_DEADLINE: Duration = Duration::from_secs(15);
/// Deliveries one sweeper pass sends at the same time, so one slow receiver
/// holds up only its own deliveries, not everyone's.
pub const SEND_CONCURRENCY: usize = 16;

// ---------------------------------------------------------------------------
// Signing

/// A new signing secret: `whsec_` + base64 of 32 random bytes.
pub fn generate_secret() -> String {
    let mut bytes = [0_u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    format!("whsec_{}", STANDARD.encode(bytes))
}

fn secret_key(secret: &str) -> Option<Vec<u8>> {
    STANDARD
        .decode(secret.strip_prefix("whsec_").unwrap_or(secret))
        .ok()
        .filter(|key| !key.is_empty())
}

/// `v1,<base64 HMAC-SHA256(key, "{id}.{timestamp}.{body}")>`.
pub fn sign(secret: &str, message_id: &str, timestamp: i64, body: &str) -> Option<String> {
    let mut mac = Hmac::<Sha256>::new_from_slice(&secret_key(secret)?).ok()?;
    mac.update(format!("{message_id}.{timestamp}.{body}").as_bytes());
    Some(format!(
        "v1,{}",
        STANDARD.encode(mac.finalize().into_bytes())
    ))
}

/// What a receiver does: any `v1,` signature in the space-separated header
/// must match (constant time) and the timestamp must be within five minutes.
pub fn verify(
    secret: &str,
    message_id: &str,
    timestamp: i64,
    body: &str,
    header: &str,
    now_seconds: i64,
) -> bool {
    if (now_seconds - timestamp).abs() > TOLERANCE_SECONDS {
        return false;
    }
    let Some(key) = secret_key(secret) else {
        return false;
    };
    header
        .split(' ')
        .filter_map(|part| part.strip_prefix("v1,"))
        .any(|candidate| {
            let Ok(expected) = STANDARD.decode(candidate) else {
                return false;
            };
            let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(&key) else {
                return false;
            };
            mac.update(format!("{message_id}.{timestamp}.{body}").as_bytes());
            mac.verify_slice(&expected).is_ok()
        })
}

// ---------------------------------------------------------------------------
// Destinations

/// A public HTTPS destination on the default port, resolved now. Every
/// failure is the same refusal, so the check cannot be used to map a network.
pub async fn check_destination(
    raw: &str,
    lookup: &Lookup,
) -> Result<(url::Url, Vec<IpAddr>), &'static str> {
    let url = url::Url::parse(raw).map_err(|_| "not a URL")?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.port().is_some_and(|port| port != 443)
    {
        return Err("not a public https URL on port 443");
    }
    let host = url.host_str().ok_or("no host")?.to_owned();
    let resolved = resolve_public_hostname(&host, lookup).await;
    if !resolved.ok || resolved.addresses.is_empty() {
        return Err("the host is not public");
    }
    let addresses: Vec<IpAddr> = resolved
        .addresses
        .iter()
        .filter_map(|entry| {
            entry
                .address
                .trim_start_matches('[')
                .trim_end_matches(']')
                .parse()
                .ok()
        })
        .collect();
    if addresses.is_empty() {
        return Err("the host is not public");
    }
    Ok((url, addresses))
}

fn system_lookup() -> Box<Lookup> {
    Box::new(futures_lookup::system)
}

fn unsafe_url(param: &str) -> OcrApiError {
    OcrApiError::invalid("The URL must be public HTTPS (port 443) and resolve to a public address.")
        .with("param", param)
}

// ---------------------------------------------------------------------------
// Endpoints (CRUD)

fn endpoint_json(row: &sqlx::postgres::PgRow) -> Value {
    json!({
        "id": row.get::<String, _>("id"),
        "object": "ocr.webhook_endpoint",
        "url": row.get::<String, _>("url"),
        "events": row.get::<Vec<String>, _>("events"),
        "status": row.get::<String, _>("status"),
        "secret_last4": row.get::<String, _>("secretLast4"),
        "consecutive_failures": row.get::<i32, _>("consecutiveFailures"),
        "last_success_at": iso_opt(row.get("lastSuccessAt")),
        "last_failure_at": iso_opt(row.get("lastFailureAt")),
        "created_at": iso(row.get("createdAt")),
    })
}

const ENDPOINT_COLUMNS: &str = r#"id, url, events, status, "secretLast4", "consecutiveFailures", "lastSuccessAt", "lastFailureAt", "createdAt""#;

pub async fn list(ctx: Ctx, Extension(config): Extension<Arc<OcrConfig>>) -> Response {
    api::run(&ctx, async {
        let caller = api::caller(&ctx, &config, false).await?;
        caller.require_scope("webhooks:manage")?;
        let rows = sqlx::query(&format!(
            r#"SELECT {ENDPOINT_COLUMNS} FROM "OcrWebhookEndpoint" WHERE "userId" = $1 AND "deletedAt" IS NULL ORDER BY "createdAt" DESC"#
        ))
        .bind(&caller.user_id)
        .fetch_all(&ctx.state.pool)
        .await?;
        Ok(no_store_json(200, &json!({ "object": "list", "data": rows.iter().map(endpoint_json).collect::<Vec<_>>() })))
    })
    .await
}

pub async fn create(
    ctx: Ctx,
    Extension(config): Extension<Arc<OcrConfig>>,
    body: Body,
) -> Response {
    api::run(&ctx, async {
        let caller = api::caller(&ctx, &config, true).await?;
        caller.require_scope("webhooks:manage")?;
        let key = idempotency::require_key(&ctx.headers)?;
        let bytes = crate::upload::read_limited(&ctx.headers, body, 16 * 1024).await.map_err(|_| OcrApiError::invalid("The body is too large."))?;
        let input: Value = serde_json::from_slice(&bytes).map_err(|_| OcrApiError::invalid("The body is not valid JSON."))?;
        let object = input.as_object().ok_or_else(|| OcrApiError::invalid("The body must be a JSON object."))?;
        if let Some(unknown) = object.keys().find(|k| !matches!(k.as_str(), "url" | "events")) {
            return Err(OcrApiError::invalid(format!("Unknown field {unknown:?}.")).with("param", unknown.as_str()));
        }
        let url = object.get("url").and_then(Value::as_str).filter(|u| u.len() <= 2048).ok_or_else(|| unsafe_url("url"))?.to_owned();
        let events: Vec<String> = match object.get("events") {
            None => vec!["ocr.job.completed".into(), "ocr.job.failed".into()],
            Some(Value::Array(items)) => {
                let mut events = Vec::new();
                for item in items {
                    let event = item.as_str().filter(|e| EVENTS.contains(e)).ok_or_else(|| {
                        OcrApiError::invalid(format!("events must be among {}.", EVENTS.join(", "))).with("param", "events")
                    })?;
                    if !events.iter().any(|e: &String| e == event) {
                        events.push(event.to_owned());
                    }
                }
                if events.is_empty() {
                    return Err(OcrApiError::invalid("Subscribe to at least one event.").with("param", "events"));
                }
                events
            }
            Some(_) => return Err(OcrApiError::invalid("events must be an array.").with("param", "events")),
        };
        let fingerprint = idempotency::fingerprint(&[b"POST /api/ocr/v1/webhooks", idempotency::canonical_json(&input).as_bytes()]);
        let pool = &ctx.state.pool;
        let started = now();
        let claim = match idempotency::begin(pool, &caller.user_id, &key, "POST /api/ocr/v1/webhooks", &fingerprint).await? {
            idempotency::Begin::Replay { status, body, .. } => return Ok(idempotency::replay_response(status, &body)),
            idempotency::Begin::Proceed(claim) => claim,
        };
        let result: ApiResult<Response> = async {
            check_destination(&url, &*system_lookup()).await.map_err(|_| unsafe_url("url"))?;
            // QF-4744 (WF-245): count and insert under one per-person lock.
            let mut tx = pool.begin().await?;
            crate::templates::lock_person(&mut tx, "ocr-webhooks", &caller.user_id).await?;
            let count: i64 = sqlx::query_scalar(r#"SELECT COUNT(*) FROM "OcrWebhookEndpoint" WHERE "userId" = $1 AND "deletedAt" IS NULL"#)
                .bind(&caller.user_id)
                .fetch_one(&mut *tx)
                .await?;
            if count >= MAX_ENDPOINTS {
                return Err(OcrApiError::invalid(format!("At most {MAX_ENDPOINTS} webhook endpoints.")));
            }
            let id = row_id();
            let secret = generate_secret();
            let sealed = secrets::seal(
                config.key_service.as_deref(),
                &secrets::context("webhook-secret", &caller.user_id, &id),
                secret.as_bytes(),
            )
            .await?;
            let row = sqlx::query(&format!(
                r#"INSERT INTO "OcrWebhookEndpoint" (id, "userId", url, events, status, "secretCiphertext", "secretEncryption", "secretWrappedKey",
                     "secretSha256", "secretLast4", "consecutiveFailures", "createdAt", "updatedAt")
                   VALUES ($1, $2, $3, $4, 'active', $5, $6, $7, $8, $9, 0, $10, $10)
                   RETURNING {ENDPOINT_COLUMNS}"#
            ))
            .bind(&id)
            .bind(&caller.user_id)
            .bind(&url)
            .bind(&events)
            .bind(&sealed.ciphertext)
            .bind(&sealed.encryption)
            .bind(&sealed.wrapped_key)
            .bind(&sealed.sha256)
            .bind(&secret[secret.len() - 4..])
            .bind(started)
            .fetch_one(&mut *tx)
            .await?;
            tx.commit().await?;
            let mut body = endpoint_json(&row);
            // Stored for replays without the secret, which is shown only now.
            body["secret"] = Value::Null;
            idempotency::complete(pool, &claim, 201, &body, Some(&id)).await?;
            body["secret"] = Value::String(secret);
            Ok(no_store_json(201, &body))
        }
        .await;
        if result.is_err() {
            idempotency::abandon(pool, &claim).await;
        }
        result
    })
    .await
}

pub async fn delete(
    ctx: Ctx,
    Extension(config): Extension<Arc<OcrConfig>>,
    Path(id): Path<String>,
) -> Response {
    api::run(&ctx, async {
        let caller = api::caller(&ctx, &config, true).await?;
        caller.require_scope("webhooks:manage")?;
        idempotency::require_key(&ctx.headers)?;
        let current = now();
        let row = sqlx::query(&format!(
            r#"UPDATE "OcrWebhookEndpoint" SET status = 'disabled', "deletedAt" = COALESCE("deletedAt", $3), "updatedAt" = $3
               WHERE id = $1 AND "userId" = $2 RETURNING {ENDPOINT_COLUMNS}"#
        ))
        .bind(&id)
        .bind(&caller.user_id)
        .bind(current)
        .fetch_optional(&ctx.state.pool)
        .await?
        .ok_or_else(|| OcrApiError::new(ApiCode::NotFound).message("No such webhook endpoint."))?;
        let mut body = endpoint_json(&row);
        body["deleted"] = Value::Bool(true);
        Ok(no_store_json(200, &body))
    })
    .await
}

// ---------------------------------------------------------------------------
// Enqueueing (called inside the lifecycle's transactions)

fn job_summary(job: &JobRow) -> Value {
    json!({
        "id": job.id,
        "object": "ocr.job",
        "status": job.status.as_str(),
        "engine": job.engine,
        "test": job.test_mode,
        "pages": {
            "total": job.page_count,
            "done": job.pages_done,
            "failed": job.pages_failed,
            "charged": job.pages_charged,
        },
        "error": job.error_code.as_ref().map(|code| json!({ "code": code })),
    })
}

async fn enqueue(
    conn: &mut PgConnection,
    job: &JobRow,
    event: &str,
    subject: &str,
    data: Value,
    include_job_url: bool,
    now: NaiveDateTime,
) -> Result<usize, sqlx::Error> {
    let endpoints: Vec<String> = sqlx::query_scalar(
        r#"SELECT id FROM "OcrWebhookEndpoint"
           WHERE "userId" = $1 AND status = 'active' AND "deletedAt" IS NULL AND ($2 = ANY(events) OR ($3 AND url = $4))
           ORDER BY "createdAt""#,
    )
    .bind(&job.user_id)
    .bind(event)
    .bind(include_job_url)
    .bind(job.webhook_url.as_deref().unwrap_or(""))
    .fetch_all(&mut *conn)
    .await?;
    for endpoint in &endpoints {
        let id = format!("ocrmsg_{}", row_id());
        let payload = json!({ "id": id, "type": event, "created_at": iso(now), "data": data });
        // Due at once on the database's clock, the one the delivery sweeper
        // compares `nextAttemptAt` with: a worker or API server whose clock
        // runs ahead would otherwise hold the delivery back by its skew.
        sqlx::query(&format!(
            r#"INSERT INTO "OcrWebhookDelivery" (id, "endpointId", "userId", "jobId", event, "dedupeKey", payload, status, attempts,
                 "nextAttemptAt", "createdAt", "updatedAt")
               VALUES ($1, $2, $3, $4, $5, $6, $7, 'pending', 0, {db_now}, {db_now}, {db_now})
               ON CONFLICT ("dedupeKey") DO NOTHING"#,
            db_now = crate::queue::DB_NOW,
        ))
        .bind(&id)
        .bind(endpoint)
        .bind(&job.user_id)
        .bind(&job.id)
        .bind(event)
        .bind(format!("{endpoint}:{event}:{subject}"))
        .bind(&payload)
        .execute(&mut *conn)
        .await?;
    }
    Ok(endpoints.len())
}

/// `ocr.job.completed` / `ocr.job.failed` to every subscribed endpoint, and
/// to the endpoint the job named in `webhook_url`.
pub async fn enqueue_job_event(
    conn: &mut PgConnection,
    job: &JobRow,
    event: &str,
    now: NaiveDateTime,
) -> Result<usize, sqlx::Error> {
    // The job row was locked before its counters moved; read them fresh.
    let row = sqlx::query(&format!(
        r#"SELECT {} FROM "OcrJob" WHERE id = $1"#,
        crate::lifecycle::job_columns()
    ))
    .bind(&job.id)
    .fetch_one(&mut *conn)
    .await?;
    let fresh = crate::lifecycle::job_row(&row);
    enqueue(
        conn,
        &fresh,
        event,
        &job.id,
        json!({ "job": job_summary(&fresh) }),
        true,
        now,
    )
    .await
}

pub async fn enqueue_page_event(
    conn: &mut PgConnection,
    job: &JobRow,
    page_no: i64,
    now: NaiveDateTime,
) -> Result<usize, sqlx::Error> {
    let data = json!({ "job": { "id": job.id, "object": "ocr.job" }, "page": { "page_no": page_no, "status": "succeeded" } });
    enqueue(
        conn,
        job,
        "ocr.page.completed",
        &format!("{}:{page_no}", job.id),
        data,
        false,
        now,
    )
    .await
}

// ---------------------------------------------------------------------------
// Delivery

/// One signed request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outgoing {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

pub type SendFuture<'a> = Pin<Box<dyn Future<Output = Result<u16, String>> + Send + 'a>>;

/// Sends a delivery and returns the HTTP status. [`HttpSender`] in
/// production; tests record instead.
pub trait Sender: Send + Sync {
    fn send<'a>(&'a self, request: &'a Outgoing) -> SendFuture<'a>;
}

/// HTTPS with the destination re-checked and its address pinned (no DNS
/// rebinding between the check and the connection), no redirects, 10 s.
pub struct HttpSender;

impl Sender for HttpSender {
    fn send<'a>(&'a self, request: &'a Outgoing) -> SendFuture<'a> {
        Box::pin(async move {
            let (url, addresses) = check_destination(&request.url, &*system_lookup())
                .await
                .map_err(str::to_owned)?;
            let host = url.host_str().ok_or("no host")?.to_owned();
            let pinned: Vec<SocketAddr> = addresses
                .into_iter()
                .map(|ip| SocketAddr::new(ip, 443))
                .collect();
            let client = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(SEND_TIMEOUT)
                .pool_max_idle_per_host(0)
                .no_proxy()
                .resolve_to_addrs(&host, &pinned)
                .user_agent("Wellfriend-OCR-Webhooks/1")
                .build()
                .map_err(|error| error.to_string())?;
            let mut builder = client.post(url).body(request.body.clone());
            for (name, value) in &request.headers {
                builder = builder.header(name, value);
            }
            let response = builder.send().await.map_err(|error| {
                if error.is_timeout() {
                    "timeout".to_owned()
                } else {
                    "connect".to_owned()
                }
            })?;
            Ok(response.status().as_u16())
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeliveryReport {
    pub delivered: usize,
    pub retrying: usize,
    pub failed: usize,
}

/// The signed request for one stored delivery.
pub fn outgoing(
    url: &str,
    secret: &str,
    message_id: &str,
    payload: &Value,
    timestamp: i64,
) -> Option<Outgoing> {
    let body = payload.to_string();
    let signature = sign(secret, message_id, timestamp, &body)?;
    Some(Outgoing {
        url: url.to_owned(),
        headers: vec![
            ("content-type".into(), "application/json".into()),
            ("webhook-id".into(), message_id.to_owned()),
            ("webhook-timestamp".into(), timestamp.to_string()),
            ("webhook-signature".into(), signature),
        ],
        body,
    })
}

/// How long a pass claims the deliveries it picked: long enough to send all
/// of them [`SEND_CONCURRENCY`] at a time, each within [`SEND_DEADLINE`],
/// so another worker never picks one up again while it is being sent.
pub fn claim_duration(deliveries: usize) -> chrono::Duration {
    let rounds = deliveries.div_ceil(SEND_CONCURRENCY).max(1) as i64;
    chrono::Duration::minutes(2).max(chrono::Duration::seconds(
        rounds * SEND_DEADLINE.as_secs() as i64 + 60,
    ))
}

/// The delivery sweeper: sends every due delivery once (claimed with
/// `FOR UPDATE SKIP LOCKED`, so several workers never send one twice at the
/// same time), [`SEND_CONCURRENCY`] at a time, and records the outcome. Each
/// request is signed with the time it is sent, not the time the pass began,
/// so a receiver's five-minute tolerance never refuses a late send.
pub async fn deliver_due(
    state: &AppState,
    config: &OcrConfig,
    sender: &dyn Sender,
    now: NaiveDateTime,
    limit: i64,
) -> ApiResult<DeliveryReport> {
    use futures_util::StreamExt;
    let pool = &state.pool;
    let mut tx = pool.begin().await?;
    let due: Vec<String> = sqlx::query_scalar(
        r#"SELECT id FROM "OcrWebhookDelivery" WHERE status = 'pending' AND "nextAttemptAt" <= $1
           ORDER BY "nextAttemptAt" LIMIT $2 FOR UPDATE SKIP LOCKED"#,
    )
    .bind(now)
    .bind(limit)
    .fetch_all(&mut *tx)
    .await?;
    // A claim: nobody else picks these up while this pass sends them.
    sqlx::query(r#"UPDATE "OcrWebhookDelivery" SET "nextAttemptAt" = $2, "updatedAt" = $3 WHERE id = ANY($1)"#)
        .bind(&due)
        .bind(now + claim_duration(due.len()))
        .bind(now)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    // Owned ids: a closure over `&String` makes this future's `Send` depend
    // on a higher-ranked lifetime, which a spawned sweeper cannot prove.
    let outcomes: Vec<(String, ApiResult<Result<u16, String>>)> =
        futures_util::stream::iter(due.iter().cloned())
            .map(|id| async move {
                let outcome = send_one(pool, config, sender, &id).await;
                (id, outcome)
            })
            .buffer_unordered(SEND_CONCURRENCY)
            .collect()
            .await;
    let mut report = DeliveryReport::default();
    // QF-4744 (WF-245): one delivery that cannot be read or recorded is
    // logged and retried after its claim expires; every other delivery of
    // the pass is still recorded.
    for (id, outcome) in outcomes {
        let recorded = match outcome {
            Ok(outcome) => record(pool, &id, outcome, now).await,
            Err(error) => Err(error),
        };
        match recorded {
            Ok("delivered") => report.delivered += 1,
            Ok("failed") => report.failed += 1,
            Ok(_) => report.retrying += 1,
            Err(error) => {
                tracing::error!(target: "ocr_webhooks", delivery = %id, error = %error.detail.as_deref().unwrap_or(&error.message), "webhook delivery not recorded; retried after its claim expires");
                report.retrying += 1;
            }
        }
    }
    Ok(report)
}

/// `Ok(status)` from the receiver, or `Err(reason)` without one.
async fn send_one(
    pool: &PgPool,
    config: &OcrConfig,
    sender: &dyn Sender,
    id: &str,
) -> ApiResult<Result<u16, String>> {
    let row = sqlx::query(
        r#"SELECT d.payload, d."userId", e.id AS endpoint, e.url, e.status, e."deletedAt", e."secretCiphertext", e."secretEncryption",
                  e."secretWrappedKey", e."secretSha256"
           FROM "OcrWebhookDelivery" d JOIN "OcrWebhookEndpoint" e ON e.id = d."endpointId" WHERE d.id = $1"#,
    )
    .bind(id)
    .fetch_one(pool)
    .await?;
    if row.get::<String, _>("status") != "active"
        || row.get::<Option<NaiveDateTime>, _>("deletedAt").is_some()
    {
        return Ok(Err("endpoint_disabled".into()));
    }
    let sealed = Sealed {
        ciphertext: row.get("secretCiphertext"),
        encryption: row.get("secretEncryption"),
        wrapped_key: row.get("secretWrappedKey"),
        sha256: row.get("secretSha256"),
    };
    let user: String = row.get("userId");
    let endpoint: String = row.get("endpoint");
    let secret = match secrets::open(
        config.key_service.as_deref(),
        &secrets::context("webhook-secret", &user, &endpoint),
        &sealed,
    )
    .await
    {
        Ok(bytes) => String::from_utf8(bytes).unwrap_or_default(),
        Err(_) => return Ok(Err("secret_unavailable".into())),
    };
    let payload: Value = row.get("payload");
    let Some(request) = outgoing(
        &row.get::<String, _>("url"),
        &secret,
        id,
        &payload,
        chrono::Utc::now().timestamp(),
    ) else {
        return Ok(Err("secret_invalid".into()));
    };
    Ok(tokio::time::timeout(SEND_DEADLINE, sender.send(&request))
        .await
        .unwrap_or_else(|_| Err("timeout".into())))
}

/// Records one attempt; returns the delivery's new status.
async fn record(
    pool: &PgPool,
    id: &str,
    outcome: Result<u16, String>,
    now: NaiveDateTime,
) -> ApiResult<&'static str> {
    let attempts: i32 =
        sqlx::query_scalar(r#"SELECT attempts FROM "OcrWebhookDelivery" WHERE id = $1"#)
            .bind(id)
            .fetch_one(pool)
            .await?;
    let attempt = i64::from(attempts) + 1;
    let (status, code, error) = match &outcome {
        Ok(code) if (200..300).contains(code) => ("delivered", Some(i32::from(*code)), None),
        Ok(code) => (
            "retry",
            Some(i32::from(*code)),
            Some(format!("http_{code}")),
        ),
        Err(reason) => ("retry", None, Some(reason.clone())),
    };
    let disabled = matches!(&outcome, Err(reason) if reason == "endpoint_disabled");
    let status = match status {
        "retry" if disabled || attempt > BACKOFF_MINUTES.len() as i64 => "failed",
        "retry" => "pending",
        other => other,
    };
    let next = match status {
        "pending" => now + chrono::Duration::minutes(BACKOFF_MINUTES[(attempt - 1) as usize]),
        _ => now,
    };
    let endpoint: String = sqlx::query_scalar(
        r#"UPDATE "OcrWebhookDelivery" SET attempts = attempts + 1, status = $2, "lastStatusCode" = $3, "lastError" = $4,
             "nextAttemptAt" = $5, "deliveredAt" = CASE WHEN $2 = 'delivered' THEN $6 ELSE "deliveredAt" END, "updatedAt" = $6
           WHERE id = $1 RETURNING "endpointId""#,
    )
    .bind(id)
    .bind(status)
    .bind(code)
    .bind(&error)
    .bind(next)
    .bind(now)
    .fetch_one(pool)
    .await?;
    if status == "delivered" {
        sqlx::query(r#"UPDATE "OcrWebhookEndpoint" SET "consecutiveFailures" = 0, "lastSuccessAt" = $2, "updatedAt" = $2 WHERE id = $1"#)
            .bind(&endpoint)
            .bind(now)
            .execute(pool)
            .await?;
    } else if !disabled {
        sqlx::query(
            r#"UPDATE "OcrWebhookEndpoint" SET "consecutiveFailures" = "consecutiveFailures" + 1, "lastFailureAt" = $2, "updatedAt" = $2 WHERE id = $1"#,
        )
        .bind(&endpoint)
        .bind(now)
        .execute(pool)
        .await?;
    }
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Standard Webhooks reference vector (also pinned by wf-billing's
    /// Dodo signature test).
    const SECRET: &str = "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw";
    const ID: &str = "msg_p5jXN8AQM9LWM0D4loKWxJek";
    const TIMESTAMP: i64 = 1_614_265_330;
    const PAYLOAD: &str = r#"{"test": 2432232314}"#;

    /// Compiles only while the sweeper's future is `Send`, as the OCR
    /// worker's `tokio::spawn` needs (a closure over `&String` in the
    /// concurrent send once broke it there).
    #[test]
    fn the_delivery_sweeper_runs_on_a_spawned_task() {
        #[allow(dead_code)]
        fn spawn(state: AppState, config: OcrConfig, sender: Box<dyn Sender>) {
            tokio::spawn(async move {
                let _ = deliver_due(&state, &config, sender.as_ref(), now(), 1).await;
            });
        }
    }

    #[test]
    fn signatures_match_the_standard_webhooks_reference() {
        assert_eq!(
            sign(SECRET, ID, TIMESTAMP, PAYLOAD).unwrap(),
            "v1,g0hM9SsE+OTPJTGt/tmIKtSyZlE3uFJELVlNIOLJ1OE="
        );
    }

    #[test]
    fn receivers_accept_only_the_exact_message_within_five_minutes() {
        let header = sign(SECRET, ID, TIMESTAMP, PAYLOAD).unwrap();
        assert!(verify(
            SECRET,
            ID,
            TIMESTAMP,
            PAYLOAD,
            &header,
            TIMESTAMP + 10
        ));
        assert!(verify(
            SECRET,
            ID,
            TIMESTAMP,
            PAYLOAD,
            &format!("v1,bogus {header}"),
            TIMESTAMP
        ));
        assert!(
            !verify(
                SECRET,
                ID,
                TIMESTAMP,
                PAYLOAD,
                &header,
                TIMESTAMP + TOLERANCE_SECONDS + 1
            ),
            "too old"
        );
        assert!(
            !verify(
                SECRET,
                ID,
                TIMESTAMP,
                r#"{"test": 2432232315}"#,
                &header,
                TIMESTAMP
            ),
            "body changed"
        );
        assert!(
            !verify(SECRET, "msg_other", TIMESTAMP, PAYLOAD, &header, TIMESTAMP),
            "id changed"
        );
        assert!(
            !verify(SECRET, ID, TIMESTAMP + 1, PAYLOAD, &header, TIMESTAMP),
            "timestamp changed"
        );
        assert!(
            !verify(
                &generate_secret(),
                ID,
                TIMESTAMP,
                PAYLOAD,
                &header,
                TIMESTAMP
            ),
            "other secret"
        );
    }

    #[test]
    fn generated_secrets_decode_to_32_bytes() {
        let secret = generate_secret();
        assert!(secret.starts_with("whsec_"));
        assert_eq!(secret_key(&secret).unwrap().len(), 32);
        assert_ne!(secret, generate_secret());
    }

    #[test]
    fn outgoing_requests_carry_the_three_headers() {
        let request = outgoing(
            "https://example.com/h",
            SECRET,
            ID,
            &json!({"a": 1}),
            TIMESTAMP,
        )
        .unwrap();
        let header = |name: &str| {
            request
                .headers
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, v)| v.clone())
                .unwrap()
        };
        assert_eq!(header("webhook-id"), ID);
        assert_eq!(header("webhook-timestamp"), TIMESTAMP.to_string());
        assert!(verify(
            SECRET,
            ID,
            TIMESTAMP,
            &request.body,
            &header("webhook-signature"),
            TIMESTAMP
        ));
    }

    #[test]
    fn retries_span_about_a_day() {
        let total: i64 = BACKOFF_MINUTES.iter().sum();
        assert_eq!(BACKOFF_MINUTES.len(), 5);
        assert!((20 * 60..=24 * 60).contains(&total), "{total} minutes");
    }

    #[tokio::test]
    async fn only_public_https_destinations_pass() {
        let lookup: Box<Lookup> = Box::new(|host: String| {
            Box::pin(async move {
                Ok(match host.as_str() {
                    "internal.example" => vec!["10.0.0.5".parse().unwrap()],
                    "mixed.example" => vec![
                        "93.184.215.14".parse().unwrap(),
                        "127.0.0.1".parse().unwrap(),
                    ],
                    _ => vec!["93.184.215.14".parse().unwrap()],
                })
            })
        });
        assert!(
            check_destination("https://hooks.example/ocr", &*lookup)
                .await
                .is_ok()
        );
        for bad in [
            "http://hooks.example/ocr",
            "https://hooks.example:8443/ocr",
            "https://user:pw@hooks.example/ocr",
            "https://internal.example/ocr",
            "https://mixed.example/ocr",
            "https://127.0.0.1/ocr",
            "https://169.254.169.254/latest",
            "https://localhost/ocr",
            "not a url",
        ] {
            assert!(check_destination(bad, &*lookup).await.is_err(), "{bad}");
        }
    }
}
