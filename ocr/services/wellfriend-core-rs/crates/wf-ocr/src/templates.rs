//! Saved Extract templates (architecture §9.4, §13.2): a person's custom
//! schema or questions under a name (`OcrTemplate`), reused by jobs through
//! `template_id`.
//!
//! | Method | Path | Does |
//! |---|---|---|
//! | GET | `/api/ocr/v1/templates` | the caller's templates, newest first |
//! | POST | `/api/ocr/v1/templates` | create `{ name, schema }`, `{ name, queries }` or `{ name, description }` (plain English) |
//! | GET | `/api/ocr/v1/templates/{id}` | one template |
//! | PATCH | `/api/ocr/v1/templates/{id}` | rename, replace the schema or queries, or set the output shaping |
//! | DELETE | `/api/ocr/v1/templates/{id}` | delete it (jobs that used it keep their copy) |
//!
//! A schema is checked by the extractor's rules ([`crate::schema`]) and
//! refused with `422 schema_invalid` and the reason. A job that names a
//! template gets the template's schema or questions copied into its options
//! at admission ([`apply`]), so editing or deleting the template never
//! changes a job already queued. Templates are keyed on `userId`: another
//! person's template is `404`, exactly like a missing one. Reads need the
//! `jobs:read` scope, writes `jobs:write` and an `Idempotency-Key`.
//!
//! **From plain English** (architecture §9.4, §10 `build_schema`): `{ name,
//! description }` saves a `building` template. The OCR worker (which alone
//! reaches the models) leases it ([`lease_builds`]), makes one `build_schema`
//! call, and hands the answer back ([`finish_build`]), which checks it with
//! the same schema rules as any other template ([`crate::schema`]) and stores
//! it `ready`, or `failed` with a public error code. The create answers
//! `201` with the ready template when the build finishes within the sync
//! wait (`?wait=false` skips waiting), `202` with the `building` template
//! otherwise (poll `GET /templates/{id}`), and the error envelope (`422
//! schema_invalid`, `422 content_refused`, `503 engine_busy`, with
//! `template_id`) when it failed. Model failures never become a 500:
//!
//! | The build | Template | Error |
//! |---|---|---|
//! | a schema the rules accept | `ready` | — |
//! | a schema the rules refuse, or no usable answer | `failed` | `schema_invalid` with the reason |
//! | the content was refused | `failed` | `content_refused` |
//! | the engine was unavailable or slow | retried with backoff, `failed` after [`MAX_BUILD_ATTEMPTS`] | `engine_busy` |
//!
//! A job naming a `building` template answers `409 result_not_ready`; a
//! `failed` one `422 schema_invalid`. Saving a schema or questions over a
//! failed template (PATCH) makes it `ready`.
//!
//! **Output shaping** (architecture §9.5): any template may also hold a
//! `shaping` (columns with display names and order, grain, date style,
//! separators, currency, metadata; [`schema::check_shaping`]), sent on
//! create or PATCH (`null` removes it). Its field columns must be fields of
//! the template's schema or questions when those are known; a template
//! still being built from a description is checked for shape only. A job
//! using the template gets the shaping copied into its options unless the
//! job sends its own.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Extension;
use axum::body::Body;
use axum::extract::{Path, Query};
use axum::response::Response;
use chrono::NaiveDateTime;
use ocr_core::OcrErrorCode;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use wf_foundation::Ctx;
use wf_foundation::http::no_store_json;
use wf_foundation::ids::row_id;
use wf_foundation::time::{iso, now};

use crate::config::OcrConfig;
use crate::error::{ApiCode, ApiResult, OcrApiError};
use crate::options::{JobOptions, Mode};
use crate::{api, idempotency, schema};

pub const MAX_TEMPLATES: i64 = 200;
/// QF-4743 (security assessment 2026-11-10 WF-89): templates built from a
/// description a person may start per rolling day (each is one AI call).
pub const MAX_DESCRIPTION_BUILDS_PER_DAY: i64 = 20;
const MAX_NAME_CHARS: usize = 80;
const MAX_QUERIES: usize = 30;
/// The longest plain-English description.
pub const MAX_DESCRIPTION_CHARS: usize = 2_000;
/// Build attempts before a template whose engine stayed unavailable fails.
pub const MAX_BUILD_ATTEMPTS: i32 = 5;
const COLUMNS: &str = r#"id, name, schema, queries, shaping, status, description, "errorCode", "errorReason", "createdAt", "updatedAt""#;

/// The public message of a failed build's code (never model text).
fn build_error_message(code: &str) -> &'static str {
    match code {
        "content_refused" => "The description could not be processed.",
        "engine_busy" => {
            "The schema could not be built because OCR is busy. Create the template again later."
        }
        _ => {
            "The description could not be turned into a schema; describe the fields again or send a schema."
        }
    }
}

