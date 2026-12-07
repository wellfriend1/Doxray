//! Engine behaviour with the deterministic mock model: fixtures, fallback,
//! call recording, cascade escalation, ensembles, shadows, hot reload and
//! the batch path.

mod common;

use std::sync::{Arc, Mutex};

use common::*;
use ocr_models::adapters::mock::{MockModel, MockReply};
use ocr_models::scheduler::CostGuard;
use ocr_models::*;
use serde_json::json;

fn strong_mock() -> MockModel {
    let mut d = ModelDescriptor::claude_haiku_5_5();
    d.key = "mock/strong".into();
    d.provider = ProviderKind::Mock;
    d.thinking = ThinkingControl::AlwaysOn;
    MockModel::new(d)
}

fn routes_with_escalation() -> RouteTable {
    let mut cfg = RouteTable::default_for(&"mock/haiku".into()).to_config();
    for route in &mut cfg.routes {
        if route.role == Role::Transcribe {
            let mut strong = route.steps[0].clone();
            strong.model = "mock/strong".into();
            strong.thinking = Thinking::Adaptive;
            route.steps.push(strong);
        }
    }
    RouteTable::from_config(cfg).unwrap()
}

#[tokio::test]
async fn fixtures_by_role_and_hash_then_role_default_then_fallback() {
    let mock = MockModel::haiku_like()
        .with_fallback(|req, i| Ok(MockReply::text(format!("fallback {} #{i}", req.role))));
    let engine_req = {
        // The engine applies the route step before the model sees the request.
        let mut r = transcribe_request();
        r.max_output_tokens = 4000;
        r.effort = Effort::Low;
        r.thinking = Thinking::Off;
        r
    };
    mock.fixture(&engine_req, vec![Ok(MockReply::text("exact fixture"))]);
    mock.role_default(
        Role::Classify,
        vec![Ok(MockReply::json(json!({"type": "invoice"})))],
    );
    let mock = Arc::new(mock);
    let engine = Arc::new(
        Engine::builder()
            .model(mock.clone())
            .routes(RouteTable::default_for(&"mock/haiku".into()))
            .sleeper(sleeper())
            .build()
            .unwrap(),
    );
    let ctx = CallContext::default();
    let a = engine
        .run_role(transcribe_request(), &ctx, 0)
        .await
        .unwrap();
    assert_eq!(a.result.output, ModelOutput::Text("exact fixture".into()));
    let classify = ModelRequest::new(Role::Classify, "Classify.", "")
        .text("x")
        .with_schema("c", json!({"type": "object"}));
    let b = engine.run_role(classify, &ctx, 0).await.unwrap();
    assert_eq!(
        b.result.output,
        ModelOutput::Json(json!({"type": "invoice"}))
    );
    let c = engine
        .run_role(
            ModelRequest::new(Role::Verify, "Verify.", "").text("y"),
            &ctx,
            0,
        )
        .await
        .unwrap();
    assert_eq!(
        c.result.output,
        ModelOutput::Text("fallback verify #2".into())
    );

    let calls = mock.calls();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].request_hash, engine_req.hash());
    assert_eq!(calls[0].image_long_edges, vec![1568]);
    assert_eq!(
        calls[1].prompt_version, "classify-v1",
        "an empty prompt version takes the step's"
    );
    assert_eq!(
        (
            calls[1].effort,
            calls[1].thinking,
            calls[1].max_output_tokens
        ),
        (Effort::Low, Thinking::Off, 300)
    );
}

