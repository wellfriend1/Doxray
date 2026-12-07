//! One OCR engine for every surface (r52, QF-3760).
//!
//! The `ocr-pdf` document operation (`POST /api/v2/document-operations`,
//! Studio and the public `/tools/ocr` workspace, tool embeds, MCP's
//! `document_process`, the SDKs and chains) and the website job route
//! (`POST /api/tools/ocr-pdf/jobs`, [`crate::website`]) run on the OCR
//! service the dashboard OCR uses (`/api/ocr/v1`): an `OcrJob` with the same
//! options, admitted by the same rules (the option grammar of
//! [`crate::options::parse`], saved templates through
//! [`crate::templates::apply`], registered webhooks, the file password sealed
//! for intake) and billed the same way: `options.billing = "credits"`, so the
//! OCR worker charges the shared OCR price once, for the pages it delivered
//! ([`crate::credits::charge_job`]). There is no second OCR engine.
//!
//! This module maps the operation's camelCase parameters onto the OCR options
//! (one function, used by both the platform bridge and the website route) and
//! names the stored objects of each output format. It touches OCR tables
//! only (`tests/isolation.rs`).

use serde_json::{Map, Value, json};
use sqlx::PgPool;
use wf_foundation::envelope::EnvelopeKeyService;

use crate::error::OcrApiError;
use crate::options::{self, Admission, JobOptions, Mode};
use crate::{secrets, store};

/// Every parameter of the `ocr-pdf` operation the bridge reads (the adapter
/// in `processing-adapters.json` accepts exactly these plus `outputName`,
/// `engine` and `fallback`, which are kept for older callers).
pub const OPERATION_PARAMETERS: [&str; 15] = [
    "mode",
    "languages",
    "outputMode",
    "outputs",
    "features",
    "quality",
    "pageRange",
    "templateId",
    "queries",
    "schema",
    "shaping",
    "password",
    "saveHistory",
    "webhookUrl",
    "priority",
];

/// Every `outputMode` (and `outputs` entry) of the operation, with the OCR
/// format it names, the file extension and the media type of the stored
/// result. The first five are the operation's original modes.
pub const OUTPUT_MODES: [(&str, &str, &str, &str); 12] = [
    ("searchable-pdf", "searchable_pdf", "pdf", "application/pdf"),
    ("text", "txt", "txt", "text/plain"),
    ("markdown", "markdown", "md", "text/markdown"),
    ("json", "json", "json", "application/json"),
    (
        "docx",
        "docx",
        "docx",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    ),
    ("html", "html", "html", "text/html"),
    (
        "xlsx",
        "xlsx",
        "xlsx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    ),
    ("csv", "csv", "csv", "text/csv"),
    ("hocr", "hocr", "hocr.html", "text/html"),
    ("alto", "alto", "alto.xml", "application/xml"),
    ("block-json", "textract_json", "textract.json", "application/json"),
    ("annotation-json", "vision_json", "vision.json", "application/json"),
];

/// The features a caller can pick (`queries` is added by itself when
/// questions are sent), and the operation's default: text and layout, as
/// the operation always read.
pub const FEATURES: [&str; 5] = ["text", "layout", "tables", "forms", "signatures"];
pub const DEFAULT_FEATURES: [&str; 2] = ["text", "layout"];

/// A refused parameter, in the operation's own names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BridgeError {
    /// The operation parameter at fault, when there is one.
    pub param: Option<String>,
    /// `invalid` (the request), `not_found` (a template), `not_ready` (a
    /// template still being built), `unavailable` (secure storage).
    pub kind: &'static str,
    pub message: String,
}

impl BridgeError {
    fn invalid(param: &str, message: impl Into<String>) -> Self {
        BridgeError { param: Some(param.to_owned()), kind: "invalid", message: message.into() }
    }

    /// The reason in one sentence that names the parameter.
    pub fn sentence(&self) -> String {
        match &self.param {
            Some(param) if !self.message.contains(param.as_str()) => format!("{param}: {}", self.message),
            _ => self.message.clone(),
        }
    }
}

