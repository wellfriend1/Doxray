//! Live monitoring (architecture §7.1, §15.4, §17.4): the model calls the OCR
//! worker records (`OcrModelCall`), each worker's engine status
//! (`OcrEngineStatus`) behind the `degraded` flag of `GET /health`, and the
//! private Admin dashboard's read of the calls per model and per document
//! type, and the check-pass paging alert ([`review_quality`]).
//!
//! Everything here is internal: model keys and costs never reach a user's
//! response. The Admin read is served by `wf-admin` behind the private Admin
//! owner gate (this crate depends on the foundation only, so it has no Admin
//! gate of its own); it calls [`model_stats`] and [`document_type_stats`].

use chrono::{Duration, NaiveDateTime};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};

/// A worker's report counts for this long; an older one (a stopped worker)
/// is ignored, so it never leaves the banner up.
pub const STATUS_FRESH_SECONDS: i64 = 120;
/// How often a running worker reports, at most (and whenever it changes).
pub const STATUS_EVERY_SECONDS: i64 = 30;

/// The paging alert (§17.4, "A 2-point drop in check-pass rate pages the
/// owner"): a model's check-pass rate over the current UTC day at least this
/// far (as a share) below its rate over the [`QUALITY_BASELINE_DAYS`] days
/// before it.
pub const QUALITY_DROP: f64 = 0.02;
/// The trailing baseline the day is compared with.
pub const QUALITY_BASELINE_DAYS: i64 = 7;
/// Fewer extracted documents than this in the day are too few to judge.
pub const QUALITY_MIN_DOCUMENTS: i64 = 50;
/// Fewer extracted documents than this in the baseline are too few to judge.
pub const QUALITY_MIN_BASELINE_DOCUMENTS: i64 = 200;

/// One model call, as the worker records it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelCall {
    pub page_no: Option<i32>,
    pub role: String,
    pub model_key: String,
    pub escalation: i32,
    pub outcome: String,
    pub attempts: i32,
    pub cached: bool,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cached_tokens: i64,
    pub cost_micro_usd: i64,
    pub latency_ms: i64,
    pub doc_type: Option<String>,
    pub document_no: Option<i32>,
    /// The extracted document's outcome, on its (last) extract call.
    pub document: Option<DocumentOutcome>,
}

/// What became of one extracted document (architecture §17.4).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DocumentOutcome {
    pub pages: i32,
    /// Every check passed (after repair).
    pub checks_passed: bool,
    /// A repair call changed a value.
    pub repaired: bool,
    /// The mean confidence of its values (0-1), when it has any.
    pub confidence: Option<f64>,
}

fn clamp_i32(value: i64) -> i32 {
    i32::try_from(value.max(0)).unwrap_or(i32::MAX)
}

/// Rows per INSERT: 22 parameters each, within PostgreSQL's 65,535.
const CALLS_PER_INSERT: usize = 1_000;

