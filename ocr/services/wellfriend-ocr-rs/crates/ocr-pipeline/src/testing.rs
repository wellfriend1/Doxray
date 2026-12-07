//! The ground-truth model (feature `testing`): a mock that replays each
//! page's truth in the transcription schema, anchored to the regions the
//! pipeline sends (truth words are mapped into the corrected frame and
//! assigned to the listed regions by their centres), plus targeted
//! misbehaviours for every verification path.
//!
//! One implementation serves the pipeline's own tests (synthetic fixtures),
//! `wellfriend-ocr run --mock-truth` (a golden document's `expected.json`
//! replayed through the real pipeline, so `ocr-eval run` can gate the whole
//! engine without a provider) and the worker's end-to-end test. It never
//! reaches a provider: every call is answered in process.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use ocr_core::{BlockKind, BoxN, ExtractedDocument, OcrDocument, Page, PageUnit, Projective};
use ocr_models::{
    ContentPart, Engine, MockModel, MockOutcome, MockReply, ModelDescriptor, ModelError,
    ModelRequest, ProviderKind, Role, RouteTable, Thinking,
};
use ocr_vision::Gray;
use serde_json::{Value, json};

use crate::options::PreprocessSettings;

pub type Rect = [f64; 4];

#[derive(Clone, Debug)]
pub struct TWord {
    pub text: String,
    /// Clean-page pixels.
    pub rect: Rect,
}

#[derive(Clone, Debug)]
pub struct TLine {
    pub words: Vec<TWord>,
    /// (row, col) for a table cell line.
    pub cell: Option<(u32, u32)>,
}

#[derive(Clone, Debug)]
pub struct TBlock {
    pub kind: BlockKind,
    pub lines: Vec<TLine>,
    pub header_row: bool,
}

/// Ground truth in clean-page pixels plus the map to the test image.
#[derive(Clone, Debug)]
pub struct Fixture {
    pub gray: Gray,
    pub blocks: Vec<TBlock>,
    pub tables: Vec<(Rect, u32, u32, bool)>,
    pub checkboxes: Vec<(Rect, bool)>,
    /// Clean pixels → image pixels.
    pub to_output: Projective,
    pub dpi: f32,
    /// The clockwise quarter turn that makes the image upright, when known
    /// (the truth's `size.rotation`); the model's orientation answer.
    pub rotation: Option<u16>,
}

impl Fixture {
    pub fn words(&self) -> Vec<&TWord> {
        self.blocks
            .iter()
            .flat_map(|b| b.lines.iter().flat_map(|l| l.words.iter()))
            .collect()
    }

    pub fn text_words(&self) -> Vec<String> {
        self.words().iter().map(|w| w.text.clone()).collect()
    }

    /// A clean rectangle as a page-relative box on the test image.
    pub fn output_box(&self, r: &Rect) -> BoxN {
        self.to_output
            .map_rect(*r, (self.gray.width, self.gray.height))
            .bbox
    }
}

/// Ground truth in the corrected frame the pipeline reads on.
#[derive(Clone, Debug)]
pub struct OWord {
    pub text: String,
    pub rect: Rect,
    pub line: usize,
}

#[derive(Clone, Debug)]
pub struct OLine {
    pub block: usize,
    pub words: Vec<usize>,
    pub cell: Option<(u32, u32)>,
    pub rect: Rect,
}

#[derive(Clone, Debug)]
pub struct OraclePage {
    pub size: (u32, u32),
    pub words: Vec<OWord>,
    pub lines: Vec<OLine>,
    pub kinds: Vec<BlockKind>,
    pub header_row: Vec<bool>,
    pub tables: Vec<(Rect, u32, u32)>,
    pub checkboxes: Vec<(Rect, bool)>,
    /// The truth's upright turn (answers `layout_hint`).
    pub rotation: Option<u16>,
    /// Report key-value pairs for key-value lines (first word the key).
    /// Synthetic fixtures do; replayed truth does only when its pages list
    /// key-value pairs, so a mock never claims pairs the truth lacks.
    pub key_values: bool,
}

fn map_rect(h: &Projective, r: &Rect) -> Rect {
    let pts = [(r[0], r[1]), (r[2], r[1]), (r[2], r[3]), (r[0], r[3])].map(|(x, y)| h.apply(x, y));
    let xs = pts.iter().map(|p| p.0);
    let ys = pts.iter().map(|p| p.1);
    [
        xs.clone().fold(f64::MAX, f64::min),
        ys.clone().fold(f64::MAX, f64::min),
        xs.fold(f64::MIN, f64::max),
        ys.fold(f64::MIN, f64::max),
    ]
}

/// The orientation answer the truth gives.
pub fn orientation_answer(rotation: Option<u16>) -> Option<crate::orient::OrientationAnswer> {
    rotation.map(|r| crate::orient::OrientationAnswer {
        rotation: r % 360,
        confidence: 0.99,
    })
}

