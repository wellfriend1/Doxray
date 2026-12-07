//! `GET /jobs/{id}/pages/{page}/image`: the page as it was read, for the
//! review screen (architecture §14.2 "the page image on the left").
//!
//! The worker keeps each page's reference image (the uploaded image frame, or
//! a PDF page rendered at the reference resolution) inside the page's
//! `intake` stage checkpoint: an `ocr_core::PageUnit` stored under
//! `ocr/{userId}/{jobId}/stages/{page}/intake-{hash}` and indexed by
//! `OcrStageCheckpoint` (`ocr-store`), its image as its own bytes after the
//! unit's JSON head ([`store::encode_intake_unit`]; checkpoints written
//! before that hold the whole unit as JSON with the image base64 inside, and
//! both are read, [`store::intake_image`]). Every box in the result is
//! page-relative on that image, so a client draws the result's boxes over it
//! as percentages.
//!
//! The image goes with the inputs: retention deletes `stages/` 1 hour after
//! upload (architecture §15.5) and this route never extends that. It answers
//!
//! - `200` with the image's own content type (`image/png` or `image/jpeg`),
//!   `Cache-Control: private, max-age=…` no longer than the time left before
//!   the deletion (at most an hour), and `X-Content-Type-Options: nosniff`;
//! - `410 result_expired` once the page images were deleted (1 hour after
//!   upload, a deleted job, or results past their retention);
//! - `404 not_found` for a page the job does not have, a page with no image
//!   (spreadsheet cells, Office pages, a test key's sample job);
//! - `409 result_not_ready` while intake has not stored the page yet;
//! - `404 job_not_found` for another person's job (never `403`).
//!
//! Same sign-in and scope as `GET /jobs/{id}/result`: a session, or a key
//! with `jobs:read`.

use std::sync::Arc;

use axum::Extension;
use axum::extract::Path;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::NaiveDateTime;
use sqlx::Row;
use wf_foundation::Ctx;

use crate::config::OcrConfig;
use crate::error::{ApiCode, ApiResult, OcrApiError};
use crate::lifecycle::JobRow;
use crate::{api, jobs, store};

/// The longest a browser may keep a page image, even with more retention left.
pub const MAX_CACHE_SECONDS: i64 = 3_600;

/// The content types a stored reference image may be served as.
pub const IMAGE_TYPES: [&str; 2] = ["image/png", "image/jpeg"];

/// The message of `410 result_expired` on this route.
pub const EXPIRED_MESSAGE: &str = "Page images are deleted 1 hour after upload.";

/// The page number in the path: 1 and up, at most the column's range.
fn page_number(raw: &str) -> ApiResult<i32> {
    raw.parse::<i32>()
        .ok()
        .filter(|page| *page >= 1)
        .ok_or_else(|| {
            OcrApiError::invalid("page must be a page number (1 and up).").with("param", "page")
        })
}

/// When the job's page images go: with its inputs (1 hour after upload), or
/// earlier with its results.
pub fn images_expire_at(job: &JobRow) -> NaiveDateTime {
    job.input_expires_at.min(job.retention_expires_at)
}

/// Whether the page images are gone (or due to go) at `at`.
pub fn images_expired(job: &JobRow, at: NaiveDateTime) -> bool {
    job.content_deleted_at.is_some() || job.input_key.is_none() || images_expire_at(job) <= at
}

/// `Cache-Control` for an image served at `at`: private, never past the
/// deletion and never longer than [`MAX_CACHE_SECONDS`].
pub fn cache_control(job: &JobRow, at: NaiveDateTime) -> String {
    let left = (images_expire_at(job) - at).num_seconds();
    format!("private, max-age={}", left.clamp(0, MAX_CACHE_SECONDS))
}

fn expired() -> OcrApiError {
    OcrApiError::new(ApiCode::ResultExpired).message(EXPIRED_MESSAGE)
}

fn no_image(page: i32) -> OcrApiError {
    OcrApiError::new(ApiCode::NotFound).message(format!("Page {page} has no image."))
}