fn template_json(row: &sqlx::postgres::PgRow) -> Value {
    let error = row.get::<Option<String>, _>("errorCode").map(|code| {
        let mut error = json!({ "code": code, "message": build_error_message(&code) });
        if let Some(reason) = row.get::<Option<String>, _>("errorReason") {
            error["reason"] = Value::String(reason);
        }
        error
    });
    json!({
        "id": row.get::<String, _>("id"),
        "object": "ocr.template",
        "name": row.get::<String, _>("name"),
        "status": row.get::<String, _>("status"),
        "description": row.get::<Option<String>, _>("description"),
        "schema": row.get::<Option<Value>, _>("schema"),
        "queries": row.get::<Vec<String>, _>("queries"),
        "shaping": row.get::<Option<Value>, _>("shaping"),
        "error": error,
        "created_at": iso(row.get("createdAt")),
        "updated_at": iso(row.get("updatedAt")),
    })
}

/// The error envelope of a failed build (`template_id` names the template).
fn failed_build_error(id: &str, code: &str, reason: Option<&str>) -> OcrApiError {
    let api = match code {
        "content_refused" => ApiCode::Engine(OcrErrorCode::ContentRefused),
        "engine_busy" => ApiCode::EngineBusy,
        _ => ApiCode::SchemaInvalid,
    };
    let mut error = OcrApiError::new(api)
        .message(build_error_message(code))
        .with("template_id", id);
    if let Some(reason) = reason {
        error = error.with("reason", reason);
    }
    error
}

fn not_found() -> OcrApiError {
    OcrApiError::new(ApiCode::NotFound).message("No such template.")
}

/// The validated content of a create or update body.
#[derive(Debug, Default, PartialEq)]
struct Input {
    name: Option<String>,
    /// `Some(None)` clears the schema (the template becomes questions only).
    schema: Option<Option<Value>>,
    queries: Option<Vec<String>>,
    /// A plain-English request for a schema (create only).
    description: Option<String>,
    /// The output shaping as sent (checked against the final schema or
    /// queries by [`schema::check_shaping`]); `Some(None)` removes it.
    shaping: Option<Option<Value>>,
}

fn parse_input(body: &Value, create: bool) -> ApiResult<Input> {
    let object = body
        .as_object()
        .ok_or_else(|| OcrApiError::invalid("The body must be a JSON object."))?;
    if let Some(unknown) = object.keys().find(|k| {
        !(matches!(k.as_str(), "name" | "schema" | "queries" | "shaping")
            || (create && k.as_str() == "description"))
    }) {
        return Err(OcrApiError::invalid(format!("Unknown field {unknown:?}."))
            .with("param", unknown.as_str()));
    }
    let mut input = Input::default();
    match object.get("name") {
        None if create => {
            return Err(OcrApiError::invalid("Name the template.").with("param", "name"));
        }
        None => {}
        Some(Value::String(name))
            if !name.trim().is_empty()
                && name.trim().chars().count() <= MAX_NAME_CHARS
                && !name.chars().any(char::is_control) =>
        {
            input.name = Some(name.trim().to_owned());
        }
        Some(_) => {
            return Err(OcrApiError::invalid(format!(
                "name must be 1-{MAX_NAME_CHARS} characters."
            ))
            .with("param", "name"));
        }
    }
    match object.get("schema") {
        None => {}
        Some(Value::Null) => input.schema = Some(None),
        Some(schema) => {
            schema::check(schema, "schema")?;
            input.schema = Some(Some(schema.clone()));
        }
    }
    match object.get("queries") {
        None => {}
        Some(Value::Array(items)) if items.len() <= MAX_QUERIES => {
            let mut queries: Vec<String> = Vec::new();
            for item in items {
                let query = item
                    .as_str()
                    .map(str::trim)
                    .filter(|q| !q.is_empty() && q.chars().count() <= 200)
                    .ok_or_else(|| {
                        OcrApiError::invalid("Each query must be 1-200 characters.")
                            .with("param", "queries")
                    })?;
                if !queries.iter().any(|seen| seen == query) {
                    queries.push(query.to_owned());
                }
            }
            input.queries = Some(queries);
        }
        Some(_) => {
            return Err(OcrApiError::invalid(format!(
                "queries must be an array of at most {MAX_QUERIES} strings."
            ))
            .with("param", "queries"));
        }
    }
    match object.get("shaping") {
        None => {}
        Some(Value::Null) => input.shaping = Some(None),
        Some(shaping) => input.shaping = Some(Some(shaping.clone())),
    }
    match object.get("description") {
        None => {}
        Some(Value::String(text))
            if !text.trim().is_empty()
                && text.trim().chars().count() <= MAX_DESCRIPTION_CHARS
                && !text
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\n' | '\t' | '\r')) =>
        {
            input.description = Some(text.trim().to_owned());
        }
        Some(_) => {
            return Err(OcrApiError::invalid(format!(
                "description must be 1-{MAX_DESCRIPTION_CHARS} characters of plain text."
            ))
            .with("param", "description"));
        }
    }
    if create {
        let has_schema = matches!(input.schema, Some(Some(_)));
        let has_queries = input.queries.as_ref().is_some_and(|q| !q.is_empty());
        let has_description = input.description.is_some();
        if usize::from(has_schema) + usize::from(has_queries) + usize::from(has_description) != 1 {
            return Err(OcrApiError::invalid(
                "A template holds a schema, queries or a description (one of them).",
            )
            .with("param", "schema"));
        }
    }
    Ok(input)
}

