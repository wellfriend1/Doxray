//! `POST /jobs`, `POST /detect`, `GET /jobs/{id}`, `GET /jobs/{id}/result`,
//! `POST /jobs/{id}/cancel` and `DELETE /jobs/{id}` (plan §8, architecture
//! §13).
//!
//! Admission validates the options, sniffs the file, stores it under
//! `ocr/{userId}/{jobId}/input/`, and creates the job with one `intake` task.
//! Pages are reserved when intake has counted them ([`crate::lifecycle::admit_pages`]):
//! the page count of a PDF or a TIFF is only known once the file is opened,
//! and reserving a guess would hold pages the job never uses. Admission
//! refuses at once (`402 insufficient_pages`) when the channel has no page at
//! all, so an empty balance never queues work; a browser job with one of the
//! month's free runs left is admitted, and intake runs it free (at most 15
//! pages) or reserves all its pages ([`crate::allowance`]).
//!
//! A browser session on no developer plan uploads at most 50 MB
//! ([`Caller::max_upload_bytes`]); API keys keep the endpoint's cap.
//!
//! A file password is never stored with the job: it is envelope-encrypted
//! into the intake task's payload, which intake clears once it has opened the
//! file (and which the retention sweeper clears regardless).
//!
//! `POST /detect` admits the same way (≤ 10 MB, ≤ 15 pages), then polls the
//! job until it finishes or the sync wait ends; on time-out it answers `202`
//! with the job, which keeps running.

use std::sync::Arc;
use std::time::Instant;

use axum::Extension;
use axum::body::Body;
use axum::extract::{Path, Query};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::NaiveDateTime;
use ocr_core::{OcrDocument, OcrErrorCode};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use wf_foundation::Ctx;
use wf_foundation::http::no_store_json;
use wf_foundation::ids::row_id;
use wf_foundation::storage::PutObject;
use wf_foundation::time::{iso, iso_opt, now};

use crate::auth::Caller;
use crate::config::OcrConfig;
use crate::error::{ApiCode, ApiResult, OcrApiError};
use crate::fetch::{self, FetchPolicy};
use crate::ledger::{Channel, available_for, db as ledger};
use crate::lifecycle::{self, JobRow, JobStatus};
use crate::options::{self, Admission, OUTPUTS};
use crate::{api, consent, idempotency, sample, secrets, store, upload};
use wf_foundation::studio_guest;

/// QF-5950: OCR inputs and results are tool files, kept for the one tool file
/// keep time (1 hour); only a saved OCR history keeps results longer.
pub const INPUT_RETENTION_HOURS: i64 = wf_foundation::tool_retention::TOOL_FILE_HOURS;
pub const RESULT_RETENTION_HOURS: i64 = wf_foundation::tool_retention::TOOL_FILE_HOURS;
pub const HISTORY_RETENTION_DAYS: i64 = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Endpoint {
    Jobs,
    Detect,
}

impl Endpoint {
    fn scope(self) -> &'static str {
        match self {
            Endpoint::Jobs => "POST /api/ocr/v1/jobs",
            Endpoint::Detect => "POST /api/ocr/v1/detect",
        }
    }

    fn max_bytes(self, config: &OcrConfig) -> usize {
        match self {
            Endpoint::Jobs => config.limits.max_upload_bytes,
            Endpoint::Detect => config.limits.max_sync_bytes,
        }
    }

    fn max_pages(self, config: &OcrConfig) -> u32 {
        match self {
            Endpoint::Jobs => config.limits.max_job_pages,
            Endpoint::Detect => config.limits.max_sync_pages,
        }
    }
}

/// Every engine code, to read a stored code back.
const ENGINE_CODES: [OcrErrorCode; 13] = [
    OcrErrorCode::UnsupportedFileType,
    OcrErrorCode::FileTooLarge,
    OcrErrorCode::TooManyPages,
    OcrErrorCode::FileEncrypted,
    OcrErrorCode::FileCorrupt,
    OcrErrorCode::ArchiveRejected,
    OcrErrorCode::ImageTooLarge,
    OcrErrorCode::ContentRefused,
    OcrErrorCode::EngineUnavailable,
    OcrErrorCode::EngineTimeout,
    OcrErrorCode::EngineOutputInvalid,
    OcrErrorCode::CostLimitReached,
    OcrErrorCode::InternalError,
];

/// The public error of a failed job's stored code.
pub fn job_error(code: &str) -> OcrApiError {
    match code {
        "insufficient_pages" => OcrApiError::new(ApiCode::InsufficientPages),
        "account_restricted" => OcrApiError::new(ApiCode::AccountRestricted),
        "sign_up_required" => {
            OcrApiError::new(ApiCode::SignUpRequired).with("signUpUrl", studio_guest::SIGN_UP_URL)
        }
        other => match ENGINE_CODES
            .into_iter()
            .find(|engine| engine.as_str() == other)
        {
            Some(engine) => OcrApiError::new(ApiCode::Engine(engine)),
            None => OcrApiError::new(ApiCode::Engine(OcrErrorCode::InternalError))
                .message("The job failed."),
        },
    }
}

/// The public view of a job. Its result counts as expired on the database's
/// clock when the row was read ([`JobRow::as_of`]), the clock retention
/// deletes it on, never the API server's.
pub fn job_json(job: &JobRow, failed_pages: &[(i64, String)]) -> Value {
    let expired = job.content_deleted_at.is_some() || job.retention_expires_at <= job.as_of;
    let available =
        job.status.terminal() && !expired && (job.test_mode || job.result_key.is_some());
    json!({
        "id": job.id,
        "object": "ocr.job",
        "status": job.status.as_str(),
        "mode": job.mode,
        "engine": job.engine,
        "quality": job.quality,
        "channel": job.channel.as_str(),
        "test": job.test_mode,
        "options": job.options,
        "input": { "name": job.input_name, "media_type": job.input_media_type, "bytes": job.input_bytes },
        "pages": {
            "total": job.page_count,
            "done": job.pages_done,
            "failed": job.pages_failed,
            "charged": job.pages_charged,
            "free": job.pages_free,
        },
        "error": job.error_code.as_deref().map(|code| {
            let error = job_error(code);
            json!({ "code": error.code.as_str(), "message": error.message })
        }),
        "failed_pages": failed_pages.iter().map(|(page, code)| json!({ "page_no": page, "code": code })).collect::<Vec<_>>(),
        "result": {
            "available": available,
            "expired": expired,
            "expires_at": iso(job.retention_expires_at),
            "formats": job.options.get("outputs").cloned().unwrap_or(json!(["json"])),
            "url": format!("/api/ocr/v1/jobs/{}/result", job.id),
        },
        "created_at": iso(job.created_at),
        "started_at": iso_opt(job.started_at),
        "completed_at": iso_opt(job.completed_at),
        "canceled_at": iso_opt(job.canceled_at),
    })
}

