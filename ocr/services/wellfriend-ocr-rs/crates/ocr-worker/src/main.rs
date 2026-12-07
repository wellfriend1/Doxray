//! `wellfriend-ocr-worker`: the OCR job worker (infra/ocr/systemd/wellfriend-ocr-worker.service).
//!
//! Exit codes: 0 stopped (or OCR is off: it exits at once and does nothing),
//! 2 refused its configuration, 3 could not start (database, object storage,
//! key service or provider key).

use std::sync::Arc;

use ocr_store::{CheckpointResponseCache, CheckpointStore, PgCheckpointStore};
use ocr_worker::service::{Worker, WorkerConfig, build_engine, worker_state};
use sqlx::postgres::PgPoolOptions;
use wf_foundation::storage::config::{ObjectStorageConfig, storage_from_config};

fn fail(code: i32, message: &str, error: &dyn std::fmt::Display) -> ! {
    tracing::error!(target: "ocr_worker", error = %error, "{message}");
    std::process::exit(code)
}

fn main() {
    // QF-4700: the worker binary doubles as its own isolated stage child.
    if std::env::args().nth(1).as_deref() == Some(ocr_worker::sandbox::CHILD_FLAG) {
        ocr_worker::sandbox::child_main();
    }
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("start the async runtime")
        .block_on(run());
}

async fn run() {
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("WELLFRIEND_OCR_LOG")
                .unwrap_or_else(|_| "info".into()),
        )
        .init();
    let config = WorkerConfig::from_env()
        .unwrap_or_else(|e| fail(2, "the OCR worker refused its configuration", &e));
    if !config.enabled {
        tracing::info!(target: "ocr_worker", "OCR is off (WELLFRIEND_OCR_ENABLED); the worker leases nothing and exits");
        return;
    }
    ocr_worker::cpu::configure(config.cpu_threads);
    // Intake, page renders and outputs parse customer files in isolated
    // children of this binary (src/sandbox.rs); there is no in-process mode.
    let executable = std::env::current_exe()
        .unwrap_or_else(|e| fail(3, "the worker cannot find its own executable", &e));
    ocr_worker::sandbox::configure(ocr_worker::sandbox::Isolation::Child(
        ocr_worker::sandbox::ChildLimits::from_lookup(executable, |name| std::env::var(name).ok()),
    ));
    // The pipeline's CPU stages (ocr-vision) use the global rayon pool: the same bound.
    let _ = rayon::ThreadPoolBuilder::new()
        .num_threads(config.cpu_threads)
        .build_global();

    let options = wf_foundation::state::prisma_connect_options(&config.database_url)
        .unwrap_or_else(|e| fail(2, "DATABASE_URL is not a database URL", &e));
    let pool = PgPoolOptions::new()
        .max_connections(config.database_connections)
        .acquire_timeout(std::time::Duration::from_secs(10))
        .connect_with(options)
        .await
        .unwrap_or_else(|e| fail(3, "the database is unreachable", &e));
    let storage_config = ObjectStorageConfig::from_env()
        .unwrap_or_else(|e| fail(2, "object storage is misconfigured", &e));
    let storage = match storage_from_config(&storage_config) {
        Ok(Some(storage)) => storage,
        Ok(None) => fail(
            2,
            "OCR needs the canonical object store (WELLFRIEND_OBJECT_STORAGE_PROVIDER is local)",
            &"local",
        ),
        Err(e) => fail(2, "object storage is misconfigured", &e),
    };
    let mut ocr = wf_ocr::OcrConfig::disabled();
    ocr.enabled = true;
    // OCR's own payment settings (optional): the sweepers' hourly check of
    // pending top-ups asks the provider with them; unset, it does nothing.
    ocr.payments =
        wf_ocr::billing::config::PaymentsConfig::from_lookup(&|name| std::env::var(name).ok());
    // The lease queue's limits and the owner's free-tier daily cost cap
    // (`WELLFRIEND_OCR_FREE_DAILY_COST_CAP_USD`; unset: no cap).
    ocr.queue = wf_ocr::config::QueueLimits::from_lookup(|name| std::env::var(name).ok());
    ocr.key_service = Some(
        wf_foundation::envelope::envelope_from_env()
            .unwrap_or_else(|e| fail(2, "the envelope key service is misconfigured", &e)),
    );

    let state = worker_state(pool.clone(), storage.clone(), config.database_connections);
    let checkpoints: Arc<dyn CheckpointStore> = Arc::new(PgCheckpointStore::new(pool, storage));
    let cache = Arc::new(CheckpointResponseCache::new(checkpoints.clone()));
    let engine = build_engine(&config, Some(cache))
        .unwrap_or_else(|e| fail(3, "the OCR engine could not start", &e.detail));
    let worker = Arc::new(Worker::new(
        state,
        ocr,
        config.settings.clone(),
        engine,
        checkpoints,
        Arc::new(wf_ocr::webhooks::HttpSender),
    ));

    let (stop, stopped) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("install the SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
        }
        let _ = stop.send(true);
    });
    worker.run(stopped).await;
}