async fn read_body(ctx: &Ctx, body: Body) -> ApiResult<Value> {
    let bytes =
        crate::upload::read_limited(&ctx.headers, body, schema::MAX_SCHEMA_BYTES + 8 * 1024)
            .await
            .map_err(|_| OcrApiError::invalid("The body is too large."))?;
    serde_json::from_slice(&bytes).map_err(|_| OcrApiError::invalid("The body is not valid JSON."))
}

pub async fn list(ctx: Ctx, Extension(config): Extension<Arc<OcrConfig>>) -> Response {
    api::run(&ctx, async {
        let caller = api::caller(&ctx, &config, false).await?;
        caller.require_scope("jobs:read")?;
        let rows = sqlx::query(&format!(
            r#"SELECT {COLUMNS} FROM "OcrTemplate" WHERE "userId" = $1 ORDER BY "createdAt" DESC, id DESC LIMIT $2"#
        ))
        .bind(&caller.user_id)
        .bind(MAX_TEMPLATES)
        .fetch_all(&ctx.state.pool)
        .await?;
        Ok(no_store_json(200, &json!({ "object": "list", "data": rows.iter().map(template_json).collect::<Vec<_>>() })))
    })
    .await
}

#[derive(Debug, Default, Deserialize)]
pub struct CreateQuery {
    /// `false`: answer `202` at once for a template built from a description.
    pub wait: Option<bool>,
}

pub async fn create(
    ctx: Ctx,
    Extension(config): Extension<Arc<OcrConfig>>,
    Query(query): Query<CreateQuery>,
    body: Body,
) -> Response {
    api::run(&ctx, async {
        let caller = api::caller(&ctx, &config, true).await?;
        caller.require_scope("jobs:write")?;
        let key = idempotency::require_key(&ctx.headers)?;
        let body = read_body(&ctx, body).await?;
        let input = parse_input(&body, true)?;
        let shaping = match input.shaping.clone().flatten() {
            Some(value) => Some(schema::check_shaping(
                &value,
                input.schema.clone().flatten().as_ref(),
                input.queries.as_deref().unwrap_or_default(),
                "shaping",
            )?),
            None => None,
        };
        let scope = "POST /api/ocr/v1/templates";
        let fingerprint = idempotency::fingerprint(&[scope.as_bytes(), idempotency::canonical_json(&body).as_bytes()]);
        let pool = &ctx.state.pool;
        let started = now();
        let claim = match idempotency::begin(pool, &caller.user_id, &key, scope, &fingerprint).await? {
            idempotency::Begin::Replay { status, body, .. } => return Ok(idempotency::replay_response(status, &body)),
            idempotency::Begin::Proceed(claim) => claim,
        };
        let result: ApiResult<(u16, Value, String)> = async {
            if input.description.is_some() {
                require_description_build(pool, &config, &caller).await?;
                // QF-6400: building from a description is one model call.
                crate::ai_models::check_ocr_on(pool).await?;
            }
            // QF-4744 (WF-245): the count and the insert run under one
            // per-person lock, so parallel creates cannot pass the limit.
            let mut tx = pool.begin().await?;
            lock_person(&mut tx, "ocr-templates", &caller.user_id).await?;
            let count: i64 = sqlx::query_scalar(r#"SELECT COUNT(*) FROM "OcrTemplate" WHERE "userId" = $1"#)
                .bind(&caller.user_id)
                .fetch_one(&mut *tx)
                .await?;
            if count >= MAX_TEMPLATES {
                return Err(OcrApiError::invalid(format!("At most {MAX_TEMPLATES} templates.")));
            }
            if input.description.is_some() {
                // Builds started in the last day: those that reached the
                // provider (their calls are recorded under the template's
                // id, deleted or not) and those still waiting.
                let started_today: i64 = sqlx::query_scalar(&format!(
                    r#"SELECT (SELECT COUNT(DISTINCT "jobId") FROM "OcrModelCall"
                               WHERE "userId" = $1 AND "jobId" LIKE 'ocrtpl\_%' AND "createdAt" > {db_now} - interval '1 day')
                            + (SELECT COUNT(*) FROM "OcrTemplate" t WHERE t."userId" = $1 AND t.status = 'building'
                               AND NOT EXISTS (SELECT 1 FROM "OcrModelCall" c WHERE c."jobId" = t.id))"#,
                    db_now = crate::queue::DB_NOW,
                ))
                .bind(&caller.user_id)
                .fetch_one(&mut *tx)
                .await?;
                if started_today >= MAX_DESCRIPTION_BUILDS_PER_DAY {
                    let mut error = OcrApiError::new(ApiCode::RateLimited).message(format!(
                        "At most {MAX_DESCRIPTION_BUILDS_PER_DAY} templates built from a description a day."
                    ));
                    error.retry_after = Some(3600);
                    return Err(error);
                }
            }
            let id = format!("ocrtpl_{}", row_id());
            // A description is built by the OCR worker; it starts `building`.
            let status = if input.description.is_some() { "building" } else { "ready" };
            let row = sqlx::query(&format!(
                r#"INSERT INTO "OcrTemplate" (id, "userId", name, schema, queries, status, description, "buildAvailableAt", "createdAt", "updatedAt", shaping)
                   VALUES ($1, $2, $3, $4, $5, $6, $7, CASE WHEN $8 THEN {due} END, $9, $9, $10) RETURNING {COLUMNS}"#,
                due = crate::queue::DB_NOW,
            ))
            .bind(&id)
            .bind(&caller.user_id)
            .bind(input.name.as_deref().unwrap_or_default())
            .bind(input.schema.clone().flatten())
            .bind(input.queries.clone().unwrap_or_default())
            .bind(status)
            .bind(input.description.as_deref())
            .bind(input.description.is_some())
            .bind(started)
            .bind(&shaping)
            .fetch_one(&mut *tx)
            .await
            .map_err(name_taken)?;
            tx.commit().await?;
            let body = template_json(&row);
            let code = if input.description.is_some() { 202 } else { 201 };
            idempotency::complete(pool, &claim, code, &body, Some(&id)).await?;
            Ok((code, body, id))
        }
        .await;
        let (code, body, id) = match result {
            Ok(created) => created,
            Err(error) => {
                idempotency::abandon(pool, &claim).await;
                return Err(error);
            }
        };
        if code == 201 || query.wait == Some(false) {
            return Ok(no_store_json(code, &body));
        }
        wait_for_build(pool, &config, &caller.user_id, &id, body).await
    })
    .await
}

