//! Request options (plan §8, architecture §13.2) and their validation.
//!
//! ```json
//! { "mode": "read", "features": ["text", "tables"], "outputs": ["json", "txt"],
//!   "quality": "standard", "languages": ["en", "hi"], "pages": "1-5,8",
//!   "password": "…", "webhook_url": "https://…", "save_history": false,
//!   "batch": false, "template_id": "ocrtpl_…", "url": "https://…" }
//! ```
//!
//! `batch: true` (or `POST /jobs?mode=batch`) runs the job's model calls
//! through the provider's batch API (architecture §7.2, §13.3): same page
//! price, finished within 24 hours. `template_id` names one of the caller's
//! saved templates (architecture §9.4; Extract only, instead of `schema` or
//! `queries`). A raw `schema` is checked by the extractor's rules
//! ([`crate::schema`]) and refused with `422 schema_invalid`. `shaping`
//! (Extract only) lays out the XLSX and CSV outputs (architecture §9.5,
//! [`crate::schema::check_shaping`]); a template's shaping is used when the
//! job sends none.
//!
//! Unknown fields are refused, so a typo never silently changes a job. The
//! password is taken out here: it is never stored in the job's options (it
//! travels envelope-encrypted in the intake task's payload; `jobs.rs`).

use serde::Serialize;
use serde_json::{Map, Value};

use crate::error::{ApiResult, OcrApiError};

pub const FEATURES: [&str; 6] = ["text", "layout", "tables", "forms", "signatures", "queries"];
/// Every output format (plan §7).
pub const OUTPUTS: [&str; 12] = [
    "json",
    "textract_json",
    "vision_json",
    "hocr",
    "alto",
    "searchable_pdf",
    "txt",
    "markdown",
    "docx",
    "xlsx",
    "csv",
    "html",
];
const FIELDS: [&str; 15] = [
    "mode",
    "features",
    "outputs",
    "quality",
    "languages",
    "pages",
    "password",
    "webhook_url",
    "queries",
    "schema",
    "save_history",
    "url",
    "batch",
    "template_id",
    "shaping",
];
const MAX_LANGUAGES: usize = 10;
const MAX_QUERIES: usize = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Read,
    Extract,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Read => "read",
            Mode::Extract => "extract",
        }
    }

    /// The only engine name users see.
    pub fn engine(self) -> &'static str {
        match self {
            Mode::Read => "read-v1",
            Mode::Extract => "extract-v1",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Quality {
    Fast,
    Standard,
    High,
}

impl Quality {
    pub fn as_str(self) -> &'static str {
        match self {
            Quality::Fast => "fast",
            Quality::Standard => "standard",
            Quality::High => "high",
        }
    }
}

/// The stored, public options of a job (no password).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct JobOptions {
    pub mode: Mode,
    pub features: Vec<String>,
    pub outputs: Vec<String>,
    pub quality: Quality,
    pub languages: Vec<String>,
    /// Normalised page ranges, e.g. `1-5,8,10-`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pages: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub queries: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema: Option<Value>,
    pub save_history: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub webhook_url: Option<String>,
    /// Model calls through the provider's batch API (asynchronous jobs only).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub batch: bool,
    /// The saved template whose schema or queries the job uses (its schema
    /// or queries are copied into these options at admission).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template_id: Option<String>,
    /// The output shaping of XLSX and CSV (architecture §9.5), validated
    /// and stored with its defaults written out; the template's when the
    /// job sends none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shaping: Option<Value>,
}

/// Parsed options plus the values that are not stored with them.
#[derive(Clone, Debug, PartialEq)]
pub struct Admission {
    pub options: JobOptions,
    pub password: Option<String>,
    pub url: Option<String>,
}

fn param_error(param: &str, message: impl Into<String>) -> OcrApiError {
    OcrApiError::invalid(message).with("param", param)
}

fn string_list(
    value: Option<&Value>,
    param: &str,
    allowed: Option<&[&str]>,
    max: usize,
) -> ApiResult<Option<Vec<String>>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let items = value
        .as_array()
        .ok_or_else(|| param_error(param, format!("{param} must be an array of strings.")))?;
    if items.len() > max {
        return Err(param_error(
            param,
            format!("{param} has more than {max} items."),
        ));
    }
    let mut out: Vec<String> = Vec::with_capacity(items.len());
    for item in items {
        let text = item
            .as_str()
            .ok_or_else(|| param_error(param, format!("{param} must be an array of strings.")))?;
        if let Some(allowed) = allowed
            && !allowed.contains(&text)
        {
            return Err(param_error(
                param,
                format!("{text:?} is not a valid {param} value."),
            ));
        }
        if !out.iter().any(|seen| seen == text) {
            out.push(text.to_owned());
        }
    }
    Ok(Some(out))
}

