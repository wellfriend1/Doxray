//! The website job route of OCR (QF-3760): `POST /api/tools/ocr-pdf/jobs`
//! and the job routes `GET /api/tools/jobs/{id}`, `GET …/download` and
//! `POST …/cancel` for an OCR job (`ocrjob_…`).
//!
//! `wf-documents` owns those routes and keeps their admission (the tool
//! policy, the account checks, the smoke context); for `ocr-pdf` it hands the
//! job to this module instead of the tools service, so the website job is a
//! dashboard OCR job: the same options ([`crate::bridge::operation_options`]),
//! the same admission and stored input ([`crate::jobs::admit_for_website`]),
//! the same billing (credits, once, for the pages delivered), and its status
//! and files are the OCR job's. The answers keep the website job shape
//! (`jobId`, `status`, `result.downloadUrl`).

use std::sync::OnceLock;

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use serde_json::{Map, Value, json};
use wf_foundation::Ctx;
use wf_foundation::http::no_store_json;
use wf_foundation::studio_guest;
use wf_foundation::time::{iso, iso_opt, now};

use crate::auth::{Caller, Via};
use crate::config::OcrConfig;
use crate::error::OcrApiError;
use crate::lifecycle::{self, JobRow, JobStatus};
use crate::{bridge, jobs, upload};

/// The website tool id whose jobs run here.
pub const TOOL_ID: &str = "ocr-pdf";

/// The OCR configuration of this process (the core's `WELLFRIEND_OCR_*`).
pub fn config() -> &'static OcrConfig {
    static CONFIG: OnceLock<OcrConfig> = OnceLock::new();
    CONFIG.get_or_init(OcrConfig::from_env)
}

/// Whether a website job id is an OCR job's.
pub fn owns(job_id: &str) -> bool {
    job_id.starts_with("ocrjob_")
}

/// The signed-in person a website job belongs to.
#[derive(Clone, Debug)]
pub struct WebsiteUser {
    pub user_id: String,
    /// On a developer plan (D1–D3): browser uploads keep the API's cap.
    pub developer_plan: bool,
    /// r54 (QF-4155): the shared organisation the job acts in; it pays.
    pub organisation_id: Option<String>,
}

fn refusal(status: u16, code: &str, message: &str, extra: Option<(&str, Value)>) -> Response {
    let mut body = json!({ "error": message, "code": code });
    if let Some((key, value)) = extra {
        body[key] = value;
    }
    no_store_json(status, &body)
}

