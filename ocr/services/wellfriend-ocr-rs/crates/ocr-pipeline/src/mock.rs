//! The placeholder model: no key, no network, deterministic. It answers
//! every read with [`PLACEHOLDER`] on each text line the geometry measured
//! (one line per measured line of each listed region), so a scanned page
//! runs through every pipeline stage (layout, read, verify, alignment,
//! confidence) without a provider. Extract runs end to end too: classify
//! answers one `generic` document with type confidence 0, extract fills
//! every requested field with an empty value (the first text field with the
//! placeholder line when the page has one), and repair returns the listed
//! fields empty, all valid against the stages' output schemas. Staging (`WELLFRIEND_OCR_ENGINE=mock`)
//! and `wellfriend-ocr run --mock` use it; replaying real text needs the
//! ground-truth model (`testing`, `--mock-truth`).
//!
//! Calls are priced like the production model, so cost accounting runs too.

use std::sync::Arc;

use ocr_models::scheduler::ResponseCache;
use ocr_models::{
    Engine, MockModel, MockReply, ModelError, ModelKey, ModelRequest, Role, RouteTable,
};
use serde_json::{Value, json};

/// The text the placeholder model reads on every measured line.
pub const PLACEHOLDER: &str = "Mock transcription line";

/// `lines=N` or `Measured text lines in the crop: N.` in a request.
fn measured_lines(text: &str) -> usize {
    text.split("Measured text lines in the crop: ")
        .nth(1)
        .and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|n| n.parse().ok())
        .unwrap_or(1)
}

/// The listed regions of a transcription request: (id, box, measured lines).
fn listed_regions(text: &str) -> Vec<(String, Vec<f64>, usize)> {
    text.lines()
        .filter_map(|line| {
            let parts: Vec<&str> = line.split_whitespace().collect();
            let id = *parts.first()?;
            let lines = parts.get(3)?.strip_prefix("lines=")?.parse().ok()?;
            if !(id.starts_with('r') && id.len() > 1 && id[1..].chars().all(|c| c.is_ascii_digit()))
            {
                return None;
            }
            let bbox: Vec<f64> = parts
                .get(2)?
                .split(',')
                .map(|v| v.trim().parse().ok())
                .collect::<Option<_>>()?;
            (bbox.len() == 4).then(|| (id.to_owned(), bbox, lines))
        })
        .collect()
}

/// The placeholder answer to one request, in the role's output schema.
pub fn reply(req: &ModelRequest) -> Value {
    let text = req.joined_text();
    let lines = |n: usize| vec![PLACEHOLDER; n.max(1)];
    match req.role {
        Role::Transcribe | Role::ConsensusRead => {
            let regions: Vec<Value> = listed_regions(&text)
                .into_iter()
                .map(|(id, bbox, n)| {
                    json!({
                        "id": id, "new": false, "kind": "text", "box": bbox,
                        "markdown": lines(n).join("\n"), "legibility": 0.9, "handwriting": false
                    })
                })
                .collect();
            json!({"regions": regions, "languages": ["en"], "scripts": ["Latn"], "direction": "ltr", "key_values": []})
        }
        Role::Reread | Role::TranscribeRegion => {
            let n = if text.contains("lines=") {
                listed_regions(&text).iter().map(|r| r.2).sum()
            } else {
                measured_lines(&text)
            };
            json!({"lines": lines(n), "legibility": 0.9})
        }
        Role::TableStructure => json!({"rows": 0, "cols": 0, "cells": []}),
        Role::BuildSchema => placeholder_schema(&text),
        Role::Classify => placeholder_classification(&text),
        Role::Extract => placeholder_extraction(req, &text),
        Role::Repair => placeholder_repair(&text),
        // No opinion on orientation: the measured one stands.
        Role::LayoutHint => json!({"rotation": 0, "confidence": 0.0}),
        _ => json!({}),
    }
}

/// `Pages N to M` in a classify request (`1..=1` when absent).
fn page_range(text: &str) -> (u64, u64) {
    let nums: Vec<u64> = text
        .split("Pages ")
        .nth(1)
        .map(|r| {
            r.split(|c: char| !c.is_ascii_digit())
                .filter(|x| !x.is_empty())
                .take(2)
                .filter_map(|x| x.parse().ok())
                .collect()
        })
        .unwrap_or_default();
    match nums[..] {
        [a, b, ..] if a <= b => (a, b),
        _ => (1, 1),
    }
}

/// A classify answer without a model: every page is one document of the
/// catch-all type (`generic`) with confidence 0, the honest "type unknown",
/// so the pipeline uses the generic schema and records the low confidence.
pub fn placeholder_classification(text: &str) -> Value {
    let (first, last) = page_range(text);
    json!({"documents": [
        {"first_page": first, "last_page": last, "type": "generic", "confidence": 0.0}
    ]})
}

