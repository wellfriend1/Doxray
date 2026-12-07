//! Verification (plan §6.6): the read is checked against the ink in both
//! directions, and every finding is resolved by a targeted model call or
//! flagged; text is never invented.
//!
//! | Finding | Action |
//! |---|---|
//! | Ink with no aligned words (missed line or word) | `reread` the region crop at 2× |
//! | Words over no ink, or more text than the ink allows | `reread` the crop; words still without ink are dropped and the page flagged `unverified_text` |
//! | `[illegible]` or low self-reported legibility | zoomed `reread`; when it disagrees, consensus |
//! | Too few words for the ink (truncation) | re-read the page one step up the cascade |
//! | Table shape differs from the ruling grid | `table_structure` on the table crop |
//! | Translation instead of copy: a region written in another script than the page's text layer or than the scripts the model reported seeing, ink far wider or narrower than the text needs compared with the page's other regions, or a re-read in another script | one re-read with the copy-not-translate prompt (`reread_copy.v1`); adopted when it changes the script back; if the mismatch persists the page is flagged `possible_translation` |
//!
//! Each finding escalates at most once along the role's route chain
//! (escalation index + 1). Re-reads draw on the job's capped repair budget
//! (the cost guard refuses beyond 30 % of first-pass spend); once refused,
//! the remaining findings are flagged.

use ocr_core::{PageFlag, PixelBox};
use ocr_models::{ModelError, ModelErrorKind, Role};
use ocr_vision::components::default_speck_area;
use ocr_vision::{LineDirection, find_lines, find_words};
use serde_json::Value;

use crate::align::{AlignCtx, AlignedRegion, align_region, to_px};
use crate::calls::{self, Caller};
use crate::consensus::{self, WeightedRead};
use crate::geom;
use crate::normalize::{MdBlock, MdKind, MdLine, MdTable, Normalized, Zone};
use crate::options::{ConsensusOptions, TilingOptions, VerifyOptions};
use crate::prepare::{AnchorKind, GeoLine, PreparedPage};
use crate::prompts;
use crate::read::{self, PageRead, ReadSource, RegionRead};
use crate::seqalign::needleman_wunsch;

/// The measured lines a region's words are matched to.
pub fn vision_lines(page: &PreparedPage, r: &RegionRead) -> Vec<GeoLine> {
    match r.anchor {
        Some(ri) => {
            let mut lines = page.layout.regions[ri].lines.clone();
            for &e in &r.extra_anchors {
                lines.extend(page.layout.regions[e].lines.iter().cloned());
            }
            if !r.extra_anchors.is_empty() {
                lines.sort_by_key(|l| (l.bbox.y0, l.bbox.x0));
            }
            lines
        }
        None => geo_lines_in(page, &r.bbox),
    }
}

/// Lines and words measured from the components inside `b` (for regions the
/// model or a re-read added).
pub fn geo_lines_in(page: &PreparedPage, b: &PixelBox) -> Vec<GeoLine> {
    let th = page.layout.text_height.max(1.0);
    let speck = default_speck_area(th);
    let boxes: Vec<PixelBox> = page.layout.checkboxes.iter().map(|c| c.bbox).collect();
    let members: Vec<u32> = page
        .components
        .components
        .iter()
        .enumerate()
        .filter(|(_, c)| {
            c.area >= speck
                && geom::contains_point(b, c.cx, c.cy)
                && !boxes.iter().any(|x| geom::contains_point(x, c.cx, c.cy))
                && (c.height() as f64) < 4.0 * th
        })
        .map(|(i, _)| i as u32)
        .collect();
    find_lines(&page.components, &members, th, LineDirection::Horizontal)
        .into_iter()
        .map(|l| {
            let words = find_words(&page.components, &l, th, LineDirection::Horizontal)
                .into_iter()
                .map(|w| w.bbox)
                .collect();
            GeoLine {
                bbox: l.bbox,
                words,
            }
        })
        .collect()
}

pub fn region_lines(r: &RegionRead) -> Vec<&MdLine> {
    r.norm.lines().collect()
}

