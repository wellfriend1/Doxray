//! Every OCR output format, rendered by code from the canonical
//! [`ocr_core::OcrDocument`] (docs/ocr/rust-engine-plan.md §7, architecture
//! §8.3–8.4 and §12). Nothing here calls a model, and every renderer is
//! deterministic: the same document and inputs always give identical bytes.
//!
//! One function per format lives in its module; [`render`] runs any set of
//! them and names the files.
//!
//! Conventions the renderers rely on (the canonical model's doc comments do
//! not spell them out):
//! - Table cells use 0-based `row`/`col`; spans are at least 1.
//! - Words inside a line are in logical (reading) order, also for
//!   right-to-left lines.
//! - Every box is page-relative (0–1, y down); pixel outputs (hOCR, ALTO)
//!   scale by `PageSize.width_px`/`height_px`.
//! - Customer-facing outputs name only the engine (`read-v1` /
//!   `extract-v1`).

pub mod alto;
pub mod canonical;
pub mod docx;
pub mod hocr;
pub mod html;
pub mod markdown;
pub mod pdf;
pub mod shape;
pub mod text;
pub mod textract;
pub mod vision;
pub mod xlsx;

mod bidi;
mod layout;
mod util;

use std::collections::BTreeMap;

use ocr_core::{OcrDocument, OcrResult, PageImage};
use serde::{Deserialize, Serialize};

pub use shape::ValueKind;

/// An output format. The string form is the public `outputs[]` name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputFormat {
    CanonicalJson,
    TextractJson,
    VisionJson,
    Hocr,
    Alto,
    SearchablePdf,
    Txt,
    Markdown,
    Docx,
    Xlsx,
    Csv,
    Html,
}

impl OutputFormat {
    pub const ALL: [OutputFormat; 12] = [
        OutputFormat::CanonicalJson,
        OutputFormat::TextractJson,
        OutputFormat::VisionJson,
        OutputFormat::Hocr,
        OutputFormat::Alto,
        OutputFormat::SearchablePdf,
        OutputFormat::Txt,
        OutputFormat::Markdown,
        OutputFormat::Docx,
        OutputFormat::Xlsx,
        OutputFormat::Csv,
        OutputFormat::Html,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            OutputFormat::CanonicalJson => "canonical_json",
            OutputFormat::TextractJson => "textract_json",
            OutputFormat::VisionJson => "vision_json",
            OutputFormat::Hocr => "hocr",
            OutputFormat::Alto => "alto",
            OutputFormat::SearchablePdf => "searchable_pdf",
            OutputFormat::Txt => "txt",
            OutputFormat::Markdown => "markdown",
            OutputFormat::Docx => "docx",
            OutputFormat::Xlsx => "xlsx",
            OutputFormat::Csv => "csv",
            OutputFormat::Html => "html",
        }
    }

    pub fn parse(name: &str) -> Option<OutputFormat> {
        OutputFormat::ALL.into_iter().find(|f| f.as_str() == name)
    }

    /// The file-name suffix (the CSV artifact becomes `-csv.zip` when it
    /// holds more than one file).
    pub fn file_suffix(self) -> &'static str {
        match self {
            OutputFormat::CanonicalJson => ".json",
            OutputFormat::TextractJson => ".textract.json",
            OutputFormat::VisionJson => ".vision.json",
            OutputFormat::Hocr => ".hocr",
            OutputFormat::Alto => ".alto.xml",
            OutputFormat::SearchablePdf => ".pdf",
            OutputFormat::Txt => ".txt",
            OutputFormat::Markdown => ".md",
            OutputFormat::Docx => ".docx",
            OutputFormat::Xlsx => ".xlsx",
            OutputFormat::Csv => ".csv",
            OutputFormat::Html => ".html",
        }
    }

    pub fn media_type(self) -> &'static str {
        match self {
            OutputFormat::CanonicalJson | OutputFormat::TextractJson | OutputFormat::VisionJson => {
                "application/json"
            }
            OutputFormat::Hocr => "application/xhtml+xml",
            OutputFormat::Alto => "application/xml",
            OutputFormat::SearchablePdf => "application/pdf",
            OutputFormat::Txt => "text/plain; charset=utf-8",
            OutputFormat::Markdown => "text/markdown; charset=utf-8",
            OutputFormat::Docx => {
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
            }
            OutputFormat::Xlsx => {
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
            }
            OutputFormat::Csv => "text/csv; charset=utf-8",
            OutputFormat::Html => "text/html; charset=utf-8",
        }
    }
}