/// QF-4744 (WF-245): a per-person transaction lock for a count-then-insert
/// limit (`scope` names the limit).
pub(crate) async fn lock_person(
    tx: &mut sqlx::PgConnection,
    scope: &str,
    user_id: &str,
) -> ApiResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1 || ':' || $2))")
        .bind(scope)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    Ok(())
}

/// QF-4743 (security assessment 2026-11-10 WF-89): a template built from a
/// description sends the description to the AI provider, so it is held to
/// the rules a job is: never from a test key (whose jobs never reach the
/// provider), only on an account that accepted the AI-processing agreement
/// (and, from the browser, OCR's own agreement) and is not restricted.
async fn require_description_build(
    pool: &PgPool,
    config: &OcrConfig,
    caller: &crate::auth::Caller,
) -> ApiResult<()> {
    if caller.test_mode() {
        return Err(OcrApiError::new(ApiCode::Forbidden)
            .message("Test keys return fixed samples and cannot build a template from a description; use a live key.")
            .with("param", "description"));
    }
    crate::consent::require_ai_processing(pool, &caller.user_id).await?;
    if caller.channel() == crate::ledger::Channel::Browser {
        crate::consent::require(pool, config, &caller.user_id).await?;
    }
    let (account, _) = crate::ledger::db::account_at(pool, &caller.user_id)
        .await
        .map_err(|error| OcrApiError::internal(format!("account: {error}")))?;
    if account.is_some_and(|account| account.restricted) {
        return Err(OcrApiError::new(ApiCode::AccountRestricted));
    }
    Ok(())
}

/// Waits up to the sync wait for the worker to build template `id`: `201`
/// with the ready template, the failed build's error, or `202` with the
/// template still `building`.
async fn wait_for_build(
    pool: &PgPool,
    config: &OcrConfig,
    user_id: &str,
    id: &str,
    building: Value,
) -> ApiResult<Response> {
    let deadline = Instant::now() + config.sync_wait;
    loop {
        let row = sqlx::query(&format!(
            r#"SELECT {COLUMNS} FROM "OcrTemplate" WHERE id = $1 AND "userId" = $2"#
        ))
        .bind(id)
        .bind(user_id)
        .fetch_optional(pool)
        .await?;
        let Some(row) = row else {
            // Deleted while it was being built.
            return Ok(no_store_json(202, &building));
        };
        match row.get::<String, _>("status").as_str() {
            "ready" => return Ok(no_store_json(201, &template_json(&row))),
            "failed" => {
                let code: Option<String> = row.get("errorCode");
                let reason: Option<String> = row.get("errorReason");
                return Err(failed_build_error(
                    id,
                    code.as_deref().unwrap_or("schema_invalid"),
                    reason.as_deref(),
                ));
            }
            _ => {}
        }
        if Instant::now() >= deadline {
            return Ok(no_store_json(202, &template_json(&row)));
        }
        tokio::time::sleep(
            config
                .sync_poll
                .min(deadline.saturating_duration_since(Instant::now())),
        )
        .await;
    }
}

