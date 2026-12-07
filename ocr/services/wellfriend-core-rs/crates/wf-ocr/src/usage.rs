//! `GET /api/ocr/v1/usage`: the page balance by bucket (architecture §13.2),
//! the browser channel's free runs this UTC month (`monthlyAllowance`, §3.8:
//! `{ month, freeRuns, used, remaining, freePageLimit }`, never spent by API
//! keys) and the caller's upload cap (`upload.maxBytes`: 50 MB for a browser
//! session on no developer plan, the API's cap otherwise).
//!
//! A guest (architecture §3.9) gets its own view, with `viewer: "guest"`:
//! `{ object, viewer, monthlyAllowance, upload: { maxBytes }, signUpUrl }`
//! (its free runs left are the fewer of its own and its network's). Everyone
//! else's view says `viewer: "user"`.
//!
//! `GET /api/ocr/v1/usage?by=day&days=30` is the usage chart's read (§14.1
//! item 7): pages used per UTC day over the last `days` days (7-90, 30 by
//! default; today included), from the ledger: the pages committed that day
//! less any REFUND that later reversed them (so a refund lowers the day the
//! page was used, never a later one), split by the channel of the job that
//! used them. Every day of the window is listed, oldest first, with zeros
//! where nothing was used.
//!
//! ```json
//! { "object": "ocr.usage_by_day", "from": "2026-10-02", "to": "2026-10-31",
//!   "days": [{ "date": "2026-10-02", "browser": 12, "api": 0, "total": 12 }, …] }
//! ```

use std::sync::Arc;

use axum::Extension;
use axum::extract::Query;
use axum::response::Response;
use chrono::{Datelike, Duration, NaiveDate};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use wf_foundation::Ctx;
use wf_foundation::http::no_store_json;
use wf_foundation::time::{iso, iso_opt};

use crate::api;
use crate::config::OcrConfig;
use crate::error::{ApiResult, OcrApiError};
use crate::ledger::{Channel, available_for, db as ledger};

pub const DEFAULT_DAYS: i64 = 30;
pub const MIN_DAYS: i64 = 7;
pub const MAX_DAYS: i64 = 90;

#[derive(Debug, Default, Deserialize)]
pub struct UsageQuery {
    pub by: Option<String>,
    pub days: Option<String>,
}

/// `days` of `?by=day`: 7-90, 30 when absent.
pub fn days_of(raw: Option<&str>) -> ApiResult<i64> {
    match raw.map(str::trim) {
        None | Some("") => Ok(DEFAULT_DAYS),
        Some(text) => text
            .parse::<i64>()
            .ok()
            .filter(|n| (MIN_DAYS..=MAX_DAYS).contains(n))
            .ok_or_else(|| {
                OcrApiError::invalid(format!("days must be {MIN_DAYS}-{MAX_DAYS}."))
                    .with("param", "days")
            }),
    }
}

/// Every day from `from` to `to` (inclusive), with the pages each channel
/// used on it (`rows`: day, channel, pages; days outside are ignored).
pub fn day_series(from: NaiveDate, to: NaiveDate, rows: &[(NaiveDate, String, i64)]) -> Vec<Value> {
    let mut out = Vec::new();
    let mut day = from;
    while day <= to {
        let used = |channel: &str| -> i64 {
            rows.iter()
                .filter(|(d, c, _)| *d == day && c == channel)
                .map(|(.., pages)| *pages)
                .sum()
        };
        let (browser, api) = (used("browser"), used("api"));
        out.push(json!({
            "date": day.format("%Y-%m-%d").to_string(),
            "browser": browser,
            "api": api,
            "total": browser + api,
        }));
        day += Duration::days(1);
    }
    out
}