/// An extract answer without a model, valid against the request's output
/// schema: every requested field present and empty (`null`, confidence 0),
/// no line items. The first text field reads [`PLACEHOLDER`] when the
/// placeholder read put it on the page (it is grounded there, so the value
/// survives the checks and marks the result as a placeholder's).
pub fn placeholder_extraction(req: &ModelRequest, text: &str) -> Value {
    let schema = req.schema.as_ref().map(|s| &s.schema);
    let names: Vec<String> = schema
        .and_then(|s| s.pointer("/properties/fields/required"))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    // "- name (Text): description" lines of the field list.
    let text_field = text
        .lines()
        .filter_map(|l| l.strip_prefix("- "))
        .find_map(|l| l.split_once(" (Text)").map(|(n, _)| n.to_owned()))
        .filter(|n| names.contains(n));
    let grounded = text.contains(PLACEHOLDER);
    let mut fields = serde_json::Map::new();
    for n in names {
        let value = if grounded && text_field.as_deref() == Some(n.as_str()) {
            json!({"value": PLACEHOLDER, "source": PLACEHOLDER, "page": first_page(text), "confidence": 0.5})
        } else {
            json!({"value": null, "source": null, "page": null, "confidence": 0.0})
        };
        fields.insert(n, value);
    }
    json!({"fields": fields, "line_items": []})
}

/// The first `=== Page N ===` of a request.
fn first_page(text: &str) -> u64 {
    text.split("=== Page ")
        .nth(1)
        .and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|n| n.parse().ok())
        .unwrap_or(1)
}

/// A repair answer without a model: each listed field (`- path: ...`)
/// comes back empty, and the document is not called inconsistent.
pub fn placeholder_repair(text: &str) -> Value {
    let fields: Vec<Value> = text
        .lines()
        .filter_map(|l| l.strip_prefix("- ")?.split(':').next())
        .map(|path| {
            let (index, name) = match path.strip_prefix("line_items[").and_then(|r| r.split_once("].")) {
                Some((i, n)) => (i.parse::<u64>().ok(), n),
                None => (None, path),
            };
            json!({"name": name, "index": index, "value": null, "source": null, "page": null, "confidence": 0.0})
        })
        .collect();
    json!({"fields": fields, "document_inconsistent": false})
}

/// A `build_schema` answer without a model: one field per comma-,
/// semicolon- or "and"-separated phrase of the description inside its
/// `<document>` tags, named in snake_case (a `date` when the phrase names a
/// date, text otherwise). Deterministic, so staging and tests can build
/// templates from plain English.
pub fn placeholder_schema(text: &str) -> Value {
    let description = text
        .split("<document>")
        .nth(1)
        .and_then(|rest| rest.split("</document>").next())
        .unwrap_or("");
    let mut names: Vec<String> = Vec::new();
    let mut fields = Vec::new();
    for phrase in description
        .split([',', ';', '\n'])
        .flat_map(|part| part.split(" and "))
    {
        let mut name = String::new();
        for c in phrase.trim().chars().flat_map(char::to_lowercase) {
            if c.is_ascii_alphanumeric() {
                name.push(c);
            } else if !name.ends_with('_') && !name.is_empty() {
                name.push('_');
            }
        }
        let mut name = name.trim_matches('_').chars().take(60).collect::<String>();
        if name.is_empty() {
            continue;
        }
        if name.starts_with(|c: char| c.is_ascii_digit()) {
            name = format!("field_{name}");
        }
        if names.contains(&name) || names.len() >= 60 {
            continue;
        }
        let kind = if name.split('_').any(|w| w == "date") {
            "date"
        } else {
            "string"
        };
        fields.push(json!({
            "name": name, "type": kind, "description": format!("The {}.", phrase.trim()),
            "enum_values": [], "items": []
        }));
        names.push(name);
    }
    json!({ "fields": fields })
}

