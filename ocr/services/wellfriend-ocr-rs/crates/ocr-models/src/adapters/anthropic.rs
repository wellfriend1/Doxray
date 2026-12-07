//! Claude on the Anthropic Messages API (plan §5.2, architecture §7.2).
//!
//! - `POST /v1/messages` with `x-api-key` and `anthropic-version: 2026-10-21`,
//!   plus `anthropic-workspace-id` when the key is a user-level key that
//!   names its workspace per request.
//! - Images as base64 `image` blocks; the system prompt as one text block
//!   marked `cache_control: ephemeral`.
//! - Structured output through `output_config.format` (JSON schema) and
//!   effort through `output_config.effort`.
//! - Never sends `temperature`, `top_p`, `top_k` or an assistant prefill.
//! - Thinking: explicit `{"type":"adaptive"}`, or off where the model allows
//!   it: `{"type":"disabled"}`, or `{"type":"between_tools"}` for a model
//!   that refuses `disabled` (the registry entry's thinking control).
//! - Message Batches (`/v1/messages/batches`) and token counting.

use std::collections::BTreeMap;
use std::time::Instant;

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::error::{ModelError, ModelErrorKind};
use crate::http::{HttpClient, HttpClientConfig, HttpRequest, HttpResponse};
use crate::model::{RawReply, VisionModel, assemble, check_request, u64_at};
use crate::secrets::{KeyFormat, Secret, read_key_file, read_secret_file};
use crate::types::{
    BatchCounts, BatchHandle, BatchPoll, ContentPart, CustomId, ModelDescriptor, ModelRequest,
    ModelResult, ProviderKind, StopKind, StructuredOutput, Thinking, ThinkingControl, TokenUsage,
};

pub const API_HOST: &str = "api.anthropic.com";
pub const BASE_URL: &str = "https://api.anthropic.com";
pub const API_VERSION: &str = "2026-10-21";
/// The OCR-only workspace key (plan §10).
pub const KEY_FILE_ENV: &str = "WELLFRIEND_OCR_ANTHROPIC_API_KEY_FILE";
/// Optional: a file holding the `wrkspc_…` id sent as `anthropic-workspace-id`.
/// A user-level key is refused without it; a workspace key needs none.
pub const WORKSPACE_FILE_ENV: &str = "WELLFRIEND_OCR_ANTHROPIC_WORKSPACE_ID_FILE";
const MAX_BATCH_RESULTS_BYTES: usize = 256 * 1024 * 1024;
const MAX_BATCH_REQUESTS: usize = 100_000;

#[derive(Clone, Debug)]
pub struct AnthropicConfig {
    pub base_url: String,
    pub api_version: String,
    pub key: Secret,
    pub workspace: Option<String>,
    pub http: HttpClientConfig,
}

/// A workspace id is `wrkspc_` followed by letters, digits or `_`.
pub fn validate_workspace_id(value: &str) -> Result<String, ModelError> {
    let value = value.trim();
    if !value.starts_with("wrkspc_")
        || value.len() > 128
        || !value.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err(ModelError::new(
            ModelErrorKind::Auth,
            "The OCR provider workspace id format is invalid.",
        ));
    }
    Ok(value.to_owned())
}

impl AnthropicConfig {
    pub fn new(key: Secret) -> Self {
        AnthropicConfig {
            base_url: BASE_URL.into(),
            api_version: API_VERSION.into(),
            key,
            workspace: None,
            http: HttpClientConfig::new([API_HOST]),
        }
    }

    /// Sends `anthropic-workspace-id` on every request.
    pub fn with_workspace(mut self, workspace: &str) -> Result<Self, ModelError> {
        self.workspace = Some(validate_workspace_id(workspace)?);
        Ok(self)
    }

    /// Reads the key with the tools-worker checks (0600, no symlink, `sk-ant-`).
    pub fn from_key_file(path: &str) -> Result<Self, ModelError> {
        Ok(Self::new(read_key_file(path, &KeyFormat::anthropic())?))
    }

    /// Reads the key file named by `WELLFRIEND_OCR_ANTHROPIC_API_KEY_FILE`
    /// and, when set, the workspace file named by
    /// `WELLFRIEND_OCR_ANTHROPIC_WORKSPACE_ID_FILE` (same private-file checks).
    pub fn from_env() -> Result<Self, ModelError> {
        let path = std::env::var(KEY_FILE_ENV).unwrap_or_default();
        if path.trim().is_empty() {
            return Err(ModelError::new(
                ModelErrorKind::Auth,
                "The OCR provider key file is not configured.",
            ));
        }
        let config = Self::from_key_file(path.trim())?;
        let workspace = std::env::var(WORKSPACE_FILE_ENV).unwrap_or_default();
        if workspace.trim().is_empty() {
            return Ok(config);
        }
        config.with_workspace(&read_secret_file(workspace.trim(), 256)?)
    }