async fn failed_pages(pool: &sqlx::PgPool, job_id: &str) -> ApiResult<Vec<(i64, String)>> {
    let rows = sqlx::query(r#"SELECT "pageNo", "errorCode" FROM "OcrPage" WHERE "jobId" = $1 AND status = 'failed' ORDER BY "pageNo""#)
        .bind(job_id)
        .fetch_all(pool)
        .await?;
    Ok(rows
        .iter()
        .map(|row| {
            (
                i64::from(row.get::<i32, _>("pageNo")),
                // The public page code (architecture §13.4); the row keeps the engine's.
                ocr_core::public_page_failure_code(
                    row.get::<Option<String>, _>("errorCode")
                        .as_deref()
                        .unwrap_or("internal_error"),
                )
                .to_owned(),
            )
        })
        .collect())
}

fn lifecycle_error(error: lifecycle::LifecycleError) -> OcrApiError {
    match error {
        lifecycle::LifecycleError::NotFound => OcrApiError::new(ApiCode::JobNotFound),
        other => OcrApiError::internal(other),
    }
}

/// The caller's job: a person's own, or a guest's own (every guest job has
/// the guest owner's user id, so its guest id must match too). Anyone
/// else's job is `404 job_not_found`.
pub(crate) async fn owned_job(ctx: &Ctx, caller: &Caller, id: &str) -> ApiResult<JobRow> {
    lifecycle::load_job(&ctx.state.pool, &caller.user_id, id)
        .await
        .map_err(lifecycle_error)?
        .filter(|job| job.guest_id.as_deref() == caller.guest().map(|(guest_id, _)| guest_id))
        .ok_or_else(|| OcrApiError::new(ApiCode::JobNotFound))
}

/// Where the document comes from: an upload, or a URL fetched server-side
/// ([`crate::fetch`]).
enum Source {
    File(upload::UploadedFile),
    Url(String),
}

/// What admission answered: the job created now, or the first response to
/// this Idempotency-Key.
struct Admitted {
    status: u16,
    body: Value,
    job_id: Option<String>,
    replayed: bool,
}

/// A guest's job is checked before its upload is read (architecture §3.9):
/// the human check, the options a guest cannot use (webhooks, templates and
/// saved history are sign-in features; guest results are kept 24 hours),
/// the AI-processing agreement (a guest cannot accept it), and a free run
/// left for the guest and its network. Its pages are counted at intake,
/// which runs it free or fails it with `sign_up_required`.
async fn admit_guest(
    ctx: &Ctx,
    config: &OcrConfig,
    guest_id: &str,
    network_key: &str,
) -> ApiResult<()> {
    api::require_human(ctx, guest_id).await?;
    if config.agreement.is_some() {
        return Err(OcrApiError::new(ApiCode::SignUpRequired)
            .message("Sign up for free and accept the processing agreement to use OCR.")
            .with("reason", "agreement_required")
            .with("signUpUrl", studio_guest::SIGN_UP_URL));
    }
    let (_, own, network) =
        crate::allowance::guest_used(&ctx.state.pool, guest_id, network_key).await?;
    let reason = if own >= crate::allowance::FREE_RUNS_PER_MONTH {
        Some("allowance_used")
    } else if network >= crate::allowance::FREE_RUNS_PER_MONTH {
        Some("network_allowance_used")
    } else {
        None
    };
    if let Some(reason) = reason {
        return Err(OcrApiError::new(ApiCode::SignUpRequired)
            .message("This month's free runs are used. Sign up for free to keep going.")
            .with("reason", reason)
            .with("freePageLimit", crate::allowance::FREE_RUN_MAX_PAGES)
            .with("freeRuns", json!({ "remaining": 0 }))
            .with("signUpUrl", studio_guest::SIGN_UP_URL));
    }
    Ok(())
}

/// The admission refusals that need no request body (QF-4742, security
/// assessment 2026-11-10 WF-26): the AI-processing agreements, the balance
/// (or credits) and the unfinished-job limit. [`admit`] runs them before the
/// body is read, so a request that will be refused never holds an upload in
/// memory; [`admit_parsed`] runs them again under the idempotency claim.
async fn admission_checks(pool: &sqlx::PgPool, config: &OcrConfig, caller: &Caller) -> ApiResult<()> {
    let test = caller.test_mode();
    let channel = caller.channel();
    // The account's AI processing agreement (QF-2591): every account job
    // that reaches the AI provider; a test key's sample job does not. A
    // guest has no account to accept it: guest runs stay under the
    // browser rule below (QF-2643).
    if !test && caller.guest().is_none() {
        consent::require_ai_processing(pool, &caller.user_id).await?;
    }
    // The AI-processing agreement (§14.4): browser jobs only, and only
    // once the owner's wording is in force (a guest was refused above
    // while it is: a guest cannot accept it).
    if channel == Channel::Browser {
        consent::require(pool, config, &caller.user_id).await?;
    }
    if !test {
        // QF-6400: while Admin has OCR switched off, a job is refused here,
        // before its upload is read; the job's own transaction checks again
        // and pins the model ([`insert_job`]).
        crate::ai_models::check_ocr_on(pool).await?;
        if config.credit_billing {
            // QF-3240: credits, not pages. A guest has no credits to pay with.
            if caller.guest().is_some() {
                return Err(OcrApiError::new(ApiCode::SignUpRequired));
            }
            let needed = crate::credits::ocr_credits(1);
            if let Some(organisation) = caller.organisation_id.as_deref() {
                // r54 (QF-4155): the organisation pays (seat, shared
                // seats, pool; caps apply); the check takes the same
                // locks as the charge and writes nothing.
                let mut tx = pool.begin().await?;
                let payer = crate::credits::organisation_payer(&mut tx, organisation, &caller.user_id, needed).await;
                tx.rollback().await?;
                match payer {
                    Ok(_) => {}
                    Err(wf_foundation::org_billing::BillingSubjectError::Database(error)) => return Err(error.into()),
                    Err(wf_foundation::org_billing::BillingSubjectError::MemberCapReached { cap, used, .. }) => {
                        return Err(OcrApiError::new(ApiCode::Forbidden)
                            .message("Your monthly limit in this organisation is used up. Ask an organisation owner to raise it.")
                            .with("reason", "ORGANISATION_MEMBER_CAP_REACHED")
                            .with("cap", cap)
                            .with("used", used));
                    }
                    Err(wf_foundation::org_billing::BillingSubjectError::AccessDenied) => {
                        return Err(OcrApiError::new(ApiCode::Forbidden)
                            .message("You are no longer an active member of this organisation.")
                            .with("reason", "ORGANISATION_ACCESS_DENIED"));
                    }
                    Err(wf_foundation::org_billing::BillingSubjectError::PoolInsufficient { largest_remaining, .. }) => {
                        return Err(OcrApiError::new(ApiCode::InsufficientCredits)
                            .message("The organisation has run out of credits. An owner can buy a credit pack for it.")
                            .with("credits_needed", needed)
                            .with("credits_available", largest_remaining));
                    }
                }
            } else {
                // QF-8640: this month's included plan credits are granted before the balance is read.
                let mut tx = pool.begin().await?;
                let at: NaiveDateTime = sqlx::query_scalar(&format!("SELECT {}", crate::queue::DB_NOW)).fetch_one(&mut *tx).await?;
                wf_foundation::credits::ensure_account_monthly_credits(&mut tx, &caller.user_id, at).await?;
                let available = crate::credits::balance(&mut tx, &caller.user_id).await?;
                tx.commit().await?;
                if available < needed {
                    return Err(OcrApiError::new(ApiCode::InsufficientCredits)
                        .message(format!("This needs {needed} credits and you have {available}. Buy credits in Billing to continue. Nothing was charged."))
                        .with("credits_needed", needed)
                        .with("credits_available", available));
                }
            }
        } else if caller.guest().is_none() {
            check_balance(pool, caller, channel).await?;
        }
        let mut conn = pool.acquire().await?;
        check_concurrency(&mut conn, &config.limits, caller).await?;
    }
    Ok(())
}

async fn admit(
    ctx: &Ctx,
    config: &OcrConfig,
    body: Body,
    endpoint: Endpoint,
    batch_query: bool,
    guests: bool,
) -> ApiResult<(Admitted, api::GuestAware)> {
    let aware = if guests {
        api::caller_or_guest(ctx, config, true).await?
    } else {
        api::GuestAware {
            caller: api::caller(ctx, config, true).await?,
            set_cookie: None,
        }
    };
    let caller = aware.caller.clone();
    caller.require_scope("jobs:write")?;
    if let Some((guest_id, network_key)) = caller.guest() {
        admit_guest(ctx, config, guest_id, network_key).await?;
    }
    let key = idempotency::require_key(&ctx.headers)?;
    // QF-4742 (WF-26): refusals that need no body run before it is read
    // (not for a replay, which answers as it first did), and the body's
    // bytes are reserved from the process's upload budget first.
    if !idempotency::exists(&ctx.state.pool, caller.idempotency_scope(), &key).await? {
        admission_checks(&ctx.state.pool, config, &caller).await?;
    }
    let max_bytes = caller.max_upload_bytes(endpoint.max_bytes(config));
    let _held = config
        .upload_budget
        .reserve_request(&ctx.headers, upload::max_request_bytes(max_bytes))?;
    let request = upload::read_job_request(&ctx.headers, body, max_bytes).await?;
    let admission = options::parse(&request.options)?;
    let (admitted, aware) =
        admit_parsed(ctx, config, aware, endpoint == Endpoint::Detect, batch_query, key, max_bytes, admission, request.file).await?;
    Ok((admitted, aware))
}

/// What the website job route ([`crate::website`]) was answered: the
/// admission's status and body and the job it created or replayed.
pub struct WebsiteAdmission {
    pub status: u16,
    pub body: Value,
    pub job_id: Option<String>,
}

/// QF-3760: the dashboard's admission, from options already parsed, for the
/// website job route (`POST /api/tools/ocr-pdf/jobs`): the same agreement,
/// credit, concurrency, webhook and template rules, the same stored input,
/// job row and intake task as `POST /api/ocr/v1/jobs`.
#[allow(clippy::too_many_arguments)]
pub async fn admit_for_website(
    ctx: &Ctx,
    config: &OcrConfig,
    caller: Caller,
    key: String,
    admission: Admission,
    file: upload::UploadedFile,
) -> ApiResult<WebsiteAdmission> {
    let max_bytes = caller.max_upload_bytes(Endpoint::Jobs.max_bytes(config));
    if file.bytes.len() > max_bytes {
        return Err(OcrApiError::new(ApiCode::Engine(OcrErrorCode::FileTooLarge))
            .message(format!("The file is larger than {} MB, the largest upload OCR takes on your plan.", max_bytes / (1024 * 1024)))
            .with("max_bytes", max_bytes as u64));
    }
    let aware = api::GuestAware { caller, set_cookie: None };
    let (admitted, _) = admit_parsed(ctx, config, aware, false, false, key, max_bytes, admission, Some(file)).await?;
    Ok(WebsiteAdmission { status: admitted.status, body: admitted.body, job_id: admitted.job_id })
}

/// [`admit`] after the request is read: everything from the guest option
/// refusals to the job row (QF-3760 shares it with the website route).
#[allow(clippy::too_many_arguments)]
async fn admit_parsed(
    ctx: &Ctx,
    config: &OcrConfig,
    aware: api::GuestAware,
    detect: bool,
    batch_query: bool,
    key: String,
    max_bytes: usize,
    admission: Admission,
    request_file: Option<upload::UploadedFile>,
) -> ApiResult<(Admitted, api::GuestAware)> {
    let endpoint = if detect { Endpoint::Detect } else { Endpoint::Jobs };
    let caller = aware.caller.clone();
    let Admission {
        mut options,
        password,
        url,
    } = admission;
    if caller.guest().is_some() {
        for (used, param) in [
            (options.webhook_url.is_some(), "webhook_url"),
            (options.template_id.is_some(), "template_id"),
            (options.save_history, "save_history"),
            // QF-4741 (WF-88): guests read at standard quality at most.
            (options.quality == crate::options::Quality::High, "quality"),
            // QF-4742 (WF-26): a server-side fetch is a sign-in feature.
            (url.is_some(), "url"),
        ] {
            if used {
                return Err(OcrApiError::new(ApiCode::Forbidden)
                    .message("Sign in to use this option.")
                    .with("param", param));
            }
        }
    }
    // The request as sent (a template is resolved below, after the replay check).
    let request_json = serde_json::to_value(&options).map_err(OcrApiError::internal)?;
    options.batch |= batch_query;
    if options.batch && endpoint == Endpoint::Detect {
        return Err(OcrApiError::invalid(
            "Batch jobs run asynchronously; send them to POST /api/ocr/v1/jobs.",
        )
        .with("param", "batch"));
    }
    let source = match (request_file, url) {
        (Some(_), Some(_)) => {
            return Err(
                OcrApiError::invalid("Send a file or a url, not both.").with("param", "url")
            );
        }
        (Some(file), None) => Source::File(file),
        (None, Some(url)) => Source::Url(url),
        (None, None) => {
            return Err(OcrApiError::invalid(
                "Attach the document in the \"file\" field, or send a \"url\".",
            )
            .with("param", "file"));
        }
    };
    let password_sha = password
        .as_deref()
        .map(|p| hex::encode(Sha256::digest(p.as_bytes())))
        .unwrap_or_default();
    let source_is_upload = matches!(source, Source::File(_));
    let (source_hash, source_name) = match &source {
        Source::File(file) => (hex::encode(Sha256::digest(&file.bytes)), file.name.clone()),
        Source::Url(url) => (
            hex::encode(Sha256::digest(url.as_bytes())),
            "url".to_owned(),
        ),
    };
    let fingerprint = idempotency::fingerprint(&[
        endpoint.scope().as_bytes(),
        idempotency::canonical_json(&request_json).as_bytes(),
        if options.batch {
            b"batch".as_slice()
        } else {
            b"".as_slice()
        },
        password_sha.as_bytes(),
        source_hash.as_bytes(),
        source_name.as_bytes(),
    ]);
    let pool = &ctx.state.pool;
    let claim = match idempotency::begin(
        pool,
        caller.idempotency_scope(),
        &key,
        endpoint.scope(),
        &fingerprint,
    )
    .await?
    {
        idempotency::Begin::Replay {
            status,
            body,
            resource_id,
        } => {
            return Ok((
                Admitted {
                    status,
                    body,
                    job_id: resource_id,
                    replayed: true,
                },
                aware,
            ));
        }
        idempotency::Begin::Proceed(claim) => claim,
    };
    let result: ApiResult<Admitted> = async {
        let test = caller.test_mode();
        let channel = caller.channel();
        admission_checks(pool, config, &caller).await?;
        if let Some(hook) = &options.webhook_url {
            let registered: Option<String> = sqlx::query_scalar(
                r#"SELECT id FROM "OcrWebhookEndpoint" WHERE "userId" = $1 AND url = $2 AND status = 'active' AND "deletedAt" IS NULL LIMIT 1"#,
            )
            .bind(&caller.user_id)
            .bind(hook)
            .fetch_optional(pool)
            .await?;
            if registered.is_none() {
                return Err(OcrApiError::invalid("Register this URL with POST /api/ocr/v1/webhooks first; deliveries are signed with its secret.")
                    .with("param", "webhook_url"));
            }
        }
        if let Some(template) = options.template_id.clone() {
            crate::templates::apply(pool, &caller.user_id, &template, &mut options).await?;
        }
        let mut _fetching = None;
        let file = match source {
            Source::File(file) => file,
            Source::Url(url) => {
                // QF-4742: a download is held like an upload.
                _fetching = Some(config.upload_budget.reserve(max_bytes)?);
                let policy = FetchPolicy::for_request(max_bytes, ctx.state.config.test_mode);
                let fetched = fetch::fetch(&url, &policy).await.map_err(|error| error.to_api())?;
                upload::UploadedFile { media_type: upload::sniff(&fetched.bytes)?, name: fetched.name, bytes: fetched.bytes }
            }
        };
        let mut options_json = serde_json::to_value(&options).map_err(OcrApiError::internal)?;
        if config.credit_billing && !test {
            options_json["billing"] = serde_json::Value::from(crate::credits::CREDIT_BILLING);
            if let Some(organisation) = caller.organisation_id.as_deref() {
                options_json["organisationId"] = serde_json::Value::from(organisation);
            }
        }
        // An upload was hashed for its fingerprint already; a download is hashed now.
        let file_sha = if source_is_upload {
            source_hash.clone()
        } else {
            hex::encode(Sha256::digest(&file.bytes))
        };
        let job_id = format!("ocrjob_{}", row_id());
        let mut payload = json!({ "maxPages": endpoint.max_pages(config), "sync": endpoint == Endpoint::Detect });
        if let Some(password) = &password {
            let sealed = secrets::seal(
                config.key_service.as_deref(),
                &secrets::context("file-password", &caller.user_id, &job_id),
                password.as_bytes(),
            )
            .await?;
            payload["password"] = sealed.to_json();
        }
        let input_key = if test {
            None
        } else {
            let storage = ctx
                .state
                .storage()
                .map_err(|error| OcrApiError::new(ApiCode::EngineBusy).message("Uploads are unavailable right now; retry later.").detail(error))?;
            let key = store::input_key(&caller.user_id, &job_id, &file.name)?;
            storage
                .put_object(PutObject { key: key.clone(), body: file.bytes.clone(), content_type: file.media_type.to_owned(), cache_control: None })
                .await
                .map_err(|error| OcrApiError::new(ApiCode::EngineBusy).message("The upload could not be stored; retry later.").detail(error))?;
            Some(key)
        };
        let retention_hours = if options.save_history {
            HISTORY_RETENTION_DAYS * 24
        } else {
            RESULT_RETENTION_HOURS
        };
        let inserted = insert_job(
            pool,
            &config.limits,
            NewJob {
                id: &job_id,
                caller: &caller,
                channel,
                options: &options_json,
                mode: options.mode,
                quality: options.quality.as_str(),
                webhook_url: options.webhook_url.as_deref(),
                idempotency_key: &key,
                file_name: &file.name,
                media_type: file.media_type,
                bytes: file.bytes.len(),
                sha256: &file_sha,
                input_key: input_key.as_deref(),
                retention_hours,
                payload: &payload,
            },
        )
        .await;
        let job = match inserted {
            Ok(job) => job,
            Err(error) => {
                if let (Some(key), Ok(storage)) = (&input_key, ctx.state.storage()) {
                    let _ = storage.delete_object(key).await;
                }
                return Err(error);
            }
        };
        let body = job_json(&job, &[]);
        idempotency::complete(pool, &claim, 202, &body, Some(&job_id)).await?;
        Ok(Admitted { status: 202, body, job_id: Some(job_id), replayed: false })
    }
    .await;
    if result.is_err() {
        idempotency::abandon(pool, &claim).await;
    }
    result.map(|admitted| (admitted, aware))
}

/// `402` at once when the channel has no page at all (or the account is
/// restricted); the exact count is reserved at intake. A browser job with
/// one of the month's free runs left passes: intake runs it free, or charges
/// it in full when it has more than 15 pages ([`crate::allowance`]). Bucket
/// expiries are compared on the database's clock, as intake's reservation
/// compares them.
async fn check_balance(pool: &sqlx::PgPool, caller: &Caller, channel: Channel) -> ApiResult<()> {
    let internal =
        |error: crate::ledger::LedgerError| OcrApiError::internal(format!("balance: {error}"));
    let (account, now) = ledger::account_at(pool, &caller.user_id)
        .await
        .map_err(internal)?;
    if account.as_ref().is_some_and(|a| a.restricted) {
        return Err(OcrApiError::new(ApiCode::AccountRestricted));
    }
    let buckets: Vec<_> = ledger::buckets(pool, &caller.user_id)
        .await
        .map_err(internal)?
        .into_iter()
        .map(|b| b.view)
        .collect();
    let overflow = account.as_ref().is_none_or(|a| a.overflow);
    let available = available_for(&buckets, channel, overflow, now);
    if available < 1 {
        if channel == Channel::Browser
            && crate::allowance::monthly_allowance(pool, &caller.user_id)
                .await?
                .remaining
                > 0
        {
            return Ok(());
        }
        return Err(insufficient_pages(
            &buckets, channel, overflow, available, now,
        ));
    }
    Ok(())
}

/// `402 insufficient_pages` with `pages_needed` and `pages_available`. A
/// browser job refused only because overflow is off also names `overflow:
/// false` and the pages it could use with overflow on, so the browser can
/// offer to turn it on (architecture §19.5).
pub fn insufficient_pages(
    buckets: &[crate::ledger::BucketView],
    channel: Channel,
    overflow: bool,
    available: i64,
    now: NaiveDateTime,
) -> OcrApiError {
    let error = OcrApiError::new(ApiCode::InsufficientPages)
        .with("pages_needed", 1)
        .with("pages_available", available);
    if channel != Channel::Browser || overflow {
        return error;
    }
    let with_overflow = available_for(buckets, channel, true, now);
    if with_overflow <= available {
        return error;
    }
    error
        .message("Not enough browser pages for this job. Your top-up pages can pay for it once you allow browser jobs to use them in your OCR settings.")
        .with("overflow", false)
        .with("pages_available_with_overflow", with_overflow)
}

/// Unfinished jobs per account: the same for everyone, 10 (QF-9220; it was 1
/// without paid pages).
async fn check_concurrency(
    conn: &mut sqlx::PgConnection,
    limits: &crate::config::Limits,
    caller: &Caller,
) -> ApiResult<()> {
    // A guest's jobs are counted per guest (every guest job has the guest
    // owner's user id), and a guest has no paid pages.
    let row = sqlx::query(
        r#"SELECT (SELECT COUNT(*) FROM "OcrJob" WHERE "userId" = $1 AND status IN ('queued','running') AND NOT "testMode"
                     AND "guestId" IS NOT DISTINCT FROM $2) AS running,
                  ($2::text IS NULL AND EXISTS (SELECT 1 FROM "OcrPageBucket" WHERE "userId" = $1 AND source IN ('plan','topup','topup_bonus'))) AS paid"#,
    )
    .bind(&caller.user_id)
    .bind(caller.guest().map(|(guest_id, _)| guest_id))
    .fetch_one(&mut *conn)
    .await?;
    let limit = if row.get::<bool, _>("paid") {
        limits.concurrent_jobs_paid
    } else {
        limits.concurrent_jobs_free
    };
    if row.get::<i64, _>("running") >= limit {
        let mut error = OcrApiError::new(ApiCode::RateLimited)
            .message(format!("At most {limit} unfinished jobs at a time."));
        error.retry_after = Some(30);
        return Err(error);
    }
    Ok(())
}