impl std::fmt::Display for OutputFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How the searchable PDF orders the characters of a right-to-left word.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RtlGlyphOrder {
    /// Characters in reading order. Extractors that read the content stream
    /// as it is (pdfminer) get the canonical text back; Poppler (`pdftotext`)
    /// and pypdf were measured to reverse the letters of each right-to-left
    /// word, because they treat drawn text as visual.
    Logical,
    /// Each word's characters in visual order (the tools worker's
    /// `visual_order`), words still in reading order. The default: Poppler,
    /// pypdf and browser viewers return the words correctly, and the existing
    /// `ocr-pdf` text layer writes the same order; pdfminer returns them reversed.
    #[default]
    Visual,
}

/// Rendering options shared by the formats.
#[derive(Clone, Debug, PartialEq)]
pub struct RenderOptions {
    /// Keep running header, footer and page-number blocks in TXT, Markdown,
    /// DOCX and HTML (architecture §8.3: kept by default).
    pub include_headers_footers: bool,
    /// Write the searchable PDF as PDF/A-2b.
    pub pdfa: bool,
    pub rtl_glyph_order: RtlGlyphOrder,
    /// Draw word boxes over the page image in the HTML output when the page
    /// image is supplied.
    pub html_overlay: bool,
    /// With `html_overlay`, the note an HTML page shows in place of its page
    /// image when that image is not supplied (`None`: nothing is shown). A
    /// copy re-rendered after the page images were deleted says so, so the
    /// text-only page reads as intended rather than broken.
    pub missing_page_image: Option<String>,
    /// Resolution assumed for page images whose DPI is unknown.
    pub default_dpi: f32,
    /// File-name stem of every artifact.
    pub base_name: String,
    /// The kind of each extracted field (from the schema it was extracted
    /// with), keyed like shaping columns (`total`, `line_items.amount`):
    /// XLSX and CSV type and format values by it ([`shape`]).
    pub field_kinds: BTreeMap<String, ValueKind>,
}

impl Default for RenderOptions {
    fn default() -> Self {
        RenderOptions {
            include_headers_footers: true,
            pdfa: false,
            rtl_glyph_order: RtlGlyphOrder::Visual,
            html_overlay: false,
            missing_page_image: None,
            default_dpi: 72.0,
            base_name: "result".into(),
            field_kinds: BTreeMap::new(),
        }
    }
}

/// What renderers need beyond the canonical document.
#[derive(Clone, Debug, Default)]
pub struct RenderInputs<'a> {
    /// The page image as uploaded (before `PageSize.rotation`), keyed by the
    /// job-wide `page_no`. JPEG is embedded untouched; other formats are
    /// decoded and stored losslessly.
    pub page_images: BTreeMap<u32, &'a PageImage>,
    /// Original PDF bytes keyed by `SourceRef.file_index`; born-digital pages
    /// are copied from them as they are.
    pub source_pdfs: BTreeMap<u32, &'a [u8]>,
    pub options: RenderOptions,
}

/// One rendered file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderedArtifact {
    pub format: OutputFormat,
    pub file_name: String,
    pub media_type: String,
    pub bytes: Vec<u8>,
}

