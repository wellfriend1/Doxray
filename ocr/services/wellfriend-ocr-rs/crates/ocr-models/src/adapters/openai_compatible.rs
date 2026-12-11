//! Any server that speaks Chat Completions: OpenAI, vLLM, Ollama, LM
//! Studio, OpenRouter, self-hosted open-weight vision models.
//! `POST {base_url}/chat/completions`, images as data URLs,
//! `response_format: json_schema` where the descriptor says it is native.

use std::time::Instant;

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::error::ModelError;
use crate::http::{HttpClient, HttpClientConfig, HttpRequest};
use crate::model::{RawReply, VisionModel, assemble, check_request, u64_at};
use crate::output::json_only_instruction;
use crate::secrets::{KeyFormat, Secret, read_key_file};
use crate::types::{
    ContentPart, ModelDescriptor, ModelRequest, ModelResult, StopKind, StructuredOutput, TokenUsage,
};

#[derive(Clone, Debug)]
pub struct OpenAiCompatibleConfig {
    /// e.g. `https://api.openai.com/v1`, `http://127.0.0.1:8000/v1` (vLLM).
    pub base_url: String,
    /// Bearer key; `None` for local servers that need none (Ollama).
    pub key: Option<Secret>,
    /// `max_tokens` (vLLM, Ollama, OpenRouter) or `max_completion_tokens` (OpenAI).
    pub max_tokens_field: String,
    /// Send `reasoning_effort` from the request's effort.
    pub send_reasoning_effort: bool,
    pub openrouter_private_routing: bool,
    /// Pin a named zero-price OpenRouter variant with no paid fallback.
    pub openrouter_free_only: bool,
    /// Select the lowest supported effort for the reasoning-required Muse Ember variant.
    pub openrouter_minimal_reasoning: bool,
    pub extra_headers: Vec<(String, String)>,
    pub http: HttpClientConfig,
}

impl OpenAiCompatibleConfig {
    pub fn new(base_url: &str, key: Option<Secret>) -> Result<Self, ModelError> {
        Ok(OpenAiCompatibleConfig {
            base_url: base_url.trim_end_matches('/').to_owned(),
            key,
            max_tokens_field: "max_tokens".into(),
            send_reasoning_effort: false,
            openrouter_private_routing: false,
            openrouter_free_only: false,
            openrouter_minimal_reasoning: false,
            extra_headers: Vec::new(),
            http: HttpClientConfig::new(Vec::<String>::new()).allow_base_url(base_url)?,
        })
    }

    pub fn with_key_file(base_url: &str, key_file: &str) -> Result<Self, ModelError> {
        Self::new(
            base_url,
            Some(read_key_file(key_file, &KeyFormat::opaque())?),
        )
    }
}

pub struct OpenAiCompatibleModel {
    desc: ModelDescriptor,
    client: HttpClient,
    config: OpenAiCompatibleConfig,
}

/// Schema names must be `[a-zA-Z0-9_-]{1,64}` for OpenAI.
pub(super) fn schema_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(64)
        .collect();
    if cleaned.is_empty() {
        "output".into()
    } else {
        cleaned
    }
}

impl OpenAiCompatibleModel {
    pub fn new(desc: ModelDescriptor, config: OpenAiCompatibleConfig) -> Result<Self, ModelError> {
        if config.openrouter_minimal_reasoning
            && (!config.openrouter_free_only || desc.provider_model != "meta/muse-ember-1.1:free")
        {
            return Err(ModelError::config(
                "Minimal reasoning requires the free Muse Ember variant.",
            ));
        }
        if config.openrouter_free_only
            && (config.base_url != "https://openrouter.ai/api/v1"
                || !desc.provider_model.ends_with(":free"))
        {
            return Err(ModelError::config(
                "Free-only routing requires an explicit OpenRouter free variant.",
            ));
        }
        let client = HttpClient::new(config.http.clone())?;
        Ok(OpenAiCompatibleModel {
            desc,
            client,
            config,
        })
    }

