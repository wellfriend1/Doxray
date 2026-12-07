//! Contract tests for the OpenAI-compatible, Gemini, Bedrock and
//! HTTP-template adapters against recorded fixtures on a local server.

mod common;

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::*;
use ocr_models::adapters::bedrock::{BedrockConfig, BedrockModel};
use ocr_models::adapters::gemini::{GeminiConfig, GeminiModel};
use ocr_models::adapters::http_template::{HttpTemplateConfig, HttpTemplateModel};
use ocr_models::adapters::openai_compatible::{OpenAiCompatibleConfig, OpenAiCompatibleModel};
use ocr_models::adapters::sigv4::{self, AwsCredentials, SignInput};
use ocr_models::secrets::Secret;
use ocr_models::*;
use serde_json::json;

fn descriptor(
    key: &str,
    provider: ProviderKind,
    provider_model: &str,
    structured: StructuredOutput,
) -> ModelDescriptor {
    let mut d = ModelDescriptor::generic(key, provider, provider_model);
    d.structured_output = structured;
    d.price = PriceMicroUsd {
        tiers: vec![PriceTier {
            up_to_prompt_tokens: None,
            input: 1_000_000,
            output: 2_000_000,
            cache_read: 100_000,
            cache_write: 0,
        }],
        batch_percent: 100,
    };
    d
}

fn engine_for(model: Arc<dyn VisionModel>, sleeper: Arc<RecordingSleeper>) -> Arc<Engine> {
    let routes = RouteTable::default_for(&model.descriptor().key);
    Arc::new(
        Engine::builder()
            .model(model)
            .routes(routes)
            .sleeper(sleeper)
            .build()
            .unwrap(),
    )
}

// ---------------------------------------------------------------- OpenAI-compatible

const OAI: &str = "/v1/chat/completions";

fn openai(
    server: &FixtureServer,
    structured: StructuredOutput,
    key: Option<&str>,
) -> Arc<dyn VisionModel> {
    let cfg = OpenAiCompatibleConfig::new(&format!("{}/v1", server.base_url), key.map(Secret::new))
        .unwrap();
    let d = descriptor(
        "openai_compatible/vision-model-1",
        ProviderKind::OpenaiCompatible,
        "vision-model-1",
        structured,
    );
    Arc::new(OpenAiCompatibleModel::new(d, cfg).unwrap())
}

#[tokio::test]
async fn openai_structured_output_with_json_schema_and_data_url_images() {
    let server = FixtureServer::start().await;
    server.on(
        "POST",
        OAI,
        vec![Reply::fixture(
            200,
            include_str!("fixtures/openai_compatible/chat_json.json"),
        )],
    );
    let engine = engine_for(
        openai(
            &server,
            StructuredOutput::NativeJsonSchema,
            Some("sk-fixture-openai-key"),
        ),
        sleeper(),
    );
    let req = extract_request().image(jpeg(800, 600));
    let out = engine
        .run_role(req, &CallContext::default(), 0)
        .await
        .unwrap();
    assert_eq!(
        out.result.output,
        ModelOutput::Json(json!({"invoice_number": "INV-001", "total": "42.00"}))
    );
    assert_eq!(
        out.result.usage,
        TokenUsage {
            input_tokens: 1000,
            output_tokens: 30,
            cache_read_tokens: 500,
            cache_write_tokens: 0
        }
    );
    assert_eq!(out.result.cost_micro_usd, 1000 + 60 + 50);
    let sent = &server.requests_to(OAI)[0];
    assert_eq!(
        sent.header("authorization"),
        Some("Bearer sk-fixture-openai-key")
    );
    let body = sent.json();
    assert_eq!(body["model"], "vision-model-1");
    assert_eq!(body["max_tokens"], 8000);
    assert_eq!(
        body["messages"][0],
        json!({"role": "system", "content": "Extract the invoice fields."})
    );
    assert_eq!(body["response_format"]["type"], "json_schema");
    assert_eq!(
        body["response_format"]["json_schema"],
        json!({"name": "invoice", "schema": invoice_schema(), "strict": true})
    );
    let img = &body["messages"][1]["content"][1];
    assert_eq!(img["type"], "image_url");
    assert!(
        img["image_url"]["url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/jpeg;base64,/9j/")
    );
    assert!(body.get("temperature").is_none());
}

#[tokio::test]
async fn openai_prompt_only_mode_adds_the_json_instruction_and_no_key_for_local_servers() {
    let server = FixtureServer::start().await;
    server.on(
        "POST",
        OAI,
        vec![Reply::fixture(
            200,
            include_str!("fixtures/openai_compatible/chat_json.json"),
        )],
    );
    let engine = engine_for(
        openai(&server, StructuredOutput::PromptOnly, None),
        sleeper(),
    );
    engine
        .run_role(extract_request(), &CallContext::default(), 0)
        .await
        .unwrap();
    let sent = &server.requests_to(OAI)[0];
    assert!(sent.header("authorization").is_none());
    let body = sent.json();
    assert!(body.get("response_format").is_none());
    assert!(
        body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("Reply with a single JSON value")
    );
}