/// Writes the calls of one page (or of a job's document step, `page_no`
/// none) for `user_id`'s job, as one multi-row INSERT (a document step with
/// more than [`CALLS_PER_INSERT`] calls writes several in one transaction).
/// Monitoring never fails the work it describes: the caller logs an error
/// and goes on.
///
/// Each row is stamped on the database's clock ([`crate::queue::DB_NOW`]),
/// the one the quality alert's UTC day and the 13-month purge compare it
/// with, whatever the recording worker's clock says.
pub async fn record_calls(
    pool: &PgPool,
    user_id: &str,
    job_id: Option<&str>,
    calls: &[ModelCall],
) -> Result<usize, sqlx::Error> {
    if calls.is_empty() {
        return Ok(0);
    }
    if calls.len() <= CALLS_PER_INSERT {
        insert_calls(user_id, job_id, calls)
            .build()
            .execute(pool)
            .await?;
        return Ok(calls.len());
    }
    let mut tx = pool.begin().await?;
    for chunk in calls.chunks(CALLS_PER_INSERT) {
        insert_calls(user_id, job_id, chunk)
            .build()
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(calls.len())
}

fn insert_calls<'a>(
    user_id: &'a str,
    job_id: Option<&'a str>,
    calls: &'a [ModelCall],
) -> sqlx::QueryBuilder<'a, sqlx::Postgres> {
    let mut insert = sqlx::QueryBuilder::new(
        r#"INSERT INTO "OcrModelCall" (id, "userId", "jobId", "pageNo", role, "modelKey", escalation, outcome, attempts,
             cached, "inputTokens", "outputTokens", "cachedTokens", "costMicroUsd", "latencyMs", "docType", "documentNo",
             "documentPages", "checksPassed", repaired, confidence, "createdAt") "#,
    );
    insert.push_values(calls, |mut row, call| {
        let document = call.document.as_ref();
        row.push_bind(format!("ocrcall_{}", wf_foundation::ids::row_id()))
            .push_bind(user_id)
            .push_bind(job_id)
            .push_bind(call.page_no)
            .push_bind(&call.role)
            .push_bind(&call.model_key)
            .push_bind(call.escalation.max(0))
            .push_bind(&call.outcome)
            .push_bind(call.attempts.max(0))
            .push_bind(call.cached)
            .push_bind(clamp_i32(call.input_tokens))
            .push_bind(clamp_i32(call.output_tokens))
            .push_bind(clamp_i32(call.cached_tokens))
            .push_bind(call.cost_micro_usd.max(0))
            .push_bind(clamp_i32(call.latency_ms))
            .push_bind(&call.doc_type)
            .push_bind(call.document_no)
            .push_bind(document.map(|d| d.pages))
            .push_bind(document.map(|d| d.checks_passed))
            .push_bind(document.map(|d| d.repaired))
            .push_bind(
                document
                    .and_then(|d| d.confidence)
                    .map(|c| c.clamp(0.0, 1.0)),
            )
            .push(crate::queue::DB_NOW);
    });
    insert
}

/// A worker's engine status: degraded while `open_circuits` > 0 or leasing is
/// `paused` after a provider outage. Reported on the database's clock
/// ([`crate::queue::DB_NOW`]), the one [`engine_degraded`] reads it on: a
/// worker seconds off would otherwise look stale (or fresh) to `/health`.
pub async fn report_engine_status(
    pool: &PgPool,
    worker_id: &str,
    open_circuits: usize,
    paused: bool,
) -> Result<(), sqlx::Error> {
    let degraded = open_circuits > 0 || paused;
    sqlx::query(&format!(
        r#"INSERT INTO "OcrEngineStatus" ("workerId", degraded, "openCircuits", paused, "reportedAt")
           VALUES ($1, $2, $3, $4, {})
           ON CONFLICT ("workerId") DO UPDATE SET degraded = EXCLUDED.degraded, "openCircuits" = EXCLUDED."openCircuits",
             paused = EXCLUDED.paused, "reportedAt" = EXCLUDED."reportedAt""#,
        crate::queue::DB_NOW
    ))
    .bind(worker_id)
    .bind(degraded)
    .bind(i32::try_from(open_circuits).unwrap_or(i32::MAX))
    .bind(paused)
    .execute(pool)
    .await?;
    Ok(())
}

/// Reported within [`STATUS_FRESH_SECONDS`] on the database's clock.
fn fresh_report() -> String {
    format!(
        r#""reportedAt" > {} - make_interval(secs => {STATUS_FRESH_SECONDS})"#,
        crate::queue::DB_NOW
    )
}

/// Whether any worker reported a degraded engine within
/// [`STATUS_FRESH_SECONDS`] (on the database's clock, as reports are
/// stamped).
pub async fn engine_degraded(pool: &PgPool) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(&format!(
        r#"SELECT EXISTS (SELECT 1 FROM "OcrEngineStatus" WHERE degraded AND {})"#,
        fresh_report()
    ))
    .fetch_one(pool)
    .await
}

/// A rate as a share of `of` (none for an empty group).
fn share(part: i64, of: i64) -> Value {
    if of > 0 {
        json!(part as f64 / of as f64)
    } else {
        Value::Null
    }
}

