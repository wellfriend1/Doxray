//! Google Gemini: `POST {base}/v1beta/models/{model}:generateContent` with
//! `inline_data` image parts, `generationConfig.responseMimeType` and
//! `responseSchema`, and the key in the `x-goog-api-key` header.

use std::time::Instant;

use async_trait::async_trait;
use serde_json::{Map, Value, json};

use crate::error::ModelError;
use crate::http::{HttpClient, HttpClientConfig, HttpRequest};
use crate::model::{RawReply, VisionModel, assemble, check_request, u64_at};
use crate::output::json_only_instruction;
use crate::secrets::{KeyFormat, Secret, read_key_file};
use crate::types::{
    ContentPart, ModelDescriptor, ModelRequest, ModelResult, StopKind, StructuredOutput, TokenUsage,
};

pub const API_HOST: &str = "generativelanguage.googleapis.com";
pub const BASE_URL: &str = "https://generativelanguage.googleapis.com";

#[derive(Clone, Debug)]
pub struct GeminiConfig {
    pub base_url: String,
    pub key: Secret,
    pub http: HttpClientConfig,
}

impl GeminiConfig {
    pub fn new(key: Secret) -> Self {
        GeminiConfig {
            base_url: BASE_URL.into(),
            key,
            http: HttpClientConfig::new([API_HOST]),
        }
    }

    pub fn from_key_file(path: &str) -> Result<Self, ModelError> {
        Ok(Self::new(read_key_file(path, &KeyFormat::opaque())?))
    }

    pub fn with_base_url(mut self, base_url: &str) -> Result<Self, ModelError> {
        self.http = self.http.allow_base_url(base_url)?;
        self.base_url = base_url.trim_end_matches('/').to_owned();
        Ok(self)
    }
}

pub struct GeminiModel {
    desc: ModelDescriptor,
    client: HttpClient,
    config: GeminiConfig,
}

/// Gemini's `responseSchema` is an OpenAPI subset: drop JSON-Schema-only
/// keywords and turn `type: [T, "null"]` into `type: T, nullable: true`.
/// The full schema is still enforced in code after the reply.
pub fn to_gemini_schema(schema: &Value) -> Value {
    match schema {
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                match k.as_str() {
                    "$schema"
                    | "$id"
                    | "additionalProperties"
                    | "$defs"
                    | "definitions"
                    | "examples" => {}
                    "type" => {
                        if let Value::Array(types) = v {
                            let non_null: Vec<&Value> = types
                                .iter()
                                .filter(|t| t.as_str() != Some("null"))
                                .collect();
                            if non_null.len() < types.len() {
                                out.insert("nullable".into(), Value::Bool(true));
                            }
                            out.insert(
                                "type".into(),
                                non_null
                                    .first()
                                    .map(|t| (*t).clone())
                                    .unwrap_or(Value::Null),
                            );
                        } else {
                            out.insert(k.clone(), v.clone());
                        }
                    }
                    "properties" => {
                        let props = v
                            .as_object()
                            .map(|p| {
                                p.iter()
                                    .map(|(name, s)| (name.clone(), to_gemini_schema(s)))
                                    .collect::<Map<_, _>>()
                            })
                            .unwrap_or_default();
                        out.insert(k.clone(), Value::Object(props));
                    }
                    _ => {
                        out.insert(k.clone(), to_gemini_schema(v));
                    }
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(to_gemini_schema).collect()),
        other => other.clone(),
    }
}

impl GeminiModel {
    pub fn new(desc: ModelDescriptor, config: GeminiConfig) -> Result<Self, ModelError> {
        let client = HttpClient::new(config.http.clone())?;
        Ok(GeminiModel {
            desc,
            client,
            config,
        })
    }

    fn model_segment(&self) -> Result<&str, ModelError> {
        let m = self.desc.provider_model.as_str();
        if !m.is_empty()
            && m.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
        {
            Ok(m)
        } else {
            Err(ModelError::config(
                "The Gemini model id has unexpected characters.",
            ))
        }
    }

