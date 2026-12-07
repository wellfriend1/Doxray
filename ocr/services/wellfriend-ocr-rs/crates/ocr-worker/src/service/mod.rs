//! The long-running worker (`wellfriend-ocr-worker`): configuration, the
//! lease loop and task handlers, templates built from plain English, and the
//! sweepers.

pub mod batch;
pub mod config;
pub mod models;
pub mod monitor;
pub mod routes;
pub mod sweep;
pub mod templates;
pub mod worker;

use std::sync::Arc;

use ocr_models::scheduler::ResponseCache;
use sqlx::PgPool;
use wf_foundation::AppState;
use wf_foundation::cache::Cache;
use wf_foundation::config::Config;
use wf_foundation::session::SessionCredentials;
use wf_foundation::storage::SharedStorage;
use wf_foundation::transport::TransportKey;

pub use config::{EngineChoice, Settings, WorkerConfig};
pub use worker::{TaskOutcome, TickReport, Worker};

use crate::engine::PageEngine;
use crate::pipeline::{PipelineEngine, load_calibration};

/// The engine the worker runs pages through: the pipeline on the provider
/// (or, for staging, on the placeholder model), with the confidence
/// calibration table when one is configured.
pub fn build_engine(
    config: &WorkerConfig,
    cache: Option<Arc<dyn ResponseCache>>,
) -> Result<Arc<dyn PageEngine>, ocr_models::ModelError> {
    let mut engine = match config.engine {
        EngineChoice::Anthropic => PipelineEngine::from_env(cache)?,
        EngineChoice::Mock => PipelineEngine::mock(cache)?,
    };
    if let Some(path) = &config.calibration_file {
        let table = load_calibration(path)
            .map_err(|e| ocr_models::ModelError::config(format!("confidence calibration: {e}")))?;
        engine = engine.with_calibration(&table);
    }
    Ok(Arc::new(engine))
}

/// The `AppState` the wf-ocr sweepers take. The worker serves no HTTP, so
/// its session and transport keys are random per process and never used.
pub fn worker_state(pool: PgPool, storage: SharedStorage, connections: u32) -> AppState {
    let mut seed = Vec::new();
    seed.extend_from_slice(&std::process::id().to_be_bytes());
    seed.extend_from_slice(format!("{:?}", std::time::SystemTime::now()).as_bytes());
    let key = ocr_core::sha256_hex(&seed);
    let config = Config {
        listen: "127.0.0.1:0".parse().expect("a loopback address"),
        database_url: String::new(),
        database_max_connections: connections,
        redis_url: None,
        credentials: SessionCredentials::new(true, key.as_bytes()).expect("a 64-byte key"),
        transport_key: TransportKey::new(key.as_bytes()).expect("a 64-byte key"),
        test_mode: false,
    };
    AppState::from_parts(config, pool, Cache::disabled()).with_storage(storage)
}

#[cfg(test)]
mod tests {
    /// The API refuses a custom schema (`422 schema_invalid`) exactly when the
    /// extractor would: both validators give the same verdict on every case.
    #[test]
    fn custom_schemas_get_the_same_verdict_from_the_api_and_the_extractor() {
        let cases = wf_ocr::schema::conformance_cases();
        assert!(cases.len() >= 15);
        for (schema, ok) in cases {
            let api = wf_ocr::schema::validate(&schema);
            let extractor = ocr_pipeline::extract::schemas::validate_custom("custom", &schema);
            assert_eq!(api.is_ok(), ok, "API: {schema}: {api:?}");
            assert_eq!(extractor.is_ok(), ok, "extractor: {schema}");
        }
    }
}