fn number(row: &sqlx::postgres::PgRow, column: &str) -> i64 {
    row.try_get::<Option<i64>, _>(column)
        .ok()
        .flatten()
        .unwrap_or(0)
}

fn float(row: &sqlx::postgres::PgRow, column: &str) -> Option<f64> {
    row.try_get::<Option<f64>, _>(column).ok().flatten()
}

/// The figures of one group of calls (a model, or a document type), §17.4:
/// check-pass, repair, fallback and refusal rates, average confidence and
/// cost per page.
fn group_json(row: &sqlx::postgres::PgRow, key: &str, value: &str) -> Value {
    let calls = number(row, "calls");
    let documents = number(row, "documents");
    let pages = number(row, "pages");
    let cost = number(row, "cost");
    json!({
        key: value,
        "calls": calls,
        "documents": documents,
        "pages": pages,
        "check_pass_rate": share(number(row, "checks_passed"), documents),
        "repair_rate": share(number(row, "repaired"), documents),
        "fallback_rate": share(number(row, "fallbacks"), calls),
        "refusal_rate": share(number(row, "refusals"), calls),
        "failure_rate": share(number(row, "failures"), calls),
        "average_confidence": float(row, "confidence"),
        "cost_micro_usd": cost,
        "cost_per_page_micro_usd": if pages > 0 { json!(cost / pages) } else { Value::Null },
        "average_latency_ms": float(row, "latency"),
    })
}

const GROUP_FIGURES: &str = r#"COUNT(*)::bigint AS calls,
       COUNT(*) FILTER (WHERE "checksPassed" IS NOT NULL)::bigint AS documents,
       COUNT(*) FILTER (WHERE "checksPassed")::bigint AS checks_passed,
       COUNT(*) FILTER (WHERE repaired)::bigint AS repaired,
       COUNT(*) FILTER (WHERE escalation > 0)::bigint AS fallbacks,
       COUNT(*) FILTER (WHERE outcome = 'refused')::bigint AS refusals,
       COUNT(*) FILTER (WHERE outcome NOT IN ('ok', 'refused', 'truncated'))::bigint AS failures,
       AVG(confidence)::float8 AS confidence,
       SUM("costMicroUsd")::bigint AS cost,
       AVG("latencyMs") FILTER (WHERE NOT cached)::float8 AS latency"#;

/// Per model since `since`: every call on it. `pages` counts the distinct
/// pages it read (page calls) plus the pages of the documents it extracted.
pub async fn model_stats(pool: &PgPool, since: NaiveDateTime) -> Result<Vec<Value>, sqlx::Error> {
    let rows = sqlx::query(&format!(
        r#"SELECT "modelKey" AS key, {GROUP_FIGURES},
                  (COUNT(DISTINCT ("jobId", "pageNo")) FILTER (WHERE "pageNo" IS NOT NULL)
                   + COALESCE(SUM("documentPages"), 0))::bigint AS pages
           FROM "OcrModelCall" WHERE "createdAt" >= $1
           GROUP BY "modelKey" ORDER BY SUM("costMicroUsd") DESC, "modelKey""#
    ))
    .bind(since)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|row| group_json(row, "model", &row.get::<String, _>("key")))
        .collect())
}

/// Per document type since `since`: the Extract calls made for documents of
/// that type; `pages` is the documents' pages.
pub async fn document_type_stats(
    pool: &PgPool,
    since: NaiveDateTime,
) -> Result<Vec<Value>, sqlx::Error> {
    let rows = sqlx::query(&format!(
        r#"SELECT "docType" AS key, {GROUP_FIGURES}, COALESCE(SUM("documentPages"), 0)::bigint AS pages
           FROM "OcrModelCall" WHERE "createdAt" >= $1 AND "docType" IS NOT NULL
           GROUP BY "docType" ORDER BY COUNT(*) DESC, "docType""#
    ))
    .bind(since)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|row| group_json(row, "document_type", &row.get::<String, _>("key")))
        .collect())
}

