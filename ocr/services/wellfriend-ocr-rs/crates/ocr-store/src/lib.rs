//! OCR worker storage (docs/ocr/rust-engine-plan.md §3.1, §2.6, §5.4).
//!
//! - [`checkpoint`]: stage checkpoints. Each stage output is stored by
//!   content hash: the bytes in object storage under
//!   `ocr/{userId}/{jobId}/stages/{page}/{stage}-{inputHash}`
//!   (`wf_ocr::store::stage_key`), the index row in `OcrStageCheckpoint`.
//!   [`PgCheckpointStore`] is the production store, [`MemoryCheckpointStore`]
//!   the test store; [`PageCheckpoints`] gives a page's checkpoints a
//!   blocking interface for synchronous pipeline code.
//! - [`cache`]: the model response cache ([`CheckpointResponseCache`],
//!   `ocr_models::scheduler::ResponseCache`) on top of the checkpoint store,
//!   scoped to the job and page that is running, so every cached response is
//!   one person's, lives under their job's prefix and goes with the job's
//!   retention (architecture §15.5).
//! - [`pages`]: reads page results (`OcrPage`) for the job's final assembly.
//! - [`memory`]: an in-memory `ObjectStorage` for tests.
//!
//! The object-storage client is the core's (`wf_foundation::storage`,
//! S3-compatible including MinIO, Bunny, or a VPS-local directory). Ledger,
//! queue and lifecycle SQL is never written here: the worker calls `wf-ocr`.

pub mod cache;
pub mod checkpoint;
pub mod memory;
pub mod pages;

pub use cache::{CacheScope, CheckpointResponseCache, scoped};
pub use checkpoint::{
    CheckpointStore, JobScope, MemoryCheckpointStore, PageCheckpoints, PgCheckpointStore, StageKey,
    StoreError, StoreResult, StoredCheckpoint,
};
pub use memory::MemoryObjectStorage;
pub use pages::{PageRow, page_rows};