/// QF-3061 (E14): a language hint is one of the published Tier 1 languages
/// (shared/contracts/ocr/languages.json, ocr-core `TIER1_LANGUAGES`), with
/// an optional region or script subtag (`pt-BR`, `zh-Hant`).
fn language_tag(tag: &str) -> bool {
    language_shape(tag) && ocr_core::languages::is_tier1(tag)
}

/// A BCP-47-shaped tag (`en`, `pt-BR`, `zh-Hant`).
fn language_shape(tag: &str) -> bool {
    let mut parts = tag.split('-');
    let primary = parts.next().unwrap_or("");
    (2..=3).contains(&primary.len())
        && primary.bytes().all(|b| b.is_ascii_alphabetic())
        && parts.all(|part| {
            (2..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric())
        })
}

/// One page range: `start..=end`, `end` open when `None`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageRange {
    pub start: u32,
    pub end: Option<u32>,
}

/// `1-5,8,10-` → ranges; 1-based, each start ≤ end, at most 100 ranges.
pub fn parse_pages(text: &str) -> Option<Vec<PageRange>> {
    let text = text.trim();
    if text.is_empty() || text.len() > 256 {
        return None;
    }
    let mut ranges = Vec::new();
    for part in text.split(',') {
        let part = part.trim();
        let number = |s: &str| -> Option<u32> {
            let s = s.trim();
            (!s.is_empty() && s.len() <= 6 && s.bytes().all(|b| b.is_ascii_digit()))
                .then(|| s.parse().ok())
                .flatten()
                .filter(|n| *n >= 1)
        };
        let range = match part.split_once('-') {
            None => {
                let page = number(part)?;
                PageRange {
                    start: page,
                    end: Some(page),
                }
            }
            Some((start, end)) => {
                let start = number(start)?;
                let end = if end.trim().is_empty() {
                    None
                } else {
                    Some(number(end)?)
                };
                if end.is_some_and(|end| end < start) {
                    return None;
                }
                PageRange { start, end }
            }
        };
        ranges.push(range);
    }
    (ranges.len() <= 100).then_some(ranges)
}

