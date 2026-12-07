//! Google Cloud Vision JSON (`DOCUMENT_TEXT_DETECTION`) to canonical pages.
//!
//! Accepted shapes:
//! - one `AnnotateImageResponse` (`{"fullTextAnnotation": …}`);
//! - a batch or file result (`{"responses": [AnnotateImageResponse, …]}`,
//!   as `images:annotate`, `files:annotate` and the async output files
//!   write), each response holding one page and optionally
//!   `context.pageNumber`;
//! - a bare `fullTextAnnotation` (`{"pages": […], "text": …}`).
//!
//! From each `fullTextAnnotation.pages[]` entry: `width`, `height`,
//! `property.detectedLanguages[].languageCode`, and `blocks[] → paragraphs[]
//! → words[] → symbols[]`, each with `boundingBox` given as
//! `normalizedVertices` (0–1, used by file results) or `vertices` (pixels on
//! a `width` x `height` page; a coordinate of 0 may be omitted, as proto3
//! JSON does), `confidence` (0–1) and `property.detectedBreak.type`.
//!
//! Vision has no line level: a word whose last symbol carries an
//! `EOL_SURE_SPACE`, `LINE_BREAK` or `HYPHEN` break ends a line. Vision has
//! no tables, key-value pairs or checkboxes in this feature, so those
//! metrics are not applicable to it.

use ocr_core::{
    AlignmentQuality, Block, BlockKind, BoxN, Direction, Geometry, Line, Page, PageKind, PageSize,
    Paragraph, PointN, Provenance, SourceRef, Symbol, TextSource, TextType, Word,
};
use serde_json::Value;

use crate::golden::Capabilities;

pub const CAPABILITIES: Capabilities = Capabilities {
    tables: false,
    key_values: false,
    selection_elements: false,
    extract: false,
};

fn f(v: &Value, k: &str) -> Option<f64> {
    v.get(k).and_then(Value::as_f64)
}

fn geometry(v: &Value, size: (f64, f64)) -> Result<Geometry, String> {
    let bp = v.get("boundingBox").or_else(|| v.get("boundingPoly"));
    let Some(bp) = bp else {
        return Ok(Geometry::from_box(BoxN::new(0.0, 0.0, 0.0, 0.0)));
    };
    let points: Vec<PointN> = if let Some(nv) = bp
        .get("normalizedVertices")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    {
        nv.iter()
            .map(|p| PointN {
                x: f(p, "x").unwrap_or(0.0) as f32,
                y: f(p, "y").unwrap_or(0.0) as f32,
            })
            .collect()
    } else if let Some(vs) = bp
        .get("vertices")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    {
        if size.0 <= 0.0 || size.1 <= 0.0 {
            return Err("pixel vertices on a page without width and height".into());
        }
        vs.iter()
            .map(|p| PointN {
                x: (f(p, "x").unwrap_or(0.0) / size.0) as f32,
                y: (f(p, "y").unwrap_or(0.0) / size.1) as f32,
            })
            .collect()
    } else {
        vec![]
    };
    if points.is_empty() {
        return Ok(Geometry::from_box(BoxN::new(0.0, 0.0, 0.0, 0.0)));
    }
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in &points {
        x0 = x0.min(p.x);
        y0 = y0.min(p.y);
        x1 = x1.max(p.x);
        y1 = y1.max(p.y);
    }
    Ok(Geometry {
        bbox: BoxN::new(x0, y0, x1, y1),
        polygon: points.into(),
    })
}

fn confidence(v: &Value) -> f32 {
    f(v, "confidence").unwrap_or(0.0).clamp(0.0, 1.0) as f32
}

fn break_type(symbol: &Value) -> Option<&str> {
    symbol
        .get("property")?
        .get("detectedBreak")?
        .get("type")?
        .as_str()
}

fn arr<'a>(v: &'a Value, k: &str) -> &'a [Value] {
    v.get(k)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// The per-page annotations with their page numbers.
fn annotated_pages(root: &Value) -> Result<Vec<(u32, &Value)>, String> {
    let mut out = Vec::new();
    if let Some(responses) = root.get("responses").and_then(Value::as_array) {
        for (i, r) in responses.iter().enumerate() {
            if let Some(e) = r.get("error") {
                return Err(format!("responses[{i}] is an error: {e}"));
            }
            let n = r
                .get("context")
                .and_then(|c| c.get("pageNumber"))
                .and_then(Value::as_u64)
                .map(|n| n as u32);
            let Some(fta) = r.get("fullTextAnnotation") else {
                continue;
            };
            for (j, p) in arr(fta, "pages").iter().enumerate() {
                out.push((n.map(|n| n + j as u32).unwrap_or((out.len() + 1) as u32), p));
            }
        }
    } else {
        let fta = root.get("fullTextAnnotation").unwrap_or(root);
        if fta.get("pages").is_none() {
            return Err(
                "no fullTextAnnotation pages (expected a Vision DOCUMENT_TEXT_DETECTION response)"
                    .into(),
            );
        }
        for (j, p) in arr(fta, "pages").iter().enumerate() {
            out.push(((j + 1) as u32, p));
        }
    }
    Ok(out)
}

