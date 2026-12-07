//! Handwriting cloning for the Wellfriend PDF editor.
//!
//! Pipeline: measure a writer's hand from a few lines of ink (`analyze`),
//! align the ink to its transcript and cut a per-writer library of letter
//! samples (`align`), then write new text in that hand either by choosing and
//! joining the writer's own samples (`concat`, the fast, controllable path) or
//! with the generative pen font bent to the measured style (`synth`, used for
//! letters the samples do not cover). `edit` erases old ink with a
//! texture-aware fill and composites new ink without touching a pixel outside
//! the edit box. `safeguards` refuses signatures and initials.

pub mod align;
pub mod analyze;
pub mod concat;
pub mod edit;
pub mod image;
pub mod safeguards;
pub mod strokefont;
pub mod synth;
pub mod vector;
pub mod wasm;
