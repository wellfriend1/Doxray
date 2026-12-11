//! Config-driven adapter for any other HTTP model: a JSON request template
//! with placeholders, an endpoint, an auth header from a key file, and JSON
//! pointers for the output text, stop reason and usage. A new in-house
//! model needs a config row, not code.
//!
//! Placeholders (substituted in one pass, so page text that happens to
//! contain `{{system}}` is never expanded again):
//!
//! | Placeholder | As a whole string value | Inside a longer string |
//! |---|---|---|
//! | `{{system}}` | the system prompt (plus the JSON-only instruction for prompt-only models) | interpolated |
//! | `{{prompt}}` | all text parts, joined by blank lines | interpolated |
//! | `{{model}}` | the descriptor's provider model id | interpolated |
//! | `{{max_tokens}}` | a JSON number | interpolated |
//! | `{{schema}}` | the output schema as JSON (or `null`) | not allowed |
//! | `{{images_b64[]}}` | an array of base64 strings; as an array element it expands in place | not allowed |
//!
//! An array element `{"$each_image": <template>}` expands to one rendered
//! template per image, where `{{image_b64}}` and `{{image_media_type}}` are
//! available.

use std::collections::BTreeMap;
use std::time::Instant;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::error::ModelError;
use crate::http::{HttpClient, HttpClientConfig, HttpRequest};
use crate::model::{RawReply, VisionModel, assemble, check_request};
use crate::output::json_only_instruction;
use crate::secrets::{KeyFormat, Secret, read_key_file};
use crate::types::{
    ModelDescriptor, ModelRequest, ModelResult, StopKind, StructuredOutput, TokenUsage,
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TemplateAuth {
    /// Header name, e.g. `authorization` or `x-api-key`.
    pub header: String,
    /// Prepended to the key, e.g. `Bearer `.
    #[serde(default)]
    pub prefix: String,
    /// Absolute path of a 0600 key file.
    pub key_file: String,
    /// Required key prefix, if the provider has one.
    #[serde(default)]
    pub key_prefix: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UsagePointers {
    #[serde(default)]
    pub input: Option<String>,
    #[serde(default)]
    pub output: Option<String>,
    #[serde(default)]
    pub cache_read: Option<String>,
    #[serde(default)]
    pub cache_write: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HttpTemplateConfig {
    pub endpoint: String,
    #[serde(default)]
    pub auth: Option<TemplateAuth>,
    /// Extra static headers (no secrets here: use `auth`).
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    pub request: Value,
    /// JSON pointer to the output text.
    pub output_pointer: String,
    #[serde(default)]
    pub stop_pointer: Option<String>,
    /// Provider stop value to stop kind; values not listed are an error.
    /// When `stop_pointer` is unset every reply is `complete`.
    #[serde(default)]
    pub stop_map: BTreeMap<String, StopKind>,
    #[serde(default)]
    pub usage: UsagePointers,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
}

fn default_timeout_secs() -> u64 {
    300
}

pub struct HttpTemplateModel {
    desc: ModelDescriptor,
    client: HttpClient,
    config: HttpTemplateConfig,
    key: Option<Secret>,
}

fn valid_pointer(p: &str) -> bool {
    p.is_empty() || p.starts_with('/')
}

fn valid_header_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn contains_placeholder(value: &Value, name: &str) -> bool {
    match value {
        Value::String(s) => s.contains(name),
        Value::Array(a) => a.iter().any(|v| contains_placeholder(v, name)),
        Value::Object(o) => o
            .iter()
            .any(|(k, v)| k.contains(name) || contains_placeholder(v, name)),
        _ => false,
    }
}

impl HttpTemplateModel {
    /// Validates the config and loads the key file (if any).
    pub fn new(desc: ModelDescriptor, config: HttpTemplateConfig) -> Result<Self, ModelError> {
        let key = match &config.auth {
            Some(auth) => {
                let format = KeyFormat {
                    prefix: auth.key_prefix.clone(),
                    ..KeyFormat::opaque()
                };
                Some(read_key_file(&auth.key_file, &format)?)
            }
            None => None,
        };
        Self::with_key(desc, config, key)
    }

    /// Like [`Self::new`] with the key supplied directly (tests, or keys
    /// loaded by the caller with the same checks).
    pub fn with_key(
        desc: ModelDescriptor,
        config: HttpTemplateConfig,
        key: Option<Secret>,
    ) -> Result<Self, ModelError> {
        let mut http =
            HttpClientConfig::new(Vec::<String>::new()).allow_base_url(&config.endpoint)?;
        http.total_timeout = std::time::Duration::from_secs(config.timeout_secs.clamp(1, 900));
        Self::with_http(desc, config, key, http)
    }

    /// Use a caller-supplied host allowlist and transport limits.
    pub fn with_http(
        desc: ModelDescriptor,
        config: HttpTemplateConfig,
        key: Option<Secret>,
        http: HttpClientConfig,
    ) -> Result<Self, ModelError> {
        if config.auth.as_ref().is_some_and(|auth| !valid_header_name(&auth.header)) {
            return Err(ModelError::config("http_template: invalid auth header name"));
        }
        let pointers = [
            Some(&config.output_pointer),
            config.stop_pointer.as_ref(),
            config.usage.input.as_ref(),
            config.usage.output.as_ref(),
            config.usage.cache_read.as_ref(),
            config.usage.cache_write.as_ref(),
        ];
        if pointers.into_iter().flatten().any(|p| !valid_pointer(p)) {
            return Err(ModelError::config(
                "http_template: JSON pointers must be empty or start with '/'",
            ));
        }
        if config
            .headers
            .keys()
            .any(|h| !valid_header_name(h) || h.eq_ignore_ascii_case("authorization"))
        {
            return Err(ModelError::config("http_template: invalid static header"));
        }
        if !contains_placeholder(&config.request, "{{prompt}}")
            && !contains_placeholder(&config.request, "{{images_b64[]}}")
            && !contains_placeholder(&config.request, "$each_image")
        {
            return Err(ModelError::config(
                "http_template: the request template has no content placeholder",
            ));
        }
        if config.auth.is_some() != key.is_some() {
            return Err(ModelError::config(
                "http_template: auth config and key must be given together",
            ));
        }
        let client = HttpClient::new(http)?;
        Ok(HttpTemplateModel {
            desc,
            client,
            config,
            key,
        })
    }

    fn vars(&self, req: &ModelRequest) -> BTreeMap<&'static str, String> {
        let mut system = req.system.clone();
        if let Some(schema) = &req.schema
            && self.desc.structured_output != StructuredOutput::NativeJsonSchema
        {
            if !system.is_empty() {
                system.push_str("\n\n");
            }
            system.push_str(&json_only_instruction(schema));
        }
        BTreeMap::from([
            ("system", system),
            ("prompt", req.joined_text()),
            ("model", self.desc.provider_model.clone()),
            ("max_tokens", req.max_output_tokens.to_string()),
        ])
    }

    /// Renders the request body. Public so tests can pin the expansion.
    pub fn render(&self, req: &ModelRequest) -> Result<Value, ModelError> {
        check_request(&self.desc, req)?;
        let vars = self.vars(req);
        let images: Vec<(String, String)> = req
            .images()
            .map(|i| (i.base64(), i.media_type.as_mime().to_owned()))
            .collect();
        render_value(&self.config.request, &vars, req, &images, None)
    }
}

/// Replaces `{{name}}` tokens in one left-to-right pass.
fn interpolate(template: &str, vars: &BTreeMap<&str, String>) -> Result<String, ModelError> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            return Ok(out);
        };
        let name = &after[..end];
        match vars.get(name) {
            Some(v) => out.push_str(v),
            None => {
                return Err(ModelError::config(format!(
                    "http_template: placeholder {{{{{name}}}}} is not allowed here"
                )));
            }
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

fn render_value(
    template: &Value,
    vars: &BTreeMap<&str, String>,
    req: &ModelRequest,
    images: &[(String, String)],
    image: Option<&(String, String)>,
) -> Result<Value, ModelError> {
    let local_vars = |image: Option<&(String, String)>| {
        let mut v = vars.clone();
        if let Some((b64, mime)) = image {
            v.insert("image_b64", b64.clone());
            v.insert("image_media_type", mime.clone());
        }
        v
    };
    Ok(match template {
        Value::String(s) => match s.as_str() {
            "{{schema}}" => req
                .schema
                .as_ref()
                .map(|s| s.schema.clone())
                .unwrap_or(Value::Null),
            "{{max_tokens}}" => json!(req.max_output_tokens),
            "{{images_b64[]}}" => Value::Array(
                images
                    .iter()
                    .map(|(b, _)| Value::String(b.clone()))
                    .collect(),
            ),
            _ => Value::String(interpolate(s, &local_vars(image))?),
        },
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Value::String(s) if s == "{{images_b64[]}}" => {
                        out.extend(images.iter().map(|(b, _)| Value::String(b.clone())));
                    }
                    Value::Object(o) if o.len() == 1 && o.contains_key("$each_image") => {
                        for img in images {
                            out.push(render_value(
                                &o["$each_image"],
                                vars,
                                req,
                                images,
                                Some(img),
                            )?);
                        }
                    }
                    other => out.push(render_value(other, vars, req, images, image)?),
                }
            }
            Value::Array(out)
        }
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                out.insert(k.clone(), render_value(v, vars, req, images, image)?);
            }
            Value::Object(out)
        }
        other => other.clone(),
    })
}