    pub fn build_body(&self, req: &ModelRequest) -> Result<Value, ModelError> {
        check_request(&self.desc, req)?;
        let mut system = req.system.clone();
        if let Some(schema) = &req.schema
            && self.desc.structured_output != StructuredOutput::NativeJsonSchema
        {
            if !system.is_empty() {
                system.push_str("\n\n");
            }
            system.push_str(&json_only_instruction(schema));
        }
        let content: Vec<Value> = req
            .content
            .iter()
            .map(|part| match part {
                ContentPart::Text(text) => json!({"type": "text", "text": text}),
                ContentPart::Image(image) => json!({
                    "type": "image_url",
                    "image_url": {"url": format!("data:{};base64,{}", image.media_type.as_mime(), image.base64())}
                }),
            })
            .collect();
        let mut messages = Vec::new();
        if !system.is_empty() {
            messages.push(json!({"role": "system", "content": system}));
        }
        messages.push(json!({"role": "user", "content": content}));
        let mut body = json!({"model": self.desc.provider_model, "messages": messages});
        body[self.config.max_tokens_field.as_str()] = json!(req.max_output_tokens);
        if let Some(schema) = &req.schema {
            match self.desc.structured_output {
                StructuredOutput::NativeJsonSchema => {
                    body["response_format"] = json!({
                        "type": "json_schema",
                        "json_schema": {"name": schema_name(&schema.name), "schema": schema.schema, "strict": true}
                    });
                }
                StructuredOutput::JsonMode => {
                    body["response_format"] = json!({"type": "json_object"})
                }
                StructuredOutput::PromptOnly => {}
            }
        }
        if self.config.send_reasoning_effort && self.desc.supports_effort {
            body["reasoning_effort"] = json!(req.effort.as_str());
        }
        if self.config.openrouter_private_routing {
            body["provider"] = json!({"zdr": true, "data_collection": "deny", "require_parameters": true, "allow_fallbacks": false});
            body["reasoning"] =
                json!({"enabled": req.thinking == crate::types::Thinking::Adaptive});
        }
        if self.config.openrouter_free_only {
            body["provider"]["require_parameters"] = json!(true);
            body["provider"]["allow_fallbacks"] = json!(false);
            body["provider"]["max_price"] = json!({
                "prompt": "0", "completion": "0", "request": "0", "image": "0"
            });
        }
        if self.config.openrouter_minimal_reasoning {
            body["reasoning"] = json!({"effort": "minimal", "exclude": true});
        }
        Ok(body)
    }
}

#[async_trait]
impl VisionModel for OpenAiCompatibleModel {
    fn descriptor(&self) -> &ModelDescriptor {
        &self.desc
    }