/// Renders every requested format once, in the order asked (duplicates are
/// rendered once). Only the searchable PDF can fail (an undecodable page
/// image or source PDF).
pub fn render(
    doc: &OcrDocument,
    formats: &[OutputFormat],
    inputs: &RenderInputs<'_>,
) -> OcrResult<Vec<RenderedArtifact>> {
    let base = util::safe_file_stem(&inputs.options.base_name);
    let opts = &inputs.options;
    let mut seen = Vec::new();
    let mut out = Vec::new();
    for &format in formats {
        if seen.contains(&format) {
            continue;
        }
        seen.push(format);
        let artifact = |bytes: Vec<u8>| RenderedArtifact {
            format,
            file_name: format!("{base}{}", format.file_suffix()),
            media_type: format.media_type().into(),
            bytes,
        };
        out.push(match format {
            OutputFormat::CanonicalJson => artifact(canonical::render(doc)),
            OutputFormat::TextractJson => artifact(textract::render(doc)),
            OutputFormat::VisionJson => artifact(vision::render(doc)),
            OutputFormat::Hocr => artifact(hocr::render(doc).into_bytes()),
            OutputFormat::Alto => artifact(alto::render(doc).into_bytes()),
            OutputFormat::SearchablePdf => artifact(pdf::render(doc, inputs)?),
            OutputFormat::Txt => artifact(text::render(doc, opts).into_bytes()),
            OutputFormat::Markdown => artifact(markdown::render(doc, opts).into_bytes()),
            OutputFormat::Docx => artifact(docx::render(doc, opts)),
            OutputFormat::Xlsx => artifact(xlsx::render_xlsx(doc, opts)),
            OutputFormat::Csv => {
                let csv = xlsx::render_csv(doc, &base, opts);
                RenderedArtifact {
                    format,
                    file_name: csv.file_name,
                    media_type: csv.media_type.into(),
                    bytes: csv.bytes,
                }
            }
            OutputFormat::Html => artifact(html::render(doc, inputs).into_bytes()),
        });
    }
    Ok(out)
}

#[cfg(test)]
pub(crate) mod fixture;
#[cfg(test)]
mod json_oracle;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_names_are_stable_snake_case() {
        let names: Vec<&str> = OutputFormat::ALL.iter().map(|f| f.as_str()).collect();
        assert_eq!(
            names,
            [
                "canonical_json",
                "textract_json",
                "vision_json",
                "hocr",
                "alto",
                "searchable_pdf",
                "txt",
                "markdown",
                "docx",
                "xlsx",
                "csv",
                "html"
            ]
        );
        for f in OutputFormat::ALL {
            assert_eq!(
                serde_json::to_value(f).unwrap(),
                serde_json::Value::String(f.as_str().into())
            );
            assert_eq!(OutputFormat::parse(f.as_str()), Some(f));
        }
        assert_eq!(OutputFormat::parse("pdf"), None);
    }

    #[test]
    fn render_produces_every_format_once_and_deterministically() {
        let doc = fixture::document();
        let inputs = RenderInputs::default();
        let mut formats = OutputFormat::ALL.to_vec();
        formats.push(OutputFormat::Txt);
        let first = render(&doc, &formats, &inputs).unwrap();
        assert_eq!(first.len(), 12);
        let second = render(&doc, &formats, &inputs).unwrap();
        assert_eq!(first, second, "rendering twice must give identical bytes");
        for a in &first {
            assert!(a.file_name.starts_with("result"), "{}", a.file_name);
            assert!(!a.bytes.is_empty(), "{}", a.format);
        }
        let names: Vec<&str> = first.iter().map(|a| a.file_name.as_str()).collect();
        assert!(names.contains(&"result.textract.json"));
        assert!(names.contains(&"result-csv.zip"), "{names:?}");
    }

    #[test]
    fn outputs_never_name_a_model_vendor() {
        let doc = fixture::document();
        for a in render(&doc, &OutputFormat::ALL, &RenderInputs::default()).unwrap() {
            let text = match a.format {
                OutputFormat::Docx | OutputFormat::Xlsx | OutputFormat::Csv => {
                    util::tests::zip_text(&a.bytes)
                }
                OutputFormat::SearchablePdf => continue, // checked by pdf::tests (compressed streams)
                _ => String::from_utf8_lossy(&a.bytes).into_owned(),
            }
            .to_lowercase();
            for vendor in [
                "amazon",
                "aws",
                "textract",
                "google",
                "anthropic",
                "claude",
                "openai",
                "gemini",
                "bedrock",
            ] {
                assert!(!text.contains(vendor), "{} names {vendor}", a.format);
            }
            let engine = if doc.engine == ocr_core::EngineVersion::ExtractV1 {
                "extract-v1"
            } else {
                "read-v1"
            };
            if matches!(
                a.format,
                OutputFormat::Hocr | OutputFormat::Alto | OutputFormat::CanonicalJson
            ) {
                assert!(text.contains(engine), "{} must name the engine", a.format);
            }
        }
    }
}
