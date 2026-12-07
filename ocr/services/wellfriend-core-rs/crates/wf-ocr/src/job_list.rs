//! `GET /api/ocr/v1/jobs?cursor=&limit=&q=`: the caller's own jobs, newest
//! first, with keyset pagination (architecture §13.2, §14.1).
//!
//! ```json
//! { "object": "list", "data": [ { "id": "ocrjob_…", "object": "ocr.job", … } ], "next_cursor": "…" }
//! ```
//!
//! The order is (`createdAt`, `id`) descending, and `next_cursor` encodes the
//! last row's pair, so a page never repeats or skips a job while new jobs
//! arrive. The cursor is opaque. `limit` is 1-100 (20 by default). Only the
//! caller's rows are read (`"userId"` = the caller); another person's jobs
//! never appear. Each item is the same job object as `GET /jobs/{id}`, without
//! its per-page failure list.
//!
//! `q` (at most 200 characters) keeps the jobs whose file name contains it,
//! ignoring case (`%` and `_` are matched literally); the cursor of a
//! searched page continues the same search.

use std::sync::Arc;

use axum::Extension;
use axum::extract::Query;
use axum::response::Response;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, NaiveDateTime};
use serde::Deserialize;
use serde_json::{Value, json};
use wf_foundation::Ctx;
use wf_foundation::http::no_store_json;

use crate::config::OcrConfig;
use crate::error::{ApiResult, OcrApiError};
use crate::jobs::job_json;
use crate::{api, lifecycle};

pub const DEFAULT_LIMIT: u32 = 20;
pub const MAX_LIMIT: u32 = 100;
/// The longest name search.
pub const MAX_QUERY_CHARS: usize = 200;

#[derive(Debug, Default, Deserialize)]
pub struct ListQuery {
    pub cursor: Option<String>,
    pub limit: Option<String>,
    pub q: Option<String>,
}