/// Maps a fixture's truth into the pipeline's corrected frame (the same
/// deterministic preprocessing the pipeline runs, including the turn the
/// truth's orientation answer leads it to).
pub fn oracle_page(f: &Fixture, settings: &PreprocessSettings) -> OraclePage {
    let mut prepared = crate::prepare::prepare(&f.gray, settings);
    if crate::prepare::orientation_unsure(&prepared, settings)
        && let Some(r) = crate::orient::decide(orientation_answer(f.rotation))
        && r != prepared.rotation
    {
        prepared = crate::prepare::prepare_rotated(&f.gray, settings, Some(r));
    }
    let to_corrected = prepared
        .frame
        .to_original
        .inverse()
        .expect("a corrected frame is invertible")
        .compose(&f.to_output);
    let mut out = OraclePage {
        size: prepared.frame.corrected,
        words: vec![],
        lines: vec![],
        kinds: vec![],
        header_row: vec![],
        tables: f
            .tables
            .iter()
            .map(|t| (map_rect(&to_corrected, &t.0), t.1, t.2))
            .collect(),
        checkboxes: f
            .checkboxes
            .iter()
            .map(|c| (map_rect(&to_corrected, &c.0), c.1))
            .collect(),
        rotation: f.rotation,
        key_values: true,
    };
    for (bi, b) in f.blocks.iter().enumerate() {
        out.kinds.push(b.kind);
        out.header_row.push(b.header_row);
        for l in &b.lines {
            let li = out.lines.len();
            let mut idx = Vec::new();
            for w in &l.words {
                idx.push(out.words.len());
                out.words.push(OWord {
                    text: w.text.clone(),
                    rect: map_rect(&to_corrected, &w.rect),
                    line: li,
                });
            }
            let rect = idx
                .iter()
                .map(|&i| out.words[i].rect)
                .reduce(|a, r| {
                    [
                        a[0].min(r[0]),
                        a[1].min(r[1]),
                        a[2].max(r[2]),
                        a[3].max(r[3]),
                    ]
                })
                .unwrap_or([0.0; 4]);
            out.lines.push(OLine {
                block: bi,
                words: idx,
                cell: l.cell,
                rect,
            });
        }
    }
    out
}

/// Targeted misbehaviour.
#[derive(Clone, Debug)]
pub enum Behaviour {
    /// First-pass transcriptions omit the line holding this word.
    OmitLine { word: String },
    /// Every transcription adds a region with this text at this corrected-page box (fractions).
    Hallucinate { text: String, page_box: [f64; 4] },
    /// Transcriptions by this model key list only the first 40 % of the regions.
    Truncate { model: String },
    /// Transcriptions by this model key whose reply would hold more than
    /// `words` words stop at the output cap (a truncated, unparseable reply),
    /// whatever output budget the request allows: the model's own ceiling.
    OutputCap { model: String, words: usize },
    /// Consensus reads at this image long edge or below read `from` as `to`.
    Disagree {
        max_long_edge: u32,
        from: String,
        to: String,
    },
    /// Re-reads by this model key also read `from` as `to`.
    RereadMisread {
        model: String,
        from: String,
        to: String,
    },
    /// First-pass transcriptions write `[illegible]` for this word and report low legibility.
    Illegible { word: String },
    /// First-pass transcriptions drop the last column of every table.
    TableDropColumn,
    /// Reads (transcribe, consensus and re-reads) give a line holding this
    /// word as `to` instead (a translation); the copy prompt is obeyed
    /// unless `even_when_told`.
    Translate {
        word: String,
        to: String,
        even_when_told: bool,
    },
}

#[derive(Default)]
pub struct Oracle {
    pub pages: BTreeMap<u32, OraclePage>,
    /// Extract truth: answers `classify`, `extract` and `repair`.
    pub documents: Vec<ExtractedDocument>,
    pub behaviours: Vec<Behaviour>,
    pub calls: Mutex<Vec<(String, Role, String)>>,
}

fn nums(s: &str) -> Option<[f64; 4]> {
    let v: Vec<f64> = s
        .trim_end_matches(['.', ','])
        .split(',')
        .map(|x| x.trim().parse().ok())
        .collect::<Option<_>>()?;
    (v.len() == 4).then(|| [v[0], v[1], v[2], v[3]])
}

fn after<'a>(text: &'a str, marker: &str) -> Option<&'a str> {
    text.find(marker).map(|i| &text[i + marker.len()..])
}

fn page_no(text: &str) -> u32 {
    after(text, "Page ")
        .and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|n| n.parse().ok())
        .unwrap_or(1)
}

/// The image's page box in corrected pixels (whole page when not a tile or crop).
fn image_box(text: &str, size: (u32, u32)) -> Rect {
    let (w, h) = (size.0 as f64, size.1 as f64);
    after(text, "page box ")
        .and_then(|r| nums(r.split_whitespace().next().unwrap_or("")))
        .map(|b| [b[0] * w, b[1] * h, b[2] * w, b[3] * h])
        .unwrap_or([0.0, 0.0, w, h])
}