pub async fn get(
    ctx: Ctx,
    Extension(config): Extension<Arc<OcrConfig>>,
    Query(query): Query<UsageQuery>,
) -> Response {
    api::run(&ctx, async {
        let aware = api::caller_or_guest(&ctx, &config, false).await?;
        let caller = aware.caller.clone();
        caller.require_scope("usage:read")?;
        let pool = &ctx.state.pool;
        if let Some((guest_id, network_key)) = caller.guest() {
            if query.by.as_deref().is_some_and(|by| !by.trim().is_empty()) {
                return Err(OcrApiError::new(crate::error::ApiCode::Forbidden).message("Sign in to see your usage by day."));
            }
            if config.credit_billing {
                // QF-3244: a guest has no free OCR run; OCR needs an account's credits.
                return Ok(aware.respond(no_store_json(
                    200,
                    &json!({
                        "object": "ocr.usage",
                        "viewer": "guest",
                        "billing": crate::credits::CREDIT_BILLING,
                        "upload": { "maxBytes": caller.max_upload_bytes(config.limits.max_upload_bytes) },
                        "signUpUrl": wf_foundation::studio_guest::SIGN_UP_URL,
                    }),
                )));
            }
            let allowance = crate::allowance::guest_monthly_allowance(pool, guest_id, network_key).await?;
            return Ok(aware.respond(no_store_json(
                200,
                &json!({
                    "object": "ocr.usage",
                    "viewer": "guest",
                    "monthlyAllowance": allowance.to_json(),
                    "upload": { "maxBytes": caller.max_upload_bytes(config.limits.max_upload_bytes) },
                    "signUpUrl": wf_foundation::studio_guest::SIGN_UP_URL,
                }),
            )));
        }
        match query.by.as_deref().map(str::trim) {
            None | Some("") => {}
            Some("day") => {
                let days = days_of(query.days.as_deref())?;
                // By the page account: entries are indexed on ("accountId",
                // "createdAt"), not on "userId". Days are the database's,
                // the clock the entries are stamped with.
                let (account, today) = ledger::account_at(pool, &caller.user_id)
                    .await
                    .map_err(|error| OcrApiError::internal(format!("usage: {error}")))?;
                let to = today.date();
                let from = to - Duration::days(days - 1);
                let rows = sqlx::query(
                    r#"WITH refunded AS (
                           SELECT "reversesId" AS id, SUM(pages) AS pages FROM "OcrLedgerEntry"
                           WHERE "accountId" = $1 AND type = 'REFUND' AND "createdAt" >= $2 AND "reversesId" IS NOT NULL
                           GROUP BY 1)
                       SELECT day, channel, SUM(pages)::bigint AS pages FROM (
                           SELECT (e."createdAt")::date AS day, COALESCE(j.channel, 'api') AS channel,
                                  SUM(GREATEST(e.pages - COALESCE(r.pages, 0), 0))::bigint AS pages
                           FROM "OcrLedgerEntry" e
                           LEFT JOIN refunded r ON r.id = e.id
                           LEFT JOIN "OcrJob" j ON j.id = e."jobId"
                           WHERE e."accountId" = $1 AND e."createdAt" >= $2 AND e.type = 'COMMIT'
                           GROUP BY 1, 2
                           UNION ALL
                           -- QF-3240: credit-billed jobs hold no OCR pages; their read pages count by day of completion.
                           SELECT ("completedAt")::date, channel, SUM("pagesCharged")::bigint FROM "OcrJob"
                           WHERE "userId" = $3 AND options->>'billing' = 'credits' AND NOT "testMode" AND "completedAt" >= $2
                           GROUP BY 1, 2
                       ) used GROUP BY 1, 2"#,
                )
                .bind(account.as_ref().map(|account| account.id.as_str()))
                .bind(from.and_hms_opt(0, 0, 0).unwrap_or_default())
                .bind(&caller.user_id)
                .fetch_all(pool)
                .await?;
                let rows: Vec<(NaiveDate, String, i64)> = rows
                    .iter()
                    .map(|row| (row.get("day"), row.get("channel"), row.get("pages")))
                    .collect();
                return Ok(no_store_json(
                    200,
                    &json!({
                        "object": "ocr.usage_by_day",
                        "from": from.format("%Y-%m-%d").to_string(),
                        "to": to.format("%Y-%m-%d").to_string(),
                        "days": day_series(from, to, &rows),
                    }),
                ));
            }
            Some(_) => {
                return Err(OcrApiError::invalid("by is \"day\" or absent.").with("param", "by"));
            }
        }
        let internal = |error: crate::ledger::LedgerError| OcrApiError::internal(format!("usage: {error}"));
        // The database's clock: the month and bucket expiries as the ledger
        // and the expiry sweeper see them.
        let (account, current) = ledger::account_at(pool, &caller.user_id).await.map_err(internal)?;
        let buckets = ledger::buckets(pool, &caller.user_id).await.map_err(internal)?;
        let allowance = crate::allowance::monthly_allowance(pool, &caller.user_id).await?;
        let views: Vec<_> = buckets.iter().map(|bucket| bucket.view.clone()).collect();
        let overflow = account.as_ref().is_none_or(|account| account.overflow);
        let month = NaiveDate::from_ymd_opt(current.year(), current.month(), 1).and_then(|day| day.and_hms_opt(0, 0, 0)).unwrap_or(current);
        let used_this_month: i64 = sqlx::query_scalar(
            r#"SELECT (COALESCE((SELECT SUM(CASE type WHEN 'COMMIT' THEN pages WHEN 'REFUND' THEN -pages ELSE 0 END)
                                  FROM "OcrLedgerEntry" WHERE "accountId" = $1 AND "createdAt" >= $2), 0)
                     + COALESCE((SELECT SUM("pagesCharged") FROM "OcrJob"
                                  WHERE "userId" = $3 AND options->>'billing' = 'credits' AND NOT "testMode" AND "completedAt" >= $2), 0))::bigint"#,
        )
        .bind(account.as_ref().map(|account| account.id.as_str()))
        .bind(month)
        .bind(&caller.user_id)
        .fetch_one(pool)
        .await?;
        if config.credit_billing {
            // QF-3244: OCR is billed in plan credits; there is no OCR page
            // balance, page bucket, overflow switch or free run to report.
            return Ok(no_store_json(
                200,
                &json!({
                    "object": "ocr.usage",
                    "viewer": "user",
                    "billing": crate::credits::CREDIT_BILLING,
                    "pages_used_this_month": used_this_month,
                    "upload": { "maxBytes": caller.max_upload_bytes(config.limits.max_upload_bytes) },
                }),
            ));
        }
        Ok(no_store_json(
            200,
            &json!({
                "object": "ocr.usage",
                "viewer": "user",
                "available": {
                    "api": available_for(&views, Channel::Api, overflow, current),
                    "browser": available_for(&views, Channel::Browser, overflow, current),
                },
                "pages_used_this_month": used_this_month,
                "monthlyAllowance": allowance.to_json(),
                "upload": { "maxBytes": caller.max_upload_bytes(config.limits.max_upload_bytes) },
                "overflow": overflow,
                "restricted": account.as_ref().is_some_and(|account| account.restricted),
                "buckets": buckets.iter().map(|bucket| {
                    let view = &bucket.view;
                    json!({
                        "id": view.id,
                        "source": view.source.as_str(),
                        "channel": view.channel.as_str(),
                        "pages_total": view.total,
                        "pages_used": view.used,
                        "pages_reserved": view.reserved,
                        "pages_available": if view.expired { 0 } else { view.available() },
                        "expires_at": iso_opt(view.expires_at),
                        "expired": view.expired || view.expires_at.is_some_and(|at| at <= current),
                        "created_at": iso(view.created_at),
                    })
                }).collect::<Vec<_>>(),
            }),
        ))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_are_bounded_and_every_day_is_listed_oldest_first() {
        assert_eq!(days_of(None).unwrap(), 30);
        assert_eq!(days_of(Some("7")).unwrap(), 7);
        assert_eq!(days_of(Some("90")).unwrap(), 90);
        for bad in ["6", "91", "x", "-1"] {
            assert!(days_of(Some(bad)).is_err(), "{bad}");
        }
        let day = |d: u32| NaiveDate::from_ymd_opt(2026, 10, d).unwrap();
        let rows = vec![
            (day(30), "browser".to_owned(), 5),
            (day(30), "api".to_owned(), 2),
            (day(31), "browser".to_owned(), 1),
            (day(1), "browser".to_owned(), 99),
        ];
        let series = day_series(day(29), day(31), &rows);
        assert_eq!(
            series,
            [
                json!({ "date": "2026-10-29", "browser": 0, "api": 0, "total": 0 }),
                json!({ "date": "2026-10-30", "browser": 5, "api": 2, "total": 7 }),
                json!({ "date": "2026-10-31", "browser": 1, "api": 0, "total": 1 }),
            ]
        );
    }
}
