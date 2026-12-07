//! The OCR job worker and the engine seam (docs/ocr/rust-engine-plan.md
//! §3.1, §5.4, §10; docs/ocr/architecture.md §15).
//!
//! - [`engine`]: the [`engine::PageEngine`] seam the worker and the CLI run
//!   pages through, with its options, context and results.
//! - [`pipeline`]: [`PipelineEngine`], `ocr-pipeline` behind the seam (the
//!   engine of the worker and the CLI).
//! - [`output`]: output-format names and rendering (shared with the CLI).
//! - [`cpu`]: the bounded CPU pool; [`backoff`]: idle and retry waits.
//! - [`service`] (feature `service`, on by default): the long-running worker
//!   (`wellfriend-ocr-worker`) on wf-ocr's queue, lifecycle and sweepers.
//!
//! Nothing here names a model vendor to customers: results carry only the
//! engine version (`read-v1`, `extract-v1`), and logs carry ids, counts,
//! timings and codes, never document text or keys.

pub mod backoff;
pub mod cpu;
pub mod engine;
pub mod output;
pub mod pipeline;
#[cfg(feature = "service")]
pub mod sandbox;
#[cfg(feature = "service")]
pub mod service;

pub use engine::{
    DocumentRun, JobOptions, Mode, PageEngine, PageFailure, PageRun, Quality, RunContext,
    StageCheckpoints, StageTrace,
};
pub use pipeline::PipelineEngine;