/// The `ILIKE` pattern of a name search (`None` for an empty one): the text
/// with `\`, `%` and `_` escaped, between wildcards.
pub fn name_pattern(raw: Option<&str>) -> ApiResult<Option<String>> {
    let text = raw.map(str::trim).unwrap_or_default();
    if text.is_empty() {
        return Ok(None);
    }
    if text.chars().count() > MAX_QUERY_CHARS {
        return Err(
            OcrApiError::invalid(format!("q is at most {MAX_QUERY_CHARS} characters."))
                .with("param", "q"),
        );
    }
    let mut pattern = String::with_capacity(text.len() + 2);
    pattern.push('%');
    for c in text.chars() {
        if matches!(c, '\\' | '%' | '_') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern.push('%');
    Ok(Some(pattern))
}

/// The cursor after a row: `(createdAt, id)`, opaque to callers.
pub fn encode_cursor(created_at: NaiveDateTime, id: &str) -> String {
    URL_SAFE_NO_PAD.encode(format!("{}|{id}", created_at.and_utc().timestamp_micros()))
}

pub fn decode_cursor(cursor: &str) -> Option<(NaiveDateTime, String)> {
    if cursor.len() > 512 {
        return None;
    }
    let text = String::from_utf8(URL_SAFE_NO_PAD.decode(cursor).ok()?).ok()?;
    let (micros, id) = text.split_once('|')?;
    let at = DateTime::from_timestamp_micros(micros.parse().ok()?)?.naive_utc();
    let id_ok = id.starts_with("ocrjob_")
        && id.len() <= 160
        && id[7..]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    id_ok.then(|| (at, id.to_owned()))
}

fn limit_of(raw: Option<&str>) -> ApiResult<u32> {
    match raw.map(str::trim) {
        None | Some("") => Ok(DEFAULT_LIMIT),
        Some(text) => text
            .parse::<u32>()
            .ok()
            .filter(|n| (1..=MAX_LIMIT).contains(n))
            .ok_or_else(|| {
                OcrApiError::invalid(format!("limit must be 1-{MAX_LIMIT}.")).with("param", "limit")
            }),
    }
}

pub async fn list(
    ctx: Ctx,
    Extension(config): Extension<Arc<OcrConfig>>,
    Query(query): Query<ListQuery>,
) -> Response {
    api::run(&ctx, async {
        let caller = api::caller(&ctx, &config, false).await?;
        caller.require_scope("jobs:read")?;
        let limit = limit_of(query.limit.as_deref())?;
        let name = name_pattern(query.q.as_deref())?;
        let after = match query.cursor.as_deref().filter(|c| !c.is_empty()) {
            None => None,
            Some(cursor) => Some(decode_cursor(cursor).ok_or_else(|| {
                OcrApiError::invalid("cursor is not valid.").with("param", "cursor")
            })?),
        };
        let rows = sqlx::query(&format!(
            // r54 (QF-4155): personal and organisation history never mix:
            // a caller sees the jobs of the tenant it acts in.
            r#"SELECT {} FROM "OcrJob" WHERE "userId" = $1
                 AND ($2::timestamp IS NULL OR ("createdAt", id) < ($2::timestamp, $3::text))
                 AND ($5::text IS NULL OR "inputName" ILIKE $5::text ESCAPE '\')
                 AND (options::jsonb ->> 'organisationId') IS NOT DISTINCT FROM $6::text
               ORDER BY "createdAt" DESC, id DESC LIMIT $4"#,
            lifecycle::job_columns()
        ))
        .bind(&caller.user_id)
        .bind(after.as_ref().map(|(at, _)| *at))
        .bind(after.as_ref().map(|(_, id)| id.as_str()))
        .bind(i64::from(limit) + 1)
        .bind(name)
        .bind(caller.organisation_id.as_deref())
        .fetch_all(&ctx.state.pool)
        .await?;
        let mut jobs: Vec<lifecycle::JobRow> = rows.iter().map(lifecycle::job_row).collect();
        let more = jobs.len() > limit as usize;
        jobs.truncate(limit as usize);
        let next = more
            .then(|| {
                jobs.last()
                    .map(|job| encode_cursor(job.created_at, &job.id))
            })
            .flatten();
        Ok(no_store_json(
            200,
            &json!({
                "object": "list",
                "data": jobs.iter().map(|job| job_json(job, &[])).collect::<Vec<_>>(),
                "next_cursor": next.map_or(Value::Null, Value::String),
            }),
        ))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursors_round_trip_and_garbage_is_refused() {
        let at = DateTime::from_timestamp_micros(1_790_000_000_123_000)
            .unwrap()
            .naive_utc();
        let cursor = encode_cursor(at, "ocrjob_abc-1");
        assert_eq!(
            decode_cursor(&cursor),
            Some((at, "ocrjob_abc-1".to_owned()))
        );
        for bad in [
            "",
            "!!",
            &URL_SAFE_NO_PAD.encode("12|x"),
            &URL_SAFE_NO_PAD.encode("x|ocrjob_a"),
            &URL_SAFE_NO_PAD.encode("1|ocrjob_a b"),
        ] {
            assert_eq!(decode_cursor(bad), None, "{bad}");
        }
        assert_eq!(name_pattern(None).unwrap(), None);
        assert_eq!(name_pattern(Some("  ")).unwrap(), None);
        assert_eq!(
            name_pattern(Some(" Scan ")).unwrap().as_deref(),
            Some("%Scan%")
        );
        assert_eq!(
            name_pattern(Some(r"50%_off\x")).unwrap().as_deref(),
            Some(r"%50\%\_off\\x%")
        );
        assert!(name_pattern(Some(&"x".repeat(201))).is_err());
        assert_eq!(limit_of(None).unwrap(), 20);
        assert_eq!(limit_of(Some("100")).unwrap(), 100);
        for bad in ["0", "101", "x", "-1"] {
            assert!(limit_of(Some(bad)).is_err(), "{bad}");
        }
    }
}
