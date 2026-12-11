//! Stateless text and image requests for servers that speak the Responses API.

use std::time::Instant;

use async_trait::async_trait;
use serde_json::{Value, json};

use super::openai_compatible::schema_name;
use crate::error::ModelError;
use crate::http::{HttpClient, HttpClientConfig, HttpRequest};
use crate::model::{RawReply, VisionModel, assemble, check_request};
use crate::output::json_only_instruction;
use crate::secrets::Secret;
use crate::types::{
    ContentPart, ModelDescriptor, ModelRequest, ModelResult, StopKind, StructuredOutput, TokenUsage,
};

pub struct OpenAiResponsesModel {
    desc: ModelDescriptor,
    endpoint: String,
    key: Option<Secret>,
    reasoning_effort: Option<&'static str>,
    client: HttpClient,
}

impl OpenAiResponsesModel {
    pub fn new(
        desc: ModelDescriptor,
        endpoint: String,
        key: Option<Secret>,
        reasoning_effort: Option<&'static str>,
        http: HttpClientConfig,
    ) -> Result<Self, ModelError> {
        Ok(Self {
            desc,
            endpoint,
            key,
            reasoning_effort,
            client: HttpClient::new(http)?,
        })
    }

    fn build_body(&self, req: &ModelRequest) -> Result<Value, ModelError> {
        check_request(&self.desc, req)?;
        let content: Vec<_> = req
            .content
            .iter()
            .map(|part| match part {
                ContentPart::Text(text) => json!({"type": "input_text", "text": text}),
                ContentPart::Image(image) => json!({
                    "type": "input_image",
                    "image_url": format!("data:{};base64,{}", image.media_type.as_mime(), image.base64()),
                    "detail": "auto",
                }),
            })
            .collect();
        let mut body = json!({
            "model": self.desc.provider_model,
            "input": [{"role": "user", "content": content}],
            "max_output_tokens": req.max_output_tokens,
            "store": false,
        });
        let mut instructions = req.system.clone();
        if let Some(schema) = &req.schema {
            if self.desc.structured_output != StructuredOutput::NativeJsonSchema {
                instructions.push_str("\n\n");
                instructions.push_str(&json_only_instruction(schema));
            }
            match self.desc.structured_output {
                StructuredOutput::NativeJsonSchema => {
                    body["text"]["format"] = json!({
                        "type": "json_schema", "name": schema_name(&schema.name),
                        "schema": schema.schema, "strict": true,
                    });
                }
                StructuredOutput::JsonMode => body["text"]["format"] = json!({"type": "json_object"}),
                StructuredOutput::PromptOnly => {}
            }
        }
        if !instructions.is_empty() {
            body["instructions"] = json!(instructions);
        }
        if let Some(effort) = self.reasoning_effort {
            body["reasoning"] = json!({"effort": effort});
        }
        Ok(body)
    }
}

#[async_trait]
impl VisionModel for OpenAiResponsesModel {
    fn descriptor(&self) -> &ModelDescriptor {
        &self.desc
    }

    async fn run(&self, req: ModelRequest) -> Result<ModelResult, ModelError> {
        let body = self.build_body(&req)?;
        let mut http = HttpRequest::post_json(self.endpoint.clone(), &body)
            .header("accept", "application/json");
        if let Some(key) = &self.key {
            http = http.secret_header(
                "authorization",
                Secret::new(format!("Bearer {}", key.expose())),
            );
        }
        let started = Instant::now();
        let response = self.client.send(http).await?;
        if !response.ok() {
            return Err(response.error("openai_responses"));
        }
        let value = response.json()?;
        let input = value.pointer("/usage/input_tokens").and_then(Value::as_u64);
        let output = value.pointer("/usage/output_tokens").and_then(Value::as_u64);
        let (Some(input), Some(output)) = (input, output) else {
            return Err(ModelError::invalid_output("Responses reply omitted token usage."));
        };
        let cached = value
            .pointer("/usage/input_tokens_details/cached_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .min(input);
        let usage = TokenUsage {
            input_tokens: input - cached,
            output_tokens: output,
            cache_read_tokens: cached,
            cache_write_tokens: 0,
        };
        let mut stop = match value["status"].as_str() {
            Some("completed") => StopKind::Complete,
            Some("incomplete") => StopKind::Truncated,
            _ => {
                return Err(ModelError::invalid_output("Responses reply did not complete.")
                    .with_spend(usage, self.desc.cost(&usage, false)));
            }
        };
        if value.pointer("/incomplete_details/reason").and_then(Value::as_str) == Some("content_filter") {
            stop = StopKind::Refused;
        }
        let mut text = String::new();
        for message in value["output"].as_array().into_iter().flatten() {
            if message["type"] != "message" || message["role"] != "assistant" {
                continue;
            }
            for part in message["content"].as_array().into_iter().flatten() {
                match part["type"].as_str() {
                    Some("refusal") => stop = StopKind::Refused,
                    Some("output_text") if message["phase"] != "commentary" => {
                        if let Some(part_text) = part["text"].as_str() {
                            text.push_str(part_text);
                        }
                    }
                    _ => {}
                }
            }
        }
        assemble(
            &self.desc,
            &req,
            RawReply {
                text,
                stop,
                usage,
                refusal_category: None,
                latency: started.elapsed(),
                rate_limit: response.rate_limit(),
            },
            false,
        )
    }
}