/// Aligns a region (first pass: no block rule).
pub fn align(page: &PreparedPage, r: &RegionRead, strict: bool) -> AlignedRegion {
    let ctx = AlignCtx {
        ink: &page.ink,
        text_height: page.layout.text_height,
    };
    let lines = region_lines(r);
    align_region(&ctx, &lines, &vision_lines(page, r), &r.bbox, strict)
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Findings {
    missed: bool,
    /// (model line, word) without ink.
    inkless: Vec<(usize, usize)>,
    too_long: bool,
    illegible: bool,
    table_shape: bool,
}

impl Findings {
    fn any(&self) -> bool {
        self.missed
            || !self.inkless.is_empty()
            || self.too_long
            || self.illegible
            || self.table_shape
    }
}

fn word_ink(page: &PreparedPage, r: &[f64; 4]) -> f64 {
    page.ink.ink_fraction(to_px(r))
}

/// Grid rows and columns from the ruling segments of the table anchor.
pub fn grid_shape(page: &PreparedPage, b: &PixelBox) -> Option<(usize, usize)> {
    let g = page
        .layout
        .grids
        .iter()
        .find(|g| geom::overlap(&g.bbox, b) as f64 >= 0.5 * geom::area(b).max(1) as f64)?;
    let th = page.layout.text_height.max(1.0);
    let cluster = |mut v: Vec<f64>| -> usize {
        v.sort_by(f64::total_cmp);
        let mut n = 0;
        let mut last = f64::NEG_INFINITY;
        for x in v {
            if x - last > th * 0.5 {
                n += 1;
            }
            last = x;
        }
        n
    };
    let gw = g.bbox.width() as f64;
    let gh = g.bbox.height() as f64;
    let ys = cluster(
        g.h_segments
            .iter()
            .filter(|s| s.width() as f64 >= 0.5 * gw)
            .map(|s| geom::center(s).1)
            .collect(),
    );
    let xs = cluster(
        g.v_segments
            .iter()
            .filter(|s| s.height() as f64 >= 0.5 * gh)
            .map(|s| geom::center(s).0)
            .collect(),
    );
    (ys >= 2 && xs >= 2).then(|| (ys - 1, xs - 1))
}

fn findings(
    page: &PreparedPage,
    r: &RegionRead,
    a: &AlignedRegion,
    opts: &VerifyOptions,
) -> Findings {
    let mut f = Findings::default();
    let th = page.layout.text_height.max(1.0);
    let vision = vision_lines(page, r);
    // Ink with no words: measured word boxes no aligned word covers.
    let aligned: Vec<PixelBox> = a
        .lines
        .iter()
        .flat_map(|l| l.words.iter().map(|w| to_px(&w.rect)))
        .collect();
    let min_area = ((0.5 * th) * (0.5 * th)) as u64;
    f.missed = !a.unmatched_vision.is_empty()
        || vision.iter().flat_map(|l| l.words.iter()).any(|w| {
            geom::area(w) >= min_area
                && !aligned
                    .iter()
                    .any(|x| geom::overlap(x, w) * 2 >= geom::area(w))
        });
    // Words with no ink under them.
    for l in &a.lines {
        for w in &l.words {
            if word_ink(page, &w.rect) < opts.min_word_ink
                && !f.inkless.contains(&(l.model_line, w.source))
            {
                f.inkless.push((l.model_line, w.source));
            }
        }
    }
    // More text than the ink allows.
    let chars: usize = region_lines(r)
        .iter()
        .map(|l| l.words.iter().map(|w| w.chars().count()).sum::<usize>())
        .sum();
    let ink_w: f64 = vision.iter().map(|l| l.bbox.width() as f64).sum();
    f.too_long = chars as f64 * th * 0.45 > 2.2 * ink_w + 4.0 * th && chars > 8;
    f.illegible = r.norm.has_illegible() || (r.legibility as f64) < opts.min_legibility;
    if let Some(ri) = r.anchor
        && page.layout.regions[ri].kind == AnchorKind::Table
        && let Some((rows, cols)) = grid_shape(page, &r.bbox)
    {
        let t = r.norm.blocks.iter().find_map(|b| b.table.as_ref());
        f.table_shape = match t {
            Some(t) => t.rows.len() != rows || t.cols != cols,
            None => true,
        };
    }
    f
}

/// Outcome of verification.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Verified {
    pub flags: Vec<PageFlag>,
    pub rereads: u32,
}

fn flag(flags: &mut Vec<PageFlag>, f: PageFlag) {
    if !flags.contains(&f) {
        flags.push(f);
    }
}

fn crop_for(page: &PreparedPage, b: &PixelBox) -> PixelBox {
    let th = page.layout.text_height.max(1.0);
    geom::pad(
        b,
        (0.6 * th).round() as u32 + 2,
        page.frame.corrected.0,
        page.frame.corrected.1,
    )
}

fn page_box(page: &PreparedPage, b: &PixelBox) -> String {
    let n = page.frame.to_n(b);
    format!("{:.3},{:.3},{:.3},{:.3}", n.x0, n.y0, n.x1, n.y1)
}

/// One re-read of a crop: plain lines and the model's legibility.
async fn reread(
    caller: &mut Caller<'_>,
    page: &PreparedPage,
    page_no: u32,
    crop: PixelBox,
    lines: usize,
    escalation: usize,
) -> Result<(Normalized, f32, bool), ModelError> {
    reread_with(caller, page, page_no, crop, lines, escalation, None).await
}