    pub fn build_body(&self, req: &ModelRequest) -> Result<Value, ModelError> {
        check_request(&self.desc, req)?;
        let mut system = req.system.clone();
        let parts: Vec<Value> = req
            .content
            .iter()
            .map(|part| match part {
                ContentPart::Text(text) => json!({"text": text}),
                ContentPart::Image(image) => {
                    json!({"inline_data": {"mime_type": image.media_type.as_mime(), "data": image.base64()}})
                }
            })
            .collect();
        let mut generation = json!({"maxOutputTokens": req.max_output_tokens});
        if let Some(schema) = &req.schema {
            match self.desc.structured_output {
                StructuredOutput::NativeJsonSchema => {
                    generation["responseMimeType"] = json!("application/json");
                    generation["responseSchema"] = to_gemini_schema(&schema.schema);
                }
                StructuredOutput::JsonMode => {
                    generation["responseMimeType"] = json!("application/json");
                    system.push_str("\n\n");
                    system.push_str(&json_only_instruction(schema));
                }
                StructuredOutput::PromptOnly => {
                    system.push_str("\n\n");
                    system.push_str(&json_only_instruction(schema));
                }
            }
        }
        let mut body =
            json!({"contents": [{"role": "user", "parts": parts}], "generationConfig": generation});
        let system = system.trim();
        if !system.is_empty() {
            body["systemInstruction"] = json!({"parts": [{"text": system}]});
        }
        Ok(body)
    }
}

#[async_trait]
impl VisionModel for GeminiModel {
    fn descriptor(&self) -> &ModelDescriptor {
        &self.desc
    }

    async fn run(&self, req: ModelRequest) -> Result<ModelResult, ModelError> {
        let body = self.build_body(&req)?;
        let url = format!(
            "{}/v1beta/models/{}:generateContent",
            self.config.base_url,
            self.model_segment()?
        );
        let http = HttpRequest::post_json(url, &body)
            .secret_header("x-goog-api-key", self.config.key.clone());
        let started = Instant::now();
        let resp = self.client.send(http).await?;
        if !resp.ok() {
            return Err(resp.error("gemini"));
        }
        let v = resp.json()?;
        let candidate = v.pointer("/candidates/0").cloned().unwrap_or_default();
        let text: String = candidate
            .pointer("/content/parts")
            .and_then(Value::as_array)
            .map(|parts| {
                parts
                    .iter()
                    .filter(|p| p.get("thought").and_then(Value::as_bool) != Some(true))
                    .filter_map(|p| p.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default();
        let blocked = v
            .pointer("/promptFeedback/blockReason")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let finish = candidate
            .get("finishReason")
            .and_then(Value::as_str)
            .unwrap_or("STOP");
        let stop = if blocked.is_some() {
            StopKind::Refused
        } else {
            match finish {
                "MAX_TOKENS" => StopKind::Truncated,
                "SAFETY" | "RECITATION" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII"
                | "IMAGE_SAFETY" => StopKind::Refused,
                _ => StopKind::Complete,
            }
        };
        let u = v.get("usageMetadata").cloned().unwrap_or_default();
        let cached = u64_at(&u, "cachedContentTokenCount");
        let usage = TokenUsage {
            input_tokens: u64_at(&u, "promptTokenCount").saturating_sub(cached),
            // Thinking tokens are billed as output.
            output_tokens: u64_at(&u, "candidatesTokenCount") + u64_at(&u, "thoughtsTokenCount"),
            cache_read_tokens: cached,
            cache_write_tokens: 0,
        };
        let refusal_category =
            (stop == StopKind::Refused).then(|| blocked.unwrap_or_else(|| finish.to_owned()));
        let reply = RawReply {
            text,
            stop,
            usage,
            refusal_category,
            latency: started.elapsed(),
            rate_limit: resp.rate_limit(),
        };
        assemble(&self.desc, &req, reply, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_conversion_drops_unsupported_keywords() {
        let s = json!({
            "type": "object", "additionalProperties": false, "$schema": "x",
            "properties": {"a": {"type": ["string", "null"]}, "b": {"type": "array", "items": {"type": "integer", "additionalProperties": false}}},
            "required": ["a"]
        });
        let g = to_gemini_schema(&s);
        assert!(g.get("additionalProperties").is_none() && g.get("$schema").is_none());
        assert_eq!(
            g["properties"]["a"],
            json!({"type": "string", "nullable": true})
        );
        assert_eq!(g["properties"]["b"]["items"], json!({"type": "integer"}));
        assert_eq!(g["required"], json!(["a"]));
    }
}