#[tokio::test]
async fn openai_truncation_refusal_and_rate_limit() {
    let server = FixtureServer::start().await;
    server.on(
        "POST",
        OAI,
        vec![
            Reply::fixture(
                429,
                include_str!("fixtures/openai_compatible/error_429.json"),
            )
            .header("retry-after-ms", "1500"),
            Reply::fixture(
                200,
                include_str!("fixtures/openai_compatible/chat_length.json"),
            ),
            Reply::fixture(
                200,
                include_str!("fixtures/openai_compatible/chat_refusal.json"),
            ),
        ],
    );
    let s = sleeper();
    let engine = engine_for(
        openai(
            &server,
            StructuredOutput::NativeJsonSchema,
            Some("sk-fixture-openai-key"),
        ),
        s.clone(),
    );
    let out = engine
        .run_role(transcribe_request(), &CallContext::default(), 0)
        .await
        .unwrap();
    // 429 → retry after 1.5 s; truncated → retry with double budget; then a refusal stops.
    assert_eq!(out.result.stop, StopKind::Refused);
    assert_eq!(out.result.attempts, 3);
    assert!(s.slept().contains(&Duration::from_millis(1500)));
    let sent = server.requests_to(OAI);
    assert_eq!(sent[1].json()["max_tokens"], 4000);
    assert_eq!(sent[2].json()["max_tokens"], 8000);
}

// ---------------------------------------------------------------- Gemini

const GEM: &str = "/v1beta/models/gemini-vision-fixture:generateContent";

fn gemini(server: &FixtureServer) -> Arc<dyn VisionModel> {
    let cfg = GeminiConfig::new(Secret::new("AIzaFixtureKey000000000000"))
        .with_base_url(&server.base_url)
        .unwrap();
    let d = descriptor(
        "gemini/gemini-vision-fixture",
        ProviderKind::Gemini,
        "gemini-vision-fixture",
        StructuredOutput::NativeJsonSchema,
    );
    Arc::new(GeminiModel::new(d, cfg).unwrap())
}

#[tokio::test]
async fn gemini_structured_output_inline_data_and_thought_tokens() {
    let server = FixtureServer::start().await;
    server.on(
        "POST",
        GEM,
        vec![Reply::fixture(
            200,
            include_str!("fixtures/gemini/generate_json.json"),
        )],
    );
    let engine = engine_for(gemini(&server), sleeper());
    let out = engine
        .run_role(
            extract_request().image(jpeg(640, 480)),
            &CallContext::default(),
            0,
        )
        .await
        .unwrap();
    assert_eq!(
        out.result.output,
        ModelOutput::Json(json!({"invoice_number": "INV-001", "total": "42.00"}))
    );
    assert_eq!(
        out.result.usage,
        TokenUsage {
            input_tokens: 1000,
            output_tokens: 65,
            cache_read_tokens: 300,
            cache_write_tokens: 0
        }
    );
    let sent = &server.requests_to(GEM)[0];
    assert_eq!(
        sent.header("x-goog-api-key"),
        Some("AIzaFixtureKey000000000000")
    );
    assert!(sent.query.is_none(), "the key never goes in the URL");
    let body = sent.json();
    assert_eq!(
        body["systemInstruction"]["parts"][0]["text"],
        "Extract the invoice fields."
    );
    assert_eq!(
        body["contents"][0]["parts"][1]["inline_data"]["mime_type"],
        "image/jpeg"
    );
    assert_eq!(
        body["generationConfig"]["responseMimeType"],
        "application/json"
    );
    assert_eq!(body["generationConfig"]["maxOutputTokens"], 8000);
    assert!(
        body["generationConfig"]["responseSchema"]
            .get("additionalProperties")
            .is_none()
    );
    assert_eq!(
        body["generationConfig"]["responseSchema"]["required"],
        json!(["invoice_number", "total"])
    );
}

#[tokio::test]
async fn gemini_overload_truncation_and_safety() {
    let server = FixtureServer::start().await;
    server.on(
        "POST",
        GEM,
        vec![
            Reply::fixture(503, include_str!("fixtures/gemini/error_503.json")),
            Reply::fixture(
                200,
                include_str!("fixtures/gemini/generate_max_tokens.json"),
            ),
            Reply::fixture(200, include_str!("fixtures/gemini/generate_safety.json")),
        ],
    );
    let s = sleeper();
    let engine = engine_for(gemini(&server), s.clone());
    let out = engine
        .run_role(transcribe_request(), &CallContext::default(), 0)
        .await
        .unwrap();
    assert_eq!(out.result.stop, StopKind::Refused);
    assert_eq!(out.result.refusal_category.as_deref(), Some("SAFETY"));
    assert_eq!(out.result.attempts, 3);
    assert_eq!(s.slept().len(), 1);
    assert_eq!(
        server.requests_to(GEM)[2].json()["generationConfig"]["maxOutputTokens"],
        8000
    );
}