/// [`reread`] with a chosen re-read prompt.
async fn reread_with(
    caller: &mut Caller<'_>,
    page: &PreparedPage,
    page_no: u32,
    crop: PixelBox,
    lines: usize,
    escalation: usize,
    prompt: Option<prompts::Prompt>,
) -> Result<(Normalized, f32, bool), ModelError> {
    let text = format!(
        "Page {page_no}. Zoomed crop of the page: page box {} (fractions of the page). Measured text lines in the crop: {lines}.",
        page_box(page, &crop)
    );
    let out = caller
        .run_prompt(Role::Reread, escalation, prompt, |step, prompt| {
            let (img, _) = page
                .model_image(Some(crop), step.image_long_edge, 2.0)
                .map_err(|e| ModelError::config(e.to_string()))?;
            Ok(calls::request(Role::Reread, prompt)
                .text(text)
                .image(img)
                .with_schema("reread", prompts::reread_schema()))
        })
        .await?;
    let v = out.json.unwrap_or(Value::Null);
    let lines: Vec<MdLine> = v
        .get("lines")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(|s| MdLine::from_text(&crate::normalize::normalize(s).plain_text()))
                .filter(|l| !l.words.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let legibility = v
        .get("legibility")
        .and_then(Value::as_f64)
        .unwrap_or(1.0)
        .clamp(0.0, 1.0) as f32;
    let norm = Normalized {
        blocks: if lines.is_empty() {
            Vec::new()
        } else {
            vec![MdBlock {
                kind: MdKind::Paragraph,
                zone: Zone::Body,
                lines,
                label: None,
                box_hint: None,
                table: None,
            }]
        },
        ..Normalized::default()
    };
    Ok((norm, legibility, out.has_next))
}

/// A re-read's lines carried into the region's existing block structure
/// when the line counts match (marks and cells kept for equal word counts).
fn carry_structure(old: &Normalized, new: &Normalized) -> Normalized {
    let old_lines: Vec<&MdLine> = old.lines().collect();
    let new_lines: Vec<&MdLine> = new.lines().collect();
    if old_lines.len() != new_lines.len() || old.blocks.is_empty() {
        let kind = match old.blocks.first().map(|b| b.kind) {
            Some(k @ (MdKind::Heading(_) | MdKind::List)) if old.blocks.len() == 1 => k,
            _ => MdKind::Paragraph,
        };
        let zone = old.blocks.first().map(|b| b.zone).unwrap_or_default();
        let lines: Vec<MdLine> = new_lines.into_iter().cloned().collect();
        return Normalized {
            blocks: if lines.is_empty() {
                Vec::new()
            } else {
                vec![MdBlock {
                    kind,
                    zone,
                    lines,
                    label: None,
                    box_hint: None,
                    table: None,
                }]
            },
            ..old.clone()
        };
    }
    let mut it = new_lines.into_iter();
    let blocks = old
        .blocks
        .iter()
        .map(|b| MdBlock {
            lines: b
                .lines
                .iter()
                .map(|ol| {
                    let nl = it.next().expect("equal line counts");
                    if nl.words.len() == ol.words.len() {
                        MdLine {
                            words: nl.words.clone(),
                            ..ol.clone()
                        }
                    } else {
                        nl.clone()
                    }
                })
                .collect(),
            ..b.clone()
        })
        .collect();
    Normalized {
        blocks,
        ..old.clone()
    }
}

/// Per line, per word: 1 when the word also appears at the aligned position
/// of the other read, 0 otherwise.
fn agreement_with(new: &Normalized, old: &Normalized) -> Vec<Vec<f32>> {
    let flat = |n: &Normalized| -> Vec<String> {
        n.lines().flat_map(|l| l.words.iter().cloned()).collect()
    };
    let (a, b) = (flat(new), flat(old));
    let pairs = needleman_wunsch(&a, &b);
    let mut agree = vec![0f32; a.len()];
    for (x, y) in pairs {
        if let (Some(i), Some(j)) = (x, y)
            && a[i] == b[j]
        {
            agree[i] = 1.0;
        }
    }
    let mut out = Vec::new();
    let mut k = 0;
    for l in new.lines() {
        out.push(agree[k..k + l.words.len()].to_vec());
        k += l.words.len();
    }
    out
}

fn same_words(a: &Normalized, b: &Normalized) -> bool {
    let f = |n: &Normalized| -> Vec<String> {
        n.lines().flat_map(|l| l.words.iter().cloned()).collect()
    };
    f(a) == f(b)
}

/// How well a candidate text fits the ink: (unmatched measured lines,
/// words without ink, unmatched model lines). Lower is better.
fn fit(page: &PreparedPage, r: &RegionRead, opts: &VerifyOptions) -> (usize, usize, usize) {
    let a = align(page, r, false);
    let inkless = a
        .lines
        .iter()
        .flat_map(|l| l.words.iter())
        .filter(|w| word_ink(page, &w.rect) < opts.min_word_ink)
        .count();
    (a.unmatched_vision.len(), inkless, a.unmatched_model.len())
}

/// Removes the given (line, word) positions from a region's text.
fn drop_words(r: &mut RegionRead, drop: &[(usize, usize)]) -> usize {
    let mut removed = 0;
    let mut li = 0usize;
    for b in &mut r.norm.blocks {
        for l in &mut b.lines {
            let doomed: Vec<usize> = drop
                .iter()
                .filter(|(x, _)| *x == li)
                .map(|(_, w)| *w)
                .collect();
            if !doomed.is_empty() {
                let keep: Vec<bool> = (0..l.words.len()).map(|w| !doomed.contains(&w)).collect();
                let mut idx = 0;
                l.words.retain(|_| {
                    idx += 1;
                    keep[idx - 1]
                });
                if !l.handwritten.is_empty() {
                    let mut idx = 0;
                    l.handwritten.retain(|_| {
                        idx += 1;
                        keep[idx - 1]
                    });
                }
                for m in &mut l.marks {
                    m.before -= doomed.iter().filter(|&&d| d < m.before).count();
                }
                l.cells.clear();
                removed += doomed.len();
            }
            li += 1;
        }
        b.lines
            .retain(|l| !l.words.is_empty() || !l.marks.is_empty());
        if b.kind == MdKind::Table && removed > 0 {
            b.table = None;
            b.kind = MdKind::Paragraph;
        }
    }
    r.norm
        .blocks
        .retain(|b| !b.lines.is_empty() || matches!(b.kind, MdKind::Mark(_)));
    r.agreement.clear();
    r.reread_agreement.clear();
    removed
}

/// A consensus between the region's reads, adding one consensus_read of the
/// region crop.
async fn consensus_region(
    caller: &mut Caller<'_>,
    page: &PreparedPage,
    page_no: u32,
    r: &mut RegionRead,
    others: Vec<Normalized>,
    copts: &ConsensusOptions,
    flags: &mut Vec<PageFlag>,
) -> Result<(), ModelError> {
    let crop = crop_for(page, &r.bbox);
    let (step, _) = caller.step(Role::ConsensusRead, 0)?;
    let listed_text = {
        let rb = r.bbox;
        let b = read::rel_box(&rb, &crop);
        format!(
            "Page {page_no}. This image is a crop of the page: page box {} (fractions of the page).\nLikely table: no.\nRegions found by image geometry (id, kind, box x0,y0,x1,y1 as fractions of this image, measured text lines):\n{} text {:.3},{:.3},{:.3},{:.3} lines={}\nReturn one entry per listed region, in this order.",
            page_box(page, &crop),
            r.id,
            b.x0,
            b.y0,
            b.x1,
            b.y1,
            vision_lines(page, r).len()
        )
    };
    let (res, booked) = caller
        .run_step(Role::ConsensusRead, &step, |step, prompt| {
            let (img, _) = page
                .model_image(Some(crop), step.image_long_edge, 2.0)
                .map_err(|e| ModelError::config(e.to_string()))?;
            Ok(calls::request(Role::ConsensusRead, prompt)
                .text(listed_text)
                .image(img)
                .with_schema("transcription", prompts::transcribe_schema()))
        })
        .await;
    caller.book(Role::ConsensusRead, booked, res.as_ref().err());
    let out = res?;
    let mut reads: Vec<(Normalized, f32)> = vec![(r.norm.clone(), copts.weight(&out.model_key))];
    for o in others {
        reads.push((o, 1.0));
    }
    if let Some(v) = out.json
        && let Some(item) = v.get("regions").and_then(Value::as_array).and_then(|a| {
            a.iter()
                .find(|x| x.get("id").and_then(Value::as_str) == Some(r.id.as_str()))
        })
    {
        let n =
            crate::normalize::normalize(item.get("markdown").and_then(Value::as_str).unwrap_or(""));
        reads.push((n, copts.weight(&out.model_key)));
    }
    if reads.len() < 2 {
        return Ok(());
    }
    let wr: Vec<WeightedRead<'_>> = reads
        .iter()
        .map(|(n, w)| WeightedRead {
            norm: n,
            weight: *w,
        })
        .collect();
    let merged = consensus::merge(&wr);
    let mut disagreement = false;
    consensus::apply(r, merged, reads.len(), &mut disagreement);
    flag(flags, PageFlag::ConsensusUsed);
    if disagreement {
        flag(flags, PageFlag::ConsensusDisagreement);
    }
    Ok(())
}

/// Reads a table's structure from its crop and returns it as Page Markdown rows.
async fn table_structure(
    caller: &mut Caller<'_>,
    page: &PreparedPage,
    page_no: u32,
    r: &RegionRead,
    escalation: usize,
) -> Result<Option<MdTable>, ModelError> {
    let crop = crop_for(page, &r.bbox);
    let text = format!(
        "Page {page_no}. Crop of one table: page box {} (fractions of the page).",
        page_box(page, &crop)
    );
    let out = caller
        .run(Role::TableStructure, escalation, |step, prompt| {
            let (img, _) = page
                .model_image(Some(crop), step.image_long_edge, 2.0)
                .map_err(|e| ModelError::config(e.to_string()))?;
            Ok(calls::request(Role::TableStructure, prompt)
                .text(text)
                .image(img)
                .with_schema("table_structure", prompts::table_structure_schema()))
        })
        .await?;
    let Some(v) = out.json else { return Ok(None) };
    let rows = v.get("rows").and_then(Value::as_u64).unwrap_or(0).min(1000) as usize;
    let cols = v.get("cols").and_then(Value::as_u64).unwrap_or(0).min(200) as usize;
    if rows == 0 || cols == 0 {
        return Ok(None);
    }
    let mut grid = vec![vec![String::new(); cols]; rows];
    let mut header_rows = 0usize;
    for c in v
        .get("cells")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let (ri, ci) = (
            c.get("row").and_then(Value::as_u64).unwrap_or(u64::MAX) as usize,
            c.get("col").and_then(Value::as_u64).unwrap_or(u64::MAX) as usize,
        );
        if ri < rows && ci < cols {
            grid[ri][ci] =
                crate::normalize::normalize(c.get("text").and_then(Value::as_str).unwrap_or(""))
                    .plain_text()
                    .replace('\n', " ");
            if c.get("header").and_then(Value::as_bool).unwrap_or(false) && ri == header_rows {
                header_rows = ri + 1;
            }
        }
    }
    Ok(Some(MdTable {
        rows: grid,
        header_rows: header_rows.min(rows),
        cols,
    }))
}

