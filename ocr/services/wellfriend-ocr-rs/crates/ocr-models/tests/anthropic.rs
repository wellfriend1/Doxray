//! Anthropic adapter contract tests against recorded fixtures on a local
//! server: request shape, parsing, and the engine's retry behaviour.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use ocr_models::adapters::{AnthropicConfig, AnthropicModel};
use ocr_models::scheduler::{BreakerConfig, CostGuard, LruResponseCache};
use ocr_models::secrets::Secret;
use ocr_models::*;
use serde_json::json;

const KEY: &str = "sk-ant-api03-fixture-key-not-real-0000";
const MSG: &str = "/v1/messages";

fn fx(name: &str) -> &'static str {
    match name {
        "text" => include_str!("fixtures/anthropic/message_text.json"),
        "json" => include_str!("fixtures/anthropic/message_json.json"),
        "invalid_json" => include_str!("fixtures/anthropic/message_invalid_json.json"),
        "schema_mismatch" => include_str!("fixtures/anthropic/message_schema_mismatch.json"),
        "max_tokens" => include_str!("fixtures/anthropic/message_max_tokens.json"),
        "refusal" => include_str!("fixtures/anthropic/message_refusal.json"),
        "429" => include_str!("fixtures/anthropic/error_429.json"),
        "529" => include_str!("fixtures/anthropic/error_529.json"),
        "500" => include_str!("fixtures/anthropic/error_500.json"),
        "count" => include_str!("fixtures/anthropic/count_tokens.json"),
        "batch_created" => include_str!("fixtures/anthropic/batch_created.json"),
        "batch_in_progress" => include_str!("fixtures/anthropic/batch_in_progress.json"),
        "batch_ended" => include_str!("fixtures/anthropic/batch_ended.json"),
        "batch_results" => include_str!("fixtures/anthropic/batch_results.jsonl"),
        _ => unreachable!(),
    }
}

struct Setup {
    server: FixtureServer,
    engine: Arc<Engine>,
    sleeper: Arc<RecordingSleeper>,
    model: Arc<AnthropicModel>,
}

async fn setup_with(config: EngineConfig, cache: bool) -> Setup {
    let server = FixtureServer::start().await;
    let cfg = AnthropicConfig::new(Secret::new(KEY))
        .with_base_url(&server.base_url)
        .unwrap();
    let model = Arc::new(AnthropicModel::new(ModelDescriptor::claude_haiku_5_5(), cfg).unwrap());
    let sleeper = sleeper();
    let mut b = Engine::builder()
        .model(model.clone())
        .routes(ocr_models::fixtures::haiku_routes())
        .sleeper(sleeper.clone())
        .config(config);
    if cache {
        b = b.cache(Arc::new(LruResponseCache::new(64)));
    }
    Setup {
        server,
        engine: Arc::new(b.build().unwrap()),
        sleeper,
        model,
    }
}

async fn setup() -> Setup {
    setup_with(EngineConfig::default(), false).await
}

#[tokio::test]
async fn a_user_level_key_names_its_workspace_on_every_request() {
    let server = FixtureServer::start().await;
    let cfg = AnthropicConfig::new(Secret::new(KEY))
        .with_workspace("wrkspc_01Fixture0000")
        .unwrap()
        .with_base_url(&server.base_url)
        .unwrap();
    let model = Arc::new(AnthropicModel::new(ModelDescriptor::claude_haiku_5_5(), cfg).unwrap());
    let engine = Arc::new(
        Engine::builder()
            .model(model)
            .routes(ocr_models::fixtures::haiku_routes())
            .sleeper(sleeper())
            .build()
            .unwrap(),
    );
    server.on("POST", MSG, vec![Reply::fixture(200, fx("text"))]);
    engine
        .run_role(transcribe_request(), &CallContext::default(), 0)
        .await
        .unwrap();
    let sent = server.requests_to(MSG);
    assert_eq!(
        sent[0].header("anthropic-workspace-id"),
        Some("wrkspc_01Fixture0000")
    );
    assert_eq!(sent[0].header("x-api-key"), Some(KEY));
    for bad in ["", "org_123", "wrkspc_bad id", "wrkspc_a/b"] {
        assert!(
            AnthropicConfig::new(Secret::new(KEY))
                .with_workspace(bad)
                .is_err(),
            "{bad}"
        );
    }
}

