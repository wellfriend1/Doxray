//! Wellfriend OCR evaluation tools (docs/ocr/rust-engine-plan.md §9,
//! docs/ocr/quality.md).
//!
//! * [`synth`]: the synthetic test set — pages rendered from known text
//!   with exact word and symbol boxes, in several layouts, with optional
//!   degradations, deterministic from a seed (§9.1).
//! * [`golden`]: the golden-set layout on disk, its loader and validation,
//!   and prediction files (§9.2).
//! * [`score`]: CER/WER, word and symbol IoU, reading order, table TEDS and
//!   cell accuracy, key-value and checkbox precision/recall, Extract field,
//!   line-item, check, hallucination and injection scores, alignment, cost
//!   and latency, summed into buckets (§9.3).
//! * [`compare`]: Textract and Vision exports converted to canonical pages
//!   and scored with the same metrics.
//! * [`gate`]: the regression gate with tolerances and ship-target floors.
//! * [`calibrate`]: isotonic confidence calibration (§6.9).
//! * [`run`]: running an engine over the golden set and scoring a source.
//!
//! Scoring reads canonical JSON files only, so it never depends on the
//! pipeline crate.

pub mod calibrate;
pub mod compare;
pub mod gate;
pub mod golden;
pub mod run;
pub mod score;
pub mod synth;