    async fn run(&self, req: ModelRequest) -> Result<ModelResult, ModelError> {
        let body = self.build_body(&req)?;
        let mut http =
            HttpRequest::post_json(format!("{}/chat/completions", self.config.base_url), &body)
                .header("accept", "application/json");
        if let Some(key) = &self.config.key {
            http = http.secret_header(
                "authorization",
                Secret::new(format!("Bearer {}", key.expose())),
            );
        }
        for (name, value) in &self.config.extra_headers {
            http = http.header(name, value);
        }
        let started = Instant::now();
        let resp = self.client.send(http).await?;
        if !resp.ok() {
            return Err(resp.error("openai_compatible"));
        }
        let v = resp.json()?;
        let choice = v.pointer("/choices/0").cloned().unwrap_or_default();
        let message = choice.get("message").cloned().unwrap_or_default();
        let refusal = message
            .get("refusal")
            .and_then(Value::as_str)
            .filter(|r| !r.is_empty())
            .is_some();
        let stop = match choice.get("finish_reason").and_then(Value::as_str) {
            _ if refusal => StopKind::Refused,
            Some("length") => StopKind::Truncated,
            Some("content_filter") => StopKind::Refused,
            _ => StopKind::Complete,
        };
        let text = message
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let u = v.get("usage").cloned().unwrap_or_default();
        let cached = v
            .pointer("/usage/prompt_tokens_details/cached_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let usage = TokenUsage {
            input_tokens: u64_at(&u, "prompt_tokens").saturating_sub(cached),
            output_tokens: u64_at(&u, "completion_tokens"),
            cache_read_tokens: cached,
            cache_write_tokens: 0,
        };
        let reply = RawReply {
            text,
            stop,
            usage,
            refusal_category: None,
            latency: started.elapsed(),
            rate_limit: resp.rate_limit(),
        };
        if self.config.openrouter_free_only {
            let cost = openrouter_cost(&u).ok_or_else(|| {
                ModelError::config("OpenRouter free response omitted valid usage cost.")
            })?;
            let mut result = assemble(&self.desc, &req, reply, false)
                .map_err(|error| error.with_spend(usage, cost))?;
            result.cost_micro_usd = cost;
            return Ok(result);
        }
        assemble(&self.desc, &req, reply, false)
    }
}

pub(super) fn openrouter_cost(usage: &Value) -> Option<u64> {
    let cost = usage["cost"].as_f64().filter(|cost| *cost >= 0.0)?;
    Some((cost * 1_000_000.0).ceil() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{ImageMediaType, ImagePart, ProviderKind, Role, Thinking};

    #[test]
    fn openrouter_requests_pin_model_and_private_vision_routing() {
        let mut config = OpenAiCompatibleConfig::new("https://openrouter.ai/api/v1", None).unwrap();
        config.openrouter_private_routing = true;
        let mut descriptor = ModelDescriptor::generic(
            "openrouter/publisher/vision-model",
            ProviderKind::OpenaiCompatible,
            "publisher/vision-model",
        );
        descriptor.structured_output = StructuredOutput::NativeJsonSchema;
        let model = OpenAiCompatibleModel::new(descriptor, config).unwrap();
        let mut request = ModelRequest::new(Role::Extract, "Read a page.", "test")
            .text("Read one image.")
            .with_schema("ocr", json!({"type": "object"}))
            .image(ImagePart::new(ImageMediaType::Png, vec![0_u8], 1, 1));
        request.thinking = Thinking::Off;
        let body = model.build_body(&request).unwrap();
        assert_eq!(body["model"], "publisher/vision-model");
        assert_eq!(
            body["provider"],
            json!({
                "zdr": true, "data_collection": "deny", "require_parameters": true, "allow_fallbacks": false,
            })
        );
        assert_eq!(body["reasoning"], json!({"enabled": false}));
        assert_eq!(body["response_format"]["type"], "json_schema");
        assert_eq!(body["messages"][1]["content"][1]["type"], "image_url");
    }

    #[test]
    fn free_openrouter_requests_disallow_paid_fallbacks_and_pin_max_prices() {
        let mut config = OpenAiCompatibleConfig::new("https://openrouter.ai/api/v1", None).unwrap();
        config.openrouter_free_only = true;
        let descriptor =
            |model| ModelDescriptor::generic("fixture", ProviderKind::OpenaiCompatible, model);
        assert!(OpenAiCompatibleModel::new(descriptor("publisher/model"), config.clone()).is_err());
        let model = OpenAiCompatibleModel::new(descriptor("publisher/model:free"), config).unwrap();
        let body = model
            .build_body(&ModelRequest::new(Role::Extract, "Read.", "test").text("sample"))
            .unwrap();
        assert_eq!(body["model"], "publisher/model:free");
        assert!(body.get("models").is_none());
        assert_eq!(
            body["provider"],
            json!({
                "require_parameters": true,
                "allow_fallbacks": false,
                "max_price": {"prompt": "0", "completion": "0", "image": "0", "request": "0"}
            })
        );
    }
}