fn storage_busy(error: impl std::fmt::Display) -> OcrApiError {
    OcrApiError::new(ApiCode::EngineBusy).detail(error)
}

pub async fn get(
    ctx: Ctx,
    Extension(config): Extension<Arc<OcrConfig>>,
    Path((id, page)): Path<(String, String)>,
) -> Response {
    api::run(&ctx, async {
        let caller = api::caller(&ctx, &config, false).await?;
        caller.require_scope("jobs:read")?;
        let job = jobs::owned_job(&ctx, &caller, &id).await?;
        let page = page_number(&page)?;
        if job.test_mode {
            return Err(OcrApiError::new(ApiCode::NotFound)
                .message("Test keys return sample results, which have no page images."));
        }
        if job.page_count.is_some_and(|count| i64::from(page) > count) {
            return Err(
                OcrApiError::new(ApiCode::NotFound).message(format!("The job has no page {page}."))
            );
        }
        // The database's clock, as the retention sweeper's.
        let current = job.as_of;
        if images_expired(&job, current) {
            return Err(expired());
        }
        let row = sqlx::query(
            r#"SELECT "outputKey", "outputSha256" FROM "OcrStageCheckpoint"
               WHERE "jobId" = $1 AND "userId" = $2 AND "pageNo" = $3 AND stage = $4
               ORDER BY "createdAt" DESC LIMIT 1"#,
        )
        .bind(&job.id)
        .bind(&job.user_id)
        .bind(page)
        .bind(store::INTAKE_STAGE)
        .fetch_optional(&ctx.state.pool)
        .await?;
        let Some(row) = row else {
            if job.status.terminal() {
                return Err(no_image(page));
            }
            return Err(OcrApiError::new(ApiCode::ResultNotReady)
                .message("This page has not been read in yet.")
                .with("status", job.status.as_str()));
        };
        let (key, sha): (String, Option<String>) = (row.get("outputKey"), row.get("outputSha256"));
        // Only this job's own objects, whatever the row says.
        if !key.starts_with(&store::job_prefix(&job.user_id, &job.id)?) {
            return Err(OcrApiError::internal(
                "an intake checkpoint outside its job",
            ));
        }
        let storage = ctx.state.storage().map_err(storage_busy)?;
        let Some(object) = storage
            .get_object_optional(&key)
            .await
            .map_err(storage_busy)?
        else {
            // Deleted by retention before the job row was updated.
            return Err(expired());
        };
        if sha.is_some_and(|sha| sha != ocr_core::sha256_hex(&object.body)) {
            return Err(OcrApiError::internal(
                "an intake checkpoint failed its checksum",
            ));
        }
        let Some((media_type, image)) =
            store::intake_image(&object.body).map_err(OcrApiError::internal)?
        else {
            return Err(no_image(page));
        };
        let media_type = media_type.trim().to_ascii_lowercase();
        if !IMAGE_TYPES.contains(&media_type.as_str()) || image.is_empty() {
            return Err(no_image(page));
        }
        Ok(image_response(
            image,
            &media_type,
            &cache_control(&job, current),
        ))
    })
    .await
}

