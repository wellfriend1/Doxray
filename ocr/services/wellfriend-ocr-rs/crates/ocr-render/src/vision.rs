//! Vision-compatible JSON (the `DOCUMENT_TEXT_DETECTION` response shape):
//! one `responses[]` entry per page, each with a `fullTextAnnotation` holding
//! that page (`blocks → paragraphs → words → symbols`, normalized vertices,
//! confidences, detected languages and breaks) and its `text`, plus
//! `context.pageNumber` as file annotation responses carry.
//!
//! Breaks follow the documented meaning: `SPACE` between words,
//! `EOL_SURE_SPACE` at a line wrap inside a paragraph, `LINE_BREAK` at the end
//! of a paragraph. `text` is the symbols joined with those breaks (a space,
//! or a newline for the two line-ending kinds).

use std::cell::RefCell;

use ocr_core::{BlockKind, BoxN, Direction, Geometry, Line, OcrDocument, Page, Paragraph, Word};
use serde::ser::{Serialize, SerializeMap, SerializeSeq, Serializer};
use serde_json::Value;
use unicode_segmentation::UnicodeSegmentation;

use crate::util::{polygon, round, unit, wide};

/// Renders the document as Vision-compatible JSON bytes. The response is
/// written as it is walked, symbol by symbol, never built as a JSON tree
/// first (a tree costs about 30 times the bytes it writes: a sheet of
/// 100,000 values needed 4.6 GB for 140 MB of JSON).
pub fn render(doc: &OcrDocument) -> Vec<u8> {
    serde_json::to_vec(&Responses(doc)).expect("the response always serializes")
}

/// The Vision-compatible response as a JSON value.
pub fn to_value(doc: &OcrDocument) -> Value {
    serde_json::to_value(Responses(doc)).expect("the response always serializes")
}

fn conf(c: f32) -> f64 {
    round(unit(c), 4)
}

fn block_type(kind: BlockKind) -> &'static str {
    match kind {
        BlockKind::Table => "TABLE",
        BlockKind::Figure | BlockKind::Stamp | BlockKind::Logo | BlockKind::Signature => "PICTURE",
        _ => "TEXT",
    }
}

/// A word's symbols: its own when present, else its grapheme clusters with
/// the word box split evenly (right to left on right-to-left lines).
pub(crate) fn symbols(word: &Word, rtl: bool) -> Vec<(String, Geometry, f32)> {
    if !word.symbols.is_empty() {
        return word
            .symbols
            .iter()
            .map(|s| (s.text.clone(), s.geometry.clone(), s.confidence))
            .collect();
    }
    let clusters: Vec<&str> = word.text.graphemes(true).collect();
    let n = clusters.len().max(1) as f32;
    let b = word.geometry.bbox;
    let step = b.width() / n;
    clusters
        .iter()
        .enumerate()
        .map(|(i, g)| {
            let i = if rtl { n - 1.0 - i as f32 } else { i as f32 };
            (
                (*g).to_owned(),
                Geometry::from_box(BoxN::new(
                    b.x0 + i * step,
                    b.y0,
                    b.x0 + (i + 1.0) * step,
                    b.y1,
                )),
                word.confidence,
            )
        })
        .collect()
}

/// `{"responses": [...]}`, one response per page.
struct Responses<'a>(&'a OcrDocument);

impl Serialize for Responses<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(1))?;
        m.serialize_entry("responses", &Each(&self.0.pages, PageResponse))?;
        m.end()
    }
}

/// A list written item by item through a borrowed view.
struct Each<'a, T, F>(&'a [T], F);

impl<'a, T, F, V> Serialize for Each<'a, T, F>
where
    F: Fn(&'a T) -> V,
    V: Serialize,
{
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut seq = s.serialize_seq(Some(self.0.len()))?;
        for item in self.0 {
            seq.serialize_element(&(self.1)(item))?;
        }
        seq.end()
    }
}