struct NewJob<'a> {
    id: &'a str,
    caller: &'a Caller,
    channel: Channel,
    options: &'a Value,
    mode: options::Mode,
    quality: &'a str,
    webhook_url: Option<&'a str>,
    idempotency_key: &'a str,
    file_name: &'a str,
    media_type: &'a str,
    bytes: usize,
    sha256: &'a str,
    input_key: Option<&'a str>,
    /// How long the result is kept ([`RESULT_RETENTION_HOURS`], or
    /// [`HISTORY_RETENTION_DAYS`] when the history is saved).
    retention_hours: i64,
    payload: &'a Value,
}

/// The job row and its intake task, in one transaction. A test key's job is
/// complete at once: one sample page, free.
///
/// Every time the queue, the sweepers and retention compare later is set
/// from the database's clock ([`crate::queue::DB_NOW`]), never the API
/// server's: `createdAt` (the 48-hour wait limit, the 13-month purge),
/// `updatedAt` (the stuck-job sweeper's progress), `inputExpiresAt` and
/// `retentionExpiresAt` (retention). A server hours off would otherwise make
/// a new job look stuck, hold it hours past its limit, or keep or delete its
/// files hours early or late.
async fn insert_job(
    pool: &sqlx::PgPool,
    limits: &crate::config::Limits,
    job: NewJob<'_>,
) -> ApiResult<JobRow> {
    let test = job.caller.test_mode();
    let mut tx = pool.begin().await?;
    if !test {
        // QF-4744 (WF-245): the unfinished-job count is taken again under a
        // per-person lock in the inserting transaction, so parallel requests
        // with different Idempotency-Keys cannot all pass it.
        crate::templates::lock_person(&mut tx, "ocr-jobs", job.caller.idempotency_scope()).await?;
        check_concurrency(&mut tx, limits, job.caller).await?;
    }
    // QF-6400: the model the job runs on, read with the insert (Off refuses
    // it before anything is stored or charged). A test key's sample job
    // reaches no model.
    let ai_model = if test {
        None
    } else {
        crate::ai_models::admit_ocr(&mut tx).await?
    };
    let row = sqlx::query(&format!(
        r#"INSERT INTO "OcrJob" (id, "userId", "apiKeyId", channel, mode, engine, status, "testMode", quality, options, "inputKey", "inputName",
             "inputMediaType", "inputBytes", "inputSha256", "pageCount", "pagesDone", "pagesFailed", "pagesCharged", "pagesFree",
             "idempotencyKey", "webhookUrl", "inputExpiresAt", "retentionExpiresAt", "startedAt", "completedAt", "guestId", "guestNetworkKey",
             "aiModel", "createdAt", "updatedAt")
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, 0, 0, $17, $18, $19,
             {db_now} + make_interval(hours => $20), {db_now} + make_interval(hours => $21),
             CASE WHEN $8 THEN {db_now} END, CASE WHEN $8 THEN {db_now} END, $22, $23, $24, {db_now}, {db_now})
           RETURNING {columns}"#,
        db_now = crate::queue::DB_NOW,
        columns = lifecycle::job_columns()
    ))
    .bind(job.id)
    .bind(&job.caller.user_id)
    .bind(job.caller.api_key_id())
    .bind(job.channel.as_str())
    .bind(job.mode.as_str())
    .bind(job.mode.engine())
    .bind(if test { "completed" } else { "queued" })
    .bind(test)
    .bind(job.quality)
    .bind(job.options)
    .bind(job.input_key)
    .bind(job.file_name)
    .bind(job.media_type)
    .bind(i32::try_from(job.bytes).unwrap_or(i32::MAX))
    .bind(job.sha256)
    .bind(test.then_some(1_i32))
    .bind(i32::from(test))
    .bind(job.idempotency_key)
    .bind(job.webhook_url)
    .bind(INPUT_RETENTION_HOURS as i32)
    .bind(i32::try_from(job.retention_hours).unwrap_or(i32::MAX))
    .bind(job.caller.guest().map(|(guest_id, _)| guest_id))
    .bind(job.caller.guest().map(|(_, network_key)| network_key))
    .bind(ai_model)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| match &error {
        sqlx::Error::Database(db) if db.is_unique_violation() => {
            OcrApiError::new(ApiCode::IdempotencyConflict).message("A job with this Idempotency-Key already exists.")
        }
        _ => OcrApiError::from(error),
    })?;
    let created = lifecycle::job_row(&row);
    if test {
        crate::webhooks::enqueue_job_event(&mut tx, &created, "ocr.job.completed", created.as_of)
            .await?;
    } else {
        sqlx::query(&format!(
            r#"INSERT INTO "OcrPageTask" (id, "jobId", "userId", "pageNo", stage, status, attempts, "maxAttempts", priority, "availableAt",
                 payload, "createdAt", "updatedAt")
               VALUES ($1, $2, $3, 0, 'intake', 'queued', 0, 5, $4, {due}, $5, {due}, {due})"#,
            due = crate::queue::DB_NOW,
        ))
        .bind(format!("ocrtask_{}", row_id()))
        .bind(job.id)
        .bind(&job.caller.user_id)
        .bind(if job.channel == Channel::Api { 1 } else { 0 })
        .bind(job.payload)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(created)
}