fn image_response(bytes: bytes::Bytes, content_type: &str, cache_control: &str) -> Response {
    let mut response = (StatusCode::OK, bytes).into_response();
    let headers = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(content_type) {
        headers.insert(header::CONTENT_TYPE, value);
    }
    if let Ok(value) = HeaderValue::from_str(cache_control) {
        headers.insert(header::CACHE_CONTROL, value);
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("inline"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use serde_json::json;
    use wf_foundation::time::now;

    fn job(created: NaiveDateTime) -> JobRow {
        JobRow {
            id: "ocrjob_a".into(),
            user_id: "u".into(),
            api_key_id: None,
            channel: crate::ledger::Channel::Browser,
            mode: "extract".into(),
            engine: "extract-v1".into(),
            status: crate::lifecycle::JobStatus::Completed,
            test_mode: false,
            quality: "standard".into(),
            options: json!({}),
            input_key: Some("ocr/u/ocrjob_a/input/scan.png".into()),
            input_name: None,
            input_media_type: None,
            input_bytes: 1,
            page_count: Some(1),
            pages_done: 1,
            pages_failed: 0,
            pages_charged: 1,
            pages_free: 0,
            error_code: None,
            webhook_url: None,
            result_key: None,
            input_expires_at: created + Duration::hours(jobs::INPUT_RETENTION_HOURS),
            retention_expires_at: created + Duration::days(jobs::HISTORY_RETENTION_DAYS),
            content_deleted_at: None,
            started_at: None,
            completed_at: None,
            canceled_at: None,
            created_at: created,
            guest_id: None,
            guest_network_key: None,
            ai_model: None,
            as_of: created,
        }
    }

    #[test]
    fn the_image_is_cached_privately_never_past_its_deletion() {
        let created = now();
        let job = job(created);
        assert_eq!(cache_control(&job, created), "private, max-age=3600");
        let late = created + Duration::hours(jobs::INPUT_RETENTION_HOURS) - Duration::seconds(90);
        assert_eq!(cache_control(&job, late), "private, max-age=90");
        assert!(!images_expired(&job, late));
        assert!(images_expired(
            &job,
            created + Duration::hours(jobs::INPUT_RETENTION_HOURS)
        ));
        // Results kept 30 days do not keep the images: they go with the inputs.
        assert_eq!(images_expire_at(&job), job.input_expires_at);
        // Results kept a shorter time take the images with them.
        let mut short = job.clone();
        short.retention_expires_at = created + Duration::minutes(30);
        assert_eq!(images_expire_at(&short), short.retention_expires_at);
        // A deleted job, or inputs already swept, has no images at all.
        let mut deleted = job.clone();
        deleted.content_deleted_at = Some(created);
        assert!(images_expired(&deleted, created));
        let mut swept = job;
        swept.input_key = None;
        assert!(images_expired(&swept, created));
    }

    #[test]
    fn page_numbers_start_at_one() {
        assert_eq!(page_number("1").unwrap(), 1);
        assert_eq!(page_number("250").unwrap(), 250);
        for bad in ["0", "-1", "x", "", "1.5", "99999999999"] {
            assert!(page_number(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_worker_keeps_each_page_image_in_the_intake_checkpoint_this_route_reads() {
        // The worker is another workspace (it depends on this crate, not the
        // reverse): its intake key and the image it stores are pinned here.
        let worker = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../wellfriend-ocr-rs/crates/ocr-worker/src/service/worker.rs"
        ))
        .unwrap();
        let key = &worker[worker.find("fn intake_key(").unwrap()..];
        let key = &key[..key.find("\n}\n").unwrap()];
        assert!(
            key.contains(&format!("\"{}\",", store::INTAKE_STAGE)),
            "{key}"
        );
        assert!(worker.contains("unit.image = image;"));
        assert!(worker.contains("let key = &intake_key(&scope.job_id, unit.page_no);"));
        // It stores the unit in the layout this route reads (the image as its
        // own bytes, `store::intake_image`) and reads both layouts back.
        assert!(worker.contains("wf_ocr::store::encode_intake_unit(unit)"));
        assert!(worker.contains("wf_ocr::store::INTAKE_UNIT_MEDIA_TYPE"));
        assert!(worker.contains("wf_ocr::store::decode_intake_unit(&b)"));
        assert!(include_str!("page_image.rs").contains("store::intake_image(&object.body)"));
        // The retention sweeper deletes the checkpoints with the inputs.
        let sweepers = include_str!("sweepers.rs");
        assert!(sweepers.contains(r#"for part in ["input/", "pages/", "stages/"]"#));
        // A stored image always has one of the served types.
        let core = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../wellfriend-ocr-rs/crates/ocr-core/src/lib.rs"
        ));
        assert!(
            core.contains(
                "/// The page as an encoded image (PNG or JPEG) at reference resolution,"
            )
        );
    }
}