struct PageResponse<'a>(&'a Page);

impl Serialize for PageResponse<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let page = self.0;
        // The page's text is gathered while its symbols are written, and
        // written after them.
        let text = RefCell::new(String::new());
        let mut m = s.serialize_map(Some(2))?;
        m.serialize_entry("fullTextAnnotation", &FullText { page, text: &text })?;
        m.serialize_entry("context", &Context(page.page_no))?;
        m.end()
    }
}

struct Context(u32);

impl Serialize for Context {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(1))?;
        m.serialize_entry("pageNumber", &self.0)?;
        m.end()
    }
}

struct FullText<'a> {
    page: &'a Page,
    text: &'a RefCell<String>,
}

impl Serialize for FullText<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(2))?;
        m.serialize_entry("pages", &[PageValue(self)])?;
        m.serialize_entry("text", &*self.text.borrow())?;
        m.end()
    }
}

struct PageValue<'a, 'b>(&'b FullText<'a>);

impl Serialize for PageValue<'_, '_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let page = self.0.page;
        let mut m = s.serialize_map(Some(5))?;
        m.serialize_entry("property", &Languages(page))?;
        m.serialize_entry("width", &page.size.width_px)?;
        m.serialize_entry("height", &page.size.height_px)?;
        m.serialize_entry("blocks", &Blocks(self.0))?;
        m.serialize_entry("confidence", &conf(page.confidence))?;
        m.end()
    }
}

struct Languages<'a>(&'a Page);

impl<'a> Serialize for Languages<'a> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        struct Language<'a>(&'a str, f64);
        impl Serialize for Language<'_> {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                let mut m = s.serialize_map(Some(2))?;
                m.serialize_entry("languageCode", self.0)?;
                m.serialize_entry("confidence", &self.1)?;
                m.end()
            }
        }
        let c = conf(self.0.confidence);
        let mut m = s.serialize_map(Some(1))?;
        m.serialize_entry(
            "detectedLanguages",
            &Each(&self.0.languages, |l: &'a String| Language(l, c)),
        )?;
        m.end()
    }
}

struct Vertices<'a>(&'a Geometry);

impl Serialize for Vertices<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        struct Vertex(f64, f64);
        impl Serialize for Vertex {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                let mut m = s.serialize_map(Some(2))?;
                m.serialize_entry("x", &self.0)?;
                m.serialize_entry("y", &self.1)?;
                m.end()
            }
        }
        let points = polygon(self.0);
        let mut m = s.serialize_map(Some(1))?;
        m.serialize_entry(
            "normalizedVertices",
            &Each(points.as_slice(), |p: &ocr_core::PointN| {
                Vertex(round(wide(p.x), 6), round(wide(p.y), 6))
            }),
        )?;
        m.end()
    }
}

struct Blocks<'a, 'b>(&'b FullText<'a>);

impl Serialize for Blocks<'_, '_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut seq = s.serialize_seq(Some(self.0.page.blocks.len()))?;
        for block in &self.0.page.blocks {
            seq.serialize_element(&BlockValue {
                block,
                text: self.0.text,
            })?;
        }
        seq.end()
    }
}

struct BlockValue<'a> {
    block: &'a ocr_core::Block,
    text: &'a RefCell<String>,
}

impl Serialize for BlockValue<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        struct Paragraphs<'a>(&'a [Paragraph], &'a RefCell<String>);
        impl Serialize for Paragraphs<'_> {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                let mut seq = s.serialize_seq(None)?;
                // A paragraph without words is left out.
                for para in self
                    .0
                    .iter()
                    .filter(|p| p.lines.iter().any(|l| !l.words.is_empty()))
                {
                    seq.serialize_element(&ParagraphValue(para, self.1))?;
                }
                seq.end()
            }
        }
        let b = self.block;
        let mut m = s.serialize_map(Some(4))?;
        m.serialize_entry("boundingBox", &Vertices(&b.geometry))?;
        m.serialize_entry("paragraphs", &Paragraphs(&b.paragraphs, self.text))?;
        m.serialize_entry("blockType", block_type(b.kind))?;
        m.serialize_entry("confidence", &conf(b.confidence))?;
        m.end()
    }
}