/// An OCR refusal in the website job shape (`{ error, code }`), with the
/// OCR code upper-cased as the website route's codes are.
fn from_ocr(error: &OcrApiError) -> Response {
    let code = error.code.as_str().to_ascii_uppercase();
    let mut body = json!({ "error": error.message, "code": code });
    if let Some(param) = error.extra.get("param") {
        body["param"] = param.clone();
    }
    // QF-6400: OCR switched off from Admin (`ocr_switched_off`).
    if let Some(reason) = error.extra.get("reason") {
        body["reason"] = reason.clone();
    }
    let mut response = no_store_json(error.status().as_u16(), &body);
    if let Some(seconds) = error.retry_after
        && let Ok(value) = HeaderValue::from_str(&seconds.to_string())
    {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

/// QF-4912 (security assessment 2026-11-10 WF-26): the refusals [`submit`]
/// makes without the body (OCR off, a guest), so the website route answers
/// them before one byte of the upload is read.
pub fn refuse_unread(signed_in: bool) -> Option<Response> {
    if !config().enabled {
        return Some(refusal(503, "OCR_ENGINE_UNAVAILABLE", "OCR is not available right now. Try again later.", None));
    }
    if !signed_in {
        // QF-3240: OCR is billed in an account's credits; a guest has none.
        return Some(refusal(
            402,
            "SIGN_UP_REQUIRED",
            "OCR is billed in credits, which come with a free account. Sign up for free to run it.",
            Some(("signUpUrl", Value::from(studio_guest::SIGN_UP_URL))),
        ));
    }
    None
}

/// QF-4912 (WF-26): the website route's request body draws on the same
/// process-wide OCR upload budget as `/api/ocr/v1/jobs`
/// ([`upload::UploadBudget`]); the permit is held until the job is answered.
pub fn reserve_body(headers: &axum::http::HeaderMap, max_body: usize) -> Result<upload::UploadPermit, Response> {
    config().upload_budget.reserve_request(headers, max_body).map_err(|error| from_ocr(&error))
}

/// QF-4912 (WF-26): a staged input read into memory reserves its size first.
pub fn reserve_bytes(bytes: usize) -> Result<upload::UploadPermit, Response> {
    config().upload_budget.reserve(bytes).map_err(|error| from_ocr(&error))
}

/// `POST /api/tools/ocr-pdf/jobs` after `wf-documents` admitted the request:
/// the form's text fields are the operation's parameters (`outputMode`,
/// `languages`, `pageRange`, `mode`, `outputs`, …), `file` the document.
pub async fn submit(
    ctx: &Ctx,
    user: Option<WebsiteUser>,
    fields: &Map<String, Value>,
    file: Option<(String, Bytes)>,
) -> Response {
    let config = config();
    if let Some(refused) = refuse_unread(user.is_some()) {
        return refused;
    }
    let Some(user) = user else {
        return refuse_unread(false).unwrap_or_else(|| refusal(500, "INTERNAL", "Unexpected state.", None));
    };
    let Some((name, bytes)) = file else {
        return refusal(400, "FILE_REQUIRED", "Attach the document to read in the file field.", None);
    };
    let request = match bridge::operation_options(fields) {
        Ok(request) => request,
        Err(error) => {
            return refusal(
                400,
                "INVALID_TOOL_OPTIONS",
                &error.sentence(),
                error.param.as_ref().map(|param| ("param", Value::from(param.as_str()))),
            );
        }
    };
    let media_type = match upload::sniff(&bytes) {
        Ok(media_type) => media_type,
        Err(error) => return from_ocr(&error),
    };
    let key = ctx
        .headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| (8..=200).contains(&value.len()))
        .map(|value| format!("website:{value}"))
        .unwrap_or_else(|| format!("website:{}", wf_foundation::ids::row_id()));
    let caller = Caller {
        user_id: user.user_id,
        via: Via::Session { email: String::new(), email_verified: true, developer_plan: user.developer_plan },
        organisation_id: user.organisation_id,
    };
    let file = upload::UploadedFile { name: if name.trim().is_empty() { "document".to_owned() } else { name }, bytes, media_type };
    match jobs::admit_for_website(ctx, config, caller, key, request.admission, file).await {
        Ok(admitted) => {
            let Some(job_id) = admitted.job_id else {
                return no_store_json(admitted.status, &admitted.body);
            };
            let status = admitted.body.get("status").and_then(Value::as_str).and_then(JobStatus::parse).unwrap_or(JobStatus::Queued);
            no_store_json(
                202,
                &json!({
                    "jobId": job_id,
                    "toolId": "ocr-pdf",
                    "status": website_status(status, false),
                    "engine": "wf-ocr",
                    "ocrJobId": job_id,
                    "pollUrl": format!("/api/tools/jobs/{job_id}"),
                    "downloadUrl": format!("/api/tools/jobs/{job_id}/download"),
                }),
            )
        }
        Err(error) => from_ocr(&error),
    }
}

/// The website status of an OCR job: a finished job whose result is still
/// being assembled is still running.
fn website_status(status: JobStatus, pending: bool) -> &'static str {
    match status {
        JobStatus::Queued => "queued",
        JobStatus::Running => "running",
        JobStatus::Completed | JobStatus::PartiallyCompleted if pending => "running",
        JobStatus::Completed | JobStatus::PartiallyCompleted => "succeeded",
        JobStatus::Failed => "failed",
        JobStatus::Canceled => "cancelled",
    }
}

/// The formats a job was asked for, its result's first.
fn formats(job: &JobRow) -> Vec<String> {
    job.options
        .get("outputs")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .filter(|items: &Vec<String>| !items.is_empty())
        .unwrap_or_else(|| vec!["json".to_owned()])
}

async fn owned(ctx: &Ctx, user_id: &str, job_id: &str) -> Result<JobRow, Response> {
    match lifecycle::load_job(&ctx.state.pool, user_id, job_id).await {
        Ok(Some(job)) if job.guest_id.is_none() => Ok(job),
        Ok(_) => Err(refusal(404, "JOB_NOT_FOUND", "Job not found.", None)),
        Err(_) => Err(refusal(503, "PROCESSING_SERVICE_UNAVAILABLE", "OCR could not be reached. Try again shortly.", None)),
    }
}

fn job_json(job: &JobRow) -> Value {
    let expired = job.content_deleted_at.is_some() || job.retention_expires_at <= job.as_of;
    let pending = job.status.terminal() && !job.test_mode && job.result_key.is_none() && job.status != JobStatus::Failed && job.status != JobStatus::Canceled;
    let status = website_status(job.status, pending);
    let formats = formats(job);
    let primary = formats.first().cloned().unwrap_or_else(|| "json".to_owned());
    let (extension, content_type) = bridge::format_file(&primary);
    let stem = job.input_name.as_deref().map(|name| name.rsplit_once('.').map_or(name, |(stem, _)| stem)).unwrap_or("document");
    let total = job.page_count.unwrap_or(0);
    let result = (status == "succeeded" && !expired).then(|| {
        json!({
            "fileName": format!("{stem}-ocr.{extension}"),
            "contentType": content_type,
            "downloadUrl": format!("/api/tools/jobs/{}/download", job.id),
            "expiresAt": iso(job.retention_expires_at),
            "metadata": {
                "engine": "wf-ocr",
                "ocrJobId": job.id,
                "mode": job.mode,
                "pages": job.pages_done,
                "pagesCharged": job.pages_charged,
                "pagesFailed": job.pages_failed,
                "outputMode": bridge::output_mode(&primary),
                "formats": formats,
            },
        })
    });
    let error = match job.status {
        JobStatus::Failed => {
            let (code, message) = bridge::failure(job.error_code.as_deref(), false);
            Some(json!({ "code": code, "message": message }))
        }
        _ if status == "succeeded" && expired => Some(json!({ "code": "OUTPUT_EXPIRED", "message": "The result was deleted when its retention ended. Run OCR again." })),
        _ => None,
    };
    json!({
        "jobId": job.id,
        "id": job.id,
        "toolId": "ocr-pdf",
        "status": status,
        "engine": "wf-ocr",
        "progress": {
            "pagesDone": job.pages_done,
            "pagesTotal": job.page_count,
            "percent": if job.status.terminal() { 100 } else if total > 0 { (job.pages_done * 100 / total).min(99) } else { 0 },
        },
        "result": result,
        "error": error,
        "createdAt": iso(job.created_at),
        "completedAt": iso_opt(job.completed_at.or(job.canceled_at)),
        "pollAfterSeconds": 2,
    })
}

