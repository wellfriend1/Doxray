//! Custom Extract schemas (architecture §9.4): the same rules the pipeline's
//! extractor applies (`ocr_pipeline::extract::schemas::validate_custom`),
//! checked when a job or a template is accepted, so a schema the extractor
//! cannot use is refused at once with `422 schema_invalid` and its reason
//! instead of failing the job later. The OCR worker's tests run both
//! validators over the same schemas and require the same verdicts.
//!
//! A schema is JSON Schema (`{"type": "object", "properties": {...}}`) or the
//! field list a schema builder returns (`{"fields": [...]}`):
//!
//! - at most [`MAX_FIELDS`] fields (repeating-row columns included) and two
//!   levels of nesting;
//! - snake_case names (≤ 64 characters), each once per level;
//! - only `string`, `number`/`integer`, `money`, `date` (or `format: date`),
//!   `boolean`, and `enum` (with values);
//! - at most one repeating table (an array of objects) whose columns are
//!   plain fields.

use serde_json::Value;

use crate::error::{ApiCode, OcrApiError};

pub const MAX_FIELDS: usize = 60;
/// The stored size cap of a schema.
pub const MAX_SCHEMA_BYTES: usize = 64 * 1024;

fn snake(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn plain_type(t: &str) -> bool {
    matches!(
        t,
        "string" | "number" | "integer" | "money" | "date" | "boolean" | "enum"
    )
}

/// (name, type, enum values, item fields) of one level.
type Raw = (String, String, usize, Option<Value>);

fn level(value: &Value) -> Result<Vec<Raw>, String> {
    if let Some(props) = value.get("properties").and_then(Value::as_object) {
        return Ok(props
            .iter()
            .map(|(name, p)| {
                let mut t = p
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("string")
                    .to_owned();
                if p.get("format").and_then(Value::as_str) == Some("date") {
                    t = "date".into();
                }
                let values = p
                    .get("enum")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter(|x| x.is_string()).count())
                    .unwrap_or(0);
                if values > 0 {
                    t = "enum".into();
                }
                let items = (t == "array").then(|| p.get("items").cloned()).flatten();
                (name.clone(), t, values, items)
            })
            .collect());
    }
    if let Some(list) = value.get("fields").and_then(Value::as_array) {
        return list
            .iter()
            .map(|p| {
                let name = p
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or("every field needs a name")?
                    .to_owned();
                let t = p
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("string")
                    .to_owned();
                let values = p
                    .get("enum_values")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter(|x| x.is_string()).count())
                    .unwrap_or(0);
                let items = p
                    .get("items")
                    .and_then(Value::as_array)
                    .map(|a| serde_json::json!({ "fields": a }));
                Ok((name, t, values, items))
            })
            .collect();
    }
    Err("a schema needs properties or fields".into())
}

/// Checks a custom schema; the error is the reason, for the response.
pub fn validate(schema: &Value) -> Result<(), String> {
    if !schema.is_object() {
        return Err("the schema must be a JSON object".into());
    }
    if schema.to_string().len() > MAX_SCHEMA_BYTES {
        return Err("the schema is larger than 64 KB".into());
    }
    let mut names: Vec<String> = Vec::new();
    let mut count = 0usize;
    let mut table = false;
    let mut plain = 0usize;
    for (name, t, values, items) in level(schema)? {
        if !snake(&name) {
            return Err(format!("field name {name:?} is not snake_case"));
        }
        if names.contains(&name) {
            return Err(format!("field {name} appears twice"));
        }
        names.push(name.clone());
        count += 1;
        if t == "array" || t == "object" {
            if table {
                return Err("only one repeating table (array of objects) is supported".into());
            }
            table = true;
            let inner = items.ok_or("an array needs item fields")?;
            let mut columns: Vec<String> = Vec::new();
            for (column, ct, _, citems) in level(&inner)? {
                if citems.is_some() || ct == "array" || ct == "object" {
                    return Err("schemas nest at most 2 levels".into());
                }
                if !snake(&column) || columns.contains(&column) {
                    return Err(format!(
                        "column name {column:?} is not snake_case or appears twice"
                    ));
                }
                columns.push(column);
                if !plain_type(&ct) {
                    return Err(format!("type {ct} is not allowed"));
                }
                count += 1;
            }
        } else {
            if !plain_type(&t) {
                return Err(format!("type {t} is not allowed"));
            }
            if t == "enum" && values == 0 {
                return Err(format!("enum field {name} has no values"));
            }
            plain += 1;
        }
        if count > MAX_FIELDS {
            return Err(format!("more than {MAX_FIELDS} fields"));
        }
    }
    if plain == 0 && !table {
        return Err("the schema has no fields".into());
    }
    Ok(())
}

/// [`validate`] as the API's `422 schema_invalid` with the reason.
pub fn check(schema: &Value, param: &str) -> Result<(), OcrApiError> {
    validate(schema).map_err(|reason| {
        OcrApiError::new(ApiCode::SchemaInvalid)
            .message(format!("The schema cannot be used: {reason}."))
            .with("param", param)
            .with("reason", reason)
    })
}

