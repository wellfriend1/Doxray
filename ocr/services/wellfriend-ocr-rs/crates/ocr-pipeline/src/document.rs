//! A job: every page through [`crate::run_page`] with bounded concurrency
//! (CPU stages on rayon, model calls async on tokio), then Extract mode
//! when asked, into one `OcrDocument`.

use std::sync::Arc;

use futures_util::future::join_all;
use ocr_core::{EngineVersion, OcrDocument, PageUnit, Usage};
use ocr_models::{CallContext, Engine};
use tokio::sync::Semaphore;

use crate::calls::CallStats;
use crate::extract;
use crate::options::{Mode, PipelineOptions};
use crate::page::{PageOutcome, run_page};

/// A job's result with each page's stage trace and the call statistics.
#[derive(Clone, Debug)]
pub struct DocumentRun {
    pub document: OcrDocument,
    pub pages: Vec<PageOutcome>,
    /// Every model call of the job, Read and Extract (internal only).
    pub stats: CallStats,
}

/// Runs a job and returns the canonical result.
pub async fn run_document(
    units: &[PageUnit],
    options: &PipelineOptions,
    engine: &Arc<Engine>,
    ctx: &CallContext<'_>,
) -> OcrDocument {
    run_document_traced(units, options, engine, ctx)
        .await
        .document
}

/// Runs a job and keeps each page's trace.
pub async fn run_document_traced(
    units: &[PageUnit],
    options: &PipelineOptions,
    engine: &Arc<Engine>,
    ctx: &CallContext<'_>,
) -> DocumentRun {
    let total = Some(units.len() as u32);
    let permits = Semaphore::new(options.max_concurrent_pages.max(1));
    let runs = units.iter().map(|u| {
        let permits = &permits;
        async move {
            let _permit = permits
                .acquire()
                .await
                .expect("the semaphore is never closed");
            run_page(u, total, options, engine, ctx).await
        }
    });
    let outcomes: Vec<PageOutcome> = join_all(runs).await;
    let mut stats = CallStats::default();
    let mut pages = Vec::new();
    let mut failed_pages = Vec::new();
    for o in &outcomes {
        stats.add(&o.stats);
        match &o.result {
            Ok(p) => pages.push(p.clone()),
            Err(f) => failed_pages.push(f.clone()),
        }
    }
    let usage = Usage {
        pages_charged: pages.iter().filter(|p| p.charged).count() as u32,
        pages_free: pages.iter().filter(|p| !p.charged).count() as u32,
    };
    let (engine_version, documents) = match &options.mode {
        Mode::Read => (EngineVersion::ReadV1, Vec::new()),
        Mode::Extract(opts) => {
            let (docs, s) = extract::run(&pages, units, opts, engine, ctx, &options.job_id).await;
            stats.add(&s);
            (EngineVersion::ExtractV1, docs)
        }
    };
    let document = OcrDocument {
        job_id: options.job_id.clone(),
        engine: engine_version,
        pages,
        documents,
        failed_pages,
        usage,
        shaping: None,
    };
    DocumentRun {
        document,
        pages: outcomes,
        stats,
    }
}