    /// Points the adapter at another base URL (a local fixture server).
    pub fn with_base_url(mut self, base_url: &str) -> Result<Self, ModelError> {
        self.http = self.http.allow_base_url(base_url)?;
        self.base_url = base_url.trim_end_matches('/').to_owned();
        Ok(self)
    }
}

pub struct AnthropicModel {
    desc: ModelDescriptor,
    client: HttpClient,
    base_url: String,
    api_version: String,
    key: Secret,
    workspace: Option<String>,
}

impl AnthropicModel {
    pub fn new(desc: ModelDescriptor, config: AnthropicConfig) -> Result<Self, ModelError> {
        if desc.provider != ProviderKind::Anthropic {
            return Err(ModelError::config(
                "The descriptor is not an Anthropic model.",
            ));
        }
        Ok(AnthropicModel {
            desc,
            client: HttpClient::new(config.http)?,
            base_url: config.base_url,
            api_version: config.api_version,
            key: config.key,
            workspace: config.workspace,
        })
    }

    fn request(&self, req: HttpRequest) -> HttpRequest {
        let req = req
            .secret_header("x-api-key", self.key.clone())
            .header("anthropic-version", &self.api_version)
            .header("accept", "application/json");
        match &self.workspace {
            Some(workspace) => req.header("anthropic-workspace-id", workspace),
            None => req,
        }
    }

    fn system_blocks(&self, req: &ModelRequest) -> Option<Value> {
        let mut system = req.system.clone();
        if let Some(schema) = &req.schema
            && self.desc.structured_output != StructuredOutput::NativeJsonSchema
        {
            if !system.is_empty() {
                system.push_str("\n\n");
            }
            system.push_str(&crate::output::json_only_instruction(schema));
        }
        if system.is_empty() {
            return None;
        }
        let mut block = json!({"type": "text", "text": system});
        if req.cache.system_prompt && self.desc.prompt_caching {
            block["cache_control"] = json!({"type": "ephemeral"});
        }
        Some(json!([block]))
    }

    fn messages(req: &ModelRequest) -> Value {
        let content: Vec<Value> = req
            .content
            .iter()
            .map(|part| match part {
                ContentPart::Text(text) => json!({"type": "text", "text": text}),
                ContentPart::Image(image) => json!({
                    "type": "image",
                    "source": {"type": "base64", "media_type": image.media_type.as_mime(), "data": image.base64()}
                }),
            })
            .collect();
        json!([{"role": "user", "content": content}])
    }

    /// The `/v1/messages` body. Public so fixture tests can pin the shape.
    pub fn build_body(&self, req: &ModelRequest) -> Result<Value, ModelError> {
        check_request(&self.desc, req)?;
        let mut body = json!({
            "model": self.desc.provider_model,
            "max_tokens": req.max_output_tokens,
            "messages": Self::messages(req),
        });
        if let Some(system) = self.system_blocks(req) {
            body["system"] = system;
        }
        let mut output_config = serde_json::Map::new();
        if self.desc.supports_effort {
            output_config.insert("effort".into(), json!(req.effort.as_str()));
        }
        if let Some(schema) = &req.schema
            && self.desc.structured_output == StructuredOutput::NativeJsonSchema
        {
            output_config.insert(
                "format".into(),
                json!({"type": "json_schema", "schema": schema.schema}),
            );
        }
        if !output_config.is_empty() {
            body["output_config"] = Value::Object(output_config);
        }
        match (self.desc.thinking, req.thinking) {
            (ThinkingControl::None, _) => {}
            (_, Thinking::Adaptive) => body["thinking"] = json!({"type": "adaptive"}),
            (ThinkingControl::BetweenToolsUpTo(_), Thinking::Off) => {
                body["thinking"] = json!({"type": "between_tools"})
            }
            (_, Thinking::Off) => body["thinking"] = json!({"type": "disabled"}),
        }
        Ok(body)
    }

