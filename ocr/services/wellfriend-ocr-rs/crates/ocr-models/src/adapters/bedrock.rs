//! Models on Amazon Bedrock through the Converse API:
//! `POST https://bedrock-runtime.{region}.amazonaws.com/model/{modelId}/converse`,
//! signed with SigV4 (see `sigv4.rs`). Image blocks are
//! `{"image":{"format":"jpeg","source":{"bytes":"<b64>"}}}`. Converse has no
//! JSON-schema mode, so structured roles get the JSON-only instruction and
//! the shared output check.

use std::time::{Instant, SystemTime};

use async_trait::async_trait;
use reqwest::Url;
use serde_json::{Value, json};

use super::sigv4::{self, AwsCredentials, SignInput};
use crate::error::{ModelError, ModelErrorKind};
use crate::http::{HttpClient, HttpClientConfig, HttpRequest};
use crate::model::{RawReply, VisionModel, assemble, check_request, u64_at};
use crate::output::json_only_instruction;
use crate::secrets::{KeyFormat, Secret, read_secret_file};
use crate::types::{ContentPart, ModelDescriptor, ModelRequest, ModelResult, StopKind, TokenUsage};

#[derive(Clone, Debug)]
pub struct BedrockConfig {
    pub region: String,
    pub credentials: AwsCredentials,
    /// Defaults to `https://bedrock-runtime.{region}.amazonaws.com`.
    pub endpoint: String,
    pub http: HttpClientConfig,
}