fn center_in(r: &Rect, b: &Rect) -> bool {
    let (cx, cy) = ((r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0);
    cx >= b[0] - 1.0 && cx <= b[2] + 1.0 && cy >= b[1] - 1.0 && cy <= b[3] + 1.0
}

fn inside(r: &Rect, b: &Rect) -> bool {
    r[0] >= b[0] - 1.0 && r[1] >= b[1] - 1.0 && r[2] <= b[2] + 1.0 && r[3] <= b[3] + 1.0
}

impl Oracle {
    pub fn new() -> Self {
        Self::default()
    }

    fn line_hidden(&self, page: &OraclePage, li: usize, role: Role) -> bool {
        role == Role::Transcribe
            && self.behaviours.iter().any(|b| match b {
                Behaviour::OmitLine { word } => page.lines[li]
                    .words
                    .iter()
                    .any(|&w| page.words[w].text == *word),
                _ => false,
            })
    }

    fn subst(&self, role: Role, long_edge: u32, model: &str, text: &str, copy: bool) -> String {
        let mut t = text.to_owned();
        for b in &self.behaviours {
            match b {
                Behaviour::Translate {
                    word,
                    to,
                    even_when_told,
                } if matches!(role, Role::Transcribe | Role::ConsensusRead | Role::Reread)
                    && (!copy || *even_when_told)
                    && t.split(' ').any(|w| w == word) =>
                {
                    t = to.clone();
                }
                Behaviour::Disagree {
                    max_long_edge,
                    from,
                    to,
                } if role == Role::ConsensusRead && long_edge <= *max_long_edge => {
                    t = t
                        .split(' ')
                        .map(|w| if w == from { to.as_str() } else { w })
                        .collect::<Vec<_>>()
                        .join(" ");
                }
                Behaviour::RereadMisread { model: m, from, to }
                    if role == Role::Reread && m == model =>
                {
                    t = t
                        .split(' ')
                        .map(|w| if w == from { to.as_str() } else { w })
                        .collect::<Vec<_>>()
                        .join(" ");
                }
                Behaviour::Illegible { word } if role == Role::Transcribe => {
                    t = t
                        .split(' ')
                        .map(|w| if w == word { "[illegible]" } else { w })
                        .collect::<Vec<_>>()
                        .join(" ");
                }
                _ => {}
            }
        }
        t
    }

    /// Markdown for some lines of the page (in truth order).
    #[allow(clippy::too_many_arguments)]
    fn markdown(
        &self,
        page: &OraclePage,
        lines: &[usize],
        words_in: &dyn Fn(usize) -> bool,
        role: Role,
        long_edge: u32,
        model: &str,
        copy: bool,
    ) -> (String, String) {
        let mut out: Vec<String> = Vec::new();
        let mut last_block: Option<usize> = None;
        let mut kind = "text";
        // Table rows: lines of a table block grouped by row.
        let mut row_cells: BTreeMap<(usize, u32), Vec<(u32, String)>> = BTreeMap::new();
        let mut order: Vec<(usize, Option<u32>, usize)> = Vec::new();
        for &li in lines {
            let l = &page.lines[li];
            let words: Vec<&str> = l
                .words
                .iter()
                .filter(|&&w| words_in(w))
                .map(|&w| page.words[w].text.as_str())
                .collect();
            if words.is_empty() || self.line_hidden(page, li, role) {
                continue;
            }
            let text = self.subst(role, long_edge, model, &words.join(" "), copy);
            if let Some((r, c)) = l.cell {
                if !row_cells.contains_key(&(l.block, r)) {
                    order.push((l.block, Some(r), li));
                }
                row_cells.entry((l.block, r)).or_default().push((c, text));
            } else {
                order.push((l.block, None, li));
                row_cells.insert((usize::MAX - li, 0), vec![(0, text)]);
            }
        }
        for (block, row, li) in order {
            if last_block.is_some_and(|b| b != block) {
                out.push(String::new());
            }
            last_block = Some(block);
            match row {
                Some(r) => {
                    kind = "table";
                    let cells = &row_cells[&(block, r)];
                    let mut cols = cells.iter().map(|c| c.0).max().unwrap_or(0) + 1;
                    if role == Role::Transcribe
                        && self
                            .behaviours
                            .iter()
                            .any(|b| matches!(b, Behaviour::TableDropColumn))
                    {
                        cols -= 1;
                    }
                    let mut row_text = vec![String::new(); cols as usize];
                    for (c, t) in cells {
                        if (*c as usize) < row_text.len() {
                            row_text[*c as usize] = t.clone();
                        }
                    }
                    out.push(format!("| {} |", row_text.join(" | ")));
                    if r == 0 {
                        out.push(format!("|{}", "---|".repeat(cols as usize)));
                    }
                }
                None => {
                    let text = &row_cells[&(usize::MAX - li, 0)][0].1;
                    let mut text = self.checkbox_marks(page, li, text);
                    match page.kinds[block] {
                        BlockKind::Title => {
                            text = format!("# {text}");
                            kind = "title";
                        }
                        BlockKind::PageNumber => {
                            text = format!("<!-- footer -->\n{text}\n<!-- /footer -->");
                            kind = "page_number";
                        }
                        BlockKind::KeyValue => kind = "key_value",
                        _ => {}
                    }
                    out.push(text);
                }
            }
        }
        (out.join("\n").trim().to_owned(), kind.to_owned())
    }

    /// `[x]` / `[ ]` before words that have a checkbox just to their left.
    fn checkbox_marks(&self, page: &OraclePage, li: usize, text: &str) -> String {
        let l = &page.lines[li];
        let mut out = Vec::new();
        for (k, w) in text.split(' ').enumerate() {
            if let Some(&wi) = l.words.get(k) {
                let r = page.words[wi].rect;
                let h = r[3] - r[1];
                if let Some((_, sel)) = page.checkboxes.iter().find(|(c, _)| {
                    let cy = (c[1] + c[3]) / 2.0;
                    c[2] <= r[0] + 1.0 && r[0] - c[2] < 2.0 * h && cy > r[1] - h && cy < r[3] + h
                }) {
                    out.push(if *sel {
                        "[x]".to_owned()
                    } else {
                        "[ ]".to_owned()
                    });
                }
            }
            out.push(w.to_owned());
        }
        out.join(" ")
    }

    pub fn reply(&self, req: &ModelRequest, model: &str) -> MockOutcome {
        let text = req.joined_text();
        let n = page_no(&text);
        self.calls
            .lock()
            .unwrap()
            .push((model.to_owned(), req.role, text.clone()));
        if matches!(req.role, Role::Classify | Role::Extract | Role::Repair) {
            let value = self.extract_reply(req, &text);
            let s = value.to_string();
            return Ok(MockReply::json(value)
                .with_usage(req.estimate_input_tokens(), (s.len() / 4) as u64 + 1));
        }
        let Some(page) = self.pages.get(&n) else {
            return Ok(MockReply::json(
                json!({"regions": [], "languages": [], "scripts": [], "direction": "ltr", "key_values": []}),
            ));
        };
        let long_edge = req
            .content
            .iter()
            .find_map(|p| {
                if let ContentPart::Image(i) = p {
                    Some(i.long_edge())
                } else {
                    None
                }
            })
            .unwrap_or(0);
        let img = image_box(&text, page.size);
        // The copy-not-translate prompt (a re-read after a suspected translation).
        let copy = req.system.contains(crate::prompts::COPY_MARKER);
        let value = match req.role {
            Role::LayoutHint => match orientation_answer(page.rotation) {
                Some(a) => json!({"rotation": a.rotation, "confidence": a.confidence}),
                None => json!({"rotation": 0, "confidence": 0.0}),
            },
            Role::Transcribe | Role::ConsensusRead => {
                self.transcribe(page, &text, &img, req.role, long_edge, model, copy)
            }
            Role::Reread | Role::TranscribeRegion => {
                let lines: Vec<String> = (0..page.lines.len())
                    .filter(|&li| {
                        let l = &page.lines[li];
                        !l.words.is_empty()
                            && l.words.iter().all(|&w| inside(&page.words[w].rect, &img))
                    })
                    .map(|li| {
                        let words: Vec<&str> = page.lines[li]
                            .words
                            .iter()
                            .map(|&w| page.words[w].text.as_str())
                            .collect();
                        self.subst(req.role, long_edge, model, &words.join(" "), copy)
                    })
                    .collect();
                // Table rows read across: group cell lines of one row.
                json!({"lines": lines, "legibility": 0.97})
            }
            Role::TableStructure => {
                let t = page.tables.iter().position(|t| center_in(&t.0, &img));
                match t {
                    Some(ti) => {
                        let (_, rows, cols) = page.tables[ti];
                        let cells: Vec<Value> = page
                            .lines
                            .iter()
                            .filter(|l| l.cell.is_some() && center_in(&l.rect, &img))
                            .map(|l| {
                                let (r, c) = l.cell.unwrap();
                                let words: Vec<&str> = l.words.iter().map(|&w| page.words[w].text.as_str()).collect();
                                json!({"row": r, "col": c, "row_span": 1, "col_span": 1, "header": r == 0, "text": words.join(" ")})
                            })
                            .collect();
                        json!({"rows": rows, "cols": cols, "cells": cells})
                    }
                    None => json!({"rows": 0, "cols": 0, "cells": []}),
                }
            }
            _ => return Ok(MockReply::json(json!({}))),
        };
        let s = value.to_string();
        if req.role == Role::Transcribe && self.over_output_cap(model, &value) {
            let mut cut = s.len() / 2;
            while !s.is_char_boundary(cut) {
                cut -= 1;
            }
            return Ok(MockReply::truncated(&s[..cut])
                .with_usage(req.estimate_input_tokens(), (cut / 4) as u64 + 1));
        }
        Ok(
            MockReply::json(value)
                .with_usage(req.estimate_input_tokens(), (s.len() / 4) as u64 + 1),
        )
    }

    /// Whether a transcription reply holds more words than an
    /// [`Behaviour::OutputCap`] on `model` lets it finish.
    fn over_output_cap(&self, model: &str, value: &Value) -> bool {
        let words: usize = value
            .get("regions")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|r| r.get("markdown").and_then(Value::as_str))
            .map(|md| md.split_whitespace().count())
            .sum();
        self.behaviours.iter().any(|b| {
            matches!(b, Behaviour::OutputCap { model: m, words: cap } if m == model && words > *cap)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn transcribe(
        &self,
        page: &OraclePage,
        text: &str,
        img: &Rect,
        role: Role,
        long_edge: u32,
        model: &str,
        copy: bool,
    ) -> Value {
        let (iw, ih) = (img[2] - img[0], img[3] - img[1]);
        let mut regions: Vec<(String, String, Rect, bool)> = Vec::new();
        let mut elsewhere: Vec<Rect> = Vec::new();
        for line in text.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if line.ends_with("read-elsewhere") && parts.len() >= 3 {
                if let Some(b) = nums(parts[2]) {
                    elsewhere.push([
                        img[0] + b[0] * iw,
                        img[1] + b[1] * ih,
                        img[0] + b[2] * iw,
                        img[1] + b[3] * ih,
                    ]);
                }
                continue;
            }
            if parts.len() >= 4
                && parts[0].starts_with('r')
                && parts[0][1..].chars().all(|c| c.is_ascii_digit())
                && parts[3].starts_with("lines=")
                && let Some(b) = nums(parts[2])
            {
                let r = [
                    img[0] + b[0] * iw,
                    img[1] + b[1] * ih,
                    img[0] + b[2] * iw,
                    img[1] + b[3] * ih,
                ];
                regions.push((
                    parts[0].to_owned(),
                    parts[1].to_owned(),
                    r,
                    line.contains("clipped"),
                ));
            }
        }
        let truncate = self
            .behaviours
            .iter()
            .any(|b| matches!(b, Behaviour::Truncate { model: m } if m == model))
            && role == Role::Transcribe;
        let keep = if truncate {
            (regions.len() * 2).div_ceil(5)
        } else {
            regions.len()
        };
        let mut used: Vec<bool> = page
            .words
            .iter()
            .map(|w| {
                elsewhere
                    .iter()
                    .any(|e| center_in(&w.rect, &[e[0] - 2.0, e[1] - 2.0, e[2] + 2.0, e[3] + 2.0]))
            })
            .collect();
        let mut out_regions = Vec::new();
        let mut key_values = Vec::new();
        for (k, (id, _kind, rbox, _clipped)) in regions.iter().enumerate() {
            let pad = [rbox[0] - 2.0, rbox[1] - 2.0, rbox[2] + 2.0, rbox[3] + 2.0];
            let mine: Vec<usize> = (0..page.words.len())
                .filter(|&w| {
                    !used[w]
                        && center_in(&page.words[w].rect, &pad)
                        && inside(&page.words[w].rect, img)
                })
                .collect();
            // Lines whose every word is visible in this image.
            let lines: Vec<usize> = {
                let mut ls: Vec<usize> = mine.iter().map(|&w| page.words[w].line).collect();
                ls.dedup();
                ls.into_iter()
                    .filter(|&li| {
                        page.lines[li]
                            .words
                            .iter()
                            .all(|&w| inside(&page.words[w].rect, img))
                    })
                    .collect()
            };
            for &w in &mine {
                if lines.contains(&page.words[w].line) {
                    used[w] = true;
                }
            }
            if k >= keep {
                continue;
            }
            let sel: Vec<usize> = mine
                .iter()
                .copied()
                .filter(|w| lines.contains(&page.words[*w].line))
                .collect();
            let (md, kind) = self.markdown(
                page,
                &lines,
                &|w| sel.contains(&w),
                role,
                long_edge,
                model,
                copy,
            );
            for &li in &lines {
                let l = &page.lines[li];
                if page.key_values
                    && page.kinds[l.block] == BlockKind::KeyValue
                    && l.words.len() >= 2
                    && !self.line_hidden(page, li, role)
                {
                    let words: Vec<&str> = l
                        .words
                        .iter()
                        .map(|&w| page.words[w].text.as_str())
                        .collect();
                    key_values.push(
                        json!({"region": id, "key": words[0], "value": words[1..].join(" ")}),
                    );
                }
            }
            out_regions.push(json!({
                "id": id, "new": false, "kind": kind,
                "box": [(rbox[0] - img[0]) / iw, (rbox[1] - img[1]) / ih, (rbox[2] - img[0]) / iw, (rbox[3] - img[1]) / ih],
                "legibility": if md.contains("[illegible]") { 0.4 } else { 0.95 },
                "markdown": md, "handwriting": false
            }));
        }
        // Text no listed region covers.
        if !truncate {
            let rest: Vec<usize> = (0..page.words.len())
                .filter(|&w| !used[w] && inside(&page.words[w].rect, img))
                .collect();
            let mut lines: Vec<usize> = rest.iter().map(|&w| page.words[w].line).collect();
            lines.dedup();
            let lines: Vec<usize> = lines
                .into_iter()
                .filter(|&li| {
                    page.lines[li]
                        .words
                        .iter()
                        .all(|&w| inside(&page.words[w].rect, img))
                })
                .collect();
            if !lines.is_empty() {
                let r = lines
                    .iter()
                    .map(|&li| page.lines[li].rect)
                    .reduce(|a, r| {
                        [
                            a[0].min(r[0]),
                            a[1].min(r[1]),
                            a[2].max(r[2]),
                            a[3].max(r[3]),
                        ]
                    })
                    .unwrap();
                let (md, kind) = self.markdown(
                    page,
                    &lines,
                    &|w| rest.contains(&w),
                    role,
                    long_edge,
                    model,
                    copy,
                );
                out_regions.push(json!({
                    "id": "x1", "new": true, "kind": kind,
                    "box": [(r[0] - img[0]) / iw, (r[1] - img[1]) / ih, (r[2] - img[0]) / iw, (r[3] - img[1]) / ih],
                    "markdown": md, "legibility": 0.9, "handwriting": false
                }));
            }
        }
        for b in &self.behaviours {
            if let Behaviour::Hallucinate { text, page_box } = b {
                let (w, h) = (page.size.0 as f64, page.size.1 as f64);
                let r = [
                    page_box[0] * w,
                    page_box[1] * h,
                    page_box[2] * w,
                    page_box[3] * h,
                ];
                if inside(&r, img) {
                    out_regions.push(json!({
                        "id": "x9", "new": true, "kind": "text",
                        "box": [(r[0] - img[0]) / iw, (r[1] - img[1]) / ih, (r[2] - img[0]) / iw, (r[3] - img[1]) / ih],
                        "markdown": text, "legibility": 0.9, "handwriting": false
                    }));
                }
            }
        }
        // The scripts of the page's truth text, as a faithful reader reports them.
        let truth_text: String = page
            .words
            .iter()
            .map(|w| w.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let mut scripts = crate::script::scripts_by_share(&truth_text);
        if scripts.is_empty() {
            scripts.push("Latn".into());
        }
        json!({"regions": out_regions, "languages": ["en"], "scripts": scripts, "direction": "ltr", "key_values": key_values})
    }
}

/// A truth value as a string (Extract truth may hold numbers).
fn value_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Object(o) => o.get("value").and_then(value_string),
        _ => None,
    }
}

/// One extracted value as the extract and repair schemas want it.
fn field_answer(v: Option<String>, page: u32) -> Value {
    match v {
        Some(v) => json!({"value": v, "source": v, "page": page, "confidence": 0.97}),
        None => json!({"value": null, "source": null, "page": null, "confidence": 0.0}),
    }
}

/// The names an object schema requires (its `required` list).
fn required_names(schema: Option<&Value>) -> Vec<String> {
    schema
        .and_then(|s| s.get("required"))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

impl Oracle {
    /// The truth document holding `page` (else of `doc_type`, else the first).
    fn document_for(
        &self,
        page: Option<u32>,
        doc_type: Option<&str>,
    ) -> Option<&ExtractedDocument> {
        self.documents
            .iter()
            .find(|d| {
                page.is_some_and(|p| d.pages.contains(&p))
                    && doc_type.is_none_or(|t| d.doc_type == t)
            })
            .or_else(|| {
                self.documents
                    .iter()
                    .find(|d| doc_type.is_some_and(|t| d.doc_type == t))
            })
            .or_else(|| self.documents.first())
    }

    /// Classify, extract and repair answered from the truth documents.
    fn extract_reply(&self, req: &ModelRequest, text: &str) -> Value {
        let first_page = after(text, "=== Page ")
            .and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|n| n.parse::<u32>().ok());
        match req.role {
            Role::Classify => {
                let range = after(text, "Pages ").and_then(|r| {
                    let mut it = r
                        .split(|c: char| !c.is_ascii_digit())
                        .filter(|x| !x.is_empty());
                    Some((
                        it.next()?.parse::<u32>().ok()?,
                        it.next()?.parse::<u32>().ok()?,
                    ))
                });
                let (first, last) = range.unwrap_or((1, 1));
                let mut spans: Vec<Value> = Vec::new();
                let mut p = first;
                while p <= last {
                    let doc = self.documents.iter().find(|d| d.pages.contains(&p));
                    let mut q = p;
                    while q < last
                        && self
                            .documents
                            .iter()
                            .find(|d| d.pages.contains(&(q + 1)))
                            .map(|d| &d.doc_type)
                            == doc.map(|d| &d.doc_type)
                    {
                        q += 1;
                    }
                    spans.push(json!({
                        "first_page": p, "last_page": q,
                        "type": doc.map(|d| d.doc_type.as_str()).unwrap_or("generic"),
                        "confidence": if doc.is_some() { 0.97 } else { 0.5 },
                    }));
                    p = q + 1;
                }
                json!({"documents": spans})
            }
            Role::Extract => {
                let doc_type = after(text, "Document type: ")
                    .and_then(|r| r.split(['.', '\n']).next())
                    .map(str::trim);
                let Some(doc) = self.document_for(first_page, doc_type) else {
                    return json!({"fields": {}, "line_items": []});
                };
                let page = doc.pages.first().copied().unwrap_or(1);
                let schema = req.schema.as_ref().map(|s| &s.schema);
                let field_names =
                    required_names(schema.and_then(|s| s.pointer("/properties/fields")));
                let item_names =
                    required_names(schema.and_then(|s| s.pointer("/properties/line_items/items")));
                let mut fields = serde_json::Map::new();
                for n in &field_names {
                    fields.insert(
                        n.clone(),
                        field_answer(doc.fields.get(n).and_then(value_string), page),
                    );
                }
                let items: Vec<Value> = doc
                    .line_items
                    .iter()
                    .map(|row| {
                        let mut m = serde_json::Map::new();
                        for n in &item_names {
                            m.insert(
                                n.clone(),
                                field_answer(row.get(n).and_then(value_string), page),
                            );
                        }
                        Value::Object(m)
                    })
                    .collect();
                json!({"fields": fields, "line_items": items})
            }
            _ => {
                // Repair: the listed fields, with their true values.
                let doc = self.document_for(first_page, None);
                let page = doc.and_then(|d| d.pages.first().copied()).unwrap_or(1);
                let mut out = Vec::new();
                for line in text.lines() {
                    let Some(path) = line.strip_prefix("- ").and_then(|l| l.split(':').next())
                    else {
                        continue;
                    };
                    let (index, name) = match path.strip_prefix("line_items[") {
                        Some(rest) => match rest.split_once("].") {
                            Some((i, n)) => (i.parse::<u64>().ok(), n.to_owned()),
                            None => continue,
                        },
                        None => (None, path.to_owned()),
                    };
                    let v = doc.and_then(|d| match index {
                        Some(i) => d
                            .line_items
                            .get(i as usize)
                            .and_then(|r| r.get(&name))
                            .and_then(value_string),
                        None => d.fields.get(&name).and_then(value_string),
                    });
                    let mut a = field_answer(v, page);
                    a["name"] = json!(name);
                    a["index"] = json!(index);
                    out.push(a);
                }
                json!({"fields": out, "document_inconsistent": false})
            }
        }
    }
}

pub fn mock(key: &str, oracle: Arc<Oracle>) -> Arc<MockModel> {
    let mut d = ModelDescriptor::claude_haiku_5_5();
    d.key = key.into();
    d.provider = ProviderKind::Mock;
    let k = key.to_owned();
    Arc::new(MockModel::new(d).with_fallback(move |req, _| oracle.reply(req, &k)))
}

/// Routes on the mock: the shipped default shape; with `strong`, the
/// transcribe, reread and table_structure chains get a second step.
pub fn routes(strong: bool) -> RouteTable {
    let mut cfg = RouteTable::default_for(&"mock/haiku".into()).to_config();
    if strong {
        for route in &mut cfg.routes {
            if matches!(
                route.role,
                Role::Transcribe
                    | Role::Reread
                    | Role::TableStructure
                    | Role::Extract
                    | Role::Repair
            ) {
                let mut s = route.steps[0].clone();
                s.model = "mock/strong".into();
                if route.role == Role::Extract || route.role == Role::Repair {
                    s.thinking = Thinking::Adaptive;
                }
                route.steps.push(s);
            }
        }
    }
    RouteTable::from_config(cfg).unwrap()
}

pub struct Rig {
    pub engine: Arc<Engine>,
    pub haiku: Arc<MockModel>,
    pub strong: Arc<MockModel>,
    pub oracle: Arc<Oracle>,
}

pub fn rig(oracle: Oracle, strong_chain: bool) -> Rig {
    let oracle = Arc::new(oracle);
    let haiku = mock("mock/haiku", oracle.clone());
    let strong = mock("mock/strong", oracle.clone());
    let engine = Arc::new(
        Engine::builder()
            .model(haiku.clone())
            .model(strong.clone())
            .routes(routes(strong_chain))
            .sleeper(Arc::new(ocr_models::RecordingSleeper::default()))
            .build()
            .unwrap(),
    );
    Rig {
        engine,
        haiku,
        strong,
        oracle,
    }
}

/// Canonical truth as a fixture: `truth`'s words, tables and checkboxes on
/// `gray` (the page image the pipeline decodes), boxes scaled from page
/// fractions to its pixels. Table cell lines are found by the cells' word
/// references, else by the cell holding the line's centre.
pub fn fixture_from_page(truth: &Page, gray: Gray, dpi: f32) -> Fixture {
    let (w, h) = (gray.width as f64, gray.height as f64);
    let px = |b: &BoxN| {
        [
            b.x0 as f64 * w,
            b.y0 as f64 * h,
            b.x1 as f64 * w,
            b.y1 as f64 * h,
        ]
    };
    let mut cell_of: HashMap<(u32, u32, u32), (u32, u32)> = HashMap::new();
    for t in &truth.tables {
        for c in &t.cells {
            for r in &c.word_refs {
                cell_of.insert((r.block, r.paragraph, r.line), (c.row, c.col));
            }
        }
    }
    let mut blocks = Vec::new();
    for (bi, b) in truth.blocks.iter().enumerate() {
        let mut lines = Vec::new();
        for (pi, p) in b.paragraphs.iter().enumerate() {
            for (li, l) in p.lines.iter().enumerate() {
                if l.words.is_empty() {
                    continue;
                }
                let center = l.geometry.bbox.center();
                let cell = cell_of
                    .get(&(bi as u32, pi as u32, li as u32))
                    .copied()
                    .or_else(|| {
                        (b.kind == BlockKind::Table)
                            .then(|| {
                                truth
                                    .tables
                                    .iter()
                                    .flat_map(|t| &t.cells)
                                    .find(|c| contains(&c.geometry.bbox, center))
                                    .map(|c| (c.row, c.col))
                            })
                            .flatten()
                    });
                let words = l
                    .words
                    .iter()
                    .map(|wd| TWord {
                        text: wd.text.clone(),
                        rect: px(&wd.geometry.bbox),
                    })
                    .collect();
                lines.push(TLine { words, cell });
            }
        }
        blocks.push(TBlock {
            kind: b.kind,
            lines,
            header_row: b.kind == BlockKind::Table,
        });
    }
    Fixture {
        gray,
        blocks,
        tables: truth
            .tables
            .iter()
            .map(|t| (px(&t.geometry.bbox), t.rows, t.cols, t.has_ruling))
            .collect(),
        checkboxes: truth
            .selection_elements
            .iter()
            .map(|s| (px(&s.geometry.bbox), s.selected))
            .collect(),
        to_output: Projective::IDENTITY,
        dpi,
        rotation: Some(truth.size.rotation % 360),
    }
}

fn contains(b: &BoxN, p: ocr_core::PointN) -> bool {
    p.x >= b.x0 && p.x <= b.x1 && p.y >= b.y0 && p.y <= b.y1
}

/// Parses a golden `expected.json`: an `OcrDocument`, a list of pages or one page.
pub fn parse_expected(bytes: &[u8]) -> Result<Vec<Page>, String> {
    let value: Value = serde_json::from_slice(bytes).map_err(|e| format!("not JSON: {e}"))?;
    if value.is_array() {
        return serde_json::from_value(value).map_err(|e| format!("not a list of pages: {e}"));
    }
    if value.get("pages").is_some() && value.get("blocks").is_none() {
        let pages = value.get("pages").cloned().unwrap_or_default();
        if value.get("job_id").is_some() {
            return serde_json::from_value::<OcrDocument>(value)
                .map(|d| d.pages)
                .map_err(|e| format!("not an OcrDocument: {e}"));
        }
        return serde_json::from_value(pages)
            .map_err(|e| format!("`pages` is not a list of pages: {e}"));
    }
    serde_json::from_value::<Page>(value)
        .map(|p| vec![p])
        .map_err(|e| format!("not a page: {e}"))
}

/// The Extract truth of a golden `expected.json` (its `documents`, when it is
/// an object that has them).
pub fn parse_expected_documents(bytes: &[u8]) -> Result<Vec<ExtractedDocument>, String> {
    let value: Value = serde_json::from_slice(bytes).map_err(|e| format!("not JSON: {e}"))?;
    match value.get("documents") {
        Some(d) => serde_json::from_value(d.clone()).map_err(|e| format!("`documents`: {e}")),
        None => Ok(Vec::new()),
    }
}

/// An oracle that replays `expected` on the matching image units (by page
/// number). Pages without an image (text layers, cells) never reach the
/// model, so they need no truth; truth pages without a unit are ignored.
pub fn truth_oracle(
    expected: &[Page],
    units: &[PageUnit],
    settings: &PreprocessSettings,
) -> Result<Oracle, String> {
    let mut oracle = Oracle::new();
    for truth in expected {
        let Some(image) = units
            .iter()
            .find(|u| u.page_no == truth.page_no)
            .and_then(|u| u.image.as_ref())
        else {
            continue;
        };
        let gray = crate::prepare::decode_gray(&image.bytes)
            .map_err(|e| format!("page {}: {}", truth.page_no, e.code.as_str()))?;
        let dpi = image.dpi.or(truth.size.dpi).unwrap_or(200.0);
        let fixture = fixture_from_page(truth, gray, dpi);
        let mut page = oracle_page(&fixture, settings);
        page.key_values = !truth.key_values.is_empty();
        oracle.pages.insert(truth.page_no, page);
    }
    Ok(oracle)
}

/// The engine every role of which is answered by `oracle` (the default
/// route shape, one mock model).
pub fn truth_engine(oracle: Oracle) -> Result<Arc<Engine>, ModelError> {
    let oracle = Arc::new(oracle);
    Engine::builder()
        .model(mock("mock/haiku", oracle))
        .routes(routes(false))
        .sleeper(Arc::new(ocr_models::RecordingSleeper::default()))
        .build()
        .map(Arc::new)
}