fn pointer_u64(v: &Value, p: &Option<String>) -> u64 {
    p.as_deref()
        .and_then(|p| v.pointer(p))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

#[async_trait]
impl VisionModel for HttpTemplateModel {
    fn descriptor(&self) -> &ModelDescriptor {
        &self.desc
    }

    async fn run(&self, req: ModelRequest) -> Result<ModelResult, ModelError> {
        let body = self.render(&req)?;
        let mut http = HttpRequest::post_json(self.config.endpoint.clone(), &body)
            .header("accept", "application/json");
        for (k, v) in &self.config.headers {
            http = http.header(k, v);
        }
        if let (Some(auth), Some(key)) = (&self.config.auth, &self.key) {
            http = http.secret_header(
                &auth.header,
                Secret::new(format!("{}{}", auth.prefix, key.expose())),
            );
        }
        let started = Instant::now();
        let resp = self.client.send(http).await?;
        if !resp.ok() {
            return Err(resp.error("http_template"));
        }
        let v = resp.json()?;
        let usage = TokenUsage {
            input_tokens: pointer_u64(&v, &self.config.usage.input),
            output_tokens: pointer_u64(&v, &self.config.usage.output),
            cache_read_tokens: pointer_u64(&v, &self.config.usage.cache_read),
            cache_write_tokens: pointer_u64(&v, &self.config.usage.cache_write),
        };
        let stop = match &self.config.stop_pointer {
            None => StopKind::Complete,
            Some(p) => {
                let raw = match v.pointer(p) {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Null) | None => String::new(),
                    Some(other) => other.to_string(),
                };
                match self.config.stop_map.get(&raw) {
                    Some(kind) => *kind,
                    None => {
                        let cost = self.desc.cost(&usage, false);
                        return Err(ModelError::invalid_output(
                            "http_template: unmapped stop reason",
                        )
                        .with_spend(usage, cost));
                    }
                }
            }
        };
        let text = match v.pointer(&self.config.output_pointer) {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Null) | None if stop != StopKind::Complete => String::new(),
            Some(other @ (Value::Object(_) | Value::Array(_))) => other.to_string(),
            _ => {
                let cost = self.desc.cost(&usage, false);
                return Err(ModelError::invalid_output(
                    "http_template: no output at the output pointer",
                )
                .with_spend(usage, cost));
            }
        };
        let reply = RawReply {
            text,
            stop,
            usage,
            refusal_category: None,
            latency: started.elapsed(),
            rate_limit: resp.rate_limit(),
        };
        assemble(&self.desc, &req, reply, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{ImageMediaType, ImagePart, ProviderKind, Role};

    fn config() -> HttpTemplateConfig {
        serde_json::from_value(json!({
            "endpoint": "https://models.internal.example/v1/read",
            "request": {
                "model": "{{model}}",
                "instructions": "{{system}}",
                "input": "Read this: {{prompt}}",
                "images": ["{{images_b64[]}}"],
                "parts": [{"$each_image": {"mime": "{{image_media_type}}", "data": "{{image_b64}}"}}],
                "schema": "{{schema}}",
                "limit": "{{max_tokens}}"
            },
            "output_pointer": "/result/text",
            "stop_pointer": "/result/stop",
            "stop_map": {"done": "complete", "length": "truncated"},
            "usage": {"input": "/usage/in", "output": "/usage/out"}
        }))
        .unwrap()
    }

    #[test]
    fn renders_placeholders_in_one_pass() {
        let desc =
            ModelDescriptor::generic("inhouse/reader-1", ProviderKind::HttpTemplate, "reader-1");
        let model = HttpTemplateModel::with_key(desc, config(), None).unwrap();
        let req = ModelRequest::new(Role::Transcribe, "Be exact.", "v1")
            .text("page says {{system}}")
            .image(ImagePart::new(ImageMediaType::Png, vec![1, 2, 3], 10, 10))
            .image(ImagePart::new(ImageMediaType::Jpeg, vec![4, 5, 6], 10, 10));
        let body = model.render(&req).unwrap();
        assert_eq!(body["model"], "reader-1");
        assert_eq!(body["instructions"], "Be exact.");
        assert_eq!(
            body["input"], "Read this: page says {{system}}",
            "page text is not re-expanded"
        );
        assert_eq!(body["images"], json!(["AQID", "BAUG"]));
        assert_eq!(
            body["parts"][1],
            json!({"mime": "image/jpeg", "data": "BAUG"})
        );
        assert_eq!(body["schema"], Value::Null);
        assert_eq!(body["limit"], 4000);
    }

    #[test]
    fn rejects_bad_configs() {
        let desc = ModelDescriptor::generic("x/y", ProviderKind::HttpTemplate, "y");
        let mut c = config();
        c.output_pointer = "result".into();
        assert!(HttpTemplateModel::with_key(desc.clone(), c, None).is_err());
        let mut c = config();
        c.request = json!({"x": "{{system}}"});
        assert!(HttpTemplateModel::with_key(desc.clone(), c, None).is_err());
        let mut c = config();
        c.endpoint = "http://models.internal.example/".into();
        let m = HttpTemplateModel::with_key(desc, c, None).unwrap();
        assert!(
            !m.client.approved("http://models.internal.example/"),
            "plain HTTP only to loopback"
        );
    }
}