/// The operation's parameter for an OCR option name.
fn operation_param(ocr: &str) -> &str {
    match ocr {
        "pages" => "pageRange",
        "template_id" => "templateId",
        "webhook_url" => "webhookUrl",
        "save_history" => "saveHistory",
        "batch" => "priority",
        other => other,
    }
}

fn from_ocr(error: &OcrApiError) -> BridgeError {
    let param = error.extra.get("param").and_then(Value::as_str).map(|param| operation_param(param).to_owned());
    let kind = match error.code.as_str() {
        "not_found" | "job_not_found" => "not_found",
        "result_not_ready" => "not_ready",
        "engine_busy" => "unavailable",
        _ => "invalid",
    };
    BridgeError { param, kind, message: error.message.clone() }
}

/// The OCR format of an `outputMode` or `outputs` entry: an operation mode
/// (`searchable-pdf`) or the OCR format's own name (`searchable_pdf`).
pub fn ocr_format(name: &str) -> Option<&'static str> {
    let name = name.trim();
    OUTPUT_MODES
        .iter()
        .find(|(mode, format, _, _)| *mode == name || *format == name)
        .map(|(_, format, _, _)| *format)
}

/// The extension and media type of the operation's stored result for an OCR
/// format.
pub fn format_file(format: &str) -> (&'static str, &'static str) {
    OUTPUT_MODES
        .iter()
        .find(|(_, candidate, _, _)| *candidate == format)
        .map_or(("pdf", "application/pdf"), |(_, _, extension, mime)| (*extension, *mime))
}

/// The `outputMode` of an OCR format (the operation's name for it).
pub fn output_mode(format: &str) -> &'static str {
    OUTPUT_MODES
        .iter()
        .find(|(_, candidate, _, _)| *candidate == format)
        .map_or("searchable-pdf", |(mode, _, _, _)| *mode)
}

/// What the operation asks the OCR service for.
#[derive(Clone, Debug, PartialEq)]
pub struct OperationRequest {
    /// The checked OCR options (no password), primary format first in
    /// `outputs`.
    pub admission: Admission,
    /// The OCR format of the operation's result document (`outputMode`).
    pub primary: &'static str,
}

impl OperationRequest {
    /// Every format, the result's first.
    pub fn formats(&self) -> &[String] {
        &self.admission.options.outputs
    }
}

fn text<'a>(params: &'a Map<String, Value>, name: &str) -> Option<&'a str> {
    params.get(name).and_then(Value::as_str).map(str::trim).filter(|value| !value.is_empty())
}

fn flag(params: &Map<String, Value>, name: &str) -> Result<Option<bool>, BridgeError> {
    match params.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(on)) => Ok(Some(*on)),
        Some(Value::String(text)) => match text.trim().to_ascii_lowercase().as_str() {
            "" => Ok(None),
            "true" | "1" | "yes" | "on" => Ok(Some(true)),
            "false" | "0" | "no" | "off" => Ok(Some(false)),
            _ => Err(BridgeError::invalid(name, format!("{name} must be true or false."))),
        },
        Some(_) => Err(BridgeError::invalid(name, format!("{name} must be true or false."))),
    }
}

fn list(value: Option<&str>) -> Vec<String> {
    value
        .map(|text| {
            text.split([',', '\n'])
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// A JSON object parameter: an object, or a string holding one.
fn object(params: &Map<String, Value>, name: &str) -> Result<Option<Value>, BridgeError> {
    match params.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(map)) => Ok(Some(Value::Object(map.clone()))),
        Some(Value::String(text)) if text.trim().is_empty() => Ok(None),
        Some(Value::String(text)) => match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(map)) => Ok(Some(Value::Object(map))),
            _ => Err(BridgeError::invalid(name, format!("{name} must be a JSON object."))),
        },
        Some(_) => Err(BridgeError::invalid(name, format!("{name} must be a JSON object."))),
    }
}

