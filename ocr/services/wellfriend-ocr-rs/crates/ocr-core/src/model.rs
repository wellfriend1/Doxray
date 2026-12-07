//! The canonical OCR result (docs/ocr/rust-engine-plan.md §4). Every output
//! format is rendered from these types, so all formats always agree.

use serde::{Deserialize, Serialize};

use crate::geometry::Geometry;

/// The engine and version shown to users. Never a provider or model name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EngineVersion {
    #[serde(rename = "read-v1")]
    ReadV1,
    #[serde(rename = "extract-v1")]
    ExtractV1,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OcrDocument {
    pub job_id: String,
    pub engine: EngineVersion,
    pub pages: Vec<Page>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub documents: Vec<ExtractedDocument>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_pages: Vec<FailedPage>,
    pub usage: Usage,
    /// The template's output shaping the simple formats were rendered with
    /// (architecture §9.5; Extract only). The canonical JSON keeps its shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shaping: Option<crate::shaping::Shaping>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SourceRef {
    pub file_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_in_archive: Option<String>,
    pub file_index: u32,
    /// 1-based page within the source file.
    pub page_in_file: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageKind {
    BornDigital,
    Scanned,
    Blank,
    Cells,
}

/// The reference image the geometry was measured on, after preprocessing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PageSize {
    pub width_px: u32,
    pub height_px: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dpi: Option<f32>,
    /// Clockwise rotation applied to the upload before reading: 0, 90, 180 or 270.
    pub rotation: u16,
    /// Residual deskew angle in degrees that was corrected.
    pub skew_degrees: f32,
    /// PDF page size in points, when the source was a PDF page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf_points: Option<[f32; 2]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Ltr,
    Rtl,
    Mixed,
    Vertical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlignmentQuality {
    /// Every word has its own measured box.
    Exact,
    /// Some blocks fell back to estimated word boxes.
    Partial,
    /// Words are spread evenly inside their block's box.
    Block,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Page {
    pub page_no: u32,
    pub source: SourceRef,
    pub kind: PageKind,
    pub size: PageSize,
    /// BCP-47 tags reported by the read; never guessed by code.
    #[serde(default)]
    pub languages: Vec<String>,
    /// Architecture §8.5: `1` when every language the read reported is a
    /// Tier 1 language, `2` (best effort) when any is not; absent when the
    /// page reports no language ([`crate::languages::language_tier`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language_tier: Option<u8>,
    /// ISO 15924 script codes, ordered by share of the page.
    #[serde(default)]
    pub scripts: Vec<String>,
    pub direction: Direction,
    /// Blocks in reading order.
    #[serde(default)]
    pub blocks: Vec<Block>,
    #[serde(default)]
    pub tables: Vec<Table>,
    #[serde(default)]
    pub key_values: Vec<KeyValue>,
    #[serde(default)]
    pub selection_elements: Vec<SelectionElement>,
    pub alignment: AlignmentQuality,
    pub confidence: f32,
    #[serde(default)]
    pub flags: Vec<PageFlag>,
    pub charged: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageFlag {
    TableReshaped,
    RereadUsed,
    ConsensusUsed,
    ConsensusDisagreement,
    UnverifiedText,
    MissedInkUnresolved,
    Truncated,
    Illegible,
    RotatedForReading,
    PerspectiveCorrected,
    Tiled,
    Escalated,
    /// A region looked translated rather than copied and a copy re-read did
    /// not settle it.
    PossibleTranslation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockKind {
    Title,
    SectionHeader,
    Text,
    List,
    Table,
    Figure,
    KeyValue,
    Header,
    Footer,
    PageNumber,
    Signature,
    Stamp,
    Logo,
    Handwriting,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Block {
    /// Stable within a page, e.g. `p3-b7`.
    pub id: String,
    pub kind: BlockKind,
    pub geometry: Geometry,
    #[serde(default)]
    pub paragraphs: Vec<Paragraph>,
    pub confidence: f32,
    /// Text a mark carries, e.g. the words on a stamp or a figure description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Paragraph {
    pub geometry: Geometry,
    pub lines: Vec<Line>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Line {
    pub geometry: Geometry,
    pub words: Vec<Word>,
    pub direction: Direction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextType {
    Printed,
    Handwriting,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextSource {
    /// Read from a born-digital PDF's text layer; no model call.
    TextLayer,
    /// One model read.
    ModelRead,
    /// Merged from several reads (plan §6.7).
    Consensus,
    /// Replaced by a zoomed re-read of its region (plan §6.6).
    Reread,
    /// Read from spreadsheet cells or Office XML.
    Native,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Provenance {
    pub source: TextSource,
    /// Number of independent reads that saw this word.
    pub reads: u8,
    /// Share of reads that agreed on this exact text (1.0 for a single read).
    pub agreement: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Word {
    pub text: String,
    pub geometry: Geometry,
    pub confidence: f32,
    pub text_type: TextType,
    #[serde(default)]
    pub symbols: Vec<Symbol>,
    pub provenance: Provenance,
}

/// One extended grapheme cluster.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Symbol {
    pub text: String,
    pub geometry: Geometry,
    pub confidence: f32,
}

/// Points at a word on the same page: block, paragraph, line and word index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WordRef {
    pub block: u32,
    pub paragraph: u32,
    pub line: u32,
    pub word: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Table {
    pub geometry: Geometry,
    pub rows: u32,
    pub cols: u32,
    pub cells: Vec<Cell>,
    /// Whether the grid came from printed ruling lines.
    pub has_ruling: bool,
    pub confidence: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Cell {
    pub row: u32,
    pub col: u32,
    pub row_span: u32,
    pub col_span: u32,
    pub header: bool,
    pub text: String,
    #[serde(default)]
    pub word_refs: Vec<WordRef>,
    pub geometry: Geometry,
    pub confidence: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KeyValue {
    pub key: String,
    pub value: String,
    #[serde(default)]
    pub key_refs: Vec<WordRef>,
    #[serde(default)]
    pub value_refs: Vec<WordRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_geometry: Option<Geometry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_geometry: Option<Geometry>,
    pub confidence: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SelectionElement {
    pub geometry: Geometry,
    pub selected: bool,
    pub confidence: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FailedPage {
    pub page_no: u32,
    /// An error code from the OCR error catalogue (architecture §13.4).
    pub code: String,
    pub retryable: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub pages_charged: u32,
    pub pages_free: u32,
}

/// One document found in an Extract job (architecture §12.1).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExtractedDocument {
    #[serde(rename = "type")]
    pub doc_type: String,
    pub type_confidence: f32,
    pub pages: Vec<u32>,
    /// Field name to field; values are strings (money and numbers are decimal strings).
    pub fields: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    pub line_items: Vec<serde_json::Map<String, serde_json::Value>>,
    #[serde(default)]
    pub checks: Vec<CheckResult>,
    pub document_inconsistent: bool,
    #[serde(default)]
    pub flags: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheckResult {
    pub name: String,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl Page {
    /// Every word on the page in reading order, with its reference.
    pub fn words(&self) -> impl Iterator<Item = (WordRef, &Word)> {
        self.blocks.iter().enumerate().flat_map(|(bi, b)| {
            b.paragraphs.iter().enumerate().flat_map(move |(pi, p)| {
                p.lines.iter().enumerate().flat_map(move |(li, l)| {
                    l.words.iter().enumerate().map(move |(wi, w)| {
                        (
                            WordRef {
                                block: bi as u32,
                                paragraph: pi as u32,
                                line: li as u32,
                                word: wi as u32,
                            },
                            w,
                        )
                    })
                })
            })
        })
    }

    /// Looks up a word by reference.
    pub fn word(&self, r: WordRef) -> Option<&Word> {
        self.blocks
            .get(r.block as usize)?
            .paragraphs
            .get(r.paragraph as usize)?
            .lines
            .get(r.line as usize)?
            .words
            .get(r.word as usize)
    }

    /// The page's text in reading order: words joined by spaces, lines by
    /// newlines, paragraphs and blocks by blank lines.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for block in &self.blocks {
            for para in &block.paragraphs {
                if !out.is_empty() {
                    out.push_str("\n\n");
                }
                let lines: Vec<String> = para
                    .lines
                    .iter()
                    .map(|l| {
                        l.words
                            .iter()
                            .map(|w| w.text.as_str())
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .collect();
                out.push_str(&lines.join("\n"));
            }
        }
        out
    }
}
