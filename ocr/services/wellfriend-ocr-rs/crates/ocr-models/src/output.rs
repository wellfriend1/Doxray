//! Shared output handling: every adapter hands its raw text and stop kind
//! here, so JSON parsing and schema validation are identical for all
//! providers (architecture §7.2: "Code validates the result either way").

use serde_json::Value;

use crate::error::{ModelError, ModelErrorKind};
use crate::types::{ModelOutput, OutputSchema, StopKind};

/// The JSON-only instruction for providers without native structured output.
pub fn json_only_instruction(schema: &OutputSchema) -> String {
    format!(
        "Reply with a single JSON value and nothing else: no prose, no code fences. \
         The value must match this JSON schema:\n{}",
        serde_json::to_string(&schema.schema).unwrap_or_default()
    )
}

/// Removes one surrounding Markdown code fence, if present.
fn strip_fence(text: &str) -> &str {
    let t = text.trim();
    let Some(rest) = t.strip_prefix("```") else {
        return t;
    };
    let rest = rest
        .strip_prefix("json")
        .or_else(|| rest.strip_prefix("JSON"))
        .unwrap_or(rest);
    rest.strip_suffix("```").unwrap_or(rest).trim()
}

/// Validates `value` against `schema`. Error details name the instance path
/// and the failed keyword only, never the value (it can be page content).
pub fn validate(schema: &Value, value: &Value) -> Result<(), ModelError> {
    let validator = jsonschema::validator_for(schema).map_err(|e| {
        ModelError::config(format!(
            "The output schema is invalid: {}",
            e.kind().keyword()
        ))
    })?;
    let problems: Vec<String> = validator
        .iter_errors(value)
        .take(5)
        .map(|e| {
            let path = e.instance_path().as_str();
            format!(
                "{} at {}",
                e.kind().keyword(),
                if path.is_empty() { "/" } else { path }
            )
        })
        .collect();
    if problems.is_empty() {
        Ok(())
    } else {
        Err(ModelError::new(
            ModelErrorKind::SchemaMismatch,
            format!(
                "The reply does not match the schema: {}",
                problems.join("; ")
            ),
        ))
    }
}

/// Checks that a schema compiles; used when routes and templates load.
pub fn check_schema(schema: &Value) -> Result<(), ModelError> {
    jsonschema::validator_for(schema).map(|_| ()).map_err(|e| {
        ModelError::config(format!(
            "The output schema is invalid: {}",
            e.kind().keyword()
        ))
    })
}

/// Turns raw model text into the result output. Truncated and refused
/// replies are returned as text without parsing (the engine decides what
/// to do with them); complete replies with a schema must parse and validate.
pub fn finish(
    text: String,
    stop: StopKind,
    schema: Option<&OutputSchema>,
) -> Result<ModelOutput, ModelError> {
    let Some(schema) = schema else {
        return Ok(ModelOutput::Text(text));
    };
    if stop != StopKind::Complete {
        return Ok(ModelOutput::Text(text));
    }
    let value: Value = serde_json::from_str(strip_fence(&text))
        .map_err(|e| ModelError::invalid_output(format!("The reply is not valid JSON: {e}")))?;
    validate(&schema.schema, &value)?;
    Ok(ModelOutput::Json(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema() -> OutputSchema {
        OutputSchema {
            name: "t".into(),
            schema: json!({"type":"object","properties":{"total":{"type":"string"}},"required":["total"],"additionalProperties":false}),
        }
    }

    #[test]
    fn parses_validates_and_strips_fences() {
        let out = finish(
            "```json\n{\"total\":\"1.00\"}\n```".into(),
            StopKind::Complete,
            Some(&schema()),
        )
        .unwrap();
        assert_eq!(out, ModelOutput::Json(json!({"total":"1.00"})));
        let err = finish("{\"total\": 5}".into(), StopKind::Complete, Some(&schema())).unwrap_err();
        assert_eq!(err.kind, ModelErrorKind::SchemaMismatch);
        assert!(err.detail.contains("type at /total"), "{}", err.detail);
        assert!(!err.detail.contains('5'));
        let err = finish("{\"total\": ".into(), StopKind::Complete, Some(&schema())).unwrap_err();
        assert_eq!(err.kind, ModelErrorKind::InvalidOutput);
        // Truncated replies are not parsed.
        assert!(matches!(
            finish("{\"tot".into(), StopKind::Truncated, Some(&schema())).unwrap(),
            ModelOutput::Text(_)
        ));
        assert!(matches!(
            finish("plain".into(), StopKind::Complete, None).unwrap(),
            ModelOutput::Text(_)
        ));
    }
}