/// The placeholder model on every role (the default route shape).
pub fn placeholder_engine(cache: Option<Arc<dyn ResponseCache>>) -> Result<Engine, ModelError> {
    let model = MockModel::haiku_like().with_fallback(|req, _| {
        let value = reply(req);
        let output = (value.to_string().len() / 4) as u64 + 1;
        Ok(MockReply::json(value).with_usage(req.estimate_input_tokens(), output))
    });
    let builder = Engine::builder()
        .model(Arc::new(model))
        .routes(RouteTable::default_for(&ModelKey::new("mock/haiku")));
    match cache {
        Some(cache) => builder.cache(cache).build(),
        None => builder.build(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The staging worker's engine registers the one mock model.
    #[test]
    fn the_placeholder_engine_registers_the_mock_model() {
        let engine = placeholder_engine(None).unwrap();
        let registered: Vec<String> = engine
            .registered()
            .iter()
            .map(|d| d.key.to_string())
            .collect();
        assert_eq!(
            registered,
            vec![ocr_core::routing::MOCK_MODEL_KEY.to_owned()]
        );
    }

    #[test]
    fn the_placeholder_builds_one_field_per_requested_phrase() {
        let text = format!(
            "The user's description of what to extract:\n{}",
            crate::prompts::wrap_document(
                "Vendor, invoice date; GST number and grand total, vendor, 2nd page"
            )
        );
        let schema = placeholder_schema(&text);
        let names: Vec<&str> = schema["fields"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "vendor",
                "invoice_date",
                "gst_number",
                "grand_total",
                "field_2nd_page"
            ]
        );
        assert_eq!(schema["fields"][1]["type"], "date");
        crate::extract::schemas::validate_custom("custom", &schema).unwrap();
        assert_eq!(placeholder_schema("no tags"), json!({ "fields": [] }));
    }

    #[test]
    fn placeholder_extract_answers_fit_the_stage_schemas() {
        use crate::extract::schemas;
        let classify =
            reply(&ModelRequest::new(Role::Classify, "", "").text("Pages 2 to 5 of the job; ..."));
        assert_eq!(
            classify["documents"],
            json!([{"first_page": 2, "last_page": 5, "type": "generic", "confidence": 0.0}])
        );
        assert!(schemas::DOC_TYPES.contains(&"generic"));
        // Extract: exactly the required fields, each a field record.
        let schema = schemas::builtin("invoice");
        let text = format!(
            "Document type: invoice.\n{}\n=== Page 3 ===\n{PLACEHOLDER}",
            schemas::describe(&schema)
        );
        let req = ModelRequest::new(Role::Extract, "", "")
            .text(text.clone())
            .with_schema("extraction", schemas::output_schema(&schema));
        let out = reply(&req);
        let fields = out["fields"].as_object().unwrap();
        let want: Vec<&str> = schema.fields.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(
            fields.keys().map(String::as_str).collect::<Vec<_>>().len(),
            want.len()
        );
        for name in &want {
            let f = &fields[*name];
            for key in ["value", "source", "page", "confidence"] {
                assert!(f.get(key).is_some(), "{name}.{key}");
            }
        }
        // The first text field carries the placeholder, on its page.
        let first_text = schema
            .fields
            .iter()
            .find(|f| format!("{:?}", f.kind) == "Text")
            .unwrap();
        assert_eq!(fields[&first_text.name]["value"], PLACEHOLDER);
        assert_eq!(fields[&first_text.name]["page"], 3);
        assert_eq!(
            fields.values().filter(|f| f["value"].is_null()).count(),
            want.len() - 1
        );
        assert_eq!(out["line_items"], json!([]));
        // Without the placeholder in the text nothing is filled in.
        let bare = reply(
            &ModelRequest::new(Role::Extract, "", "")
                .text(text.replace(PLACEHOLDER, "other"))
                .with_schema("extraction", schemas::output_schema(&schema)),
        );
        assert!(
            bare["fields"]
                .as_object()
                .unwrap()
                .values()
                .all(|f| f["value"].is_null())
        );
        // Repair: the listed fields come back empty, with their indexes.
        let repair = reply(&ModelRequest::new(Role::Repair, "", "").text(
            "Failed check: totals\nFields to look at again:\n- total: 12.00\n- line_items[1].amount: 4.00\n",
        ));
        assert_eq!(
            repair,
            json!({"fields": [
                {"name": "total", "index": null, "value": null, "source": null, "page": null, "confidence": 0.0},
                {"name": "amount", "index": 1, "value": null, "source": null, "page": null, "confidence": 0.0}
            ], "document_inconsistent": false})
        );
    }

    #[test]
    fn listed_regions_parse_and_other_lines_are_ignored() {
        let text = "Page 1 of 2.\nLikely table: no.\nRegions found by image geometry (id, kind, box x0,y0,x1,y1 as fractions of this image, measured text lines):\n\
r1 text 0.100,0.050,0.900,0.120 lines=2\nr2 title 0.1,0.2,0.5,0.25 lines=1 clipped (transcribe only the lines fully inside this image)\n\
r3 text 0.1,0.3,0.9,0.4 read-elsewhere\nReturn one entry per listed region, in this order.";
        let regions = listed_regions(text);
        assert_eq!(
            regions
                .iter()
                .map(|r| (r.0.as_str(), r.2))
                .collect::<Vec<_>>(),
            [("r1", 2), ("r2", 1)]
        );
        assert_eq!(regions[0].1, [0.1, 0.05, 0.9, 0.12]);
        assert_eq!(
            measured_lines("Page 3. Zoomed crop … Measured text lines in the crop: 4."),
            4
        );
    }
}
