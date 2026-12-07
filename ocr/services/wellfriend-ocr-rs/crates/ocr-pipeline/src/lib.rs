//! Wellfriend OCR pipeline (docs/ocr/rust-engine-plan.md §6): page units in,
//! the canonical `OcrDocument` out.
//!
//! - [`run_page`] runs one page through the stage DAG (triage, preprocess,
//!   layout, region-anchored read with tiling, verification with re-reads
//!   and consensus, alignment, tables and forms, confidence), checkpointing
//!   each stage by content hash ([`checkpoint`]).
//! - [`run_document`] runs a job with bounded concurrency and, in Extract
//!   mode, splits, classifies, extracts, validates and repairs documents
//!   ([`extract`]).
//! - Every model call goes through `ocr_models::Engine` by role; prompts
//!   come from the versioned [`prompts`] library and treat page content as
//!   data.
//! - [`mock`] is the placeholder model for staging and `--mock` runs;
//!   `testing` (feature `testing`) is the ground-truth model.

pub mod align;
pub mod assemble;
pub mod calls;
pub mod checkpoint;
pub mod confidence;
pub mod consensus;
pub mod document;
pub mod extract;
pub mod geom;
pub mod mock;
pub mod normalize;
pub mod options;
pub mod orient;
pub mod page;
pub mod photo_lines;
pub mod prepare;
pub mod prompts;
pub mod read;
pub mod script;
pub mod seqalign;
pub mod tables;
#[cfg(feature = "testing")]
pub mod testing;
pub mod verify;

pub use checkpoint::{
    CheckpointKey, CheckpointStore, MemoryCheckpointStore, PIPELINE_VERSION, StageRecord,
};
pub use confidence::{Calibration, ConfidenceModel, WordFeatures};
pub use document::{DocumentRun, run_document, run_document_traced};
pub use extract::ExtractOptions;
pub use options::{
    ConsensusOptions, Mode, PipelineOptions, PreprocessSettings, TilingOptions, VerifyOptions,
};
pub use page::{PageOutcome, run_page};