#[tokio::test]
async fn success_sends_the_documented_shape_and_parses_usage_and_cost() {
    let s = setup().await;
    s.server.on(
        "POST",
        MSG,
        vec![Reply::fixture(200, fx("text")).header("anthropic-ratelimit-requests-limit", "4000")],
    );
    let out = s
        .engine
        .run_role(transcribe_request(), &CallContext::default(), 0)
        .await
        .unwrap();
    let r = &out.result;
    assert_eq!(r.stop, StopKind::Complete);
    assert_eq!(
        r.output,
        ModelOutput::Text("# ACME Ltd\n\nInvoice INV-001\n\nTotal: 42.00".into())
    );
    assert_eq!(
        r.usage,
        TokenUsage {
            input_tokens: 2950,
            output_tokens: 40,
            cache_read_tokens: 600,
            cache_write_tokens: 0
        }
    );
    assert_eq!(
        r.cost_micro_usd, 321,
        "2950*0.10 + 40*0.50 + 600*0.01 per MTok"
    );
    assert_eq!(r.model_key.as_str(), "anthropic/claude-haiku-5-5");
    assert_eq!(r.attempts, 1);
    assert!(!out.has_next);

    let sent = s.server.requests_to(MSG);
    assert_eq!(sent.len(), 1);
    let req = &sent[0];
    assert_eq!(req.header("x-api-key"), Some(KEY));
    assert_eq!(req.header("anthropic-version"), Some("2026-10-21"));
    assert_eq!(req.header("content-type"), Some("application/json"));
    assert_eq!(
        req.header("anthropic-workspace-id"),
        None,
        "a workspace key names no workspace"
    );
    let body = req.json();
    assert_eq!(body["model"], "claude-haiku-5-5");
    assert_eq!(
        body["max_tokens"], 4000,
        "transcribe cap from the default route"
    );
    assert_eq!(body["system"][0]["text"], "Transcribe the page exactly.");
    assert_eq!(
        body["system"][0]["cache_control"],
        json!({"type": "ephemeral"})
    );
    assert_eq!(body["messages"][0]["role"], "user");
    let image = &body["messages"][0]["content"][0];
    assert_eq!(image["type"], "image");
    assert_eq!(image["source"]["type"], "base64");
    assert_eq!(image["source"]["media_type"], "image/jpeg");
    assert_eq!(
        body["messages"][0]["content"][1],
        json!({"type": "text", "text": "Page 1 of 1."})
    );
    assert_eq!(body["thinking"], json!({"type": "disabled"}));
    assert_eq!(body["output_config"], json!({"effort": "low"}));
    for banned in ["temperature", "top_p", "top_k", "stop_sequences"] {
        assert!(body.get(banned).is_none(), "{banned} must not be sent");
    }
    assert_eq!(
        body["messages"].as_array().unwrap().len(),
        1,
        "no assistant prefill"
    );
}

#[tokio::test]
async fn structured_output_uses_output_config_and_is_validated() {
    let s = setup().await;
    s.server
        .on("POST", MSG, vec![Reply::fixture(200, fx("json"))]);
    let out = s
        .engine
        .run_role(extract_request(), &CallContext::default(), 0)
        .await
        .unwrap();
    assert_eq!(
        out.result.output,
        ModelOutput::Json(json!({"invoice_number": "INV-001", "total": "42.00"}))
    );
    assert_eq!(out.result.usage.cache_write_tokens, 520);
    let body = s.server.requests_to(MSG)[0].json();
    assert_eq!(
        body["output_config"]["format"],
        json!({"type": "json_schema", "schema": invoice_schema()})
    );
    assert_eq!(body["output_config"]["effort"], "medium");
    assert_eq!(body["thinking"], json!({"type": "adaptive"}));
    assert_eq!(body["max_tokens"], 8000);
}