/// Converts a Vision response into canonical pages.
pub fn to_pages(root: &Value, file_name: &str) -> Result<Vec<Page>, String> {
    let mut pages = Vec::new();
    for (page_no, p) in annotated_pages(root)? {
        let size = (f(p, "width").unwrap_or(0.0), f(p, "height").unwrap_or(0.0));
        let at = |e: String| format!("page {page_no}: {e}");
        let mut blocks = Vec::new();
        for (bi, b) in arr(p, "blocks").iter().enumerate() {
            let mut paragraphs = Vec::new();
            for para in arr(b, "paragraphs") {
                let mut lines: Vec<Vec<Word>> = vec![vec![]];
                for w in arr(para, "words") {
                    let syms = arr(w, "symbols");
                    let symbols: Vec<Symbol> = syms
                        .iter()
                        .map(|s| {
                            Ok(Symbol {
                                text: s
                                    .get("text")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_string(),
                                geometry: geometry(s, size)?,
                                confidence: confidence(s),
                            })
                        })
                        .collect::<Result<_, String>>()
                        .map_err(at)?;
                    let text: String = symbols.iter().map(|s| s.text.as_str()).collect();
                    if text.is_empty() {
                        continue;
                    }
                    let word = Word {
                        text,
                        geometry: geometry(w, size).map_err(at)?,
                        confidence: confidence(w),
                        text_type: TextType::Printed,
                        symbols,
                        provenance: Provenance {
                            source: TextSource::ModelRead,
                            reads: 1,
                            agreement: 1.0,
                        },
                    };
                    lines.last_mut().expect("one line").push(word);
                    if matches!(
                        syms.last().and_then(break_type),
                        Some("EOL_SURE_SPACE" | "LINE_BREAK" | "HYPHEN")
                    ) {
                        lines.push(vec![]);
                    }
                }
                let lines: Vec<Line> = lines
                    .into_iter()
                    .filter(|l| !l.is_empty())
                    .map(|words| Line {
                        geometry: Geometry::from_box(
                            words
                                .iter()
                                .map(|w| w.geometry.bbox)
                                .reduce(|a, b| a.union(&b))
                                .expect("non-empty"),
                        ),
                        words,
                        direction: Direction::Ltr,
                    })
                    .collect();
                if !lines.is_empty() {
                    paragraphs.push(Paragraph {
                        geometry: geometry(para, size).map_err(at)?,
                        lines,
                    });
                }
            }
            if paragraphs.is_empty() {
                continue;
            }
            blocks.push(Block {
                id: format!("p{page_no}-b{bi}"),
                kind: if b.get("blockType").and_then(Value::as_str) == Some("TABLE") {
                    BlockKind::Table
                } else {
                    BlockKind::Text
                },
                geometry: geometry(b, size).map_err(at)?,
                paragraphs,
                confidence: confidence(b),
                label: None,
            });
        }
        let languages: Vec<String> = p
            .get("property")
            .map(|pr| arr(pr, "detectedLanguages"))
            .unwrap_or(&[])
            .iter()
            .filter_map(|l| {
                l.get("languageCode")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect();
        pages.push(Page {
            page_no,
            source: SourceRef {
                file_name: file_name.into(),
                path_in_archive: None,
                file_index: 0,
                page_in_file: page_no,
            },
            kind: PageKind::Scanned,
            size: PageSize {
                width_px: size.0.max(0.0) as u32,
                height_px: size.1.max(0.0) as u32,
                dpi: None,
                rotation: 0,
                skew_degrees: 0.0,
                pdf_points: None,
            },
            language_tier: ocr_core::language_tier(&languages),
            languages,
            scripts: vec![],
            direction: Direction::Ltr,
            blocks,
            tables: vec![],
            key_values: vec![],
            selection_elements: vec![],
            alignment: AlignmentQuality::Exact,
            confidence: confidence(p),
            flags: vec![],
            charged: true,
        });
    }
    pages.sort_by_key(|p| p.page_no);
    Ok(pages)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sym(t: &str, x0: u32, brk: Option<&str>) -> Value {
        let mut s = json!({
            "text": t,
            "confidence": 0.98,
            // x of 0 omitted as proto3 JSON does.
            "boundingBox": { "vertices": [ { "x": x0, "y": 10 }, { "x": x0 + 10, "y": 10 }, { "x": x0 + 10, "y": 30 }, { "x": x0, "y": 30 } ] }
        });
        if x0 == 0 {
            s["boundingBox"]["vertices"][0] = json!({ "y": 10 });
            s["boundingBox"]["vertices"][3] = json!({ "y": 30 });
        }
        if let Some(b) = brk {
            s["property"] = json!({ "detectedBreak": { "type": b } });
        }
        s
    }

    /// A hand-written images:annotate response: one block, one paragraph,
    /// "Hi there" on the first line and "you" on the second, pixel vertices.
    fn image_response() -> Value {
        json!({
            "fullTextAnnotation": {
                "pages": [{
                    "property": { "detectedLanguages": [{ "languageCode": "en", "confidence": 0.99 }] },
                    "width": 200, "height": 100,
                    "blocks": [{
                        "blockType": "TEXT",
                        "boundingBox": { "vertices": [ { "y": 10 }, { "x": 120, "y": 10 }, { "x": 120, "y": 70 }, { "y": 70 } ] },
                        "confidence": 0.97,
                        "paragraphs": [{
                            "boundingBox": { "vertices": [ { "y": 10 }, { "x": 120, "y": 10 }, { "x": 120, "y": 70 }, { "y": 70 } ] },
                            "words": [
                                { "confidence": 0.99, "boundingBox": { "vertices": [ { "y": 10 }, { "x": 20, "y": 10 }, { "x": 20, "y": 30 }, { "y": 30 } ] },
                                  "symbols": [ sym("H", 0, None), sym("i", 10, Some("SPACE")) ] },
                                { "confidence": 0.6, "boundingBox": { "vertices": [ { "x": 30, "y": 10 }, { "x": 80, "y": 10 }, { "x": 80, "y": 30 }, { "x": 30, "y": 30 } ] },
                                  "symbols": [ sym("t", 30, None), sym("h", 40, None), sym("e", 50, None), sym("r", 60, None), sym("e", 70, Some("EOL_SURE_SPACE")) ] },
                                { "confidence": 0.9, "boundingBox": { "vertices": [ { "y": 50 }, { "x": 30, "y": 50 }, { "x": 30, "y": 70 }, { "y": 70 } ] },
                                  "symbols": [ sym("y", 0, None), sym("o", 10, None), sym("u", 20, Some("LINE_BREAK")) ] }
                            ]
                        }]
                    }]
                }],
                "text": "Hi there\nyou\n"
            }
        })
    }

    #[test]
    fn vision_pixel_vertices_and_breaks_become_lines() {
        let pages = to_pages(&image_response(), "a.png").unwrap();
        let p = &pages[0];
        assert_eq!(p.text(), "Hi there\nyou");
        assert_eq!(p.languages, vec!["en".to_string()]);
        let w: Vec<&Word> = p.words().map(|(_, w)| w).collect();
        assert_eq!(w[0].geometry.bbox, BoxN::new(0.0, 0.1, 0.1, 0.3));
        assert_eq!(w[1].symbols.len(), 5);
        assert!((w[1].confidence - 0.6).abs() < 1e-6);
        assert_eq!(p.size.width_px, 200);
    }

    #[test]
    fn vision_file_results_use_normalized_vertices_and_page_numbers() {
        let nv = |x0: f64, y0: f64, x1: f64, y1: f64| json!({ "normalizedVertices": [ { "x": x0, "y": y0 }, { "x": x1, "y": y0 }, { "x": x1, "y": y1 }, { "x": x0, "y": y1 } ] });
        let page = |word: &str| {
            json!({
                "width": 612, "height": 792,
                "blocks": [{ "boundingBox": nv(0.1, 0.1, 0.5, 0.2), "paragraphs": [{ "boundingBox": nv(0.1, 0.1, 0.5, 0.2), "words": [
                    { "boundingBox": nv(0.1, 0.1, 0.3, 0.2), "confidence": 0.9,
                      "symbols": word.chars().map(|c| json!({ "text": c.to_string(), "boundingBox": nv(0.1, 0.1, 0.2, 0.2) })).collect::<Vec<_>>() }
                ]}]}]
            })
        };
        let file = json!({
            "inputConfig": { "mimeType": "application/pdf" },
            "responses": [
                { "fullTextAnnotation": { "pages": [page("two")], "text": "two" }, "context": { "uri": "gs://b/a.pdf", "pageNumber": 2 } },
                { "fullTextAnnotation": { "pages": [page("one")], "text": "one" }, "context": { "uri": "gs://b/a.pdf", "pageNumber": 1 } }
            ]
        });
        let pages = to_pages(&file, "a.pdf").unwrap();
        assert_eq!(
            pages
                .iter()
                .map(|p| (p.page_no, p.text()))
                .collect::<Vec<_>>(),
            vec![(1, "one".into()), (2, "two".into())]
        );
        assert_eq!(
            pages[0].words().next().unwrap().1.geometry.bbox,
            BoxN::new(0.1, 0.1, 0.3, 0.2)
        );
        assert!(to_pages(&json!({"responses": [{"error": {"code": 3}}]}), "x").is_err());
        assert!(to_pages(&json!({"foo": 1}), "x").is_err());
    }
}
