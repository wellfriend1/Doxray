//! Wellfriend OCR vision: pure-Rust document image geometry
//! (docs/ocr/rust-engine-plan.md §6.2-6.4). Nothing here recognizes text:
//! the model reads, and this crate measures where the ink is.
//!
//! Every function is deterministic: the same pixels give the same result on
//! any machine and thread count (parallel loops only split independent rows
//! or regions).

pub mod analyze;
pub mod binarize;
pub mod blank;
pub mod checkbox;
pub mod components;
pub mod deskew;
pub mod handwriting;
pub mod illumination;
pub mod image;
pub mod ink;
pub mod layout;
pub mod orientation;
pub mod perspective;
pub mod preprocess;
pub mod ruling;
pub mod transform;
pub mod triage;

pub use analyze::{AnalyzeOptions, PageAnalysis, PageLine, PageWord, analyze_binary, analyze_page};
pub use binarize::{
    AutoBinarization, SauvolaParams, binarize_auto, otsu_split, otsu_threshold, sauvola,
};
pub use blank::{BlankCheck, check_blank};
pub use checkbox::{Checkbox, find_blob_checkboxes, find_checkboxes};
pub use components::{
    Component, Components, Run, connected_components, despeckle, estimate_text_height,
};
pub use deskew::{SkewEstimate, estimate_skew, rotate, rotate_quarter};
pub use handwriting::{StrokeStats, handwriting_likelihood, stroke_stats};
pub use illumination::{normalize_illumination, prepare_page, stretch_contrast};
pub use image::{Binary, Gray, box_iou};
pub use ink::{InkMap, inkless_words, uncovered_ink};
pub use layout::{
    LineDirection, Region, RegionKind, TextLine, WordBox, XyCutParams, find_lines, find_words,
    segment_regions,
};
pub use orientation::{Orientation, UpDownHint, detect_orientation, detect_orientation_with};
pub use perspective::{PerspectiveCorrection, correct_perspective, find_page_quad};
pub use preprocess::{PreprocessOptions, Preprocessed, preprocess};
pub use ruling::{Grid, LineAxis, RulingLines, Segment, find_grids, find_ruling_lines};
pub use transform::{Correction, Homography};
pub use triage::{TriageCheck, TriageDecision};