/// Whether an update body replaces the template's content.
fn has_content(body: &Value) -> bool {
    body.get("schema").is_some() || body.get("queries").is_some()
}

fn name_taken(error: sqlx::Error) -> OcrApiError {
    match &error {
        sqlx::Error::Database(db) if db.is_unique_violation() => {
            OcrApiError::invalid("A template with this name exists.").with("param", "name")
        }
        _ => OcrApiError::from(error),
    }
}

pub async fn get(
    ctx: Ctx,
    Extension(config): Extension<Arc<OcrConfig>>,
    Path(id): Path<String>,
) -> Response {
    api::run(&ctx, async {
        let caller = api::caller(&ctx, &config, false).await?;
        caller.require_scope("jobs:read")?;
        let row = sqlx::query(&format!(
            r#"SELECT {COLUMNS} FROM "OcrTemplate" WHERE id = $1 AND "userId" = $2"#
        ))
        .bind(&id)
        .bind(&caller.user_id)
        .fetch_optional(&ctx.state.pool)
        .await?
        .ok_or_else(not_found)?;
        Ok(no_store_json(200, &template_json(&row)))
    })
    .await
}

pub async fn update(
    ctx: Ctx,
    Extension(config): Extension<Arc<OcrConfig>>,
    Path(id): Path<String>,
    body: Body,
) -> Response {
    api::run(&ctx, async {
        let caller = api::caller(&ctx, &config, true).await?;
        caller.require_scope("jobs:write")?;
        idempotency::require_key(&ctx.headers)?;
        let body = read_body(&ctx, body).await?;
        let input = parse_input(&body, false)?;
        let pool = &ctx.state.pool;
        let mut tx = pool.begin().await?;
        let current = sqlx::query(&format!(
            r#"SELECT {COLUMNS} FROM "OcrTemplate" WHERE id = $1 AND "userId" = $2 FOR UPDATE"#
        ))
        .bind(&id)
        .bind(&caller.user_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(not_found)?;
        let name = input.name.unwrap_or_else(|| current.get("name"));
        let schema = match input.schema {
            Some(schema) => schema,
            None => current.get::<Option<Value>, _>("schema"),
        };
        let queries = input.queries.unwrap_or_else(|| current.get("queries"));
        let status: String = current.get("status");
        // A new shaping, or new content under a kept one, is checked
        // against the template's fields as they will be.
        let shaping_given = input.shaping.is_some();
        let shaping = match input.shaping {
            Some(shaping) => shaping,
            None => current.get::<Option<Value>, _>("shaping"),
        };
        let shaping = match shaping {
            Some(value) if shaping_given || has_content(&body) => Some(schema::check_shaping(
                &value,
                schema.as_ref(),
                &queries,
                "shaping",
            )?),
            other => other,
        };
        // Saving a schema or questions over a failed (or still building)
        // template replaces the build; a rename alone leaves it as it is.
        let content_given = has_content(&body);
        if (status == "ready" || content_given) && schema.is_some() != queries.is_empty() {
            return Err(OcrApiError::invalid(
                "A template holds a schema or queries (one of them).",
            )
            .with("param", "schema"));
        }
        let next = if content_given {
            "ready"
        } else {
            status.as_str()
        };
        let row = sqlx::query(&format!(
            r#"UPDATE "OcrTemplate" SET name = $3, schema = $4, queries = $5, status = $7,
                 "errorCode" = CASE WHEN $7 = 'ready' THEN NULL ELSE "errorCode" END,
                 "errorReason" = CASE WHEN $7 = 'ready' THEN NULL ELSE "errorReason" END,
                 "leaseOwner" = CASE WHEN $7 = 'ready' THEN NULL ELSE "leaseOwner" END,
                 "leaseExpiresAt" = CASE WHEN $7 = 'ready' THEN NULL ELSE "leaseExpiresAt" END,
                 shaping = $8, "updatedAt" = $6
               WHERE id = $1 AND "userId" = $2 RETURNING {COLUMNS}"#
        ))
        .bind(&id)
        .bind(&caller.user_id)
        .bind(&name)
        .bind(&schema)
        .bind(&queries)
        .bind(now())
        .bind(next)
        .bind(&shaping)
        .fetch_one(&mut *tx)
        .await
        .map_err(name_taken)?;
        tx.commit().await?;
        Ok(no_store_json(200, &template_json(&row)))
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
        caller.require_scope("jobs:write")?;
        idempotency::require_key(&ctx.headers)?;
        let row = sqlx::query(&format!(
            r#"DELETE FROM "OcrTemplate" WHERE id = $1 AND "userId" = $2 RETURNING {COLUMNS}"#
        ))
        .bind(&id)
        .bind(&caller.user_id)
        .fetch_optional(&ctx.state.pool)
        .await?
        .ok_or_else(not_found)?;
        let mut body = template_json(&row);
        body["deleted"] = Value::Bool(true);
        Ok(no_store_json(200, &body))
    })
    .await
}

/// Copies the caller's template into a job's options (admission). Another
/// person's template, or a missing one, is `404`.
pub async fn apply(
    pool: &PgPool,
    user_id: &str,
    template_id: &str,
    options: &mut JobOptions,
) -> ApiResult<()> {
    let row = sqlx::query(
        r#"SELECT schema, queries, shaping, status, "errorCode", "errorReason" FROM "OcrTemplate" WHERE id = $1 AND "userId" = $2"#,
    )
    .bind(template_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| not_found().with("param", "template_id"))?;
    if options.mode != Mode::Extract {
        return Err(
            OcrApiError::invalid("A template needs mode \"extract\".").with("param", "template_id")
        );
    }
    match row.get::<String, _>("status").as_str() {
        "building" => {
            let mut error = OcrApiError::new(ApiCode::ResultNotReady)
                .message("The template is still being built; retry in a few seconds.")
                .with("param", "template_id");
            error.retry_after = Some(5);
            return Err(error);
        }
        "failed" => {
            let reason: Option<String> = row.get("errorReason");
            let mut error = OcrApiError::new(ApiCode::SchemaInvalid)
                .message(
                    "The template could not be built; save a schema for it or create it again.",
                )
                .with("param", "template_id");
            if let Some(reason) = reason {
                error = error.with("reason", reason);
            }
            return Err(error);
        }
        _ => {}
    }
    let schema: Option<Value> = row.get("schema");
    let queries: Vec<String> = row.get("queries");
    if let Some(schema) = &schema {
        // Stored templates were checked when saved; check again in case the rules tightened.
        schema::check(schema, "template_id")?;
    }
    if !queries.is_empty() && !options.features.iter().any(|f| f == "queries") {
        options.features.push("queries".to_owned());
    }
    // The job's own shaping wins; otherwise the template's, checked again.
    if options.shaping.is_none()
        && let Some(shaping) = row.get::<Option<Value>, _>("shaping")
    {
        options.shaping = Some(schema::check_shaping(
            &shaping,
            schema.as_ref(),
            &queries,
            "template_id",
        )?);
    } else if let Some(shaping) = options.shaping.take() {
        options.shaping = Some(schema::check_shaping(
            &shaping,
            schema.as_ref(),
            &queries,
            "shaping",
        )?);
    }
    options.schema = schema;
    options.queries = queries;
    Ok(())
}

// ---------------------------------------------------------------------------
// Builds from plain English, for the OCR worker

/// A template the worker is to build: its description and who owns it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaBuild {
    pub id: String,
    pub user_id: String,
    pub description: String,
    /// This attempt's number (1 on the first lease).
    pub attempts: i32,
}