/// The Admin dashboard's whole read: the window (days back from `now`), both
/// groupings, and the engine status of each worker that reported in the
/// last [`STATUS_FRESH_SECONDS`] (on the database's clock).
pub async fn dashboard(pool: &PgPool, days: i64, now: NaiveDateTime) -> Result<Value, sqlx::Error> {
    let since = now - Duration::days(days);
    let models = model_stats(pool, since).await?;
    let types = document_type_stats(pool, since).await?;
    let degraded = engine_degraded(pool).await?;
    let quality_alerts = recent_quality_alerts(pool, since).await?;
    let workers = sqlx::query(&format!(
        r#"SELECT "workerId", degraded, "openCircuits", paused, "reportedAt" FROM "OcrEngineStatus"
           WHERE {} ORDER BY "workerId""#,
        fresh_report()
    ))
    .fetch_all(pool)
    .await?;
    Ok(json!({
        "days": days,
        "since": wf_foundation::time::iso(since),
        "degraded": degraded,
        "workers": workers.iter().map(|row| json!({
            "worker_id": row.get::<String, _>("workerId"),
            "degraded": row.get::<bool, _>("degraded"),
            "open_circuits": row.get::<i32, _>("openCircuits"),
            "paused": row.get::<bool, _>("paused"),
            "reported_at": wf_foundation::time::iso(row.get::<NaiveDateTime, _>("reportedAt")),
        })).collect::<Vec<_>>(),
        "models": models,
        "document_types": types,
        "quality_alerts": quality_alerts,
    }))
}

/// One model the quality alert paged for.
#[derive(Clone, Debug, PartialEq)]
pub struct QualityAlert {
    pub model_key: String,
    /// The start of the alert window (the UTC day).
    pub window_start: NaiveDateTime,
    pub check_pass_rate: f64,
    pub baseline_rate: f64,
    pub documents: i64,
    pub baseline_documents: i64,
}

/// Whether a day's rate is a paging drop against its baseline.
pub fn quality_dropped(rate: f64, baseline: f64) -> bool {
    // A small tolerance so an exact two-point drop pages despite rounding.
    baseline - rate >= QUALITY_DROP - 1e-9
}