/// The OCR options of an `ocr-pdf` operation, checked by the OCR option
/// rules exactly as the dashboard's `POST /api/ocr/v1/jobs` checks them.
///
/// * `mode`: `read` (default) or `extract`;
/// * `outputMode`: the result document's format (default `searchable-pdf`);
///   `outputs`: further formats, comma-separated (each a mode name or an OCR
///   format name);
/// * `features`: comma-separated (default text and layout); `queries` (one
///   question per line) adds the queries feature;
/// * `languages`: comma-separated codes; empty or `auto` detects them;
/// * `pageRange`: page numbers and ranges (odd, even and last are turned
///   into numbers at admission);
/// * `templateId`, `schema`, `shaping`: Extract only, as on the dashboard;
/// * `password`, `saveHistory`, `webhookUrl`; `priority: batch` is the
///   batch path.
pub fn operation_options(params: &Map<String, Value>) -> Result<OperationRequest, BridgeError> {
    let primary_name = text(params, "outputMode").unwrap_or("searchable-pdf");
    let Some(primary) = ocr_format(primary_name) else {
        return Err(BridgeError::invalid(
            "outputMode",
            format!(
                "outputMode must be one of {}.",
                OUTPUT_MODES.iter().map(|(mode, _, _, _)| *mode).collect::<Vec<_>>().join(", ")
            ),
        ));
    };
    let mut outputs = vec![primary.to_owned()];
    for name in list(text(params, "outputs")) {
        let format = ocr_format(&name).ok_or_else(|| {
            BridgeError::invalid("outputs", format!("{name:?} is not an output format."))
        })?;
        if !outputs.iter().any(|seen| seen == format) {
            outputs.push(format.to_owned());
        }
    }
    let mut features = list(text(params, "features"));
    if let Some(bad) = features.iter().find(|feature| !FEATURES.contains(&feature.as_str())) {
        return Err(BridgeError::invalid(
            "features",
            format!("{bad:?} is not a feature; use {}.", FEATURES.join(", ")),
        ));
    }
    if features.is_empty() {
        features = DEFAULT_FEATURES.iter().map(|feature| (*feature).to_owned()).collect();
    }
    features.dedup();
    let queries: Vec<String> = text(params, "queries")
        .map(|text| text.lines().map(str::trim).filter(|line| !line.is_empty()).map(str::to_owned).collect())
        .unwrap_or_default();
    if !queries.is_empty() {
        features.push("queries".to_owned());
    }
    let languages: Vec<String> = match text(params, "languages") {
        None => Vec::new(),
        Some(value) if value.eq_ignore_ascii_case("auto") => Vec::new(),
        Some(value) => list(Some(value)),
    };
    let mode = text(params, "mode").unwrap_or("read");
    let batch = match text(params, "priority") {
        None | Some("standard") => false,
        Some("batch") => true,
        Some(_) => return Err(BridgeError::invalid("priority", "priority must be standard or batch.")),
    };
    let mut ocr = json!({
        "mode": mode,
        "features": features,
        "outputs": outputs,
        "quality": text(params, "quality").unwrap_or("standard"),
        "languages": languages,
        "save_history": flag(params, "saveHistory")?.unwrap_or(false),
    });
    if batch {
        ocr["batch"] = Value::Bool(true);
    }
    if let Some(pages) = text(params, "pageRange") {
        ocr["pages"] = Value::from(pages);
    }
    if let Some(template) = text(params, "templateId") {
        ocr["template_id"] = Value::from(template);
    }
    if !queries.is_empty() {
        ocr["queries"] = Value::from(queries);
    }
    if let Some(schema) = object(params, "schema")? {
        ocr["schema"] = schema;
    }
    if let Some(shaping) = object(params, "shaping")? {
        ocr["shaping"] = shaping;
    }
    if let Some(hook) = text(params, "webhookUrl") {
        ocr["webhook_url"] = Value::from(hook);
    }
    if let Some(password) = params.get("password").and_then(Value::as_str).filter(|value| !value.is_empty()) {
        ocr["password"] = Value::from(password);
    }
    let admission = options::parse(&ocr).map_err(|error| from_ocr(&error))?;
    Ok(OperationRequest { admission, primary })
}