/// `POST /jobs?mode=batch` asks for the batch path (same as the `batch` option).
#[derive(Debug, Default, Deserialize)]
pub struct CreateQuery {
    pub mode: Option<String>,
}

pub async fn create(
    ctx: Ctx,
    Extension(config): Extension<Arc<OcrConfig>>,
    Query(query): Query<CreateQuery>,
    body: Body,
) -> Response {
    api::run(&ctx, async {
        let batch = match query.mode.as_deref() {
            None | Some("") | Some("standard") => false,
            Some("batch") => true,
            Some(_) => {
                return Err(
                    OcrApiError::invalid("mode must be \"batch\" or \"standard\".")
                        .with("param", "mode"),
                );
            }
        };
        let (admitted, aware) = admit(&ctx, &config, body, Endpoint::Jobs, batch, true).await?;
        Ok(aware.respond(admitted_response(
            admitted.status,
            &admitted.body,
            admitted.job_id.as_deref(),
            admitted.replayed,
        )))
    })
    .await
}

fn admitted_response(status: u16, body: &Value, job_id: Option<&str>, replayed: bool) -> Response {
    let mut response = if replayed {
        idempotency::replay_response(status, body)
    } else {
        no_store_json(status, body)
    };
    if let Some(id) = job_id
        && let Ok(location) = HeaderValue::from_str(&format!("/api/ocr/v1/jobs/{id}"))
    {
        response.headers_mut().insert(header::LOCATION, location);
    }
    response
}