/// The lines of a paragraph that have words.
fn nonempty(lines: &[Line]) -> impl Iterator<Item = &Line> + Clone {
    lines.iter().filter(|l| !l.words.is_empty())
}

struct ParagraphValue<'a>(&'a Paragraph, &'a RefCell<String>);

impl Serialize for ParagraphValue<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        struct Words<'a>(&'a [Line], &'a RefCell<String>);
        impl Serialize for Words<'_> {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                let mut seq = s.serialize_seq(None)?;
                let n_lines = nonempty(self.0).count();
                for (li, line) in nonempty(self.0).enumerate() {
                    let rtl = line.direction == Direction::Rtl;
                    for (wi, word) in line.words.iter().enumerate() {
                        let brk = if wi + 1 < line.words.len() {
                            "SPACE"
                        } else if li + 1 < n_lines {
                            "EOL_SURE_SPACE"
                        } else {
                            "LINE_BREAK"
                        };
                        seq.serialize_element(&WordValue {
                            word,
                            rtl,
                            brk,
                            text: self.1,
                        })?;
                    }
                }
                seq.end()
            }
        }
        let para = self.0;
        let (mut sum, mut n) = (0.0, 0usize);
        for w in nonempty(&para.lines).flat_map(|l| &l.words) {
            sum += unit(w.confidence);
            n += 1;
        }
        let mean = sum / n as f64;
        let mut m = s.serialize_map(Some(3))?;
        m.serialize_entry("boundingBox", &Vertices(&para.geometry))?;
        m.serialize_entry("words", &Words(&para.lines, self.1))?;
        m.serialize_entry("confidence", &round(mean, 4))?;
        m.end()
    }
}

struct WordValue<'a> {
    word: &'a Word,
    rtl: bool,
    brk: &'static str,
    text: &'a RefCell<String>,
}

impl Serialize for WordValue<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        struct Symbols<'a>(&'a WordValue<'a>);
        impl Serialize for Symbols<'_> {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                let w = self.0;
                let syms = symbols(w.word, w.rtl);
                let count = syms.len();
                let mut seq = s.serialize_seq(Some(count))?;
                for (i, (t, g, c)) in syms.iter().enumerate() {
                    let brk = (i + 1 == count).then_some(w.brk);
                    {
                        let mut text = w.text.borrow_mut();
                        text.push_str(t);
                        if let Some(kind) = brk {
                            text.push_str(if kind == "SPACE" { " " } else { "\n" });
                        }
                    }
                    seq.serialize_element(&SymbolValue {
                        brk,
                        geometry: g,
                        text: t,
                        confidence: *c,
                    })?;
                }
                seq.end()
            }
        }
        let mut m = s.serialize_map(Some(3))?;
        m.serialize_entry("boundingBox", &Vertices(&self.word.geometry))?;
        m.serialize_entry("symbols", &Symbols(self))?;
        m.serialize_entry("confidence", &conf(self.word.confidence))?;
        m.end()
    }
}

struct SymbolValue<'a> {
    brk: Option<&'static str>,
    geometry: &'a Geometry,
    text: &'a str,
    confidence: f32,
}