// ---------------------------------------------------------------- Bedrock

const BR_MODEL: &str = "us.anthropic.fixture-v1:0";
const BR_PATH: &str = "/model/us.anthropic.fixture-v1%3A0/converse";

fn creds() -> AwsCredentials {
    AwsCredentials {
        access_key_id: "AKIAFIXTURE000000000".into(),
        secret_access_key: Secret::new("fixtureSecretKey/0000000000000000000000"),
        session_token: Some(Secret::new("fixture-session-token")),
    }
}

fn bedrock(server: &FixtureServer) -> Arc<dyn VisionModel> {
    let cfg = BedrockConfig::new("us-east-1", creds())
        .unwrap()
        .with_endpoint(&server.base_url)
        .unwrap();
    let mut d = descriptor(
        "bedrock/fixture",
        ProviderKind::Bedrock,
        BR_MODEL,
        StructuredOutput::PromptOnly,
    );
    d.prompt_caching = true;
    Arc::new(BedrockModel::new(d, cfg).unwrap())
}

#[tokio::test]
async fn bedrock_converse_is_sigv4_signed_with_image_blocks() {
    let server = FixtureServer::start().await;
    server.on(
        "POST",
        BR_PATH,
        vec![Reply::fixture(
            200,
            include_str!("fixtures/bedrock/converse_text.json"),
        )],
    );
    let engine = engine_for(bedrock(&server), sleeper());
    let before = SystemTime::now();
    let out = engine
        .run_role(transcribe_request(), &CallContext::default(), 0)
        .await
        .unwrap();
    assert_eq!(
        out.result.output,
        ModelOutput::Text("# ACME Ltd\n\nTotal: 42.00".into())
    );
    assert_eq!(out.result.usage.input_tokens, 2100);

    let sent = &server.requests_to(BR_PATH)[0];
    let body = sent.json();
    assert_eq!(body["messages"][0]["content"][0]["image"]["format"], "jpeg");
    assert!(
        body["messages"][0]["content"][0]["image"]["source"]["bytes"]
            .as_str()
            .unwrap()
            .starts_with("/9j/")
    );
    assert_eq!(
        body["system"][1],
        json!({"cachePoint": {"type": "default"}})
    );
    assert_eq!(body["inferenceConfig"]["maxTokens"], 4000);
    assert_eq!(
        sent.header("x-amz-security-token"),
        Some("fixture-session-token")
    );

    // Re-derive the signature from what the server received.
    let auth = sent.header("authorization").unwrap();
    let amz_date = sent.header("x-amz-date").unwrap();
    assert!(auth.starts_with(&format!(
        "AWS4-HMAC-SHA256 Credential=AKIAFIXTURE000000000/{}/us-east-1/bedrock/aws4_request",
        &amz_date[..8]
    )));
    let signed: Vec<(String, String)> = [
        "content-type",
        "host",
        "x-amz-content-sha256",
        "x-amz-date",
        "x-amz-security-token",
    ]
    .iter()
    .map(|h| (h.to_string(), sent.header(h).unwrap().to_string()))
    .collect();
    assert!(auth.contains(
        "SignedHeaders=content-type;host;x-amz-content-sha256;x-amz-date;x-amz-security-token,"
    ));
    let secs = before.duration_since(UNIX_EPOCH).unwrap().as_secs();
    let at = (secs.saturating_sub(5)..secs + 60)
        .map(|s| UNIX_EPOCH + Duration::from_secs(s))
        .find(|t| sigv4::amz_date(*t) == amz_date)
        .expect("signing time near now");
    let expected = sigv4::sign(
        &creds(),
        &SignInput {
            method: "POST",
            path: &sent.path,
            query: "",
            headers: &signed,
            payload: &sent.body,
            region: "us-east-1",
            service: "bedrock",
            at,
            double_encode_path: true,
        },
    );
    assert_eq!(auth, expected.authorization);
    assert_eq!(
        sent.header("x-amz-content-sha256").unwrap(),
        sigv4::payload_hash(&sent.body)
    );
}