/// What the worker's `build_schema` call gave.
#[derive(Clone, Debug, PartialEq)]
pub enum BuildOutcome {
    /// The model's schema, still to be checked by the schema rules.
    Built(Value),
    /// The engine was unavailable or slow: try again after `after`.
    Retry { code: OcrErrorCode, after: Duration },
    /// The call failed for good (`content_refused`, unusable output, …).
    Failed { code: OcrErrorCode },
}

/// The public error of a build that failed for good, from the engine code.
fn public_build_error(code: OcrErrorCode) -> (&'static str, Option<&'static str>) {
    match code {
        OcrErrorCode::ContentRefused => ("content_refused", None),
        OcrErrorCode::EngineUnavailable | OcrErrorCode::EngineTimeout => ("engine_busy", None),
        _ => (
            "schema_invalid",
            Some("the description could not be turned into a schema"),
        ),
    }
}

/// Leases up to `limit` templates waiting to be built (new, retried after
/// their backoff, or whose earlier lease expired with attempts left); a
/// template whose last lease expired with no attempts left fails
/// `engine_busy` first. Nothing is leased while OCR is off.
pub async fn lease_builds(
    pool: &PgPool,
    config: &OcrConfig,
    worker: &str,
    limit: i64,
    lease: Duration,
    now: NaiveDateTime,
) -> ApiResult<Vec<SchemaBuild>> {
    lease_builds_for(pool, config, worker, None, limit, lease, now).await
}