#[derive(Debug, Default, Deserialize)]
pub struct DetectQuery {
    pub wait: Option<bool>,
}

pub async fn detect(
    ctx: Ctx,
    Extension(config): Extension<Arc<OcrConfig>>,
    Query(query): Query<DetectQuery>,
    body: Body,
) -> Response {
    api::run(&ctx, async {
        let (admitted, _) = admit(&ctx, &config, body, Endpoint::Detect, false, false).await?;
        let Some(job_id) = admitted.job_id.clone() else {
            return Ok(admitted_response(
                admitted.status,
                &admitted.body,
                None,
                admitted.replayed,
            ));
        };
        if query.wait == Some(false) {
            return Ok(admitted_response(
                admitted.status,
                &admitted.body,
                Some(&job_id),
                admitted.replayed,
            ));
        }
        let pool = &ctx.state.pool;
        let deadline = Instant::now() + config.sync_wait;
        let user_id: String = sqlx::query_scalar(r#"SELECT "userId" FROM "OcrJob" WHERE id = $1"#)
            .bind(&job_id)
            .fetch_one(pool)
            .await?;
        loop {
            let job = lifecycle::load_job(pool, &user_id, &job_id)
                .await
                .map_err(lifecycle_error)?
                .ok_or_else(|| OcrApiError::new(ApiCode::JobNotFound))?;
            if job.status.terminal() {
                return finished_detect(&ctx, &job).await;
            }
            if Instant::now() >= deadline {
                return Ok(admitted_response(
                    202,
                    &job_json(&job, &[]),
                    Some(&job_id),
                    admitted.replayed,
                ));
            }
            tokio::time::sleep(
                config
                    .sync_poll
                    .min(deadline.saturating_duration_since(Instant::now())),
            )
            .await;
        }
    })
    .await
}

/// The synchronous answer of a finished job: the canonical document inline
/// plus every other requested format that was rendered, as base64.
async fn finished_detect(ctx: &Ctx, job: &JobRow) -> ApiResult<Response> {
    let pool = &ctx.state.pool;
    let current = job.as_of;
    match job.status {
        JobStatus::Completed | JobStatus::PartiallyCompleted => {
            let document = read_document(ctx, job).await?;
            let mut outputs = serde_json::Map::new();
            if !job.test_mode {
                for format in requested_outputs(job) {
                    if matches!(format.as_str(), "json" | "txt") {
                        continue;
                    }
                    if let Ok(storage) = ctx.state.storage()
                        && let Ok(Some((key, _, _))) =
                            store::find_output(storage.as_ref(), &job.user_id, &job.id, &format)
                                .await
                        && let Ok(object) = storage.get_object(&key).await
                    {
                        outputs.insert(format, Value::String(STANDARD.encode(&object.body)));
                    }
                }
            }
            if requested_outputs(job).iter().any(|f| f == "txt") {
                let text = match rendered_text(ctx, job).await {
                    Some(text) => text,
                    None => document_text(&document).into(),
                };
                outputs.insert("txt".into(), Value::String(STANDARD.encode(text)));
            }
            let failed = failed_pages(pool, &job.id).await?;
            Ok(no_store_json(
                200,
                &json!({ "job": job_json(job, &failed), "result": document, "outputs": outputs }),
            ))
        }
        JobStatus::Failed => {
            let mut error = job_error(job.error_code.as_deref().unwrap_or("internal_error"))
                .with("job_id", job.id.clone());
            if error.code == ApiCode::InsufficientPages {
                let buckets: Vec<_> = ledger::buckets(pool, &job.user_id)
                    .await
                    .map_err(|e| OcrApiError::internal(format!("balance: {e}")))?
                    .into_iter()
                    .map(|b| b.view)
                    .collect();
                let overflow = ledger::account(pool, &job.user_id)
                    .await
                    .ok()
                    .flatten()
                    .is_none_or(|a| a.overflow);
                error = error
                    .with("pages_needed", job.page_count.unwrap_or(0))
                    .with(
                        "pages_available",
                        available_for(&buckets, job.channel, overflow, current),
                    );
            }
            Err(error)
        }
        _ => Err(OcrApiError::new(ApiCode::ResultNotReady)
            .message("The job was cancelled.")
            .with("status", job.status.as_str())),
    }
}

fn requested_outputs(job: &JobRow) -> Vec<String> {
    job.options
        .get("outputs")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_else(|| vec!["json".to_owned()])
}

/// The TXT the worker rendered for a job that asked for it (plan §7: tables
/// tab-separated, headers and footers as the job's options say), or `None`
/// (a test key, a job that did not ask for TXT, or no stored file).
async fn rendered_text(ctx: &Ctx, job: &JobRow) -> Option<bytes::Bytes> {
    if job.test_mode || !requested_outputs(job).iter().any(|f| f == "txt") {
        return None;
    }
    let storage = ctx.state.storage().ok()?;
    let (key, _, _) = store::find_output(storage.as_ref(), &job.user_id, &job.id, "txt")
        .await
        .ok()??;
    Some(storage.get_object(&key).await.ok()?.body)
}

/// The fallback TXT, from the canonical document alone: each page's blocks
/// in reading order, pages separated by a form feed. Tables that no block
/// stands for are not in it, so a job that asked for `txt` is answered with
/// the worker's rendering instead ([`rendered_text`]).
pub fn document_text(document: &OcrDocument) -> String {
    document
        .pages
        .iter()
        .map(|page| page.text())
        .collect::<Vec<_>>()
        .join("\n\u{c}\n")
}

async fn read_document(ctx: &Ctx, job: &JobRow) -> ApiResult<OcrDocument> {
    if job.test_mode {
        return Ok(sample::document(&job.id, job.mode == "extract"));
    }
    let key = job.result_key.as_deref().ok_or_else(|| {
        OcrApiError::new(ApiCode::ResultNotReady).with("status", job.status.as_str())
    })?;
    let storage = ctx
        .state
        .storage()
        .map_err(|error| OcrApiError::new(ApiCode::EngineBusy).detail(error))?;
    let object = storage
        .get_object(key)
        .await
        .map_err(|error| OcrApiError::new(ApiCode::EngineBusy).detail(error))?;
    // A document stored before failed pages carried their public codes is
    // shown with them too (architecture §13.4).
    serde_json::from_slice::<OcrDocument>(&object.body)
        .map(OcrDocument::with_public_failure_codes)
        .map_err(|error| OcrApiError::internal(format!("stored document: {error}")))
}

pub async fn get(
    ctx: Ctx,
    Extension(config): Extension<Arc<OcrConfig>>,
    Path(id): Path<String>,
) -> Response {
    api::run(&ctx, async {
        let aware = api::caller_or_guest(&ctx, &config, false).await?;
        let caller = &aware.caller;
        caller.require_scope("jobs:read")?;
        let job = owned_job(&ctx, caller, &id).await?;
        Ok(aware.respond(no_store_json(200, &job_body(&ctx.state.pool, &job).await?)))
    })
    .await
}

/// [`job_json`] with the job's failed pages and, for a cancelled job,
/// `result.pending`: its done pages' result is still being assembled (poll
/// until it is `available`).
async fn job_body(pool: &sqlx::PgPool, job: &JobRow) -> ApiResult<Value> {
    let failed = failed_pages(pool, &job.id).await?;
    let mut body = job_json(job, &failed);
    body["result"]["pending"] = Value::Bool(
        lifecycle::result_pending(pool, job)
            .await
            .map_err(lifecycle_error)?,
    );
    Ok(body)
}

/// `POST /jobs/{id}/cancel` (architecture §13.2): pages not yet done are
/// released exactly and never charged; pages already done stay charged and
/// keep their results, which the worker assembles into the job's result
/// (`result.pending` until it is `available`; [`lifecycle::cancel`]). The job
/// ends `canceled`. A finished job is answered unchanged. `DELETE` is the one
/// that deletes files and results.
pub async fn cancel(
    ctx: Ctx,
    Extension(config): Extension<Arc<OcrConfig>>,
    Path(id): Path<String>,
) -> Response {
    api::run(&ctx, async {
        let aware = api::caller_or_guest(&ctx, &config, true).await?;
        let caller = &aware.caller;
        caller.require_scope("jobs:write")?;
        idempotency::require_key(&ctx.headers)?;
        let job = owned_job(&ctx, caller, &id).await?;
        let current = now();
        let canceled = lifecycle::cancel(&ctx.state.pool, &job.id, current)
            .await
            .map_err(lifecycle_error)?;
        let job = owned_job(&ctx, caller, &id).await?;
        let mut body = job_body(&ctx.state.pool, &job).await?;
        body["canceled_now"] = Value::Bool(canceled.now);
        Ok(aware.respond(no_store_json(200, &body)))
    })
    .await
}

#[derive(Debug, Default, Deserialize)]
pub struct ResultQuery {
    pub format: Option<String>,
    pub page_token: Option<String>,
    pub page_size: Option<u32>,
    /// `url`: a signed download link (15 minutes) instead of the bytes.
    pub download: Option<String>,
}

pub async fn result(
    ctx: Ctx,
    Extension(config): Extension<Arc<OcrConfig>>,
    Path(id): Path<String>,
    Query(query): Query<ResultQuery>,
) -> Response {
    api::run(&ctx, async {
        let aware = api::caller_or_guest(&ctx, &config, false).await?;
        let caller = &aware.caller;
        caller.require_scope("jobs:read")?;
        let job = owned_job(&ctx, caller, &id).await?;
        let response: ApiResult<Response> = async {
            // The database's clock, as the retention sweeper's.
            let current = job.as_of;
            if job.content_deleted_at.is_some() || job.retention_expires_at <= current {
                return Err(OcrApiError::new(ApiCode::ResultExpired));
            }
            let format = query.format.clone().unwrap_or_else(|| "json".to_owned());
            if !OUTPUTS.contains(&format.as_str()) {
                return Err(OcrApiError::invalid(format!("format must be one of {}.", OUTPUTS.join(", "))).with("param", "format"));
            }
            if !matches!(format.as_str(), "json" | "txt") && !requested_outputs(&job).contains(&format) {
                return Err(OcrApiError::invalid("This format was not requested for the job.").with("param", "format"));
            }
            if !job.status.terminal() || (!job.test_mode && job.result_key.is_none()) {
                return Err(OcrApiError::new(ApiCode::ResultNotReady).with("status", job.status.as_str()));
            }
            match format.as_str() {
                "json" => {
                    let mut document = read_document(&ctx, &job).await?;
                    let size = query.page_size.unwrap_or(50).clamp(1, 100) as usize;
                    let start: usize = match query.page_token.as_deref() {
                        None | Some("") => 0,
                        Some(token) => token.parse().map_err(|_| OcrApiError::invalid("page_token is not valid.").with("param", "page_token"))?,
                    };
                    let total = document.pages.len();
                    document.pages = document.pages.into_iter().skip(start).take(size).collect();
                    let next = start.checked_add(size).filter(|end| *end < total).map(|end| end.to_string());
                    let mut body = serde_json::to_value(&document).map_err(OcrApiError::internal)?;
                    body["next_page_token"] = next.map_or(Value::Null, Value::String);
                    body["status"] = Value::String(job.status.as_str().to_owned());
                    Ok(no_store_json(200, &body))
                }
                "txt" => {
                    let text = match rendered_text(&ctx, &job).await {
                        Some(text) => text,
                        None => document_text(&read_document(&ctx, &job).await?).into(),
                    };
                    Ok(file_response(text, "text/plain; charset=utf-8", &format!("{}.txt", job.id)))
                }
                other => {
                    if job.test_mode {
                        return Err(OcrApiError::new(ApiCode::ResultNotReady).message("Test keys return the json and txt formats only."));
                    }
                    let storage = ctx.state.storage().map_err(|error| OcrApiError::new(ApiCode::EngineBusy).detail(error))?;
                    crate::edits::require_rendered(&ctx.state.pool, &job.id).await?;
                    let Some((key, extension, content_type)) = store::find_output(storage.as_ref(), &job.user_id, &job.id, other)
                        .await
                        .map_err(|error| OcrApiError::new(ApiCode::EngineBusy).detail(error))?
                    else {
                        return Err(OcrApiError::new(ApiCode::ResultNotReady).message("This format is not ready yet."));
                    };
                    if query.download.as_deref() == Some("url") && storage.presigned_urls() {
                        let url = storage.presigned_download_url(&key, Some(15 * 60)).await.map_err(|error| OcrApiError::new(ApiCode::EngineBusy).detail(error))?;
                        // QF-2921: a link to a store on the server's own loopback or
                        // private network reaches nobody else; answer with the bytes.
                        if publicly_reachable(&url) {
                            return Ok(no_store_json(200, &json!({ "url": url, "expires_at": iso(current + chrono::Duration::minutes(15)) })));
                        }
                    }
                    let object = storage.get_object(&key).await.map_err(|error| OcrApiError::new(ApiCode::EngineBusy).detail(error))?;
                    Ok(file_response(object.body, content_type, &format!("{}.{extension}", job.id)))
                }
            }
        }
        .await;
        Ok(aware.respond(response?))
    })
    .await
}

/// QF-3760: a finished job's file in `format`, exactly as `GET /result`
/// serves it (the result document for `json`, the rendered or derived text
/// for `txt`, the stored rendering otherwise): `(bytes, content type,
/// extension)`. The website job route downloads the operation's result
/// with it.
pub async fn result_file(ctx: &Ctx, job: &JobRow, format: &str) -> ApiResult<(bytes::Bytes, &'static str, &'static str)> {
    if job.content_deleted_at.is_some() || job.retention_expires_at <= job.as_of {
        return Err(OcrApiError::new(ApiCode::ResultExpired));
    }
    if !job.status.terminal() || (!job.test_mode && job.result_key.is_none()) {
        return Err(OcrApiError::new(ApiCode::ResultNotReady).with("status", job.status.as_str()));
    }
    match format {
        "json" => {
            let document = read_document(ctx, job).await?;
            let bytes = serde_json::to_vec(&document).map_err(OcrApiError::internal)?;
            Ok((bytes::Bytes::from(bytes), "application/json", "json"))
        }
        "txt" => {
            let text = match rendered_text(ctx, job).await {
                Some(text) => text,
                None => bytes::Bytes::from(document_text(&read_document(ctx, job).await?)),
            };
            Ok((text, "text/plain; charset=utf-8", "txt"))
        }
        other => {
            if job.test_mode {
                return Err(OcrApiError::new(ApiCode::ResultNotReady).message("Test keys return the json and txt formats only."));
            }
            let storage = ctx.state.storage().map_err(|error| OcrApiError::new(ApiCode::EngineBusy).detail(error))?;
            crate::edits::require_rendered(&ctx.state.pool, &job.id).await?;
            let Some((key, extension, content_type)) = store::find_output(storage.as_ref(), &job.user_id, &job.id, other)
                .await
                .map_err(|error| OcrApiError::new(ApiCode::EngineBusy).detail(error))?
            else {
                return Err(OcrApiError::new(ApiCode::ResultNotReady).message("This format is not ready yet."));
            };
            let object = storage.get_object(&key).await.map_err(|error| OcrApiError::new(ApiCode::EngineBusy).detail(error))?;
            Ok((object.body, content_type, extension))
        }
    }
}

/// Whether a signed storage link can be opened by someone other than this
/// server (QF-2921): an http(s) URL whose host is not a loopback, private,
/// link-local or `localhost` address. Production's MinIO listens on
/// `127.0.0.1:9000`, so its links are answered with the bytes instead.
pub fn publicly_reachable(link: &str) -> bool {
    let Ok(parsed) = url::Url::parse(link) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    match parsed.host() {
        Some(url::Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            !(name == "localhost"
                || name.ends_with(".localhost")
                || name.ends_with(".internal")
                || name.ends_with(".local")
                || !name.contains('.'))
        }
        Some(url::Host::Ipv4(ip)) => {
            !(ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.is_broadcast()
                || (ip.octets()[0] == 100 && (ip.octets()[1] & 0xc0) == 64))
        }
        Some(url::Host::Ipv6(ip)) => {
            let first = ip.segments()[0];
            !(ip.is_loopback()
                || ip.is_unspecified()
                || (first & 0xfe00) == 0xfc00
                || (first & 0xffc0) == 0xfe80
                || ip
                    .to_ipv4_mapped()
                    .is_some_and(|v4| v4.is_loopback() || v4.is_private()))
        }
        None => false,
    }
}

fn file_response(bytes: bytes::Bytes, content_type: &str, file_name: &str) -> Response {
    let mut response = (StatusCode::OK, bytes).into_response();
    let headers = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(content_type) {
        headers.insert(header::CONTENT_TYPE, value);
    }
    if let Ok(value) = HeaderValue::from_str(&format!("attachment; filename=\"{file_name}\"")) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// Cancels the job if it is still running (pages done stay charged, the rest
/// are released) and deletes its files and results now. Later result
/// requests answer `410 result_expired`.
pub async fn delete(
    ctx: Ctx,
    Extension(config): Extension<Arc<OcrConfig>>,
    Path(id): Path<String>,
) -> Response {
    api::run(&ctx, async {
        let caller = api::caller(&ctx, &config, true).await?;
        caller.require_scope("jobs:write")?;
        idempotency::require_key(&ctx.headers)?;
        let job = owned_job(&ctx, &caller, &id).await?;
        let pool = &ctx.state.pool;
        let current = now();
        let mut tx = pool.begin().await?;
        lifecycle::cancel_tx(&mut tx, &job.id, current)
            .await
            .map_err(lifecycle_error)?;
        tx.commit().await?;
        delete_content(&ctx.state, &job.user_id, &job.id, current).await?;
        let job = owned_job(&ctx, &caller, &id).await?;
        let failed = failed_pages(pool, &job.id).await?;
        let mut body = job_json(&job, &failed);
        body["deleted"] = Value::Bool(true);
        Ok(no_store_json(200, &body))
    })
    .await
}

/// Removes every object of a job (only under `ocr/{userId}/{jobId}/`), with
/// the index rows of its stage checkpoints, and marks its content deleted.
/// Shared with the retention sweeper.
pub async fn delete_content(
    state: &wf_foundation::AppState,
    user_id: &str,
    job_id: &str,
    now: NaiveDateTime,
) -> ApiResult<usize> {
    let mut deleted = 0;
    if let Ok(storage) = state.storage() {
        deleted = store::delete_prefix(storage.as_ref(), &store::job_prefix(user_id, job_id)?)
            .await
            .map_err(|error| {
                OcrApiError::new(ApiCode::EngineBusy)
                    .message("The files could not be deleted; retry.")
                    .detail(error)
            })?;
    }
    sqlx::query(
        r#"UPDATE "OcrJob" SET "contentDeletedAt" = COALESCE("contentDeletedAt", $2), "resultKey" = NULL, "inputKey" = NULL, "updatedAt" = $2
           WHERE id = $1"#,
    )
    .bind(job_id)
    .bind(now)
    .execute(&state.pool)
    .await?;
    sqlx::query(r#"UPDATE "OcrPage" SET "resultKey" = NULL, "updatedAt" = $2 WHERE "jobId" = $1 AND "resultKey" IS NOT NULL"#)
        .bind(job_id)
        .bind(now)
        .execute(&state.pool)
        .await?;
    sqlx::query(r#"DELETE FROM "OcrStageCheckpoint" WHERE "jobId" = $1"#)
        .bind(job_id)
        .execute(&state.pool)
        .await?;
    sqlx::query(r#"UPDATE "OcrPageTask" SET payload = '{}'::jsonb, "updatedAt" = $2 WHERE "jobId" = $1 AND payload <> '{}'::jsonb"#)
        .bind(job_id)
        .bind(now)
        .execute(&state.pool)
        .await?;
    Ok(deleted)
}

#[cfg(test)]
mod publicly_reachable_tests {
    use super::publicly_reachable;

    #[test]
    fn loopback_and_private_storage_links_are_not_handed_out() {
        for link in [
            "http://127.0.0.1:9000/wellfriend-private/ocr/output.pdf?X-Amz-Signature=x",
            "http://localhost:9000/bucket/key",
            "http://minio:9000/bucket/key",
            "http://10.0.0.5/bucket/key",
            "http://192.168.1.4:9000/key",
            "http://172.20.0.2/key",
            "http://100.64.0.1/key",
            "http://[::1]:9000/key",
            "http://[fd00::1]/key",
            "http://[::ffff:127.0.0.1]/key",
            "http://storage.internal/key",
            "file:///etc/passwd",
            "not a url",
        ] {
            assert!(!publicly_reachable(link), "{link}");
        }
    }

    #[test]
    fn public_storage_links_are_handed_out() {
        for link in [
            "https://bucket.s3.eu-central-1.amazonaws.com/key?X-Amz-Signature=x",
            "https://objects.wellfriend.dev/key",
            "https://8.8.8.8/key",
        ] {
            assert!(publicly_reachable(link), "{link}");
        }
    }
}