/// The check-pass paging alert (§17.4), one bounded pass a sweeper runs:
/// for each model with at least [`QUALITY_MIN_DOCUMENTS`] extracted
/// documents in the current UTC day and [`QUALITY_MIN_BASELINE_DOCUMENTS`]
/// in the [`QUALITY_BASELINE_DAYS`] days before it, a check-pass rate
/// [`QUALITY_DROP`] or more below the baseline's is logged as an
/// `ocr_quality_alert` error for the on-call alert, once per model per day
/// (`OcrQualityAlert`). Nothing else changes: routing a model away is the
/// owner's decision in the route editor. Safe to run on every sweep.
pub async fn review_quality(
    pool: &PgPool,
    now: NaiveDateTime,
) -> Result<Vec<QualityAlert>, sqlx::Error> {
    let window_start = now.date().and_time(chrono::NaiveTime::MIN);
    let baseline_start = window_start - Duration::days(QUALITY_BASELINE_DAYS);
    let rows = sqlx::query(
        r#"WITH day AS (
             SELECT "modelKey", COUNT(*) FILTER (WHERE "checksPassed" IS NOT NULL)::bigint AS documents,
                    COUNT(*) FILTER (WHERE "checksPassed")::bigint AS passed
             FROM "OcrModelCall" WHERE "createdAt" >= $1 AND "createdAt" <= $2 GROUP BY "modelKey"),
           baseline AS (
             SELECT "modelKey", COUNT(*) FILTER (WHERE "checksPassed" IS NOT NULL)::bigint AS documents,
                    COUNT(*) FILTER (WHERE "checksPassed")::bigint AS passed
             FROM "OcrModelCall" WHERE "createdAt" >= $3 AND "createdAt" < $1 GROUP BY "modelKey")
           SELECT d."modelKey", d.documents, d.passed, b.documents AS baseline_documents, b.passed AS baseline_passed
           FROM day d JOIN baseline b ON b."modelKey" = d."modelKey"
           WHERE d.documents >= $4 AND b.documents >= $5
             AND NOT EXISTS (SELECT 1 FROM "OcrQualityAlert" a WHERE a."modelKey" = d."modelKey" AND a."windowStart" = $1)
           ORDER BY d."modelKey""#,
    )
    .bind(window_start)
    .bind(now)
    .bind(baseline_start)
    .bind(QUALITY_MIN_DOCUMENTS)
    .bind(QUALITY_MIN_BASELINE_DOCUMENTS)
    .fetch_all(pool)
    .await?;
    let mut alerts = Vec::new();
    for row in &rows {
        let documents: i64 = row.get("documents");
        let baseline_documents: i64 = row.get("baseline_documents");
        let rate = row.get::<i64, _>("passed") as f64 / documents as f64;
        let baseline = row.get::<i64, _>("baseline_passed") as f64 / baseline_documents as f64;
        if !quality_dropped(rate, baseline) {
            continue;
        }
        let alert = QualityAlert {
            model_key: row.get("modelKey"),
            window_start,
            check_pass_rate: rate,
            baseline_rate: baseline,
            documents,
            baseline_documents,
        };
        let inserted = sqlx::query(
            r#"INSERT INTO "OcrQualityAlert" (id, "modelKey", "windowStart", "checkPassRate", "baselineRate", documents,
                 "baselineDocuments", "createdAt")
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8) ON CONFLICT ("modelKey", "windowStart") DO NOTHING"#,
        )
        .bind(format!("ocrqa_{}", wf_foundation::ids::row_id()))
        .bind(&alert.model_key)
        .bind(window_start)
        .bind(rate)
        .bind(baseline)
        .bind(clamp_i32(documents))
        .bind(clamp_i32(baseline_documents))
        .bind(now)
        .execute(pool)
        .await?
        .rows_affected()
            == 1;
        if inserted {
            tracing::error!(
                target: "ocr_quality_alert",
                model = %alert.model_key,
                check_pass_rate = alert.check_pass_rate,
                baseline_rate = alert.baseline_rate,
                documents = alert.documents,
                baseline_documents = alert.baseline_documents,
                window_start = %wf_foundation::time::iso(window_start),
                "OCR check-pass rate dropped {:.1} points against the trailing {QUALITY_BASELINE_DAYS}-day baseline",
                (alert.baseline_rate - alert.check_pass_rate) * 100.0
            );
            alerts.push(alert);
        }
    }
    Ok(alerts)
}

/// The quality alerts of the last `days` days, newest first (the Admin page).
pub async fn recent_quality_alerts(
    pool: &PgPool,
    since: NaiveDateTime,
) -> Result<Vec<Value>, sqlx::Error> {
    let rows = sqlx::query(
        r#"SELECT "modelKey", "windowStart", "checkPassRate", "baselineRate", documents, "baselineDocuments", "createdAt"
           FROM "OcrQualityAlert" WHERE "createdAt" >= $1 ORDER BY "createdAt" DESC, "modelKey" LIMIT 100"#,
    )
    .bind(since)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|row| {
            json!({
                "model": row.get::<String, _>("modelKey"),
                "window_start": wf_foundation::time::iso(row.get::<NaiveDateTime, _>("windowStart")),
                "check_pass_rate": row.get::<f64, _>("checkPassRate"),
                "baseline_rate": row.get::<f64, _>("baselineRate"),
                "documents": row.get::<i32, _>("documents"),
                "baseline_documents": row.get::<i32, _>("baselineDocuments"),
                "paged_at": wf_foundation::time::iso(row.get::<NaiveDateTime, _>("createdAt")),
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_two_point_drop_pages_and_less_does_not() {
        assert!(quality_dropped(0.93, 0.95));
        assert!(quality_dropped(0.90, 0.95));
        assert!(!quality_dropped(0.931, 0.95));
        assert!(!quality_dropped(0.97, 0.95));
    }
}