/// [`lease_builds`] restricted to one person's templates (`user_id`), as a
/// test or an inline build leases them.
pub async fn lease_builds_for(
    pool: &PgPool,
    config: &OcrConfig,
    worker: &str,
    user_id: Option<&str>,
    limit: i64,
    lease: Duration,
    now: NaiveDateTime,
) -> ApiResult<Vec<SchemaBuild>> {
    if !config.enabled || limit <= 0 {
        return Ok(Vec::new());
    }
    // Build leases expire, and a build is due (new, or retried after its
    // backoff), on the database's clock, as tasks are
    // ([`crate::queue::DB_NOW`]): a worker whose clock runs ahead cannot take
    // a build another worker is running nor retry one before its backoff.
    let db_now = crate::queue::DB_NOW;
    sqlx::query(&format!(
        r#"UPDATE "OcrTemplate" SET status = 'failed', "errorCode" = 'engine_busy', "errorReason" = NULL,
             "leaseOwner" = NULL, "leaseExpiresAt" = NULL, "updatedAt" = $1
           WHERE status = 'building' AND "leaseExpiresAt" <= {db_now} AND "buildAttempts" >= $2
             AND ($3::text IS NULL OR "userId" = $3)"#,
    ))
    .bind(now)
    .bind(MAX_BUILD_ATTEMPTS)
    .bind(user_id)
    .execute(pool)
    .await?;
    let rows = sqlx::query(&format!(
        r#"UPDATE "OcrTemplate" t SET "leaseOwner" = $1, "leaseExpiresAt" = {db_now} + make_interval(secs => $2::float8),
             "buildAttempts" = t."buildAttempts" + 1, "updatedAt" = $3
           FROM (SELECT id FROM "OcrTemplate"
                 WHERE status = 'building' AND "buildAttempts" < $5 AND ($6::text IS NULL OR "userId" = $6)
                   AND (("leaseOwner" IS NULL AND ("buildAvailableAt" IS NULL OR "buildAvailableAt" <= {db_now})) OR "leaseExpiresAt" <= {db_now})
                 ORDER BY COALESCE("buildAvailableAt", "createdAt"), id LIMIT $4 FOR UPDATE SKIP LOCKED) picked
           WHERE t.id = picked.id
           RETURNING t.id, t."userId", t.description, t."buildAttempts""#,
    ))
    .bind(worker)
    .bind(lease.as_secs_f64())
    .bind(now)
    .bind(limit)
    .bind(MAX_BUILD_ATTEMPTS)
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|row| SchemaBuild {
            id: row.get("id"),
            user_id: row.get("userId"),
            description: row
                .get::<Option<String>, _>("description")
                .unwrap_or_default(),
            attempts: row.get("buildAttempts"),
        })
        .collect())
}