#[tokio::test]
async fn truncation_retries_once_with_double_the_budget() {
    let s = setup().await;
    s.server.on(
        "POST",
        MSG,
        vec![
            Reply::fixture(200, fx("max_tokens")),
            Reply::fixture(200, fx("text")),
        ],
    );
    let out = s
        .engine
        .run_role(transcribe_request(), &CallContext::default(), 0)
        .await
        .unwrap();
    assert_eq!(out.result.stop, StopKind::Complete);
    assert_eq!(out.result.attempts, 2);
    assert_eq!(
        out.result.usage.output_tokens, 4040,
        "usage sums both attempts"
    );
    let sent = s.server.requests_to(MSG);
    assert_eq!(sent[0].json()["max_tokens"], 4000);
    assert_eq!(sent[1].json()["max_tokens"], 8000);
    assert!(s.sleeper.slept().is_empty(), "no backoff for truncation");
}

#[tokio::test]
async fn truncation_twice_returns_truncated_for_the_caller_to_escalate() {
    let s = setup().await;
    s.server
        .on("POST", MSG, vec![Reply::fixture(200, fx("max_tokens"))]);
    let out = s
        .engine
        .run_role(transcribe_request(), &CallContext::default(), 0)
        .await
        .unwrap();
    assert_eq!(out.result.stop, StopKind::Truncated);
    assert_eq!(out.result.attempts, 2);
    assert_eq!(s.server.requests_to(MSG).len(), 2);
}

#[tokio::test]
async fn refusal_is_not_retried() {
    let s = setup().await;
    s.server
        .on("POST", MSG, vec![Reply::fixture(200, fx("refusal"))]);
    let out = s
        .engine
        .run_role(transcribe_request(), &CallContext::default(), 0)
        .await
        .unwrap();
    assert_eq!(out.result.stop, StopKind::Refused);
    assert_eq!(out.result.attempts, 1);
    assert_eq!(s.server.requests_to(MSG).len(), 1);
}

#[tokio::test]
async fn rate_limit_429_honours_retry_after_and_halves_concurrency() {
    let s = setup().await;
    let limit_before = s
        .engine
        .concurrency_limit(&"anthropic/claude-haiku-5-5".into())
        .unwrap();
    s.server.on(
        "POST",
        MSG,
        vec![
            Reply::fixture(429, fx("429")).header("retry-after", "7"),
            Reply::fixture(200, fx("text")),
        ],
    );
    let out = s
        .engine
        .run_role(transcribe_request(), &CallContext::default(), 0)
        .await
        .unwrap();
    assert_eq!(out.result.attempts, 2);
    let slept = s.sleeper.slept();
    assert!(slept.contains(&Duration::from_secs(7)), "{slept:?}");
    let limit_after = s
        .engine
        .concurrency_limit(&"anthropic/claude-haiku-5-5".into())
        .unwrap();
    assert_eq!(limit_after, limit_before / 2);
}

#[tokio::test]
async fn retry_after_above_sixty_seconds_is_capped() {
    let s = setup().await;
    s.server.on(
        "POST",
        MSG,
        vec![
            Reply::fixture(429, fx("429")).header("retry-after", "3600"),
            Reply::fixture(200, fx("text")),
        ],
    );
    s.engine
        .run_role(transcribe_request(), &CallContext::default(), 0)
        .await
        .unwrap();
    assert!(
        s.sleeper
            .slept()
            .iter()
            .all(|d| *d <= Duration::from_secs(60))
    );
}

#[tokio::test]
async fn overload_529_backs_off_then_succeeds() {
    let s = setup().await;
    s.server.on(
        "POST",
        MSG,
        vec![
            Reply::fixture(529, fx("529")),
            Reply::fixture(200, fx("text")),
        ],
    );
    let out = s
        .engine
        .run_role(transcribe_request(), &CallContext::default(), 0)
        .await
        .unwrap();
    assert_eq!(out.result.attempts, 2);
    let slept = s.sleeper.slept();
    assert_eq!(slept.len(), 1);
    assert!(
        slept[0] >= Duration::from_millis(250) && slept[0] <= Duration::from_millis(500),
        "{slept:?}"
    );
    assert!(
        s.engine
            .concurrency_limit(&"anthropic/claude-haiku-5-5".into())
            .unwrap()
            < 16
    );
}