/// [`operation_options`] plus the account checks the dashboard makes at
/// admission: the template is the caller's own and ready for Extract, and a
/// webhook is a registered, active endpoint. Nothing is written.
pub async fn check(pool: &PgPool, user_id: &str, params: &Map<String, Value>) -> Result<OperationRequest, BridgeError> {
    // QF-6400: an operation is refused while Admin has OCR switched off;
    // the platform pins the model when it starts the job.
    crate::ai_models::check_ocr_on(pool).await.map_err(|error| BridgeError {
        param: None,
        kind: "unavailable",
        message: error.message,
    })?;
    let mut request = operation_options(params)?;
    account_checks(pool, user_id, &mut request.admission.options).await?;
    Ok(request)
}

async fn account_checks(pool: &PgPool, user_id: &str, options: &mut JobOptions) -> Result<(), BridgeError> {
    if let Some(hook) = options.webhook_url.clone() {
        let registered: Option<String> = sqlx::query_scalar(
            r#"SELECT id FROM "OcrWebhookEndpoint" WHERE "userId" = $1 AND url = $2 AND status = 'active' AND "deletedAt" IS NULL LIMIT 1"#,
        )
        .bind(user_id)
        .bind(&hook)
        .fetch_optional(pool)
        .await
        .map_err(|_| BridgeError { param: Some("webhookUrl".into()), kind: "unavailable", message: "The webhook could not be checked; retry.".into() })?;
        if registered.is_none() {
            return Err(BridgeError::invalid(
                "webhookUrl",
                "webhookUrl must be an OCR webhook endpoint registered on your account (Dashboard, OCR, Webhooks).",
            ));
        }
    }
    if let Some(template) = options.template_id.clone() {
        crate::templates::apply(pool, user_id, &template, options).await.map_err(|error| from_ocr(&error))?;
    }
    Ok(())
}

/// An OCR job ready to be written: its stored options (the template applied,
/// `billing = "credits"`), the intake payload (with the sealed password) and
/// how long its result is kept.
#[derive(Clone, Debug)]
pub struct Prepared {
    pub options: Value,
    pub payload: Value,
    pub mode: Mode,
    pub quality: &'static str,
    pub webhook_url: Option<String>,
    pub retention_hours: i64,
    pub primary: &'static str,
    pub formats: Vec<String>,
}

/// Prepares the OCR job `job_id` for `user_id` from the operation's
/// parameters: the dashboard's admission rules, the password sealed for this
/// job only, and credit billing (QF-3760: charged once, by the OCR worker,
/// for the pages delivered, exactly as a dashboard job).
pub async fn prepare(
    pool: &PgPool,
    key_service: Option<&dyn EnvelopeKeyService>,
    user_id: &str,
    job_id: &str,
    params: &Map<String, Value>,
    max_pages: u32,
) -> Result<Prepared, BridgeError> {
    let mut request = operation_options(params)?;
    account_checks(pool, user_id, &mut request.admission.options).await?;
    let job = &request.admission.options;
    let mut stored = serde_json::to_value(job).map_err(|error| BridgeError { param: None, kind: "invalid", message: error.to_string() })?;
    stored["billing"] = Value::from(crate::credits::CREDIT_BILLING);
    let mut payload = json!({ "maxPages": max_pages, "sync": false });
    if let Some(password) = &request.admission.password {
        let sealed = secrets::seal(key_service, &secrets::context("file-password", user_id, job_id), password.as_bytes())
            .await
            .map_err(|error| BridgeError { param: Some("password".into()), kind: "unavailable", message: error.message.clone() })?;
        payload["password"] = sealed.to_json();
    }
    let retention_hours = if job.save_history {
        crate::jobs::HISTORY_RETENTION_DAYS * 24
    } else {
        crate::jobs::RESULT_RETENTION_HOURS
    };
    Ok(Prepared {
        options: stored,
        payload,
        mode: job.mode,
        quality: job.quality.as_str(),
        webhook_url: job.webhook_url.clone(),
        retention_hours,
        primary: request.primary,
        formats: job.outputs.clone(),
    })
}