/// Settles one leased build: a schema the rules accept makes the template
/// `ready`; one they refuse, or a failure for good, makes it `failed` with
/// the public code; an unavailable engine retries after the backoff until
/// [`MAX_BUILD_ATTEMPTS`], then fails `engine_busy`. Returns the template's
/// status afterwards, or `None` when this worker no longer holds the lease
/// (the template was deleted, edited, or re-leased elsewhere).
pub async fn finish_build(
    pool: &PgPool,
    build: &SchemaBuild,
    worker: &str,
    outcome: BuildOutcome,
    now: NaiveDateTime,
) -> ApiResult<Option<&'static str>> {
    let (status, schema, code, reason, available): (
        &'static str,
        Option<Value>,
        Option<&str>,
        Option<String>,
        Option<f64>,
    ) = match outcome {
        BuildOutcome::Built(value) => match schema::validate(&value) {
            Ok(()) => ("ready", Some(value), None, None, None),
            Err(reason) => ("failed", None, Some("schema_invalid"), Some(reason), None),
        },
        BuildOutcome::Retry { code, after } if build.attempts < MAX_BUILD_ATTEMPTS => {
            tracing::warn!(template = %build.id, code = code.as_str(), "a template build will be retried");
            (
                "building",
                None,
                None,
                None,
                Some(crate::queue::seconds(after)),
            )
        }
        BuildOutcome::Retry { .. } => ("failed", None, Some("engine_busy"), None, None),
        BuildOutcome::Failed { code } => {
            let (public, reason) = public_build_error(code);
            (
                "failed",
                None,
                Some(public),
                reason.map(str::to_owned),
                None,
            )
        }
    };
    // The backoff runs on the database's clock, as the lease that reads it.
    let updated = sqlx::query(&format!(
        r#"UPDATE "OcrTemplate" SET status = $3, schema = COALESCE($4, schema), "errorCode" = $5, "errorReason" = $6,
             "buildAvailableAt" = COALESCE({due}, "buildAvailableAt"), "leaseOwner" = NULL, "leaseExpiresAt" = NULL, "updatedAt" = $8
           WHERE id = $1 AND "leaseOwner" = $2 AND status = 'building'"#,
        due = crate::queue::db_after("$7"),
    ))
    .bind(&build.id)
    .bind(worker)
    .bind(status)
    .bind(schema)
    .bind(code)
    .bind(reason.map(|r| r.chars().take(300).collect::<String>()))
    .bind(available)
    .bind(now)
    .execute(pool)
    .await?
    .rows_affected();
    Ok((updated == 1).then_some(status))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Map;

    fn example() -> Map<String, Value> {
        let mut map = Map::new();
        map.insert("name".into(), json!("Indian GST invoice"));
        map.insert(
        "schema".into(),
        json!({"type": "object", "properties": {"gst_number": {"type": "string"}, "total": {"type": "money"}}}),
    );
        map
    }

    #[test]
    fn inputs_hold_a_name_and_a_valid_schema_or_queries() {
        let ok = parse_input(&Value::Object(example()), true).unwrap();
        assert_eq!(ok.name.as_deref(), Some("Indian GST invoice"));
        assert!(matches!(ok.schema, Some(Some(_))));
        let queries = parse_input(
            &json!({"name": "q", "queries": ["What is the total?", "What is the total?"]}),
            true,
        )
        .unwrap();
        assert_eq!(queries.queries.unwrap(), ["What is the total?"]);
        for (body, code, param) in [
            (
                json!({"schema": example()["schema"]}),
                "invalid_request",
                "name",
            ),
            (
                json!({"name": "", "schema": example()["schema"]}),
                "invalid_request",
                "name",
            ),
            (json!({"name": "a"}), "invalid_request", "schema"),
            (
                json!({"name": "a", "schema": example()["schema"], "queries": ["x"]}),
                "invalid_request",
                "schema",
            ),
            (
                json!({"name": "a", "schema": {"properties": {"Bad Name": {"type": "string"}}}}),
                "schema_invalid",
                "schema",
            ),
            (
                json!({"name": "a", "queries": [""]}),
                "invalid_request",
                "queries",
            ),
            (
                json!({"name": "a", "colour": "red"}),
                "invalid_request",
                "colour",
            ),
        ] {
            let error = parse_input(&body, true).unwrap_err();
            assert_eq!(
                (
                    error.code.as_str(),
                    error.extra.get("param").and_then(Value::as_str)
                ),
                (code, Some(param)),
                "{body}"
            );
        }
        // A shaping rides along on create and update; null removes it.
        let shaped = parse_input(
            &json!({"name": "s", "queries": ["Total?"], "shaping": {"grain": "line_item"}}),
            true,
        )
        .unwrap();
        assert_eq!(shaped.shaping, Some(Some(json!({"grain": "line_item"}))));
        assert_eq!(
            parse_input(&json!({"shaping": null}), false)
                .unwrap()
                .shaping,
            Some(None)
        );
        // An update may change one thing.
        assert_eq!(
            parse_input(&json!({"name": "renamed"}), false).unwrap(),
            Input {
                name: Some("renamed".into()),
                ..Input::default()
            }
        );
    }

    #[test]
    fn a_plain_english_description_is_a_template_of_its_own() {
        let built = parse_input(
            &json!({"name": "GST invoice", "description": "  vendor, invoice date, GST number, grand total\n"}),
            true,
        )
        .unwrap();
        assert_eq!(
            built.description.as_deref(),
            Some("vendor, invoice date, GST number, grand total")
        );
        for (body, create, param) in [
            (
                json!({"name": "a", "description": "x", "queries": ["q"]}),
                true,
                "schema",
            ),
            (json!({"name": "a", "description": ""}), true, "description"),
            (json!({"name": "a", "description": 7}), true, "description"),
            (
                json!({"name": "a", "description": "a\u{0}b"}),
                true,
                "description",
            ),
            (
                json!({"name": "a", "description": "x".repeat(MAX_DESCRIPTION_CHARS + 1)}),
                true,
                "description",
            ),
            // A description builds a new template; an update cannot rebuild one.
            (json!({"description": "x"}), false, "description"),
        ] {
            let error = parse_input(&body, create).unwrap_err();
            assert_eq!(
                error.extra.get("param").and_then(Value::as_str),
                Some(param),
                "{body}"
            );
        }
        // Failures map to the public catalogue, never to a 500.
        for (code, public) in [
            (OcrErrorCode::ContentRefused, "content_refused"),
            (OcrErrorCode::EngineUnavailable, "engine_busy"),
            (OcrErrorCode::EngineTimeout, "engine_busy"),
            (OcrErrorCode::EngineOutputInvalid, "schema_invalid"),
            (OcrErrorCode::InternalError, "schema_invalid"),
            (OcrErrorCode::CostLimitReached, "schema_invalid"),
        ] {
            let (name, _) = public_build_error(code);
            assert_eq!(name, public);
            let error = failed_build_error("ocrtpl_1", name, None);
            assert_ne!(error.status().as_u16(), 500, "{name}");
            assert_eq!(error.code.as_str(), public);
            assert_eq!(error.extra.get("template_id"), Some(&json!("ocrtpl_1")));
        }
    }
}