pub fn format_pages(ranges: &[PageRange]) -> String {
    ranges
        .iter()
        .map(|range| match range.end {
            Some(end) if end == range.start => range.start.to_string(),
            Some(end) => format!("{}-{end}", range.start),
            None => format!("{}-", range.start),
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// Validates a request's options object.
pub fn parse(value: &Value) -> ApiResult<Admission> {
    let empty = Map::new();
    let object = match value {
        Value::Null => &empty,
        Value::Object(map) => map,
        _ => return Err(OcrApiError::invalid("The options must be a JSON object.")),
    };
    if let Some(unknown) = object.keys().find(|key| !FIELDS.contains(&key.as_str())) {
        return Err(param_error(unknown, format!("Unknown option {unknown:?}.")));
    }
    let mode = match object.get("mode").map(|v| v.as_str()) {
        None => Mode::Read,
        Some(Some("read")) => Mode::Read,
        Some(Some("extract")) => Mode::Extract,
        _ => return Err(param_error("mode", "mode must be \"read\" or \"extract\".")),
    };
    let quality = match object.get("quality").map(|v| v.as_str()) {
        None => Quality::Standard,
        Some(Some("fast")) => Quality::Fast,
        Some(Some("standard")) => Quality::Standard,
        Some(Some("high")) => Quality::High,
        _ => {
            return Err(param_error(
                "quality",
                "quality must be \"fast\", \"standard\" or \"high\".",
            ));
        }
    };
    let features = string_list(
        object.get("features"),
        "features",
        Some(&FEATURES),
        FEATURES.len(),
    )?
    .unwrap_or_else(|| vec!["text".to_owned()]);
    if features.is_empty() {
        return Err(param_error(
            "features",
            "features must name at least one feature.",
        ));
    }
    let outputs = string_list(
        object.get("outputs"),
        "outputs",
        Some(&OUTPUTS),
        OUTPUTS.len(),
    )?
    .unwrap_or_else(|| vec!["json".to_owned()]);
    if outputs.is_empty() {
        return Err(param_error(
            "outputs",
            "outputs must name at least one format.",
        ));
    }
    let languages =
        string_list(object.get("languages"), "languages", None, MAX_LANGUAGES)?.unwrap_or_default();
    if let Some(bad) = languages.iter().find(|tag| !language_tag(tag)) {
        return Err(param_error(
            "languages",
            format!("{bad:?} is not a supported language. Use one of the languages in shared/contracts/ocr/languages.json, such as en, hi or pt-BR."),
        ));
    }
    let pages = match object.get("pages") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(format_pages(&parse_pages(text).ok_or_else(|| {
            param_error("pages", "pages must look like \"1-5,8,10-\" (1-based).")
        })?)),
        Some(_) => {
            return Err(param_error(
                "pages",
                "pages must be a string such as \"1-5,8\".",
            ));
        }
    };
    let queries =
        string_list(object.get("queries"), "queries", None, MAX_QUERIES)?.unwrap_or_default();
    if queries
        .iter()
        .any(|q| q.trim().is_empty() || q.chars().count() > 200)
    {
        return Err(param_error(
            "queries",
            "Each query must be 1-200 characters.",
        ));
    }
    if features.iter().any(|f| f == "queries") == queries.is_empty() {
        return Err(param_error(
            "queries",
            "The queries feature needs queries, and queries need the queries feature.",
        ));
    }
    let schema = match object.get("schema") {
        None | Some(Value::Null) => None,
        Some(Value::Object(schema)) => {
            if mode != Mode::Extract {
                return Err(param_error("schema", "A schema needs mode \"extract\"."));
            }
            let schema = Value::Object(schema.clone());
            if schema.to_string().len() > crate::schema::MAX_SCHEMA_BYTES {
                return Err(param_error("schema", "The schema is larger than 64 KB."));
            }
            crate::schema::check(&schema, "schema")?;
            Some(schema)
        }
        Some(_) => return Err(param_error("schema", "schema must be a JSON object.")),
    };
    let save_history = match object.get("save_history") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(on)) => *on,
        Some(_) => {
            return Err(param_error(
                "save_history",
                "save_history must be true or false.",
            ));
        }
    };
    let text = |name: &str, max: usize| -> ApiResult<Option<String>> {
        match object.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) if !text.is_empty() && text.chars().count() <= max => {
                Ok(Some(text.clone()))
            }
            Some(_) => Err(param_error(
                name,
                format!("{name} must be a string of 1-{max} characters."),
            )),
        }
    };
    let batch = match object.get("batch") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(on)) => *on,
        Some(_) => return Err(param_error("batch", "batch must be true or false.")),
    };
    let template_id = text("template_id", 128)?;
    if let Some(id) = &template_id {
        if mode != Mode::Extract {
            return Err(param_error(
                "template_id",
                "A template needs mode \"extract\".",
            ));
        }
        if schema.is_some() || !queries.is_empty() {
            return Err(param_error(
                "template_id",
                "Send a template_id, a schema or queries, not more than one.",
            ));
        }
        if !id.starts_with("ocrtpl_") {
            return Err(param_error(
                "template_id",
                "template_id is not a template id.",
            ));
        }
    }
    let shaping = match object.get("shaping") {
        None | Some(Value::Null) => None,
        Some(value) => {
            if mode != Mode::Extract {
                return Err(param_error("shaping", "A shaping needs mode \"extract\"."));
            }
            Some(crate::schema::check_shaping(
                value,
                schema.as_ref(),
                &queries,
                "shaping",
            )?)
        }
    };
    let password = text("password", 256)?;
    let url = text("url", 2048)?;
    let webhook_url = text("webhook_url", 2048)?;
    if let Some(hook) = &webhook_url
        && !hook.starts_with("https://")
    {
        return Err(param_error(
            "webhook_url",
            "webhook_url must be an https URL.",
        ));
    }
    Ok(Admission {
        options: JobOptions {
            mode,
            features,
            outputs,
            quality,
            languages,
            pages,
            queries,
            schema,
            save_history,
            webhook_url,
            batch,
            template_id,
            shaping,
        },
        password,
        url,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_are_read_text_json_standard() {
        let admission = parse(&json!({})).unwrap();
        assert_eq!(admission.options.mode, Mode::Read);
        assert_eq!(admission.options.features, ["text"]);
        assert_eq!(admission.options.outputs, ["json"]);
        assert_eq!(admission.options.quality, Quality::Standard);
        assert_eq!(parse(&Value::Null).unwrap(), admission);
    }

    #[test]
    fn every_listed_value_is_accepted_and_nothing_else() {
        let all = parse(&json!({
            "mode": "extract", "features": FEATURES, "outputs": OUTPUTS, "quality": "high",
            "languages": ["en", "pt-BR", "zh-Hant"], "pages": " 1-5, 8,10- ", "queries": ["What is the total?"],
            "schema": {"type": "object", "properties": {"total": {"type": "number"}}}, "save_history": true, "password": "secret",
            "webhook_url": "https://example.com/hook", "batch": true
        }))
        .unwrap();
        assert_eq!(all.options.outputs.len(), 12);
        assert_eq!(all.options.pages.as_deref(), Some("1-5,8,10-"));
        assert!(all.options.batch);
        assert_eq!(all.password.as_deref(), Some("secret"));
        let stored = serde_json::to_value(&all.options).unwrap();
        assert!(
            stored.get("password").is_none(),
            "the password is never part of the stored options"
        );
        for (body, param) in [
            (json!({"mode": "ocr"}), "mode"),
            (json!({"quality": "max"}), "quality"),
            (json!({"features": ["text", "handwriting"]}), "features"),
            (json!({"outputs": ["pdf"]}), "outputs"),
            (json!({"outputs": []}), "outputs"),
            (json!({"languages": ["english"]}), "languages"),
            (json!({"languages": ["xx"]}), "languages"),
            (json!({"languages": ["pa-Arab"]}), "languages"),
            (json!({"pages": "0-3"}), "pages"),
            (json!({"pages": "5-2"}), "pages"),
            (json!({"pages": 3}), "pages"),
            (json!({"features": ["queries"]}), "queries"),
            (json!({"schema": {"type": "object"}}), "schema"),
            (
                json!({"mode": "extract", "schema": {"type": "object"}}),
                "schema",
            ),
            (
                json!({"mode": "extract", "schema": {"properties": {"Total": {"type": "number"}}}}),
                "schema",
            ),
            (json!({"batch": "yes"}), "batch"),
            (json!({"shaping": {"grain": "document"}}), "shaping"),
            (
                json!({"mode": "extract", "shaping": {"grain": "page"}}),
                "shaping",
            ),
            (
                json!({"mode": "extract", "queries": ["Total?"], "features": ["queries"], "shaping": {"columns": [{"key": "q2"}]}}),
                "shaping",
            ),
            (json!({"template_id": "ocrtpl_a"}), "template_id"),
            (
                json!({"mode": "extract", "template_id": "x"}),
                "template_id",
            ),
            (
                json!({"mode": "extract", "template_id": "ocrtpl_a", "schema": {"properties": {"a": {}}}}),
                "template_id",
            ),
            (json!({"webhook_url": "http://example.com"}), "webhook_url"),
            (json!({"password": ""}), "password"),
            (json!({"modee": "read"}), "modee"),
        ] {
            let error = parse(&body).unwrap_err();
            assert_eq!(
                error.extra.get("param").and_then(Value::as_str),
                Some(param),
                "{body}"
            );
        }
        assert!(parse(&json!([1])).is_err());
        let shaped = parse(&json!({"mode": "extract", "shaping": {"columns": [{"key": "total", "name": "Total"}], "date_style": "dd/mm/yyyy"}})).unwrap();
        let stored = serde_json::to_value(&shaped.options).unwrap();
        assert_eq!(stored["shaping"]["date_style"], "dd/mm/yyyy");
        assert_eq!(stored["shaping"]["columns"][0]["name"], "Total");
    }

    /// QF-3061 (E14): the picker's list is the Tier 1 list, and every listed
    /// language (with a region subtag too) is accepted.
    #[test]
    fn languages_match_the_shared_contract() {
        let contract: Value = serde_json::from_str(include_str!("../../../../../shared/contracts/ocr/languages.json")).unwrap();
        let codes: Vec<&str> = contract["languages"].as_array().unwrap().iter().map(|entry| entry["code"].as_str().unwrap()).collect();
        assert_eq!(codes, ocr_core::languages::TIER1_LANGUAGES.to_vec());
        for code in &codes {
            assert!(parse(&json!({"languages": [code]})).is_ok(), "{code}");
        }
        assert!(parse(&json!({"languages": ["pt-BR", "zh-Hant"]})).is_ok());
    }

    #[test]
    fn page_ranges_round_trip() {
        let ranges = parse_pages("3,1-2,7-").unwrap();
        assert_eq!(
            ranges,
            [
                PageRange {
                    start: 3,
                    end: Some(3)
                },
                PageRange {
                    start: 1,
                    end: Some(2)
                },
                PageRange {
                    start: 7,
                    end: None
                }
            ]
        );
        assert_eq!(format_pages(&ranges), "3,1-2,7-");
        for bad in ["", "a", "1--2", "-3", "1,,2", "1-2-3", "9999999"] {
            assert_eq!(parse_pages(bad), None, "{bad}");
        }
    }
}