/// Page Markdown lines for a table.
pub fn table_block(t: MdTable, zone: Zone) -> MdBlock {
    let lines = t
        .rows
        .iter()
        .map(|row| {
            let mut line = MdLine::default();
            for cell in row {
                let start = line.words.len();
                for w in cell.split_whitespace() {
                    line.words.push(w.to_owned());
                    line.handwritten.push(false);
                }
                line.cells.push((start, line.words.len()));
            }
            line
        })
        .collect();
    MdBlock {
        kind: MdKind::Table,
        zone,
        lines,
        label: None,
        box_hint: None,
        table: Some(t),
    }
}

/// Scripts counted as one for the translation check (Japanese mixes kana
/// and Han; Korean may mix Hangul and Han).
fn script_family(s: &str) -> &str {
    match s {
        "Hani" | "Hira" | "Kana" | "Jpan" | "Hans" | "Hant" => "Hani",
        "Hang" | "Kore" => "Hang",
        other => other,
    }
}

fn region_text(n: &Normalized) -> String {
    n.lines().map(MdLine::text).collect::<Vec<_>>().join(" ")
}

/// The region's text against its measured ink: em of text per text height
/// of measured word width (about constant within a page whose regions are
/// copied in their own script).
fn ink_ratio(page: &PreparedPage, r: &RegionRead) -> Option<f64> {
    // Table rows mix short cells and wide gutters: not comparable.
    if r.norm.blocks.iter().any(|b| b.kind == MdKind::Table) {
        return None;
    }
    let text = region_text(&r.norm);
    if text.chars().filter(|c| c.is_alphanumeric()).count() < 12 {
        return None;
    }
    let th = page.layout.text_height.max(1.0);
    let ink: f64 = vision_lines(page, r)
        .iter()
        .flat_map(|l| l.words.iter())
        .map(|w| w.width() as f64 / th)
        .sum();
    (ink > 0.0).then(|| crate::script::text_advance(&text) / ink)
}