impl Serialize for SymbolValue<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        struct Break(&'static str);
        impl Serialize for Break {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                struct Kind(&'static str);
                impl Serialize for Kind {
                    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                        let mut m = s.serialize_map(Some(1))?;
                        m.serialize_entry("type", self.0)?;
                        m.end()
                    }
                }
                let mut m = s.serialize_map(Some(1))?;
                m.serialize_entry("detectedBreak", &Kind(self.0))?;
                m.end()
            }
        }
        let mut m = s.serialize_map(None)?;
        if let Some(kind) = self.brk {
            m.serialize_entry("property", &Break(kind))?;
        }
        m.serialize_entry("boundingBox", &Vertices(self.geometry))?;
        m.serialize_entry("text", self.text)?;
        m.serialize_entry("confidence", &conf(self.confidence))?;
        m.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture;

    #[test]
    fn one_response_per_page_with_the_documented_shape() {
        let doc = fixture::document();
        let v = to_value(&doc);
        let responses = v["responses"].as_array().unwrap();
        assert_eq!(responses.len(), 3);
        let fta = &responses[0]["fullTextAnnotation"];
        let page = &fta["pages"][0];
        assert_eq!(page["width"], 1000);
        assert_eq!(page["height"], 1400);
        assert_eq!(
            page["property"]["detectedLanguages"][0]["languageCode"],
            "en"
        );
        let block = &page["blocks"][1];
        assert_eq!(block["blockType"], "TEXT");
        assert_eq!(
            block["boundingBox"]["normalizedVertices"]
                .as_array()
                .unwrap()
                .len(),
            4
        );
        let word = &block["paragraphs"][0]["words"][0];
        let syms: Vec<&str> = word["symbols"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["text"].as_str().unwrap())
            .collect();
        assert_eq!(syms, ["T", "A", "X"]);
        assert_eq!(
            word["symbols"][2]["property"]["detectedBreak"]["type"],
            "SPACE"
        );
        let last = &block["paragraphs"][0]["words"][1]["symbols"][6];
        assert_eq!(last["property"]["detectedBreak"]["type"], "LINE_BREAK");
        let kinds: Vec<&str> = page["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["blockType"].as_str().unwrap())
            .collect();
        assert!(kinds.contains(&"TABLE") && kinds.contains(&"PICTURE"));
        assert!(
            fta["text"]
                .as_str()
                .unwrap()
                .starts_with("ACME Corp\nTAX INVOICE\nBill to\n")
        );
        assert_eq!(responses[2]["fullTextAnnotation"]["text"], "");
        assert_eq!(responses[2]["context"]["pageNumber"], 3);
    }

    #[test]
    fn line_wraps_inside_a_paragraph_are_eol_sure_space() {
        let doc = fixture::document();
        let v = to_value(&doc);
        let list =
            &v["responses"][0]["fullTextAnnotation"]["pages"][0]["blocks"][5]["paragraphs"][0];
        let breaks: Vec<&str> = list["words"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w["symbols"].as_array().unwrap().last().unwrap()["property"]["detectedBreak"]["type"].as_str().unwrap())
            .collect();
        assert_eq!(breaks, ["SPACE", "EOL_SURE_SPACE", "SPACE", "LINE_BREAK"]);
    }

    #[test]
    fn graphemes_stay_whole_and_rtl_symbols_run_right_to_left() {
        let doc = fixture::document();
        let v = to_value(&doc);
        let page = &v["responses"][1]["fullTextAnnotation"]["pages"][0];
        let deva = &page["blocks"][1]["paragraphs"][0]["words"][0]["symbols"];
        let deva: Vec<&str> = deva
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["text"].as_str().unwrap())
            .collect();
        assert_eq!(deva.concat(), "नमस्ते");
        assert!(
            deva.len() < "नमस्ते".chars().count(),
            "combining marks stay with their base"
        );
        let arabic = &page["blocks"][2]["paragraphs"][0]["words"][0]["symbols"];
        let x = |i: usize| {
            arabic[i]["boundingBox"]["normalizedVertices"][0]["x"]
                .as_f64()
                .unwrap()
        };
        assert!(x(0) > x(1), "first logical letter is rightmost");
        assert!(
            v["responses"][1]["fullTextAnnotation"]["text"]
                .as_str()
                .unwrap()
                .contains("مرحبا بالعالم\n")
        );
    }
}