    fn parse_message(
        &self,
        req: &ModelRequest,
        message: &Value,
        resp: Option<&HttpResponse>,
        batch: bool,
        latency: std::time::Duration,
    ) -> Result<ModelResult, ModelError> {
        let text: String = message
            .get("content")
            .and_then(Value::as_array)
            .map(|blocks| {
                blocks
                    .iter()
                    .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                    .filter_map(|b| b.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default();
        let usage_v = message.get("usage").cloned().unwrap_or_default();
        let usage = TokenUsage {
            input_tokens: u64_at(&usage_v, "input_tokens"),
            output_tokens: u64_at(&usage_v, "output_tokens"),
            cache_read_tokens: u64_at(&usage_v, "cache_read_input_tokens"),
            cache_write_tokens: u64_at(&usage_v, "cache_creation_input_tokens"),
        };
        let rate_limit = resp.and_then(HttpResponse::rate_limit);
        let stop = match message.get("stop_reason").and_then(Value::as_str) {
            Some("end_turn" | "stop_sequence") => StopKind::Complete,
            Some("max_tokens" | "model_context_window_exceeded") => StopKind::Truncated,
            Some("refusal") => StopKind::Refused,
            other => {
                let cost = self.desc.cost(&usage, batch);
                return Err(ModelError::invalid_output(format!(
                    "anthropic: unexpected stop_reason {}",
                    other.unwrap_or("<missing>")
                ))
                .with_spend(usage, cost));
            }
        };
        let refusal_category = (stop == StopKind::Refused)
            .then(|| {
                message
                    .pointer("/stop_details/category")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .flatten();
        assemble(
            &self.desc,
            req,
            RawReply {
                text,
                stop,
                usage,
                refusal_category,
                latency,
                rate_limit,
            },
            batch,
        )
    }

    /// `POST /v1/messages/count_tokens`: exact prompt size before sending
    /// (architecture §7.2 keeps Haiku prompts under 100K tokens).
    pub async fn count_tokens(&self, req: &ModelRequest) -> Result<u64, ModelError> {
        let full = self.build_body(req)?;
        let mut body = json!({"model": full["model"], "messages": full["messages"]});
        if let Some(system) = full.get("system") {
            body["system"] = system.clone();
        }
        if let Some(thinking) = full.get("thinking") {
            body["thinking"] = thinking.clone();
        }
        let resp = self
            .client
            .send(self.request(HttpRequest::post_json(
                format!("{}/v1/messages/count_tokens", self.base_url),
                &body,
            )))
            .await?;
        if !resp.ok() {
            return Err(resp.error("anthropic"));
        }
        resp.json()?
            .get("input_tokens")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                ModelError::invalid_output("anthropic: count_tokens returned no input_tokens")
            })
    }

    fn batch_id_segment(id: &str) -> Result<&str, ModelError> {
        if !id.is_empty()
            && id.len() <= 256
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            Ok(id)
        } else {
            Err(ModelError::invalid_output("anthropic: unexpected batch id"))
        }
    }

    fn batch_item(&self, req: &ModelRequest, result: &Value) -> Result<ModelResult, ModelError> {
        match result.get("type").and_then(Value::as_str) {
            Some("succeeded") => {
                let message = result.get("message").cloned().unwrap_or_default();
                self.parse_message(req, &message, None, true, std::time::Duration::ZERO)
            }
            Some("errored") => {
                let err_type = result
                    .pointer("/error/error/type")
                    .and_then(Value::as_str)
                    .unwrap_or("error");
                let kind = match err_type {
                    "invalid_request_error" => ModelErrorKind::BadRequest,
                    "rate_limit_error" => ModelErrorKind::RateLimited,
                    "overloaded_error" => ModelErrorKind::Overloaded,
                    "authentication_error" | "permission_error" => ModelErrorKind::Auth,
                    _ => ModelErrorKind::Server,
                };
                Err(ModelError::new(
                    kind,
                    format!("anthropic batch: {err_type}"),
                ))
            }
            Some(other @ ("canceled" | "expired")) => Err(ModelError::new(
                ModelErrorKind::Timeout,
                format!("anthropic batch: request {other}"),
            )),
            _ => Err(ModelError::invalid_output(
                "anthropic batch: unknown result type",
            )),
        }
    }
}

#[async_trait]
impl VisionModel for AnthropicModel {
    fn descriptor(&self) -> &ModelDescriptor {
        &self.desc
    }

    async fn run(&self, req: ModelRequest) -> Result<ModelResult, ModelError> {
        let body = self.build_body(&req)?;
        let started = Instant::now();
        let resp = self
            .client
            .send(self.request(HttpRequest::post_json(
                format!("{}/v1/messages", self.base_url),
                &body,
            )))
            .await?;
        if !resp.ok() {
            return Err(resp.error("anthropic"));
        }
        let message = resp.json()?;
        self.parse_message(&req, &message, Some(&resp), false, started.elapsed())
    }

    /// Requests are sent with provider ids `r0..rN`; the handle maps them
    /// back, so callers may use any custom id format (the plan's
    /// `job:page:role:attempt` contains colons, which the API rejects).
    async fn submit_batch(
        &self,
        reqs: Vec<(CustomId, ModelRequest)>,
    ) -> Result<BatchHandle, ModelError> {
        if !self.desc.batch {
            return Err(ModelError::unsupported("This model has no batch API."));
        }
        if reqs.is_empty() || reqs.len() > MAX_BATCH_REQUESTS {
            return Err(ModelError::config("A batch needs 1 to 100,000 requests."));
        }
        let mut requests = Vec::with_capacity(reqs.len());
        let mut submitted = Vec::with_capacity(reqs.len());
        let mut schemas = BTreeMap::new();
        for (i, (custom_id, req)) in reqs.iter().enumerate() {
            if submitted.contains(custom_id) {
                return Err(ModelError::config("Batch custom ids must be unique."));
            }
            requests.push(json!({"custom_id": format!("r{i}"), "params": self.build_body(req)?}));
            submitted.push(custom_id.clone());
            if let Some(schema) = &req.schema {
                schemas.insert(
                    custom_id.clone(),
                    json!({"name": schema.name, "schema": schema.schema}),
                );
            }
        }
        let resp = self
            .client
            .send(self.request(HttpRequest::post_json(
                format!("{}/v1/messages/batches", self.base_url),
                &json!({"requests": requests}),
            )))
            .await?;
        if !resp.ok() {
            return Err(resp.error("anthropic"));
        }
        let id = resp
            .json()?
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_default();
        Self::batch_id_segment(&id)?;
        Ok(BatchHandle {
            id,
            provider: ProviderKind::Anthropic,
            model_key: self.desc.key.clone(),
            submitted,
            schemas,
        })
    }

    async fn poll_batch(&self, handle: &BatchHandle) -> Result<BatchPoll, ModelError> {
        let id = Self::batch_id_segment(&handle.id)?;
        let resp = self
            .client
            .send(self.request(HttpRequest::get(format!(
                "{}/v1/messages/batches/{id}",
                self.base_url
            ))))
            .await?;
        if !resp.ok() {
            return Err(resp.error("anthropic"));
        }
        let status = resp.json()?;
        let counts_v = status.get("request_counts").cloned().unwrap_or_default();
        let counts = BatchCounts {
            processing: u64_at(&counts_v, "processing"),
            succeeded: u64_at(&counts_v, "succeeded"),
            errored: u64_at(&counts_v, "errored"),
            canceled: u64_at(&counts_v, "canceled"),
            expired: u64_at(&counts_v, "expired"),
        };
        if status.get("processing_status").and_then(Value::as_str) != Some("ended") {
            return Ok(BatchPoll::InProgress(counts));
        }
        let results_url = status
            .get("results_url")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ModelError::invalid_output("anthropic: ended batch has no results_url")
            })?;
        if !self.client.approved(results_url) {
            return Err(ModelError::config(
                "anthropic: batch results_url is not on the egress allowlist",
            ));
        }
        let mut get = self.request(HttpRequest::get(results_url));
        get.max_response_bytes = Some(MAX_BATCH_RESULTS_BYTES);
        let resp = self.client.send(get).await?;
        if !resp.ok() {
            return Err(resp.error("anthropic"));
        }
        // Rebuild minimal requests from the handle so the shared output
        // check (schema validation) runs on batch results too.
        let mut out = BTreeMap::new();
        for line in resp
            .body
            .split(|b| *b == b'\n')
            .filter(|l| !l.iter().all(u8::is_ascii_whitespace))
        {
            let row: Value = serde_json::from_slice(line).map_err(|_| {
                ModelError::invalid_output("anthropic: batch results line is not JSON")
            })?;
            let provider_id = row.get("custom_id").and_then(Value::as_str).unwrap_or("");
            let Some(index) = provider_id
                .strip_prefix('r')
                .and_then(|n| n.parse::<usize>().ok())
            else {
                continue;
            };
            let Some(custom_id) = handle.submitted.get(index) else {
                continue;
            };
            let mut req = ModelRequest::new(crate::types::Role::Transcribe, "", "");
            if let Some(schema) = handle.schemas.get(custom_id) {
                req.schema = serde_json::from_value(schema.clone()).ok();
            }
            let outcome = self.batch_item(&req, row.get("result").unwrap_or(&Value::Null));
            out.insert(custom_id.clone(), outcome);
        }
        for custom_id in &handle.submitted {
            out.entry(custom_id.clone()).or_insert_with(|| {
                Err(ModelError::invalid_output(
                    "anthropic batch: result missing",
                ))
            });
        }
        Ok(BatchPoll::Ended(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Effort, ImageMediaType, ImagePart, Role};

    fn model() -> AnthropicModel {
        AnthropicModel::new(
            ModelDescriptor::claude_haiku_5_5(),
            AnthropicConfig::new(Secret::new("sk-ant-test-0000000000000000000")),
        )
        .unwrap()
    }

    #[test]
    fn body_has_cached_system_image_blocks_and_no_sampling_params() {
        let req = ModelRequest::new(Role::Extract, "You extract.", "extract-v1")
            .image(ImagePart::new(
                ImageMediaType::Jpeg,
                vec![0xff, 0xd8, 0xff],
                100,
                200,
            ))
            .text("Page 1")
            .with_schema("invoice", json!({"type": "object"}));
        let req = ModelRequest {
            effort: Effort::Medium,
            thinking: Thinking::Adaptive,
            max_output_tokens: 8000,
            ..req
        };
        let body = model().build_body(&req).unwrap();
        assert_eq!(body["model"], "claude-haiku-5-5");
        assert_eq!(body["max_tokens"], 8000);
        assert_eq!(
            body["system"][0]["cache_control"],
            json!({"type": "ephemeral"})
        );
        assert_eq!(
            body["messages"][0]["content"][0]["source"]["media_type"],
            "image/jpeg"
        );
        assert_eq!(body["messages"][0]["content"][0]["source"]["data"], "/9j/");
        assert_eq!(body["output_config"]["format"]["type"], "json_schema");
        assert_eq!(body["output_config"]["effort"], "medium");
        assert_eq!(body["thinking"], json!({"type": "adaptive"}));
        for banned in ["temperature", "top_p", "top_k"] {
            assert!(body.get(banned).is_none());
        }
        assert_eq!(
            body["messages"].as_array().unwrap().len(),
            1,
            "no assistant prefill"
        );
    }

    #[test]
    fn thinking_off_is_refused_above_high_effort() {
        let base = ModelRequest::new(Role::Transcribe, "s", "v").text("x");
        let ok = model()
            .build_body(&ModelRequest {
                effort: Effort::High,
                ..base.clone()
            })
            .unwrap();
        assert_eq!(ok["thinking"], json!({"type": "disabled"}));
        let err = model()
            .build_body(&ModelRequest {
                effort: Effort::Xhigh,
                ..base
            })
            .unwrap_err();
        assert_eq!(err.kind, ModelErrorKind::Config);
    }

    /// A registry model that refuses `disabled` turns thinking off with
    /// `between_tools` (same effort limit); one whose thinking is always on
    /// refuses a thinking-off step before anything is sent.
    #[test]
    fn thinking_off_follows_the_registry_entry_s_control() {
        let base = ModelRequest::new(Role::Transcribe, "s", "v").text("x");
        let with = |thinking| {
            let mut desc = ModelDescriptor::claude_haiku_5_5();
            desc.key = "anthropic/registry-model".into();
            desc.provider_model = "registry-model".into();
            desc.thinking = thinking;
            AnthropicModel::new(
                desc,
                AnthropicConfig::new(Secret::new("sk-ant-test-0000000000000000000")),
            )
            .unwrap()
        };
        let between = with(ThinkingControl::BetweenToolsUpTo(Effort::High));
        let body = between.build_body(&base).unwrap();
        assert_eq!(body["thinking"], json!({"type": "between_tools"}));
        assert_eq!(body["model"], "registry-model");
        assert_eq!(body["output_config"]["effort"], "low");
        let err = between
            .build_body(&ModelRequest {
                effort: Effort::Max,
                ..base.clone()
            })
            .unwrap_err();
        assert_eq!(err.kind, ModelErrorKind::Config);
        let adaptive = between
            .build_body(&ModelRequest {
                thinking: Thinking::Adaptive,
                ..base.clone()
            })
            .unwrap();
        assert_eq!(adaptive["thinking"], json!({"type": "adaptive"}));
        let always = with(ThinkingControl::AlwaysOn);
        assert_eq!(
            always.build_body(&base).unwrap_err().kind,
            ModelErrorKind::Config
        );
    }

    #[test]
    fn oversized_images_are_refused_before_sending() {
        let req = ModelRequest::new(Role::Transcribe, "s", "v").image(ImagePart::new(
            ImageMediaType::Png,
            vec![0],
            2000,
            100,
        ));
        assert_eq!(
            model().build_body(&req).unwrap_err().kind,
            ModelErrorKind::ImageTooLarge
        );
    }
}