#[tokio::test]
async fn server_errors_then_success_and_the_retry_limit() {
    let s = setup().await;
    s.server.on(
        "POST",
        MSG,
        vec![
            Reply::fixture(500, fx("500")),
            Reply::fixture(502, fx("500")),
            Reply::fixture(200, fx("text")),
        ],
    );
    let out = s
        .engine
        .run_role(transcribe_request(), &CallContext::default(), 0)
        .await
        .unwrap();
    assert_eq!(out.result.attempts, 3);
    assert_eq!(s.sleeper.slept().len(), 2);

    // Persistent 5xx: three retries (four attempts), then the error.
    let s = setup().await;
    s.server
        .on("POST", MSG, vec![Reply::fixture(500, fx("500"))]);
    let err = s
        .engine
        .run_role(transcribe_request(), &CallContext::default(), 0)
        .await
        .unwrap_err();
    assert_eq!(err.kind, ModelErrorKind::Server);
    assert_eq!(err.code(), ocr_core::OcrErrorCode::EngineUnavailable);
    assert_eq!(s.server.requests_to(MSG).len(), 4);
    assert!(!err.detail.contains(KEY));
}

#[tokio::test]
async fn circuit_opens_after_repeated_failures() {
    let config = EngineConfig {
        retry: scheduler::RetryPolicy {
            max_transient_retries: 0,
            ..Default::default()
        },
        breaker: BreakerConfig {
            failure_threshold: 2,
            open_for: Duration::from_secs(60),
            half_open_probes: 1,
        },
        ..Default::default()
    };
    let s = setup_with(config, false).await;
    s.server
        .on("POST", MSG, vec![Reply::fixture(500, fx("500"))]);
    for _ in 0..2 {
        assert_eq!(
            s.engine
                .run_role(transcribe_request(), &CallContext::default(), 0)
                .await
                .unwrap_err()
                .kind,
            ModelErrorKind::Server
        );
    }
    let err = s
        .engine
        .run_role(transcribe_request(), &CallContext::default(), 0)
        .await
        .unwrap_err();
    assert_eq!(err.kind, ModelErrorKind::CircuitOpen);
    assert_eq!(
        s.server.requests_to(MSG).len(),
        2,
        "an open circuit sends nothing"
    );
}

#[tokio::test]
async fn invalid_json_gets_one_repair_retry_with_the_parse_error() {
    let s = setup().await;
    s.server.on(
        "POST",
        MSG,
        vec![
            Reply::fixture(200, fx("invalid_json")),
            Reply::fixture(200, fx("json")),
        ],
    );
    let guard = CostGuard::new(1_000_000);
    let ctx = CallContext {
        budget: Some(&guard),
        ..Default::default()
    };
    let out = s.engine.run_role(extract_request(), &ctx, 0).await.unwrap();
    assert_eq!(
        out.result.output,
        ModelOutput::Json(json!({"invoice_number": "INV-001", "total": "42.00"}))
    );
    assert_eq!(out.result.attempts, 2);
    let sent = s.server.requests_to(MSG);
    let first = sent[0].json();
    let second = sent[1].json();
    assert_eq!(first["messages"][0]["content"].as_array().unwrap().len(), 1);
    let note = &second["messages"][0]["content"][1]["text"];
    assert!(note.as_str().unwrap().contains("not valid JSON"), "{note}");
    assert_eq!(
        second["messages"].as_array().unwrap().len(),
        1,
        "the repair is a user note, never a prefill"
    );
    // Both attempts were billed to the job.
    assert_eq!(
        guard.snapshot().first_pass_micro_usd,
        out.result.cost_micro_usd
    );
    assert!(out.result.cost_micro_usd > 0);
}

