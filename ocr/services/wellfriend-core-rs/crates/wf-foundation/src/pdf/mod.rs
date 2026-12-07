//! The pdf-lib writer (pdf-lib 1.17.1), once: `PDFDocument.create()`,
//! `embedFont(StandardFonts.Helvetica | HelveticaBold)`, `embedPng`,
//! `addPage`, `drawText`, `drawRectangle`, `drawLine`, `drawImage`, the
//! information dictionary setters and `save()`, reproduced byte for byte for
//! the same inputs: object numbering, resource names (`SimpleRNG`), content
//! stream operators, number formatting, WinAnsi encoding and Helvetica
//! metrics, pako's deflate and the object-stream and cross-reference-stream
//! layout. The only input pdf-lib takes from the clock (`CreationDate` and
//! `ModDate`) is the caller's `now`.
//!
//! RC1-73: domain crates render pdf-lib documents through this module; the
//! shared-helpers guard refuses private copies of its pieces.

pub mod deflate;
mod document;
mod font;
mod object;
pub mod png;
pub mod standard_fonts;

pub use document::{
    A4, Document, EmbeddablePng, FontRef, ImageOptions, ImageRef, LineOptions, RectangleOptions,
    Rgb, TextOptions, rgb,
};
pub use font::StandardFont;
pub use object::{hex_text, number_to_string};