/// `GET /api/tools/jobs/{id}` for an OCR job.
pub async fn status(ctx: &Ctx, user_id: Option<&str>, job_id: &str) -> Response {
    let Some(user_id) = user_id else {
        return refusal(404, "JOB_NOT_FOUND", "Job not found.", None);
    };
    match owned(ctx, user_id, job_id).await {
        Ok(job) => no_store_json(200, &job_json(&job)),
        Err(response) => response,
    }
}

/// `GET /api/tools/jobs/{id}/download` for an OCR job: the result in the
/// format the job named first (its `outputMode`).
pub async fn download(ctx: &Ctx, user_id: Option<&str>, job_id: &str) -> Response {
    let Some(user_id) = user_id else {
        return refusal(404, "JOB_NOT_FOUND", "Job not found.", None);
    };
    let job = match owned(ctx, user_id, job_id).await {
        Ok(job) => job,
        Err(response) => return response,
    };
    let primary = formats(&job).first().cloned().unwrap_or_else(|| "json".to_owned());
    match jobs::result_file(ctx, &job, &primary).await {
        Ok((body, content_type, extension)) => {
            let stem = job.input_name.as_deref().map(|name| name.rsplit_once('.').map_or(name, |(stem, _)| stem)).unwrap_or("document");
            let safe: String = stem.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' }).collect();
            let mut response = (StatusCode::OK, body).into_response();
            let headers = response.headers_mut();
            if let Ok(value) = HeaderValue::from_str(content_type) {
                headers.insert(header::CONTENT_TYPE, value);
            }
            if let Ok(value) = HeaderValue::from_str(&format!("attachment; filename=\"{safe}-ocr.{extension}\"")) {
                headers.insert(header::CONTENT_DISPOSITION, value);
            }
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
        }
        Err(error) => from_ocr(&error),
    }
}

/// `POST /api/tools/jobs/{id}/cancel` for an OCR job: pages not yet read
/// are released and never charged; the job ends `cancelled`.
pub async fn cancel(ctx: &Ctx, user_id: Option<&str>, job_id: &str) -> Response {
    let Some(user_id) = user_id else {
        return refusal(404, "JOB_NOT_FOUND", "Job not found.", None);
    };
    let job = match owned(ctx, user_id, job_id).await {
        Ok(job) => job,
        Err(response) => return response,
    };
    if lifecycle::cancel(&ctx.state.pool, &job.id, now()).await.is_err() {
        return refusal(503, "PROCESSING_SERVICE_UNAVAILABLE", "The job could not be cancelled right now. Try again.", None);
    }
    match owned(ctx, user_id, job_id).await {
        Ok(job) => no_store_json(200, &job_json(&job)),
        Err(response) => response,
    }
}

/// `POST /api/tools/jobs/{id}/retry` for an OCR job: a finished OCR job is
/// run again as a new job, never in place.
pub fn retry() -> Response {
    refusal(
        409,
        "JOB_NOT_RETRYABLE",
        "An OCR job is not retried in place. Submit the document again to start a new job; a failed job was not charged.",
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ocr_job_ids_are_recognised() {
        assert!(owns("ocrjob_cmwgazk8h0000uyi2exyh40iw"));
        assert!(!owns("job_6vpawswx2rohaqrpkjx5khkuym"));
        assert!(!owns("jobrow_RKhF8AMQdt"));
    }

    #[test]
    fn statuses_follow_the_ocr_job() {
        assert_eq!(website_status(JobStatus::Queued, false), "queued");
        assert_eq!(website_status(JobStatus::Running, false), "running");
        assert_eq!(website_status(JobStatus::Completed, true), "running");
        assert_eq!(website_status(JobStatus::Completed, false), "succeeded");
        assert_eq!(website_status(JobStatus::PartiallyCompleted, false), "succeeded");
        assert_eq!(website_status(JobStatus::Failed, false), "failed");
        assert_eq!(website_status(JobStatus::Canceled, false), "cancelled");
    }
}