#[tokio::test]
async fn schema_mismatch_twice_fails_with_engine_output_invalid() {
    let s = setup().await;
    s.server.on(
        "POST",
        MSG,
        vec![Reply::fixture(200, fx("schema_mismatch"))],
    );
    let err = s
        .engine
        .run_role(extract_request(), &CallContext::default(), 0)
        .await
        .unwrap_err();
    assert_eq!(err.kind, ModelErrorKind::SchemaMismatch);
    assert_eq!(err.code(), ocr_core::OcrErrorCode::EngineOutputInvalid);
    assert!(err.detail.contains("type at /total"), "{}", err.detail);
    assert_eq!(s.server.requests_to(MSG).len(), 2);
    assert!(
        err.cost_micro_usd > 0,
        "failed attempts still report their cost"
    );
}

#[tokio::test]
async fn cost_guard_blocks_before_any_request_leaves() {
    let s = setup().await;
    s.server
        .on("POST", MSG, vec![Reply::fixture(200, fx("text"))]);
    let guard = CostGuard::new(10);
    let ctx = CallContext {
        budget: Some(&guard),
        ..Default::default()
    };
    let err = s
        .engine
        .run_role(transcribe_request(), &ctx, 0)
        .await
        .unwrap_err();
    assert_eq!(err.kind, ModelErrorKind::BudgetExceeded);
    assert!(s.server.requests().is_empty());
    // Re-reads are capped at 30% of first-pass spend.
    let guard = CostGuard::new(1_000_000);
    let reread =
        ModelRequest::new(Role::Reread, "Re-read the crop.", "reread-v1").image(jpeg(800, 400));
    let ctx = CallContext {
        budget: Some(&guard),
        ..Default::default()
    };
    assert_eq!(
        s.engine.run_role(reread, &ctx, 0).await.unwrap_err().kind,
        ModelErrorKind::BudgetExceeded
    );
}

#[tokio::test]
async fn response_cache_serves_identical_requests_for_free() {
    let s = setup_with(EngineConfig::default(), true).await;
    s.server
        .on("POST", MSG, vec![Reply::fixture(200, fx("text"))]);
    let a = s
        .engine
        .run_role(transcribe_request(), &CallContext::default(), 0)
        .await
        .unwrap();
    let b = s
        .engine
        .run_role(transcribe_request(), &CallContext::default(), 0)
        .await
        .unwrap();
    assert!(!a.result.cached && b.result.cached);
    assert_eq!(b.result.cost_micro_usd, 0);
    assert_eq!(a.result.output, b.result.output);
    assert_eq!(s.server.requests_to(MSG).len(), 1);
}

#[tokio::test]
async fn count_tokens_helper() {
    let s = setup().await;
    s.server.on(
        "POST",
        "/v1/messages/count_tokens",
        vec![Reply::fixture(200, fx("count"))],
    );
    let req = s
        .engine
        .prepare(
            &s.engine
                .plan(Role::Transcribe, &CallContext::default(), "", 0)
                .unwrap()
                .primary[0],
            transcribe_request(),
        )
        .unwrap();
    assert_eq!(s.model.count_tokens(&req).await.unwrap(), 3012);
    let body = s.server.requests_to("/v1/messages/count_tokens")[0].json();
    assert!(body.get("max_tokens").is_none());
    assert_eq!(body["model"], "claude-haiku-5-5");
}

