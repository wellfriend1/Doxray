//! Live smoke test against the real Anthropic API. Ignored by default and a
//! no-op unless `WELLFRIEND_OCR_ANTHROPIC_API_KEY_FILE` names a 0600 key
//! file. Run with:
//!
//! ```text
//! WELLFRIEND_OCR_ANTHROPIC_API_KEY_FILE=/path/to/key \
//!   cargo test -p ocr-models --test live_anthropic -- --ignored --nocapture
//! ```

use std::sync::Arc;

use ocr_models::adapters::{AnthropicConfig, AnthropicModel};
use ocr_models::scheduler::CostGuard;
use ocr_models::*;
use serde_json::json;

#[tokio::test]
#[ignore = "calls the live Anthropic API; needs WELLFRIEND_OCR_ANTHROPIC_API_KEY_FILE"]
async fn live_haiku_transcribe_and_extract() {
    if std::env::var("WELLFRIEND_OCR_ANTHROPIC_API_KEY_FILE")
        .map(|v| v.trim().is_empty())
        .unwrap_or(true)
    {
        eprintln!("WELLFRIEND_OCR_ANTHROPIC_API_KEY_FILE is not set; skipping");
        return;
    }
    let model = Arc::new(
        AnthropicModel::new(
            ocr_models::ModelDescriptor::claude_haiku_5_5(),
            AnthropicConfig::from_env().expect("key file"),
        )
        .unwrap(),
    );
    let engine = Arc::new(
        Engine::builder()
            .model(model.clone())
            .routes(ocr_models::fixtures::haiku_routes())
            .build()
            .unwrap(),
    );
    let guard = CostGuard::new(50_000); // 5 US cents
    let ctx = CallContext {
        budget: Some(&guard),
        ..Default::default()
    };

    let req = ModelRequest::new(
        Role::Transcribe,
        "Copy the user's text exactly, as Markdown.",
        "transcribe-v1",
    )
    .text("INVOICE INV-001\nTotal due: 42.00 EUR");
    let tokens = model
        .count_tokens(
            &engine
                .prepare(
                    &engine.plan(Role::Transcribe, &ctx, "", 0).unwrap().primary[0],
                    req.clone(),
                )
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(tokens > 0);
    let out = engine.run_role(req, &ctx, 0).await.unwrap();
    assert_eq!(out.result.stop, StopKind::Complete);
    assert!(out.result.output.as_text().unwrap().contains("INV-001"));

    let extract = ModelRequest::new(
        Role::Extract,
        "Extract the invoice fields from the user's text.",
        "extract-v1",
    )
    .text("INVOICE INV-001\nTotal due: 42.00 EUR")
    .with_schema(
        "invoice",
        json!({
            "type": "object",
            "properties": {"invoice_number": {"type": "string"}, "total": {"type": "string"}},
            "required": ["invoice_number", "total"],
            "additionalProperties": false
        }),
    );
    let out = engine.run_role(extract, &ctx, 0).await.unwrap();
    assert_eq!(
        out.result.output.as_json().unwrap()["invoice_number"],
        "INV-001"
    );
    eprintln!("live smoke spent {} micro-USD", guard.snapshot().total());
}