/// Checks a template's or a job's output shaping (architecture §9.5,
/// `ocr_core::shaping`) and returns it as stored, defaults written out.
/// When the fields are known (a custom schema, or questions `q1`…), every
/// field column must name one of them; with a built-in type any field name
/// is accepted (a missing field is an empty cell). Refused with `400
/// invalid_request`, `param` and the reason.
pub fn check_shaping(
    shaping: &Value,
    schema: Option<&Value>,
    queries: &[String],
    param: &str,
) -> Result<Value, OcrApiError> {
    let refuse = |reason: String| {
        OcrApiError::invalid(format!("The shaping cannot be used: {reason}."))
            .with("param", param)
            .with("reason", reason)
    };
    let parsed = ocr_core::Shaping::parse(shaping).map_err(refuse)?;
    let known: Option<Vec<String>> = match schema {
        Some(schema) => ocr_core::shaping::schema_field_keys(schema),
        None if !queries.is_empty() => Some((1..=queries.len()).map(|i| format!("q{i}")).collect()),
        None => None,
    };
    if let Some(known) = known
        && let Some(unknown) = parsed.unknown_fields(&known).first()
    {
        return Err(refuse(format!(
            "column {unknown} is not a field of the template"
        )));
    }
    Ok(parsed.to_value())
}

/// Schemas and the verdict the extractor gives them; shared with the OCR
/// worker's cross-check against the pipeline's own validator.
pub fn conformance_cases() -> Vec<(Value, bool)> {
    use serde_json::json;
    let many: serde_json::Map<String, Value> = (0..61)
        .map(|i| (format!("f{i}"), json!({"type": "string"})))
        .collect();
    let sixty: serde_json::Map<String, Value> = (0..60)
        .map(|i| (format!("f{i}"), json!({"type": "string"})))
        .collect();
    vec![
        (
            json!({"type": "object", "properties": {"vendor": {"type": "string"}, "total": {"type": "number"}}}),
            true,
        ),
        (
            json!({"properties": {"issued": {"type": "string", "format": "date"}, "paid": {"type": "boolean"}}}),
            true,
        ),
        (
            json!({"properties": {"kind": {"type": "string", "enum": ["a", "b"]}}}),
            true,
        ),
        (
            json!({"properties": {"items": {"type": "array", "items": {"properties": {"hsn": {"type": "string"}, "amount": {"type": "money"}}}}}}),
            true,
        ),
        (
            json!({"fields": [{"name": "gst_number", "type": "string"}, {"name": "rows", "type": "array", "items": [{"name": "qty", "type": "number"}]}]}),
            true,
        ),
        (json!({"properties": sixty}), true),
        (Value::Object(many.clone()), false),
        (json!({"properties": many}), false),
        (json!({"type": "object"}), false),
        (json!({"properties": {}}), false),
        (json!({"properties": {"Vendor": {"type": "string"}}}), false),
        (
            json!({"properties": {"vendor name": {"type": "string"}}}),
            false,
        ),
        (
            json!({"fields": [{"name": "a", "type": "string"}, {"name": "a", "type": "number"}]}),
            false,
        ),
        (json!({"properties": {"blob": {"type": "binary"}}}), false),
        (json!({"fields": [{"name": "kind", "type": "enum"}]}), false),
        (
            json!({"properties": {"a": {"type": "array", "items": {"properties": {"x": {"type": "string"}}}}, "b": {"type": "array", "items": {"properties": {"y": {"type": "string"}}}}}}),
            false,
        ),
        (
            json!({"properties": {"a": {"type": "array", "items": {"properties": {"x": {"type": "array", "items": {"properties": {"z": {"type": "string"}}}}}}}}}),
            false,
        ),
        (json!({"properties": {"a": {"type": "array"}}}), false),
        (json!({"fields": [{"type": "string"}]}), false),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn schemas_follow_the_extractor_rules() {
        for (schema, ok) in conformance_cases() {
            assert_eq!(validate(&schema).is_ok(), ok, "{schema}");
        }
        let error = check(
            &json!({"properties": {"Bad": {"type": "string"}}}),
            "schema",
        )
        .unwrap_err();
        assert_eq!(
            (error.code.as_str(), error.status().as_u16()),
            ("schema_invalid", 422)
        );
        assert!(error.message.contains("snake_case"), "{}", error.message);
        assert_eq!(
            validate(&json!([1])).unwrap_err(),
            "the schema must be a JSON object"
        );
    }

    #[test]
    fn shapings_are_checked_and_their_columns_must_be_fields() {
        let schema = json!({"properties": {"total": {"type": "money"}, "items": {"type": "array", "items": {"properties": {"amount": {"type": "money"}}}}}});
        let stored = check_shaping(
            &json!({"columns": [{"key": "$document"}, {"key": "total", "name": "Total"}, {"key": "line_items.amount"}], "grain": "line_item"}),
            Some(&schema),
            &[],
            "shaping",
        )
        .unwrap();
        assert_eq!(stored["grain"], "line_item");
        assert_eq!(stored["decimal"], ".", "defaults are written out");
        for (shaping, schema, queries, reason) in [
            (
                json!({"columns": [{"key": "vat"}]}),
                Some(&schema),
                vec![],
                "not a field",
            ),
            (
                json!({"columns": [{"key": "q3"}]}),
                None,
                vec!["a".to_owned(), "b".to_owned()],
                "not a field",
            ),
            (json!({"grain": "page"}), None, vec![], "grain"),
        ] {
            let error = check_shaping(&shaping, schema, &queries, "shaping").unwrap_err();
            assert_eq!(
                (error.code.as_str(), error.status().as_u16()),
                ("invalid_request", 400)
            );
            assert_eq!(error.extra.get("param"), Some(&json!("shaping")));
            assert!(error.message.contains(reason), "{}", error.message);
        }
        // A built-in type: any field name.
        assert!(check_shaping(&json!({"columns": [{"key": "vat"}]}), None, &[], "shaping").is_ok());
    }
}