#[tokio::test]
async fn batch_submit_poll_and_results_out_of_order() {
    let s = setup().await;
    let batch_path = "/v1/messages/batches";
    let status_path = "/v1/messages/batches/msgbatch_01FixtureBatch";
    let results_path = "/v1/messages/batches/msgbatch_01FixtureBatch/results";
    s.server.on(
        "POST",
        batch_path,
        vec![Reply::fixture(200, fx("batch_created"))],
    );
    let ended = fx("batch_ended").replace("{{BASE}}", &s.server.base_url);
    s.server.on(
        "GET",
        status_path,
        vec![
            Reply::fixture(200, fx("batch_in_progress")),
            Reply::fixture(200, &ended),
        ],
    );
    s.server.on(
        "GET",
        results_path,
        vec![Reply::raw(200, "application/binary", fx("batch_results"))],
    );

    let routes = s.engine.routes().unwrap();
    let transcribe = routes
        .resolve(Role::Transcribe, QualityTier::Standard, None)
        .unwrap()
        .steps[0]
        .clone();
    let reqs = vec![
        ("job1:1:transcribe:0".to_string(), transcribe_request()),
        (
            "job1:2:transcribe:0".to_string(),
            transcribe_request().text("page 2"),
        ),
        (
            "job1:3:transcribe:0".to_string(),
            ModelRequest::new(Role::Transcribe, "Transcribe.", TRANSCRIBE_PROMPT_VERSION)
                .text("x")
                .with_schema("invoice", invoice_schema()),
        ),
    ];
    let handle = s.engine.submit_batch(&transcribe, reqs).await.unwrap();
    assert_eq!(handle.id, "msgbatch_01FixtureBatch");
    let submitted = s.server.requests_to(batch_path)[0].json();
    let ids: Vec<&str> = submitted["requests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["custom_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        ["r0", "r1", "r2"],
        "provider ids carry no job data and no colons"
    );
    assert_eq!(
        submitted["requests"][0]["params"]["model"],
        "claude-haiku-5-5"
    );

    // The handle survives a restart.
    let handle: BatchHandle =
        serde_json::from_str(&serde_json::to_string(&handle).unwrap()).unwrap();
    match s.engine.poll_batch(&handle).await.unwrap() {
        BatchPoll::InProgress(c) => assert_eq!((c.processing, c.succeeded), (1, 2)),
        BatchPoll::Ended(_) => panic!("first poll is in progress"),
    }
    let BatchPoll::Ended(results) = s.engine.poll_batch(&handle).await.unwrap() else {
        panic!("second poll has ended");
    };
    assert_eq!(results.len(), 3);
    let page1 = results["job1:1:transcribe:0"].as_ref().unwrap();
    assert_eq!(page1.output, ModelOutput::Text("Page one text".into()));
    assert_eq!(
        page1.cost_micro_usd, 175,
        "batch price is half: (3000*0.10 + 100*0.50)/2"
    );
    assert_eq!(
        results["job1:2:transcribe:0"].as_ref().unwrap_err().kind,
        ModelErrorKind::BadRequest
    );
    let page3 = results["job1:3:transcribe:0"].as_ref().unwrap();
    assert_eq!(
        page3.output,
        ModelOutput::Json(json!({"invoice_number": "INV-003", "total": "7.50"}))
    );
    let get = &s.server.requests_to(results_path)[0];
    assert_eq!(get.header("x-api-key"), Some(KEY));
}

#[tokio::test]
async fn batch_results_url_off_the_allowlist_is_refused() {
    let s = setup().await;
    let status_path = "/v1/messages/batches/msgbatch_01FixtureBatch";
    let ended = fx("batch_ended").replace("{{BASE}}", "https://attacker.example");
    s.server
        .on("GET", status_path, vec![Reply::fixture(200, &ended)]);
    let handle = BatchHandle {
        id: "msgbatch_01FixtureBatch".into(),
        provider: ProviderKind::Anthropic,
        model_key: "anthropic/claude-haiku-5-5".into(),
        submitted: vec!["a".into()],
        schemas: Default::default(),
    };
    let err = s.engine.poll_batch(&handle).await.unwrap_err();
    assert_eq!(err.kind, ModelErrorKind::Config);
    assert_eq!(
        s.server.requests().len(),
        1,
        "the key was not sent anywhere else"
    );
}

#[tokio::test]
async fn oversized_images_and_prompt_version_mismatch_never_leave() {
    let s = setup().await;
    let big =
        ModelRequest::new(Role::Transcribe, "s", TRANSCRIBE_PROMPT_VERSION).image(jpeg(2000, 1000));
    assert_eq!(
        s.engine
            .run_role(big, &CallContext::default(), 0)
            .await
            .unwrap_err()
            .kind,
        ModelErrorKind::ImageTooLarge
    );
    let wrong = ModelRequest::new(Role::Transcribe, "s", "transcribe-v9").text("x");
    assert_eq!(
        s.engine
            .run_role(wrong, &CallContext::default(), 0)
            .await
            .unwrap_err()
            .kind,
        ModelErrorKind::Config
    );
    assert!(s.server.requests().is_empty());
}