#[tokio::test]
async fn bedrock_throttling_truncation_guardrail_and_json_instruction() {
    let server = FixtureServer::start().await;
    server.on(
        "POST",
        BR_PATH,
        vec![
            Reply::fixture(429, include_str!("fixtures/bedrock/error_throttling.json")),
            Reply::fixture(
                200,
                include_str!("fixtures/bedrock/converse_max_tokens.json"),
            ),
            Reply::fixture(
                200,
                include_str!("fixtures/bedrock/converse_guardrail.json"),
            ),
        ],
    );
    let s = sleeper();
    let engine = engine_for(bedrock(&server), s.clone());
    let out = engine
        .run_role(extract_request(), &CallContext::default(), 0)
        .await
        .unwrap();
    assert_eq!(out.result.stop, StopKind::Refused);
    assert_eq!(
        out.result.refusal_category.as_deref(),
        Some("guardrail_intervened")
    );
    assert_eq!(out.result.attempts, 3);
    let sent = server.requests_to(BR_PATH);
    assert!(
        sent[0].json()["system"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Reply with a single JSON value")
    );
    assert_eq!(
        sent[2].json()["inferenceConfig"]["maxTokens"],
        8192,
        "doubled, capped at the model maximum"
    );
}

// ---------------------------------------------------------------- HTTP template

fn template_config(endpoint: &str, key_file: &str) -> HttpTemplateConfig {
    serde_json::from_value(json!({
        "endpoint": endpoint,
        "auth": {"header": "x-model-key", "prefix": "Key ", "key_file": key_file},
        "headers": {"x-client": "wellfriend-ocr"},
        "request": {
            "instructions": "{{system}}",
            "input": "{{prompt}}",
            "images": ["{{images_b64[]}}"],
            "max_new_tokens": "{{max_tokens}}"
        },
        "output_pointer": "/result/text",
        "stop_pointer": "/result/stop",
        "stop_map": {"done": "complete", "length": "truncated", "blocked": "refused"},
        "usage": {"input": "/usage/in", "output": "/usage/out"}
    }))
    .unwrap()
}

fn key_file() -> String {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!(
        "ocr-models-template-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("model.key");
    std::fs::write(&path, "inhouse-fixture-key-123\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    path.to_str().unwrap().to_owned()
}

#[tokio::test]
async fn http_template_maps_request_and_response_by_config() {
    let server = FixtureServer::start().await;
    server.on(
        "POST",
        "/read",
        vec![Reply::fixture(
            200,
            include_str!("fixtures/http_template/read_ok.json"),
        )],
    );
    let key = key_file();
    let d = descriptor(
        "inhouse/reader-1",
        ProviderKind::HttpTemplate,
        "reader-1",
        StructuredOutput::PromptOnly,
    );
    let model = Arc::new(
        HttpTemplateModel::new(
            d,
            template_config(&format!("{}/read", server.base_url), &key),
        )
        .unwrap(),
    );
    let engine = engine_for(model, sleeper());
    let out = engine
        .run_role(transcribe_request(), &CallContext::default(), 0)
        .await
        .unwrap();
    assert_eq!(
        out.result.output,
        ModelOutput::Text("# ACME Ltd\n\nTotal: 42.00".into())
    );
    assert_eq!(out.result.usage.input_tokens, 900);
    let sent = &server.requests_to("/read")[0];
    assert_eq!(
        sent.header("x-model-key"),
        Some("Key inhouse-fixture-key-123")
    );
    assert_eq!(sent.header("x-client"), Some("wellfriend-ocr"));
    let body = sent.json();
    assert_eq!(body["instructions"], "Transcribe the page exactly.");
    assert_eq!(body["input"], "Page 1 of 1.");
    assert_eq!(body["images"].as_array().unwrap().len(), 1);
    assert_eq!(body["max_new_tokens"], 4000);
    std::fs::remove_dir_all(std::path::Path::new(&key).parent().unwrap()).unwrap();
}

#[tokio::test]
async fn http_template_rejects_unmapped_stop_reasons() {
    let server = FixtureServer::start().await;
    server.on(
        "POST",
        "/read",
        vec![Reply::fixture(
            200,
            include_str!("fixtures/http_template/read_weird_stop.json"),
        )],
    );
    let key = key_file();
    let d = descriptor(
        "inhouse/reader-1",
        ProviderKind::HttpTemplate,
        "reader-1",
        StructuredOutput::PromptOnly,
    );
    let model = Arc::new(
        HttpTemplateModel::new(
            d,
            template_config(&format!("{}/read", server.base_url), &key),
        )
        .unwrap(),
    );
    let engine = engine_for(model, sleeper());
    let err = engine
        .run_role(transcribe_request(), &CallContext::default(), 0)
        .await
        .unwrap_err();
    assert_eq!(err.kind, ModelErrorKind::InvalidOutput);
    assert!(err.cost_micro_usd > 0);
    std::fs::remove_dir_all(std::path::Path::new(&key).parent().unwrap()).unwrap();
}