#[tokio::test]
async fn cascade_escalates_on_caller_signal_after_a_refusal() {
    let haiku = Arc::new(MockModel::haiku_like());
    haiku.role_default(Role::Transcribe, vec![Ok(MockReply::refused())]);
    let strong = Arc::new(strong_mock());
    strong.role_default(Role::Transcribe, vec![Ok(MockReply::text("strong read"))]);
    let engine = Arc::new(
        Engine::builder()
            .model(haiku.clone())
            .model(strong.clone())
            .routes(routes_with_escalation())
            .sleeper(sleeper())
            .build()
            .unwrap(),
    );
    let ctx = CallContext::default();
    let first = engine
        .run_role(transcribe_request(), &ctx, 0)
        .await
        .unwrap();
    assert_eq!(first.result.stop, StopKind::Refused);
    assert!(first.has_next);
    let second = engine
        .run_role(transcribe_request(), &ctx, first.escalation + 1)
        .await
        .unwrap();
    assert_eq!(
        second.result.output,
        ModelOutput::Text("strong read".into())
    );
    assert_eq!(second.result.model_key.as_str(), "mock/strong");
    assert!(!second.has_next);
    assert_eq!(strong.calls()[0].thinking, Thinking::Adaptive);
    assert!(
        engine
            .run_role(transcribe_request(), &ctx, 2)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn ensemble_runs_every_step_in_parallel() {
    let mock = Arc::new(MockModel::haiku_like().with_fallback(|req, _| {
        Ok(MockReply::text(format!(
            "read at {}",
            req.images().next().map(|i| i.long_edge()).unwrap_or(0)
        )))
    }));
    let engine = Arc::new(
        Engine::builder()
            .model(mock.clone())
            .routes(RouteTable::default_for(&"mock/haiku".into()))
            .sleeper(sleeper())
            .build()
            .unwrap(),
    );
    let ctx = CallContext {
        tier: Some(QualityTier::High),
        ..Default::default()
    };
    let plan = engine.plan(Role::ConsensusRead, &ctx, "h", 0).unwrap();
    assert_eq!(
        plan.primary
            .iter()
            .map(|s| s.image_long_edge)
            .collect::<Vec<_>>(),
        vec![1568, 1280]
    );
    // The caller rasters to the smallest step edge so one request fits every step.
    let req =
        ModelRequest::new(Role::ConsensusRead, "Read.", "consensus_read-v1").image(jpeg(1280, 900));
    let reads = engine.run_ensemble(req.clone(), &ctx).await.unwrap();
    assert_eq!(reads.len(), 2);
    assert!(
        reads
            .iter()
            .all(|(_, r)| r.as_ref().unwrap().output == ModelOutput::Text("read at 1280".into()))
    );
    // A cascade call on an ensemble route is refused.
    assert!(engine.run_role(req, &ctx, 0).await.is_err());
}

struct Sink(Mutex<Vec<(Role, String, bool)>>);

impl ShadowSink for Sink {
    fn record(
        &self,
        role: Role,
        step: &RouteStep,
        _hash: &str,
        outcome: &Result<ModelResult, ModelError>,
    ) {
        self.0
            .lock()
            .unwrap()
            .push((role, step.model.to_string(), outcome.is_ok()));
    }
}

#[tokio::test]
async fn shadow_steps_run_on_sampled_requests_and_never_touch_the_budget() {
    let haiku = Arc::new(MockModel::haiku_like());
    haiku.role_default(Role::Transcribe, vec![Ok(MockReply::text("primary"))]);
    let candidate = Arc::new(strong_mock());
    candidate.role_default(Role::Transcribe, vec![Ok(MockReply::text("candidate"))]);
    let mut cfg = RouteTable::default_for(&"mock/haiku".into()).to_config();
    let i = cfg
        .routes
        .iter()
        .position(|r| r.role == Role::Transcribe)
        .unwrap();
    let mut shadow = cfg.routes[i].steps[0].clone();
    shadow.model = "mock/strong".into();
    shadow.thinking = Thinking::Adaptive;
    shadow.shadow = Some(ShadowSpec { sample_rate: 1.0 });
    cfg.routes[i].steps.push(shadow);
    let sink = Arc::new(Sink(Mutex::new(Vec::new())));
    let engine = Arc::new(
        Engine::builder()
            .model(haiku)
            .model(candidate.clone())
            .routes(RouteTable::from_config(cfg).unwrap())
            .sleeper(sleeper())
            .shadow_sink(sink.clone())
            .build()
            .unwrap(),
    );
    let guard = CostGuard::new(1_000_000);
    let ctx = CallContext {
        budget: Some(&guard),
        ..Default::default()
    };
    let out = engine
        .run_role(transcribe_request(), &ctx, 0)
        .await
        .unwrap();
    assert_eq!(out.result.output, ModelOutput::Text("primary".into()));
    for _ in 0..50 {
        if !sink.0.lock().unwrap().is_empty() {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(
        sink.0.lock().unwrap().clone(),
        vec![(Role::Transcribe, "mock/strong".to_string(), true)]
    );
    assert_eq!(
        guard.snapshot().total(),
        out.result.cost_micro_usd,
        "the shadow cost is not charged to the job"
    );
}

#[tokio::test]
async fn hot_reload_validates_before_swapping() {
    let engine = Engine::builder()
        .model(Arc::new(MockModel::haiku_like()))
        .routes(RouteTable::default_for(&"mock/haiku".into()))
        .sleeper(sleeper())
        .build()
        .unwrap();
    let before = engine.routes().unwrap();
    let err = engine
        .replace_routes(ocr_models::fixtures::haiku_routes())
        .unwrap_err();
    assert_eq!(err.kind, ModelErrorKind::Config);
    assert!(err.detail.contains("not registered"));
    assert!(
        Arc::ptr_eq(&before, &engine.routes().unwrap()),
        "the old table stays live"
    );
    let mut cfg = before.to_config();
    cfg.routes[0].steps[0].max_output_tokens = 1234;
    engine
        .replace_routes(RouteTable::from_config(cfg).unwrap())
        .unwrap();
    assert_eq!(
        engine
            .routes()
            .unwrap()
            .resolve(Role::Transcribe, QualityTier::Standard, None)
            .unwrap()
            .steps[0]
            .max_output_tokens,
        1234
    );
    // Building with routes that name an unknown model fails.
    assert!(
        Engine::builder()
            .model(Arc::new(MockModel::haiku_like()))
            .routes(ocr_models::fixtures::haiku_routes())
            .build()
            .is_err()
    );
}

#[tokio::test]
async fn mock_batch_path_and_invalid_json_repair() {
    let mock = Arc::new(MockModel::haiku_like());
    mock.role_default(
        Role::Extract,
        vec![
            Ok(MockReply::text("{\"invoice_number\": ")),
            Ok(MockReply::json(
                json!({"invoice_number": "A", "total": "1.00"}),
            )),
        ],
    );
    let engine = Arc::new(
        Engine::builder()
            .model(mock.clone())
            .routes(RouteTable::default_for(&"mock/haiku".into()))
            .sleeper(sleeper())
            .build()
            .unwrap(),
    );
    let out = engine
        .run_role(extract_request(), &CallContext::default(), 0)
        .await
        .unwrap();
    assert_eq!(out.result.attempts, 2);
    assert!(mock.calls()[1].text.contains("could not be used"));

    let step = engine
        .plan(Role::Extract, &CallContext::default(), "", 0)
        .unwrap()
        .primary[0]
        .clone();
    let handle = engine
        .submit_batch(&step, vec![("job:1:extract:0".into(), extract_request())])
        .await
        .unwrap();
    let BatchPoll::Ended(results) = engine.poll_batch(&handle).await.unwrap() else {
        panic!("mock batches end at once")
    };
    let r = results["job:1:extract:0"].as_ref().unwrap();
    assert_eq!(
        r.output,
        ModelOutput::Json(json!({"invoice_number": "A", "total": "1.00"}))
    );
}

#[tokio::test]
async fn image_bytes_and_keys_stay_out_of_debug_output() {
    let req = transcribe_request();
    let shown = format!("{req:?}");
    assert!(shown.contains("ImagePart(image/jpeg, 1200x1568"));
    assert!(!shown.contains("255, 216"));
    let key = ocr_models::secrets::Secret::new("sk-ant-api03-secret-0000000000000");
    let cfg = ocr_models::adapters::AnthropicConfig::new(key);
    assert!(!format!("{cfg:?}").contains("secret-0000"));
}

#[tokio::test]
async fn the_call_log_records_each_call_with_its_step_outcome_and_document() {
    let haiku = Arc::new(MockModel::haiku_like());
    haiku.role_default(Role::Transcribe, vec![Ok(MockReply::refused())]);
    let strong = Arc::new(strong_mock());
    strong.role_default(Role::Transcribe, vec![Ok(MockReply::text("strong read"))]);
    let engine = Arc::new(
        Engine::builder()
            .model(haiku.clone())
            .model(strong.clone())
            .routes(routes_with_escalation())
            .sleeper(sleeper())
            .build()
            .unwrap(),
    );
    let log = call_log::CallLog::new();
    let ctx = CallContext::default();
    call_log::logged(log.clone(), async {
        let first = engine
            .run_role(transcribe_request(), &ctx, 0)
            .await
            .unwrap();
        call_log::note_document(1, "invoice");
        engine
            .run_role(transcribe_request(), &ctx, first.escalation + 1)
            .await
            .unwrap();
    })
    .await;
    // Outside `logged` nothing is recorded.
    engine
        .run_role(transcribe_request(), &ctx, 1)
        .await
        .unwrap();
    let calls = log.take();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        (
            calls[0].model_key.as_str(),
            calls[0].escalation,
            calls[0].outcome.as_str(),
            calls[0].document.clone()
        ),
        ("mock/haiku", 0, "refused", None)
    );
    assert_eq!(
        (
            calls[1].model_key.as_str(),
            calls[1].escalation,
            calls[1].outcome.as_str()
        ),
        ("mock/strong", 1, "ok")
    );
    assert_eq!(calls[1].document, Some((1, "invoice".to_owned())));
    assert_eq!(calls[1].role, Role::Transcribe);
    assert!(log.is_empty(), "take empties the log");
}

#[tokio::test]
async fn open_circuits_count_the_failing_models() {
    let haiku = Arc::new(MockModel::haiku_like());
    haiku.role_default(
        Role::Transcribe,
        vec![Err(ModelError::new(ModelErrorKind::Server, "down"))],
    );
    let engine = Arc::new(
        Engine::builder()
            .model(haiku.clone())
            .routes(RouteTable::default_for(&"mock/haiku".into()))
            .sleeper(sleeper())
            .config(EngineConfig {
                retry: scheduler::RetryPolicy {
                    max_transient_retries: 0,
                    ..Default::default()
                },
                breaker: scheduler::BreakerConfig {
                    failure_threshold: 1,
                    open_for: std::time::Duration::from_secs(60),
                    half_open_probes: 1,
                },
                ..Default::default()
            })
            .build()
            .unwrap(),
    );
    assert_eq!(engine.open_circuits(), 0);
    let log = call_log::CallLog::new();
    let error = call_log::logged(
        log.clone(),
        engine.run_role(transcribe_request(), &CallContext::default(), 0),
    )
    .await
    .unwrap_err();
    assert_eq!(error.kind, ModelErrorKind::Server);
    assert_eq!(
        engine.open_circuits(),
        1,
        "the failing model's circuit is open"
    );
    assert_eq!(log.take()[0].outcome, "server");
}