/// Why a region looks translated rather than copied, if it does.
fn translation_suspect(
    page: &PreparedPage,
    r: &RegionRead,
    layer_script: Option<&str>,
    reported: &[String],
    page_ratio: Option<f64>,
) -> Option<&'static str> {
    let text = region_text(&r.norm);
    if text.chars().filter(|c| c.is_alphabetic()).count() < 4 {
        return None;
    }
    let script = script_family(crate::script::dominant_script(&text)?);
    if let Some(l) = layer_script
        && script_family(l) != script
    {
        return Some("layer");
    }
    if !reported.is_empty() && !reported.iter().any(|s| script_family(s) == script) {
        return Some("reported");
    }
    if let (Some(p), Some(x)) = (page_ratio, ink_ratio(page, r))
        && (x / p > TRANSLATION_INK_RATIO || p / x > TRANSLATION_INK_RATIO)
    {
        return Some("ink");
    }
    None
}

/// How far (as a factor) a region's text-per-ink may stray from the page's
/// typical value before it is checked for a translation.
pub const TRANSLATION_INK_RATIO: f64 = 2.2;

/// The translation-instead-of-copy check for the listed regions: one re-read
/// each with the copy-not-translate prompt. A re-read in another script than
/// the read replaces it (after an ink-width suspicion, any re-read with other
/// words does); a script mismatch that persists flags the page.
#[allow(clippy::too_many_arguments)]
async fn translation_check(
    caller: &mut Caller<'_>,
    page: &PreparedPage,
    page_no: u32,
    read: &mut PageRead,
    suspects: Vec<(usize, &'static str)>,
    layer_script: Option<&str>,
    opts: &VerifyOptions,
    out: &mut Verified,
) -> bool {
    let mut budget_out = false;
    let reported = read.scripts.clone();
    for (k, why) in suspects {
        // Ink width alone is a reason to look again, never to flag: the copy
        // re-read either agrees with the read (it was copied) or replaces it.
        let script_signal = why != "ink";
        if budget_out || out.rereads >= opts.max_rereads_per_page {
            if script_signal {
                flag(&mut out.flags, PageFlag::PossibleTranslation);
            }
            continue;
        }
        let original = read.regions[k].clone();
        let before =
            crate::script::dominant_script(&region_text(&original.norm)).map(script_family);
        let crop = crop_for(page, &original.bbox);
        let lines = vision_lines(page, &original).len();
        match reread_with(
            caller,
            page,
            page_no,
            crop,
            lines,
            0,
            Some(prompts::REREAD_COPY_V1),
        )
        .await
        {
            Ok((norm, legibility, _)) if norm.word_count() > 0 => {
                out.rereads += 1;
                flag(&mut out.flags, PageFlag::RereadUsed);
                let copied = carry_structure(&original.norm, &norm);
                let after =
                    crate::script::dominant_script(&region_text(&copied)).map(script_family);
                let candidate = RegionRead {
                    norm: copied.clone(),
                    ..original.clone()
                };
                let changed = after != before;
                if changed || (!script_signal && !same_words(&copied, &original.norm)) {
                    // The copy re-read is what the page says.
                    let region = &mut read.regions[k];
                    region.reread_agreement = agreement_with(&copied, &original.norm);
                    region.norm = copied;
                    region.legibility = legibility;
                    region.source = ReadSource::Reread;
                    region.reads = region.reads.saturating_add(1);
                }
                let persists = script_signal
                    && (!changed
                        || translation_suspect(page, &candidate, layer_script, &reported, None)
                            .is_some());
                if persists {
                    flag(&mut out.flags, PageFlag::PossibleTranslation);
                }
            }
            Ok(_) => {
                out.rereads += 1;
                if script_signal {
                    flag(&mut out.flags, PageFlag::PossibleTranslation);
                }
            }
            Err(e) => {
                budget_out |= e.kind == ModelErrorKind::BudgetExceeded;
                if script_signal {
                    flag(&mut out.flags, PageFlag::PossibleTranslation);
                }
            }
        }
    }
    budget_out
}

fn median(mut v: Vec<f64>) -> Option<f64> {
    if v.len() < 3 {
        return None;
    }
    v.sort_by(f64::total_cmp);
    Some(v[v.len() / 2])
}

/// Runs every check and resolves findings.
#[allow(clippy::too_many_arguments)]
pub async fn verify(
    caller: &mut Caller<'_>,
    page: &PreparedPage,
    page_no: u32,
    total: Option<u32>,
    read: &mut PageRead,
    first_escalation: usize,
    first_has_next: bool,
    opts: &VerifyOptions,
    copts: &ConsensusOptions,
    tiling: &TilingOptions,
    layer_script: Option<&str>,
) -> Verified {
    let mut out = Verified::default();
    if read.consensus {
        flag(&mut out.flags, PageFlag::ConsensusUsed);
    }
    if read.consensus_disagreement {
        flag(&mut out.flags, PageFlag::ConsensusDisagreement);
    }
    if read.table_reshaped {
        flag(&mut out.flags, PageFlag::TableReshaped);
    }
    if !opts.enabled {
        return out;
    }
    let mut budget_out = false;
    let refused = |e: &ModelError| e.kind == ModelErrorKind::BudgetExceeded;

    // Truncation: length against ink density. Only the missing regions are
    // read again, up the chain or in smaller images (`read::complete`).
    let measured = page.layout.word_count;
    let short =
        measured >= 20 && (read.word_count() as f64) < opts.min_word_ratio * measured as f64;
    if read.truncated || short {
        let c = read::complete(
            caller,
            page,
            page_no,
            total,
            read,
            first_escalation,
            first_has_next,
            tiling,
            opts.min_word_ratio,
        )
        .await;
        if c.improved {
            out.rereads += 1;
            flag(&mut out.flags, PageFlag::RereadUsed);
            if c.escalated {
                flag(&mut out.flags, PageFlag::Escalated);
            }
        }
        budget_out |= c.budget_out;
        if !c.improved || c.unresolved {
            flag(&mut out.flags, PageFlag::Truncated);
        }
        let still_short =
            measured >= 20 && (read.word_count() as f64) < opts.min_word_ratio * measured as f64;
        if still_short {
            flag(&mut out.flags, PageFlag::Truncated);
        }
    }

    // Translation instead of copy.
    {
        let ratios: Vec<f64> = read
            .regions
            .iter()
            .filter_map(|r| ink_ratio(page, r))
            .collect();
        let page_ratio = median(ratios);
        let suspects: Vec<(usize, &'static str)> = (0..read.regions.len())
            .filter_map(|k| {
                translation_suspect(
                    page,
                    &read.regions[k],
                    layer_script,
                    &read.scripts,
                    page_ratio,
                )
                .map(|why| (k, why))
            })
            .collect();
        if !suspects.is_empty() {
            budget_out |= translation_check(
                caller,
                page,
                page_no,
                read,
                suspects,
                layer_script,
                opts,
                &mut out,
            )
            .await;
        }
    }
    let mut script_disagreements: Vec<(usize, &'static str)> = Vec::new();

    // Region findings.
    for k in 0..read.regions.len() {
        let a = align(page, &read.regions[k], false);
        let f = findings(page, &read.regions[k], &a, opts);
        if !f.any() {
            continue;
        }
        let is_table = read.regions[k]
            .norm
            .blocks
            .iter()
            .any(|b| b.kind == MdKind::Table);
        if f.table_shape {
            let mut resolved = false;
            if !budget_out && out.rereads < opts.max_rereads_per_page {
                let grid = grid_shape(page, &read.regions[k].bbox);
                for escalation in 0..2 {
                    match table_structure(caller, page, page_no, &read.regions[k], escalation).await
                    {
                        Ok(Some(t)) => {
                            out.rereads += 1;
                            let fits = grid.is_some_and(|(r, c)| t.rows.len() == r && t.cols == c);
                            if fits || escalation == 1 {
                                let zone = read.regions[k]
                                    .norm
                                    .blocks
                                    .first()
                                    .map(|b| b.zone)
                                    .unwrap_or_default();
                                read.regions[k].norm.blocks = vec![table_block(t, zone)];
                                read.regions[k].source = ReadSource::Reread;
                                flag(&mut out.flags, PageFlag::RereadUsed);
                                resolved = fits;
                                break;
                            }
                        }
                        Ok(None) => {}
                        Err(e) => {
                            budget_out |= refused(&e);
                            break;
                        }
                    }
                    if !caller
                        .step(Role::TableStructure, escalation)
                        .map(|s| s.1)
                        .unwrap_or(false)
                    {
                        break;
                    }
                    flag(&mut out.flags, PageFlag::Escalated);
                }
            }
            if !resolved {
                flag(&mut out.flags, PageFlag::TableReshaped);
            }
        }
        if is_table || !(f.missed || !f.inkless.is_empty() || f.too_long || f.illegible) {
            continue;
        }
        let original = read.regions[k].clone();
        let before = fit(page, &original, opts);
        let mut accepted: Option<(Normalized, f32)> = None;
        let mut reread_versions: Vec<Normalized> = Vec::new();
        if !budget_out {
            let crop = crop_for(page, &original.bbox);
            let lines = vision_lines(page, &original).len();
            let mut escalation = 0;
            loop {
                if out.rereads >= opts.max_rereads_per_page {
                    break;
                }
                match reread(caller, page, page_no, crop, lines, escalation).await {
                    Ok((norm, legibility, has_next)) => {
                        out.rereads += 1;
                        flag(&mut out.flags, PageFlag::RereadUsed);
                        let candidate_norm = carry_structure(&original.norm, &norm);
                        let candidate = RegionRead {
                            norm: candidate_norm.clone(),
                            ..original.clone()
                        };
                        // A re-read in another script than the read: one of
                        // them translated; the copy re-read settles it.
                        let script = |n: &Normalized| {
                            crate::script::dominant_script(&region_text(n)).map(script_family)
                        };
                        if script(&candidate_norm).is_some()
                            && script(&original.norm).is_some()
                            && script(&candidate_norm) != script(&original.norm)
                            && !script_disagreements.iter().any(|(x, _)| *x == k)
                        {
                            script_disagreements.push((k, "reread"));
                        }
                        let after = fit(page, &candidate, opts);
                        let fewer_illegible =
                            original.norm.has_illegible() && !candidate_norm.has_illegible();
                        let better = (after.0 < before.0 && after.1 <= before.1)
                            || (after.1 < before.1 && after.0 <= before.0)
                            || (after.0 <= before.0
                                && after.1 <= before.1
                                && (fewer_illegible || f.illegible || f.too_long));
                        reread_versions.push(candidate_norm.clone());
                        if better && candidate_norm.word_count() > 0 {
                            accepted = Some((candidate_norm, legibility));
                            break;
                        }
                        if !has_next || escalation >= 1 {
                            break;
                        }
                        escalation += 1;
                        flag(&mut out.flags, PageFlag::Escalated);
                    }
                    Err(e) => {
                        budget_out |= refused(&e);
                        break;
                    }
                }
            }
        }
        let region = &mut read.regions[k];
        if let Some((norm, legibility)) = accepted {
            let changed = !same_words(&norm, &original.norm);
            region.reread_agreement = agreement_with(&norm, &original.norm);
            region.norm = norm;
            region.legibility = region.legibility.max(legibility);
            region.source = ReadSource::Reread;
            region.reads = region.reads.saturating_add(1);
            // A re-read that changed words already read (not only filled
            // gaps) is a disagreement: settle it by consensus.
            let filled_only = {
                let old: Vec<String> = original
                    .norm
                    .lines()
                    .flat_map(|l| l.words.iter().cloned())
                    .filter(|w| w != crate::normalize::ILLEGIBLE)
                    .collect();
                let new: Vec<String> = region
                    .norm
                    .lines()
                    .flat_map(|l| l.words.iter().cloned())
                    .collect();
                let pairs = needleman_wunsch(&old, &new);
                pairs.iter().all(|p| match p {
                    (Some(i), Some(j)) => old[*i] == new[*j],
                    (Some(_), None) => false,
                    _ => true,
                })
            };
            if changed && !filled_only && copts.on_disagreement && !budget_out {
                let mut prior = vec![original.norm.clone()];
                prior.retain(|n| n.word_count() > 0);
                if let Err(e) =
                    consensus_region(caller, page, page_no, region, prior, copts, &mut out.flags)
                        .await
                {
                    budget_out |= refused(&e);
                }
            }
        } else if f.illegible
            && reread_versions
                .iter()
                .any(|n| !same_words(n, &original.norm))
            && copts.on_disagreement
            && !budget_out
        {
            let others = reread_versions.clone();
            if let Err(e) =
                consensus_region(caller, page, page_no, region, others, copts, &mut out.flags).await
            {
                budget_out |= refused(&e);
            }
        }
        // Words that still have no ink under them are dropped, never kept.
        let a = align(page, region, false);
        let still = findings(page, region, &a, opts);
        if !still.inkless.is_empty() {
            drop_words(region, &still.inkless);
            flag(&mut out.flags, PageFlag::UnverifiedText);
        }
        if still.missed {
            let a2 = align(page, region, true);
            let ff = findings(page, region, &a2, opts);
            if ff.missed {
                flag(&mut out.flags, PageFlag::MissedInkUnresolved);
            }
        }
        if region.norm.has_illegible() {
            flag(&mut out.flags, PageFlag::Illegible);
        }
    }
    if !script_disagreements.is_empty() && !budget_out {
        budget_out |= translation_check(
            caller,
            page,
            page_no,
            read,
            script_disagreements,
            layer_script,
            opts,
            &mut out,
        )
        .await;
    }
    read.regions.retain(|r| {
        r.norm.word_count() > 0
            || r.norm
                .blocks
                .iter()
                .any(|b| matches!(b.kind, MdKind::Mark(_)))
            || r.anchor.is_some()
    });

    // Ink outside every region: re-read those crops as new regions.
    let covered: Vec<PixelBox> = read
        .regions
        .iter()
        .map(|r| r.bbox)
        .chain(page.layout.regions.iter().map(|r| r.bbox))
        .chain(page.layout.checkboxes.iter().map(|c| c.bbox))
        .chain(page.layout.grids.iter().map(|g| g.bbox))
        .collect();
    let th = page.layout.text_height.max(1.0);
    let loose = ocr_vision::uncovered_ink(
        &page.components,
        &covered,
        (th * th * 0.5) as u32,
        (th * 0.8) as u32,
    );
    for b in loose
        .into_iter()
        .filter(|b| b.height() as f64 >= 0.5 * th && (b.height() as f64) < 6.0 * th)
        .take(4)
    {
        if budget_out || out.rereads >= opts.max_rereads_per_page {
            flag(&mut out.flags, PageFlag::MissedInkUnresolved);
            break;
        }
        let crop = crop_for(page, &b);
        match reread(caller, page, page_no, crop, geo_lines_in(page, &b).len(), 0).await {
            Ok((norm, legibility, _)) if norm.word_count() > 0 => {
                out.rereads += 1;
                flag(&mut out.flags, PageFlag::RereadUsed);
                let new = RegionRead {
                    id: format!("v{}", out.rereads),
                    anchor: None,
                    kind: "text".into(),
                    bbox: b,
                    norm,
                    legibility,
                    handwriting: false,
                    source: ReadSource::Reread,
                    reads: 1,
                    agreement: Vec::new(),
                    reread_agreement: Vec::new(),
                    stitched: false,
                    extra_anchors: Vec::new(),
                };
                let pos = read
                    .regions
                    .iter()
                    .rposition(|r| r.bbox.y0 <= b.y0)
                    .map(|p| p + 1)
                    .unwrap_or(0);
                read.regions.insert(pos, new);
            }
            Ok(_) => {
                out.rereads += 1;
                flag(&mut out.flags, PageFlag::MissedInkUnresolved);
            }
            Err(e) => {
                budget_out |= refused(&e);
                flag(&mut out.flags, PageFlag::MissedInkUnresolved);
            }
        }
    }
    out
}