/// Where a finished job's file of `format` is kept, in the order to look for
/// it. `json` is the job's result document itself; `txt` is the rendered
/// text, else the document's text ([`text_from_document`]).
pub fn output_keys(user_id: &str, job_id: &str, format: &str) -> Vec<(String, &'static str, &'static str)> {
    store::output_candidates(user_id, job_id, format).unwrap_or_default()
}

/// The text of a stored result document (pages in reading order, separated
/// by a form feed), as `GET /result?format=txt` answers a job without a
/// rendered TXT.
pub fn text_from_document(bytes: &[u8]) -> Option<String> {
    let document: ocr_core::OcrDocument = serde_json::from_slice(bytes).ok()?;
    Some(crate::jobs::document_text(&document))
}

/// The operation's failure for a failed OCR job: a registered error code and
/// a sentence that says what happened and that nothing was charged.
pub fn failure(code: Option<&str>, password_sent: bool) -> (&'static str, &'static str) {
    match code.unwrap_or("internal_error") {
        "unsupported_file_type" | "archive_rejected" => (
            "UNSUPPORTED_FILE_TYPE",
            "OCR reads PDFs, images, Office files, CSV, e-mails and ZIPs of them; this file is another type. Nothing was charged.",
        ),
        "file_too_large" => ("FILE_TOO_LARGE", "The file is larger than OCR reads in one job. Nothing was charged."),
        "image_too_large" => ("IMAGE_TOO_LARGE", "An image in the file is larger than OCR reads. Nothing was charged."),
        "too_many_pages" => (
            "PAGE_LIMIT_EXCEEDED",
            "The file has more pages than one OCR job reads; choose fewer pages or split it. Nothing was charged.",
        ),
        "file_encrypted" if password_sent => (
            "INCORRECT_PASSWORD",
            "The password did not open the PDF. Check it and run OCR again. Nothing was charged.",
        ),
        "file_encrypted" => (
            "DOCUMENT_PASSWORD_REQUIRED",
            "The PDF is locked with a password. Type its password in the PDF password option and run OCR again. Nothing was charged.",
        ),
        "file_corrupt" => ("INVALID_PDF", "The file is damaged and could not be opened. Nothing was charged."),
        "content_refused" => (
            "AI_PROVIDER_REFUSED",
            "OCR declined to read this file. Nothing was charged.",
        ),
        "engine_unavailable" => (
            "OCR_ENGINE_UNAVAILABLE",
            "OCR is unavailable right now. Try again in a few minutes. Nothing was charged.",
        ),
        "engine_timeout" => (
            "EXECUTION_TIMEOUT",
            "OCR took too long on this file. Try again, or choose fewer pages. Nothing was charged.",
        ),
        "engine_output_invalid" => (
            "AI_OUTPUT_INVALID",
            "OCR returned an unusable result. Try again. Nothing was charged.",
        ),
        "cost_limit_reached" => (
            "AI_COST_LIMIT_EXCEEDED",
            "The job reached its processing limit before it finished. Nothing was charged.",
        ),
        "insufficient_credits" => (
            "INSUFFICIENT_CREDITS",
            "Your credits do not cover the OCR of this file. Credits come with your plan; nothing was charged.",
        ),
        _ => ("OCR_FAILED", "OCR could not read this file. Nothing was charged."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn the_defaults_are_the_operations_old_behaviour() {
        let request = operation_options(&params(json!({}))).unwrap();
        let options = &request.admission.options;
        assert_eq!(request.primary, "searchable_pdf");
        assert_eq!(options.outputs, ["searchable_pdf"]);
        assert_eq!(options.features, ["text", "layout"]);
        assert_eq!(options.mode, Mode::Read);
        assert!(options.languages.is_empty(), "no languages: the engine detects them");
        assert!(!options.save_history);
    }

    #[test]
    fn every_output_mode_names_a_dashboard_format() {
        for (mode, format, _, _) in OUTPUT_MODES {
            assert!(options::OUTPUTS.contains(&format), "{format}");
            let request = operation_options(&params(json!({ "outputMode": mode }))).unwrap();
            assert_eq!(request.primary, format);
            assert_eq!(output_mode(format), mode);
        }
        assert_eq!(OUTPUT_MODES.len(), options::OUTPUTS.len(), "every dashboard format is an output mode");
    }

    #[test]
    fn every_dashboard_option_maps() {
        let request = operation_options(&params(json!({
            "mode": "extract", "outputMode": "json", "outputs": "xlsx, csv,searchable-pdf,json",
            "features": "text,tables,forms", "quality": "high", "languages": "en,hi", "pageRange": "1-3,5",
            "queries": "What is the total?\n\nWho signed it?", "shaping": "", "saveHistory": true,
            "priority": "batch", "password": "s3cret", "webhookUrl": "https://example.com/hook"
        })))
        .unwrap();
        let options = &request.admission.options;
        assert_eq!(options.outputs, ["json", "xlsx", "csv", "searchable_pdf"]);
        assert_eq!(options.features, ["text", "tables", "forms", "queries"]);
        assert_eq!(options.queries, ["What is the total?", "Who signed it?"]);
        assert_eq!(options.pages.as_deref(), Some("1-3,5"));
        assert_eq!(options.languages, ["en", "hi"]);
        assert!(options.batch && options.save_history);
        assert_eq!(request.admission.password.as_deref(), Some("s3cret"));
        assert_eq!(options.webhook_url.as_deref(), Some("https://example.com/hook"));
    }

    #[test]
    fn auto_languages_detect_and_bad_values_name_the_operation_parameter() {
        assert!(operation_options(&params(json!({ "languages": "auto" }))).unwrap().admission.options.languages.is_empty());
        for (body, param) in [
            (json!({ "outputMode": "pdf" }), "outputMode"),
            (json!({ "outputs": "tiff" }), "outputs"),
            (json!({ "features": "handwriting" }), "features"),
            (json!({ "languages": "klingon" }), "languages"),
            (json!({ "pageRange": "5-2" }), "pageRange"),
            (json!({ "mode": "ocr" }), "mode"),
            (json!({ "templateId": "ocrtpl_x" }), "templateId"),
            (json!({ "schema": "{\"type\":\"object\"}" }), "schema"),
            (json!({ "schema": "[1]" , "mode": "extract" }), "schema"),
            (json!({ "saveHistory": "maybe" }), "saveHistory"),
            (json!({ "priority": "urgent" }), "priority"),
            (json!({ "webhookUrl": "http://example.com" }), "webhookUrl"),
            (json!({ "mode": "extract", "templateId": "ocrtpl_a", "queries": "Total?" }), "templateId"),
        ] {
            let error = operation_options(&params(body.clone())).unwrap_err();
            assert_eq!(error.param.as_deref(), Some(param), "{body}");
            assert_eq!(error.kind, "invalid");
        }
    }

    #[test]
    fn failures_map_to_registered_codes_and_say_nothing_was_charged() {
        for code in [
            "unsupported_file_type", "file_too_large", "too_many_pages", "file_encrypted", "file_corrupt",
            "archive_rejected", "image_too_large", "content_refused", "engine_unavailable", "engine_timeout",
            "engine_output_invalid", "cost_limit_reached", "internal_error", "insufficient_credits",
        ] {
            let (mapped, message) = failure(Some(code), false);
            assert!(!mapped.is_empty() && message.ends_with("charged."), "{code}");
        }
        assert_eq!(failure(Some("file_encrypted"), true).0, "INCORRECT_PASSWORD");
        assert_eq!(failure(Some("file_encrypted"), false).0, "DOCUMENT_PASSWORD_REQUIRED");
        assert_eq!(failure(Some("engine_timeout"), false).0, "EXECUTION_TIMEOUT");
    }
}