fn valid_region(region: &str) -> bool {
    !region.is_empty()
        && region.len() <= 32
        && region
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

impl BedrockConfig {
    pub fn new(region: &str, credentials: AwsCredentials) -> Result<Self, ModelError> {
        if !valid_region(region) {
            return Err(ModelError::config("The Bedrock region is invalid."));
        }
        let host = format!("bedrock-runtime.{region}.amazonaws.com");
        Ok(BedrockConfig {
            region: region.to_owned(),
            credentials,
            endpoint: format!("https://{host}"),
            http: HttpClientConfig::new([host]),
        })
    }

    /// Reads a private JSON key file:
    /// `{"access_key_id": "...", "secret_access_key": "...", "session_token": "..."?}`.
    pub fn from_key_file(region: &str, path: &str) -> Result<Self, ModelError> {
        let format = KeyFormat::json_document();
        let text = read_secret_file(path, format.max_len)?;
        format.validate(&text, true)?;
        let v: Value = serde_json::from_str(&text).map_err(|_| {
            ModelError::new(ModelErrorKind::Auth, "The Bedrock key file is not JSON.")
        })?;
        let field = |k: &str| {
            v.get(k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        };
        let id = field("access_key_id").unwrap_or("");
        let secret = field("secret_access_key").unwrap_or("");
        let id_ok = (16..=128).contains(&id.len())
            && (id.starts_with("AKIA") || id.starts_with("ASIA"))
            && id.bytes().all(|b| b.is_ascii_alphanumeric());
        if !id_ok || secret.len() < 16 || secret.chars().any(char::is_whitespace) {
            return Err(ModelError::new(
                ModelErrorKind::Auth,
                "The Bedrock credential format is invalid.",
            ));
        }
        let credentials = AwsCredentials {
            access_key_id: id.to_owned(),
            secret_access_key: Secret::new(secret),
            session_token: field("session_token").map(Secret::new),
        };
        Self::new(region, credentials)
    }

    pub fn with_endpoint(mut self, endpoint: &str) -> Result<Self, ModelError> {
        self.http = self.http.allow_base_url(endpoint)?;
        self.endpoint = endpoint.trim_end_matches('/').to_owned();
        Ok(self)
    }
}

pub struct BedrockModel {
    desc: ModelDescriptor,
    client: HttpClient,
    config: BedrockConfig,
}

impl BedrockModel {
    pub fn new(desc: ModelDescriptor, config: BedrockConfig) -> Result<Self, ModelError> {
        let client = HttpClient::new(config.http.clone())?;
        Ok(BedrockModel {
            desc,
            client,
            config,
        })
    }

    pub fn build_body(&self, req: &ModelRequest) -> Result<Value, ModelError> {
        check_request(&self.desc, req)?;
        let mut system = req.system.clone();
        if let Some(schema) = &req.schema {
            if !system.is_empty() {
                system.push_str("\n\n");
            }
            system.push_str(&json_only_instruction(schema));
        }
        let content: Vec<Value> = req
            .content
            .iter()
            .map(|part| match part {
                ContentPart::Text(text) => json!({"text": text}),
                ContentPart::Image(image) => {
                    json!({"image": {"format": image.media_type.short(), "source": {"bytes": image.base64()}}})
                }
            })
            .collect();
        let mut body = json!({
            "messages": [{"role": "user", "content": content}],
            "inferenceConfig": {"maxTokens": req.max_output_tokens},
        });
        if !system.is_empty() {
            let mut blocks = vec![json!({"text": system})];
            if req.cache.system_prompt && self.desc.prompt_caching {
                blocks.push(json!({"cachePoint": {"type": "default"}}));
            }
            body["system"] = Value::Array(blocks);
        }
        Ok(body)
    }

    /// The URL and the signed headers for one Converse call at time `at`.
    pub fn signed_request(&self, body: &Value, at: SystemTime) -> Result<HttpRequest, ModelError> {
        let model: String = sigv4::uri_encode(&self.desc.provider_model, true);
        let url = format!("{}/model/{model}/converse", self.config.endpoint);
        let parsed =
            Url::parse(&url).map_err(|_| ModelError::config("The Bedrock URL is invalid."))?;
        let host = match (parsed.host_str(), parsed.port()) {
            (Some(h), Some(p)) => format!("{h}:{p}"),
            (Some(h), None) => h.to_owned(),
            _ => return Err(ModelError::config("The Bedrock URL has no host.")),
        };
        let payload = serde_json::to_vec(body).unwrap_or_default();
        let amz_date = sigv4::amz_date(at);
        let content_sha = sigv4::payload_hash(&payload);
        let mut signed = vec![
            ("content-type".to_string(), "application/json".to_string()),
            ("host".to_string(), host),
            ("x-amz-content-sha256".to_string(), content_sha.clone()),
            ("x-amz-date".to_string(), amz_date.clone()),
        ];
        if let Some(token) = &self.config.credentials.session_token {
            signed.push((
                "x-amz-security-token".to_string(),
                token.expose().to_owned(),
            ));
        }
        let sig = sigv4::sign(
            &self.config.credentials,
            &SignInput {
                method: "POST",
                path: parsed.path(),
                query: parsed.query().unwrap_or(""),
                headers: &signed,
                payload: &payload,
                region: &self.config.region,
                service: "bedrock",
                at,
                double_encode_path: true,
            },
        );
        let mut http = HttpRequest {
            method: reqwest::Method::POST,
            url,
            headers: Vec::new(),
            body: Some(payload),
            timeout: None,
            max_response_bytes: None,
        }
        .header("content-type", "application/json")
        .header("accept", "application/json")
        .header("x-amz-date", amz_date)
        .header("x-amz-content-sha256", content_sha)
        .secret_header("authorization", Secret::new(sig.authorization));
        if let Some(token) = &self.config.credentials.session_token {
            http = http.secret_header("x-amz-security-token", token.clone());
        }
        Ok(http)
    }
}

#[async_trait]
impl VisionModel for BedrockModel {
    fn descriptor(&self) -> &ModelDescriptor {
        &self.desc
    }

    async fn run(&self, req: ModelRequest) -> Result<ModelResult, ModelError> {
        let body = self.build_body(&req)?;
        let http = self.signed_request(&body, SystemTime::now())?;
        let started = Instant::now();
        let resp = self.client.send(http).await?;
        if !resp.ok() {
            return Err(resp.error("bedrock"));
        }
        let v = resp.json()?;
        let text: String = v
            .pointer("/output/message/content")
            .and_then(Value::as_array)
            .map(|blocks| {
                blocks
                    .iter()
                    .filter_map(|b| b.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default();
        let reason = v
            .get("stopReason")
            .and_then(Value::as_str)
            .unwrap_or("end_turn");
        let stop = match reason {
            "max_tokens" | "model_context_window_exceeded" => StopKind::Truncated,
            "guardrail_intervened" | "content_filtered" => StopKind::Refused,
            _ => StopKind::Complete,
        };
        let u = v.get("usage").cloned().unwrap_or_default();
        let usage = TokenUsage {
            input_tokens: u64_at(&u, "inputTokens"),
            output_tokens: u64_at(&u, "outputTokens"),
            cache_read_tokens: u64_at(&u, "cacheReadInputTokens"),
            cache_write_tokens: u64_at(&u, "cacheWriteInputTokens"),
        };
        let refusal_category = (stop == StopKind::Refused).then(|| reason.to_owned());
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
