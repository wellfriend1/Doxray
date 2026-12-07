//! The read stage (plan §6.5): region-anchored transcription, tiling with
//! Smith–Waterman stitching, and the parsing of every reply into normalized
//! region reads.
//!
//! The model gets the model image plus the anchor regions (id, kind,
//! image-relative box, measured line count) and returns Page Markdown per
//! region, any regions the geometry missed, the scripts and languages it
//! saw, form key-value pairs and its own legibility per region.
//!
//! Tiling: when the median letter height at the step's model resolution is
//! under `min_text_height_px` (the route step's `tile_min_text_height_px`
//! when it sets one, see [`tiling_for`]), or the page is taller than `max_aspect`
//! widths, the corrected page is cut into overlapping horizontal bands
//! (`ocr_raster::tile_tall`). A region wholly inside a band is read in the
//! band where it sits furthest from the edges; a region no band contains is
//! read clipped in every band it touches and its parts are stitched by
//! Smith–Waterman alignment of their word tokens (line breaks are tokens),
//! so the words of the overlap appear once and none are lost.

use futures_util::future::join_all;
use ocr_core::{BoxN, PixelBox};
use ocr_models::{ModelError, ModelErrorKind, Role, RouteStep, StopKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::calls::{self, CallResult, Caller};
use crate::geom;
use crate::normalize::{self, MdBlock, MdKind, MdLine, Normalized, Zone};
use crate::options::{ConsensusOptions, TilingOptions};
use crate::prepare::{AnchorKind, PreparedPage};
use crate::prompts;
use crate::seqalign;

/// Where a region's current text came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadSource {
    ModelRead,
    Reread,
    Consensus,
}

/// One region's read, in corrected-frame pixels.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RegionRead {
    pub id: String,
    /// Index into the layout's anchor regions; `None` for regions the model added.
    pub anchor: Option<usize>,
    /// The kind the model reported (`text`, `table`, `title`, ...).
    pub kind: String,
    pub bbox: PixelBox,
    pub norm: Normalized,
    pub legibility: f32,
    pub handwriting: bool,
    pub source: ReadSource,
    /// Independent reads behind the text.
    pub reads: u8,
    /// Per line, per word: share of read weight that agreed (empty = one read).
    #[serde(default)]
    pub agreement: Vec<Vec<f32>>,
    /// Per line, per word: a re-read confirmed (1), changed (0) the word; empty = not re-read.
    #[serde(default)]
    pub reread_agreement: Vec<Vec<f32>>,
    /// The region was stitched from tile parts.
    #[serde(default)]
    pub stitched: bool,
    /// Further anchors joined into this region (the rows of one table read
    /// as separate regions).
    #[serde(default)]
    pub extra_anchors: Vec<usize>,
}

impl RegionRead {
    pub fn word_agreement(&self, line: usize, word: usize) -> f32 {
        self.agreement
            .get(line)
            .and_then(|l| l.get(word))
            .copied()
            .unwrap_or(1.0)
    }

    pub fn reread_agreement(&self, line: usize, word: usize) -> Option<f32> {
        self.reread_agreement
            .get(line)
            .and_then(|l| l.get(word))
            .copied()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KvRead {
    pub region: String,
    pub key: String,
    pub value: String,
}

/// The page's read.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PageRead {
    pub regions: Vec<RegionRead>,
    pub languages: Vec<String>,
    pub scripts: Vec<String>,
    pub direction: Option<String>,
    pub key_values: Vec<KvRead>,
    pub tiles: usize,
    /// A tile part could not be aligned to its neighbour.
    pub stitch_failures: usize,
    /// The model stopped early or returned unparseable output.
    pub truncated: bool,
    /// The anchors listed in an image whose reply stopped early or did not
    /// parse: the truncation re-read reads these (and only these) again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub incomplete: Vec<usize>,
    /// Ensemble reads were merged.
    pub consensus: bool,
    /// Some consensus column had no majority.
    pub consensus_disagreement: bool,
    pub table_reshaped: bool,
}

impl PageRead {
    pub fn word_count(&self) -> usize {
        self.regions.iter().map(|r| r.norm.word_count()).sum()
    }
}

/// A band of the corrected page sent as one image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TileBox {
    pub bbox: PixelBox,
}

/// The tiling options a route step reads with: the step's
/// `tile_min_text_height_px` replaces the pipeline default when set (the
/// model image's long edge is the step's `image_long_edge`), so the
/// threshold can be tuned per step and quality tier in the route table.
pub fn tiling_for(tiling: &TilingOptions, step: &RouteStep) -> TilingOptions {
    TilingOptions {
        min_text_height_px: step
            .tile_min_text_height_px
            .unwrap_or(tiling.min_text_height_px),
        ..*tiling
    }
}

/// Tiles for a page (one tile = the whole page).
pub fn plan_tiles(page: &PreparedPage, long_edge: u32, opts: &TilingOptions) -> Vec<PixelBox> {
    let (w, h) = page.frame.corrected;
    let whole = vec![PixelBox {
        x0: 0,
        y0: 0,
        x1: w,
        y1: h,
    }];
    if w == 0 || h == 0 {
        return whole;
    }
    // QF-9607: a book spread is read as its two pages, left then right, each
    // its own image (one page-wide image lost most of the spread's text).
    if let Some(cut) = page.spread_cut
        && cut > 0
        && cut < w
    {
        return vec![
            PixelBox {
                x0: 0,
                y0: 0,
                x1: cut,
                y1: h,
            },
            PixelBox {
                x0: cut,
                y0: 0,
                x1: w,
                y1: h,
            },
        ];
    }
    if !opts.enabled {
        return whole;
    }
    let th = page.layout.text_height.max(1.0);
    // Model images are never larger than the upload (see `model_image`), so
    // the scale a tile can reach is capped at the upload's resolution: a
    // low-resolution upload is not cut into tiles that cannot help.
    let upload = 1.0 / page.scale.max(1) as f64;
    let scale = (long_edge as f64 / w.max(h) as f64).min(upload);
    let target = (opts.min_text_height_px / th).min(upload);
    let small = scale < target * 0.999;
    let tall = h as f64 > opts.max_aspect * w as f64;
    if !small && !tall {
        return whole;
    }
    // The longest source edge a tile may have so letters reach the threshold.
    let max_long = (long_edge as f64 / target).max(w as f64 * 0.5);
    let tile_h = max_long.max(w as f64).min(2.0 * w as f64).min(h as f64);
    if tile_h >= h as f64 {
        return whole;
    }
    let overlap = (opts.overlap * tile_h).max(3.0 * th) / tile_h;
    ocr_raster::tile_tall(w, h, 0.0, tile_h / w as f64, overlap.min(0.5))
        .into_iter()
        .map(|t| PixelBox {
            x0: t.x,
            y0: t.y,
            x1: t.x + t.width,
            y1: t.y + t.height,
        })
        .collect()
}

/// Which anchors each tile reads: whole regions in the tile where they sit
/// furthest from the edges; regions no tile contains are read clipped in
/// every tile they touch.
fn assign(page: &PreparedPage, tiles: &[PixelBox]) -> (Vec<Vec<(usize, bool)>>, Vec<usize>) {
    let mut per_tile: Vec<Vec<(usize, bool)>> = vec![Vec::new(); tiles.len()];
    let mut split = Vec::new();
    for (ri, r) in page.layout.regions.iter().enumerate() {
        let mut best: Option<(usize, i64)> = None;
        for (ti, t) in tiles.iter().enumerate() {
            // Side-by-side tiles (a spread) hold a region only when it is inside them across too.
            if r.bbox.y0 >= t.y0 && r.bbox.y1 <= t.y1 && r.bbox.x0 >= t.x0 && r.bbox.x1 <= t.x1 {
                let margin = (r.bbox.y0 as i64 - t.y0 as i64).min(t.y1 as i64 - r.bbox.y1 as i64);
                if best.is_none_or(|(_, m)| margin > m) {
                    best = Some((ti, margin));
                }
            }
        }
        match best {
            Some((ti, _)) => per_tile[ti].push((ri, false)),
            None => {
                split.push(ri);
                for (ti, t) in tiles.iter().enumerate() {
                    if geom::y_overlap(&r.bbox, t) > 0 && geom::x_overlap(&r.bbox, t) > 0 {
                        per_tile[ti].push((ri, true));
                    }
                }
            }
        }
    }
    (per_tile, split)
}

/// `b` clipped to `tile` (a box outside it collapses onto its edge).
fn clip_to(b: &PixelBox, tile: &PixelBox) -> PixelBox {
    geom::px(
        b.x0.clamp(tile.x0, tile.x1),
        b.y0.clamp(tile.y0, tile.y1),
        b.x1.clamp(tile.x0, tile.x1),
        b.y1.clamp(tile.y0, tile.y1),
    )
}

fn fmt_box(b: &BoxN) -> String {
    format!("{:.3},{:.3},{:.3},{:.3}", b.x0, b.y0, b.x1, b.y1)
}

/// A box in corrected pixels relative to `tile`, as fractions of the tile.
pub fn rel_box(b: &PixelBox, tile: &PixelBox) -> BoxN {
    let (w, h) = (tile.width().max(1) as f32, tile.height().max(1) as f32);
    BoxN::new(
        (b.x0 as f32 - tile.x0 as f32) / w,
        (b.y0 as f32 - tile.y0 as f32) / h,
        (b.x1 as f32 - tile.x0 as f32) / w,
        (b.y1 as f32 - tile.y0 as f32) / h,
    )
}

/// Fractions of `tile` back to corrected pixels.
fn abs(b: &BoxN, tile: &PixelBox) -> PixelBox {
    let (w, h) = (tile.width() as f32, tile.height() as f32);
    geom::px(
        (tile.x0 as f32 + b.x0 * w).floor().max(0.0) as u32,
        (tile.y0 as f32 + b.y0 * h).floor().max(0.0) as u32,
        (tile.x0 as f32 + b.x1 * w).ceil() as u32,
        (tile.y0 as f32 + b.y1 * h).ceil() as u32,
    )
}

/// The trusted user text of a transcription request: page facts and the
/// region list, and the job's sanitized language hints. No page content is
/// ever placed here.
#[allow(clippy::too_many_arguments)]
pub fn transcribe_text(
    page: &PreparedPage,
    page_no: u32,
    total: Option<u32>,
    tile: &PixelBox,
    tile_index: usize,
    tiles: usize,
    regions: &[(usize, bool)],
    language_hints: &[String],
) -> String {
    let mut s = match total {
        Some(t) => format!("Page {page_no} of {t}.\n"),
        None => format!("Page {page_no}.\n"),
    };
    if !language_hints.is_empty() {
        s.push_str(&format!(
            "Language hints from the requester (they may be wrong; copy what is printed and report the languages you see): {}.\n",
            language_hints.join(", ")
        ));
    }
    let full = PixelBox {
        x0: 0,
        y0: 0,
        x1: page.frame.corrected.0,
        y1: page.frame.corrected.1,
    };
    if tiles > 1 || *tile != full {
        s.push_str(&format!(
            "This image is tile {} of {} of the page, covering page box {}.\n",
            tile_index + 1,
            tiles,
            fmt_box(&rel_box(tile, &full))
        ));
    }
    let table = regions
        .iter()
        .any(|(ri, _)| page.layout.regions[*ri].kind == AnchorKind::Table);
    // Full-width tiles only cut vertically; a re-read crop cuts both ways.
    let elsewhere: Vec<usize> = (0..page.layout.regions.len())
        .filter(|ri| {
            !regions.iter().any(|(r, _)| r == ri)
                && geom::y_overlap(&page.layout.regions[*ri].bbox, tile) > 0
                && geom::x_overlap(&page.layout.regions[*ri].bbox, tile) > 0
        })
        .collect();
    s.push_str(&format!(
        "Likely table: {}.\n",
        if table { "yes" } else { "no" }
    ));
    s.push_str("Regions found by image geometry (id, kind, box x0,y0,x1,y1 as fractions of this image, measured text lines):\n");
    for &(ri, clipped) in regions {
        let r = &page.layout.regions[ri];
        let b = clip_to(&r.bbox, tile);
        let lines = r
            .lines
            .iter()
            .filter(|l| l.bbox.y0 >= tile.y0 && l.bbox.y1 <= tile.y1)
            .count();
        s.push_str(&format!(
            "{} {} {} lines={}{}\n",
            r.id,
            r.kind.as_str(),
            fmt_box(&rel_box(&b, tile)),
            lines,
            if clipped {
                " clipped (transcribe only the lines fully inside this image)"
            } else {
                ""
            }
        ));
    }
    if !elsewhere.is_empty() {
        s.push_str("Regions read from another image (do not transcribe them and do not add their text as new regions):\n");
        for ri in elsewhere {
            let r = &page.layout.regions[ri];
            let b = clip_to(&r.bbox, tile);
            s.push_str(&format!(
                "{} {} {} read-elsewhere\n",
                r.id,
                r.kind.as_str(),
                fmt_box(&rel_box(&b, tile))
            ));
        }
    }
    s.push_str("Return one entry per listed region, in this order.");
    s
}

fn str_at<'v>(v: &'v Value, k: &str) -> &'v str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn box_at(v: &Value) -> Option<BoxN> {
    let a = v.get("box")?.as_array()?;
    if a.len() != 4 {
        return None;
    }
    let f: Vec<f32> = a
        .iter()
        .map(|x| x.as_f64().map(|x| x as f32))
        .collect::<Option<_>>()?;
    let b = BoxN::new(f[0], f[1], f[2], f[3]);
    (b.width() > 0.0 && b.height() > 0.0).then_some(b)
}

/// One parsed transcription of one tile.
#[derive(Clone, Debug, Default)]
pub struct TileReply {
    /// (anchor index or None, id, kind, corrected box, normalized, legibility, handwriting)
    pub regions: Vec<RegionRead>,
    pub languages: Vec<String>,
    pub scripts: Vec<String>,
    pub direction: Option<String>,
    pub key_values: Vec<KvRead>,
    pub table_reshaped: bool,
}

/// Parses a transcription reply for `tile` (whose listed anchors are
/// `listed`). Listed anchors the reply omits come back empty, so verification
/// sees their ink as missed.
pub fn parse_transcribe(
    page: &PreparedPage,
    tile: &PixelBox,
    tile_index: usize,
    listed: &[(usize, bool)],
    v: &Value,
) -> TileReply {
    let mut out = TileReply::default();
    let mut seen = vec![false; listed.len()];
    let strings = |k: &str| -> Vec<String> {
        v.get(k)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    out.languages = strings("languages");
    out.scripts = strings("scripts");
    out.direction = v
        .get("direction")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let mut new_ids = 0usize;
    let mut renamed: Vec<(String, String)> = Vec::new();
    for r in v
        .get("regions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let id = str_at(r, "id").to_owned();
        let is_new = r.get("new").and_then(Value::as_bool).unwrap_or(false);
        let listed_at = (!is_new)
            .then(|| {
                listed
                    .iter()
                    .position(|(ri, _)| page.layout.regions[*ri].id == id)
            })
            .flatten();
        let mut norm = normalize::normalize(str_at(r, "markdown"));
        // Box comments are fractions of the image the model saw; keep them
        // as fractions of the corrected page.
        for b in &mut norm.blocks {
            if let Some(h) = b.box_hint {
                b.box_hint = Some(page.frame.to_n(&abs(&h, tile)));
            }
        }
        out.table_reshaped |= norm.table_reshaped;
        let legibility = r
            .get("legibility")
            .and_then(Value::as_f64)
            .unwrap_or(1.0)
            .clamp(0.0, 1.0) as f32;
        let handwriting = r
            .get("handwriting")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let kind = str_at(r, "kind").to_owned();
        match listed_at {
            Some(k) if !seen[k] => {
                seen[k] = true;
                let ri = listed[k].0;
                out.regions.push(RegionRead {
                    id: page.layout.regions[ri].id.clone(),
                    anchor: Some(ri),
                    kind,
                    bbox: page.layout.regions[ri].bbox,
                    norm,
                    legibility,
                    handwriting,
                    source: ReadSource::ModelRead,
                    reads: 1,
                    agreement: Vec::new(),
                    reread_agreement: Vec::new(),
                    stitched: false,
                    extra_anchors: Vec::new(),
                });
            }
            Some(_) => {}
            None => {
                let Some(b) = box_at(r) else { continue };
                // Text inside a measured region belongs to that region (read
                // here or in another tile): a new region is only for ink the
                // geometry did not find.
                let (cx, cy) = geom::center(&abs(&b, tile));
                if page
                    .layout
                    .regions
                    .iter()
                    .any(|a| geom::contains_point(&a.bbox, cx, cy))
                {
                    continue;
                }
                if norm.word_count() == 0
                    && !norm
                        .blocks
                        .iter()
                        .any(|b| matches!(b.kind, MdKind::Mark(_)))
                {
                    continue;
                }
                new_ids += 1;
                let new_id = format!("t{}x{}", tile_index + 1, new_ids);
                renamed.push((id, new_id.clone()));
                out.regions.push(RegionRead {
                    id: new_id,
                    anchor: None,
                    kind,
                    bbox: abs(&b, tile),
                    norm,
                    legibility,
                    handwriting,
                    source: ReadSource::ModelRead,
                    reads: 1,
                    agreement: Vec::new(),
                    reread_agreement: Vec::new(),
                    stitched: false,
                    extra_anchors: Vec::new(),
                });
            }
        }
    }
    for (k, (ri, _)) in listed.iter().enumerate() {
        if !seen[k] {
            let a = &page.layout.regions[*ri];
            out.regions.push(RegionRead {
                id: a.id.clone(),
                anchor: Some(*ri),
                kind: "text".into(),
                bbox: a.bbox,
                norm: Normalized::default(),
                legibility: 1.0,
                handwriting: false,
                source: ReadSource::ModelRead,
                reads: 1,
                agreement: Vec::new(),
                reread_agreement: Vec::new(),
                stitched: false,
                extra_anchors: Vec::new(),
            });
        }
    }
    for kv in v
        .get("key_values")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let region = str_at(kv, "region").to_owned();
        let region = renamed
            .iter()
            .find(|(o, _)| *o == region)
            .map(|(_, n)| n.clone())
            .unwrap_or(region);
        let (key, value) = (
            str_at(kv, "key").trim().to_owned(),
            str_at(kv, "value").trim().to_owned(),
        );
        if !key.is_empty() {
            out.key_values.push(KvRead { region, key, value });
        }
    }
    out
}

/// Stitches the clipped reads of one region, top to bottom. The overlap is
/// found line by line ([`seqalign::overlap_cut_by`]); two lines match when
/// the Needleman–Wunsch alignment of their word tokens agrees, so a word
/// misread in one tile still lets the lines pair, while look-alike lines
/// (the same item at another price) do not.
fn stitch(parts: &[Normalized]) -> (Normalized, bool) {
    let parts: Vec<(Normalized, bool)> = parts.iter().map(|p| (p.clone(), false)).collect();
    stitch_parts(&parts)
}

/// [`stitch`] where a part marked `true` was cut from the one before it at
/// a line gap: it follows without overlap, so it is appended, not aligned.
/// Parts that all join at gaps keep their blocks (a table cut between rows
/// is one table again).
fn stitch_parts(parts: &[(Normalized, bool)]) -> (Normalized, bool) {
    if parts.len() > 1 && parts[1..].iter().all(|(_, gap)| *gap) {
        return (join_at_gaps(parts.iter().map(|(p, _)| p)), true);
    }
    let mut acc: Vec<MdLine> = Vec::new();
    let mut ok = true;
    for (p, gap) in parts {
        let next: Vec<MdLine> = p.lines().cloned().collect();
        if acc.is_empty() {
            acc = next;
            continue;
        }
        if next.is_empty() {
            continue;
        }
        if *gap {
            acc.extend(next);
            continue;
        }
        match seqalign::overlap_cut_by(&acc, &next, |x, y| seqalign::similarity(&x.words, &y.words))
        {
            Some((keep, skip, _)) => {
                acc.truncate(keep);
                acc.extend(next.into_iter().skip(skip));
            }
            None => {
                ok = false;
                acc.extend(next);
            }
        }
    }
    let lines = acc;
    let all_tables = parts
        .iter()
        .filter(|(p, _)| !p.blocks.is_empty())
        .all(|(p, _)| p.blocks.iter().all(|b| b.kind == MdKind::Table));
    let kind = if all_tables && lines.iter().all(|l| !l.cells.is_empty()) {
        MdKind::Table
    } else {
        MdKind::Paragraph
    };
    let table = (kind == MdKind::Table).then(|| {
        let rows: Vec<Vec<String>> = lines
            .iter()
            .map(|l| {
                l.cells
                    .iter()
                    .map(|&(a, b)| l.words[a..b].join(" "))
                    .collect()
            })
            .collect();
        let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
        let header_rows = parts
            .iter()
            .find_map(|(p, _)| {
                p.blocks
                    .first()
                    .and_then(|b| b.table.as_ref())
                    .map(|t| t.header_rows)
            })
            .unwrap_or(0);
        normalize::MdTable {
            rows,
            header_rows,
            cols,
        }
    });
    let norm = Normalized {
        blocks: vec![MdBlock {
            kind,
            zone: Zone::Body,
            lines,
            label: None,
            box_hint: None,
            table,
        }],
        languages: Vec::new(),
        table_reshaped: parts.iter().any(|(p, _)| p.table_reshaped),
        stripped: parts.iter().any(|(p, _)| p.stripped),
    };
    (norm, ok)
}

/// Parts cut at line gaps, in order: their blocks one after another, a
/// table continued across a cut (same column count) joined into one.
fn join_at_gaps<'a>(parts: impl Iterator<Item = &'a Normalized>) -> Normalized {
    let mut out = Normalized::default();
    for p in parts {
        for l in &p.languages {
            if !out.languages.contains(l) {
                out.languages.push(l.clone());
            }
        }
        out.table_reshaped |= p.table_reshaped;
        out.stripped |= p.stripped;
        for (k, b) in p.blocks.iter().enumerate() {
            if k == 0
                && let Some(prev) = out.blocks.last_mut()
                && prev.kind == MdKind::Table
                && b.kind == MdKind::Table
                && let (Some(pt), Some(bt)) = (prev.table.as_mut(), b.table.as_ref())
                && pt.cols == bt.cols
            {
                // Every row is kept: a continuation has no header of its
                // own, so a first row marked as one is a data row.
                pt.rows.extend(bt.rows.iter().cloned());
                prev.lines.extend(b.lines.iter().cloned());
                continue;
            }
            out.blocks.push(b.clone());
        }
    }
    out
}

/// Merges per-tile replies into the page read.
fn merge_tiles(
    page: &PreparedPage,
    replies: Vec<TileReply>,
    split: &[usize],
    tiles: usize,
) -> PageRead {
    let mut read = PageRead {
        tiles,
        ..PageRead::default()
    };
    let mut by_anchor: Vec<Option<RegionRead>> = vec![None; page.layout.regions.len()];
    let mut split_parts: Vec<Vec<RegionRead>> = vec![Vec::new(); page.layout.regions.len()];
    let mut extra: Vec<RegionRead> = Vec::new();
    for reply in replies {
        for l in reply.languages {
            if !read.languages.contains(&l) {
                read.languages.push(l);
            }
        }
        for s in reply.scripts {
            if !read.scripts.contains(&s) {
                read.scripts.push(s);
            }
        }
        if read.direction.is_none() {
            read.direction = reply.direction;
        }
        read.table_reshaped |= reply.table_reshaped;
        for kv in reply.key_values {
            if !read.key_values.contains(&kv) {
                read.key_values.push(kv);
            }
        }
        for r in reply.regions {
            match r.anchor {
                Some(ri) if split.contains(&ri) => split_parts[ri].push(r),
                Some(ri) => by_anchor[ri] = Some(r),
                None => extra.push(r),
            }
        }
    }
    for &ri in split {
        let parts = std::mem::take(&mut split_parts[ri]);
        if parts.is_empty() {
            continue;
        }
        let norms: Vec<Normalized> = parts.iter().map(|p| p.norm.clone()).collect();
        // QF-9607: a spread's two pages share no lines: the left part is followed by the right one.
        let (norm, ok) = if page.spread_cut.is_some() {
            (join_at_gaps(norms.iter()), true)
        } else {
            stitch(&norms)
        };
        if !ok {
            read.stitch_failures += 1;
        }
        let first = &parts[0];
        by_anchor[ri] = Some(RegionRead {
            norm,
            legibility: parts.iter().map(|p| p.legibility).fold(1.0, f32::min),
            handwriting: parts.iter().any(|p| p.handwriting),
            stitched: true,
            ..first.clone()
        });
    }
    read.regions = by_anchor.into_iter().flatten().collect();
    // Regions the model added go after the anchor they follow on the page.
    for e in extra {
        let pos = read
            .regions
            .iter()
            .rposition(|r| {
                r.bbox.y0 <= e.bbox.y0
                    || (geom::y_overlap(&r.bbox, &e.bbox) > 0 && r.bbox.x0 <= e.bbox.x0)
            })
            .map(|p| p + 1)
            .unwrap_or(0);
        read.regions.insert(pos, e);
    }
    read
}

/// Why a transcription pass produced no read.
#[derive(Clone, Debug)]
pub enum ReadFailure {
    /// The model declined to read the page.
    Refused,
    Model(ModelError),
}

impl From<ModelError> for ReadFailure {
    fn from(e: ModelError) -> Self {
        ReadFailure::Model(e)
    }
}

impl ReadFailure {
    /// Whether the next step of the cascade may succeed where this one failed.
    pub fn escalates(&self) -> bool {
        match self {
            ReadFailure::Refused => true,
            ReadFailure::Model(e) => matches!(
                e.kind,
                ModelErrorKind::InvalidOutput
                    | ModelErrorKind::SchemaMismatch
                    | ModelErrorKind::CircuitOpen
                    | ModelErrorKind::Server
                    | ModelErrorKind::Overloaded
                    | ModelErrorKind::Timeout
                    | ModelErrorKind::Network
                    | ModelErrorKind::RateLimited
                    | ModelErrorKind::TooLarge
            ),
        }
    }
}

type Booking = (Option<(prompts::Prompt, u64)>, Option<ModelError>);

/// One image of a transcription pass: a box of the corrected page and the
/// anchors listed for it (`true`: clipped to the box, its parts stitched).
#[derive(Clone, Debug, PartialEq)]
pub struct ReadUnit {
    /// The part of the page this image is cut from (a tile, or a part of
    /// one cut at a line gap); crops are made relative to it, so the same
    /// listing always gets the same image.
    pub tile: PixelBox,
    pub bbox: PixelBox,
    pub listed: Vec<(usize, bool)>,
    /// The clipped anchors' part in this image starts at a line gap below
    /// their part in the previous image: the parts join without overlap.
    pub after_gap: bool,
}

impl ReadUnit {
    /// The same image with the same listing is the same request.
    fn same_request(&self, other: &ReadUnit) -> bool {
        self.tile == other.tile && self.bbox == other.bbox && self.listed == other.listed
    }
}

/// What one image of a pass came back with.
enum UnitOutcome {
    /// The parsed reply; `complete` is false when the model stopped early or
    /// the reply did not parse (its listed anchors then read empty).
    Read {
        reply: TileReply,
        complete: bool,
    },
    Failed(ReadFailure),
}

/// Reads `units` with `role` at `step`, concurrently. New regions the model
/// adds are numbered from `id_base`, so a later pass never reuses an id.
#[allow(clippy::too_many_arguments)]
async fn read_units(
    caller: &Caller<'_>,
    page: &PreparedPage,
    page_no: u32,
    total: Option<u32>,
    role: Role,
    step: &RouteStep,
    units: &[ReadUnit],
    id_base: usize,
    no_cache: bool,
) -> (Vec<UnitOutcome>, Option<String>, Vec<Booking>) {
    let full = PixelBox {
        x0: 0,
        y0: 0,
        x1: page.frame.corrected.0,
        y1: page.frame.corrected.1,
    };
    let n_units = units.len();
    let futures = units.iter().enumerate().map(|(ui, unit)| async move {
        let text = transcribe_text(
            page,
            page_no,
            total,
            &unit.bbox,
            ui,
            n_units,
            &unit.listed,
            &caller.language_hints,
        );
        let crop = (unit.bbox != full).then_some(unit.bbox);
        caller
            .run_step(role, step, |step, prompt| {
                let (img, _) = page
                    .model_image(crop, step.image_long_edge, 1.0)
                    .map_err(|e| ModelError::config(e.to_string()))?;
                let mut req = calls::request(role, prompt)
                    .text(text)
                    .image(img)
                    .with_schema("transcription", prompts::transcribe_schema());
                req.cache.response_cache = !no_cache;
                Ok(req)
            })
            .await
    });
    let results = join_all(futures).await;
    let mut bookings = Vec::new();
    let mut outcomes = Vec::new();
    let mut model_key = None;
    for (ui, (res, booked)) in results.into_iter().enumerate() {
        match res {
            Ok(CallResult {
                stop: StopKind::Refused,
                ..
            }) => {
                bookings.push((booked, None));
                outcomes.push(UnitOutcome::Failed(ReadFailure::Refused));
            }
            Ok(CallResult {
                json,
                stop,
                model_key: mk,
                ..
            }) => {
                model_key = Some(mk);
                let complete = stop == StopKind::Complete && json.is_some();
                let reply = parse_transcribe(
                    page,
                    &units[ui].bbox,
                    id_base + ui,
                    &units[ui].listed,
                    json.as_ref().unwrap_or(&Value::Null),
                );
                bookings.push((booked, None));
                outcomes.push(UnitOutcome::Read { reply, complete });
            }
            Err(e) => {
                bookings.push((booked, Some(e.clone())));
                outcomes.push(UnitOutcome::Failed(ReadFailure::Model(e)));
            }
        }
    }
    (outcomes, model_key, bookings)
}

/// Runs a transcription pass with `role` (transcribe or consensus_read)
/// at `step`, tiling as needed.
#[allow(clippy::too_many_arguments)]
async fn pass_with_step(
    caller: &Caller<'_>,
    page: &PreparedPage,
    page_no: u32,
    total: Option<u32>,
    role: Role,
    step: &RouteStep,
    tiling: &TilingOptions,
    no_cache: bool,
) -> (Result<(PageRead, String), ReadFailure>, Vec<Booking>) {
    let tiles = plan_tiles(page, step.image_long_edge, &tiling_for(tiling, step));
    let (assignment, split) = assign(page, &tiles);
    let units: Vec<ReadUnit> = tiles
        .iter()
        .zip(assignment)
        .map(|(t, listed)| ReadUnit {
            tile: *t,
            bbox: *t,
            listed,
            after_gap: false,
        })
        .collect();
    let (outcomes, model_key, bookings) = read_units(
        caller, page, page_no, total, role, step, &units, 0, no_cache,
    )
    .await;
    let mut replies = Vec::new();
    let mut incomplete: Vec<usize> = Vec::new();
    let mut failure: Option<ReadFailure> = None;
    for (unit, outcome) in units.iter().zip(outcomes) {
        match outcome {
            UnitOutcome::Read { reply, complete } => {
                if !complete {
                    for &(a, _) in &unit.listed {
                        if !incomplete.contains(&a) {
                            incomplete.push(a);
                        }
                    }
                }
                replies.push(reply);
            }
            UnitOutcome::Failed(f) => {
                failure.get_or_insert(f);
            }
        }
    }
    if let Some(f) = failure {
        return (Err(f), bookings);
    }
    incomplete.sort_unstable();
    let mut read = merge_tiles(page, replies, &split, tiles.len());
    read.truncated = !incomplete.is_empty();
    read.incomplete = incomplete;
    let model_key = model_key.unwrap_or_else(|| step.model.to_string());
    (Ok((read, model_key)), bookings)
}

/// Output of one transcription pass (one model, every tile).
pub struct Pass {
    pub read: PageRead,
    pub model_key: String,
    pub has_next: bool,
    pub escalation: usize,
}

/// One transcription pass through the cascade at `escalation`.
#[allow(clippy::too_many_arguments)]
pub async fn transcribe(
    caller: &mut Caller<'_>,
    page: &PreparedPage,
    page_no: u32,
    total: Option<u32>,
    role: Role,
    escalation: usize,
    tiling: &TilingOptions,
    no_cache: bool,
) -> Result<Pass, ReadFailure> {
    let (step, has_next) = caller.step(role, escalation)?;
    let (res, bookings) =
        pass_with_step(caller, page, page_no, total, role, &step, tiling, no_cache).await;
    for (b, e) in bookings {
        caller.book(role, b, e.as_ref());
    }
    if escalation > 0 {
        caller.stats.escalations += 1;
    }
    let (read, model_key) = res?;
    Ok(Pass {
        read,
        model_key,
        has_next,
        escalation,
    })
}

/// The first read of a page: one transcription, escalating along the chain
/// when the model refuses or fails; on an ensemble consensus route (quality
/// tier `high`) every member reads and the reads are merged.
pub async fn first_read(
    caller: &mut Caller<'_>,
    page: &PreparedPage,
    page_no: u32,
    total: Option<u32>,
    tiling: &TilingOptions,
    consensus: &ConsensusOptions,
    high_tier: bool,
) -> Result<Pass, ReadFailure> {
    if high_tier && let Some(steps) = caller.ensemble_steps(Role::ConsensusRead)? {
        let runs = join_all(steps.iter().map(|s| {
            pass_with_step(
                caller,
                page,
                page_no,
                total,
                Role::ConsensusRead,
                s,
                tiling,
                false,
            )
        }))
        .await;
        let mut reads: Vec<(PageRead, String)> = Vec::new();
        let mut last_err = None;
        for (res, bookings) in runs {
            for (b, e) in bookings {
                caller.book(Role::ConsensusRead, b, e.as_ref());
            }
            match res {
                Ok(r) => reads.push(r),
                Err(e) => last_err = Some(e),
            }
        }
        if reads.is_empty() {
            return Err(last_err
                .unwrap_or_else(|| ReadFailure::Model(ModelError::config("empty ensemble"))));
        }
        let key = reads[0].1.clone();
        let merged = crate::consensus::merge_page_reads(reads, consensus);
        return Ok(Pass {
            read: merged,
            model_key: key,
            has_next: false,
            escalation: 0,
        });
    }
    let mut escalation = 0;
    loop {
        match transcribe(
            caller,
            page,
            page_no,
            total,
            Role::Transcribe,
            escalation,
            tiling,
            false,
        )
        .await
        {
            Ok(p) => return Ok(p),
            Err(f) => {
                let (_, has_next) = caller.step(Role::Transcribe, escalation)?;
                if has_next && f.escalates() {
                    escalation += 1;
                    continue;
                }
                return Err(f);
            }
        }
    }
}

/// Rounds of the truncation re-read: each reads what is still missing,
/// in images no earlier request used.
const COMPLETION_ROUNDS: usize = 3;
/// How often one image may be halved when its request was already made.
const MAX_SPLIT_DEPTH: usize = 3;
/// A region is short when it reads no word while its lines measure some,
/// or has at least this many measured words and reads fewer than the
/// page's minimum share of them.
const MIN_REGION_WORDS: usize = 3;

/// What [`complete`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Completion {
    /// A re-read replaced or added a region's read.
    pub improved: bool,
    /// The re-reads went one step up the chain.
    pub escalated: bool,
    /// A region whose image stopped early is still unread.
    pub unresolved: bool,
    /// The job's cost guard refused a call.
    pub budget_out: bool,
}

/// Measured words of an anchor (its geometric lines).
fn measured_words(page: &PreparedPage, a: usize) -> usize {
    page.layout.regions[a]
        .lines
        .iter()
        .map(|l| l.words.len())
        .sum()
}

/// The groups of anchors to read again: per region read, its anchors when
/// an image listing one of them stopped early, or when it reads clearly
/// fewer words than its lines measure; anchors no region read covers at
/// all. With none found and `fallback`, every anchor with words (the page
/// as a whole is short).
fn completion_targets(
    page: &PreparedPage,
    read: &PageRead,
    ratio: f64,
    fallback: bool,
) -> Vec<Vec<usize>> {
    let mut groups = Vec::new();
    let mut covered = vec![false; page.layout.regions.len()];
    for r in &read.regions {
        let Some(a) = r.anchor else { continue };
        let anchors: Vec<usize> = std::iter::once(a)
            .chain(r.extra_anchors.iter().copied())
            .filter(|&a| a < covered.len())
            .collect();
        for &a in &anchors {
            covered[a] = true;
        }
        let measured: usize = anchors.iter().map(|&a| measured_words(page, a)).sum();
        let cut = anchors.iter().any(|a| read.incomplete.contains(a));
        let words = r.norm.word_count();
        let short = (measured >= MIN_REGION_WORDS && (words as f64) < ratio * measured as f64)
            || (measured > 0 && words == 0);
        if cut || short {
            groups.push(anchors);
        }
    }
    for (a, seen) in covered.iter().enumerate() {
        if !seen && (read.incomplete.contains(&a) || measured_words(page, a) > 0) {
            groups.push(vec![a]);
        }
    }
    if groups.is_empty() && fallback {
        groups = (0..page.layout.regions.len())
            .filter(|&a| measured_words(page, a) > 0)
            .map(|a| vec![a])
            .collect();
    }
    groups
}

/// The part of `tile` around the listed anchors (their boxes inside the
/// tile, padded by two letter heights).
fn crop_around(page: &PreparedPage, tile: &PixelBox, listed: &[(usize, bool)]) -> PixelBox {
    let pad = (page.layout.text_height * 2.0).max(4.0) as u32;
    let union = listed
        .iter()
        .map(|&(a, _)| clip_to(&page.layout.regions[a].bbox, tile))
        .reduce(|a, b| a.union(&b))
        .unwrap_or(*tile);
    clip_to(
        &geom::px(
            union.x0.saturating_sub(pad),
            union.y0.saturating_sub(pad),
            union.x1.saturating_add(pad),
            union.y1.saturating_add(pad),
        ),
        tile,
    )
}

/// Halves a unit: its anchors into two groups of about equal measured
/// words, or a single anchor at the line gap nearest its middle (both
/// halves list it clipped). Nothing when it cannot be cut (one line).
fn split_unit(page: &PreparedPage, unit: &ReadUnit) -> Vec<ReadUnit> {
    let inside = |a: usize| -> Vec<&crate::prepare::GeoLine> {
        page.layout.regions[a]
            .lines
            .iter()
            .filter(|l| l.bbox.y0 >= unit.bbox.y0 && l.bbox.y1 <= unit.bbox.y1)
            .collect()
    };
    if unit.listed.len() >= 2 {
        let words: Vec<usize> = unit
            .listed
            .iter()
            .map(|&(a, _)| inside(a).iter().map(|l| l.words.len()).sum::<usize>())
            .collect();
        let total: usize = words.iter().sum();
        let mut acc = 0usize;
        let k = (1..unit.listed.len())
            .min_by_key(|&k| {
                acc = words[..k].iter().sum();
                (2 * acc).abs_diff(total)
            })
            .unwrap_or(1);
        return [&unit.listed[..k], &unit.listed[k..]]
            .into_iter()
            .map(|g| ReadUnit {
                tile: unit.tile,
                bbox: crop_around(page, &unit.tile, g),
                listed: g.to_vec(),
                after_gap: unit.after_gap,
            })
            .collect();
    }
    let Some(&(a, _)) = unit.listed.first() else {
        return Vec::new();
    };
    let mut lines = inside(a);
    lines.sort_by_key(|l| l.bbox.y0);
    let total: usize = lines.iter().map(|l| l.words.len()).sum();
    let mut best: Option<(usize, u32)> = None;
    let (mut above, mut bottom) = (0usize, 0u32);
    for k in 1..lines.len() {
        above += lines[k - 1].words.len();
        bottom = bottom.max(lines[k - 1].bbox.y1);
        if bottom >= lines[k].bbox.y0 {
            continue;
        }
        let cut = (bottom + lines[k].bbox.y0).div_ceil(2);
        let off = (2 * above).abs_diff(total);
        if best.is_none_or(|(o, _)| off < o) {
            best = Some((off, cut));
        }
    }
    let Some((_, cut)) = best else {
        return Vec::new();
    };
    let top = PixelBox {
        y1: cut,
        ..unit.tile
    };
    let low = PixelBox {
        y0: cut,
        ..unit.tile
    };
    let listed = vec![(a, true)];
    vec![
        ReadUnit {
            tile: top,
            bbox: crop_around(page, &top, &listed),
            listed: listed.clone(),
            after_gap: unit.after_gap,
        },
        ReadUnit {
            tile: low,
            bbox: crop_around(page, &low, &listed),
            listed,
            after_gap: true,
        },
    ]
}

/// Plans `unit` for a round: kept as is when it is new or its complete
/// reply can be reused, halved (recursively) when the same request was
/// already made, dropped when it cannot be halved further.
fn plan_unit(
    page: &PreparedPage,
    unit: ReadUnit,
    sent: &[ReadUnit],
    done: &[(ReadUnit, TileReply)],
    depth: usize,
    out: &mut Vec<ReadUnit>,
) {
    let reusable = done.iter().any(|(u, _)| u.same_request(&unit));
    if reusable || !sent.iter().any(|u| u.same_request(&unit)) {
        out.push(unit);
        return;
    }
    if depth >= MAX_SPLIT_DEPTH {
        return;
    }
    for piece in split_unit(page, &unit) {
        plan_unit(page, piece, sent, done, depth + 1, out);
    }
}

/// Applies a round's replies: each target group whose anchors were all
/// read completely, and read to more words than before, replaces its old
/// read; regions the model added outside every region are added. Returns
/// whether anything changed, and the anchors that now have a complete read
/// (replaced or confirmed).
fn apply_round(
    read: &mut PageRead,
    groups: &[Vec<usize>],
    planned: &[ReadUnit],
    done: &[(ReadUnit, TileReply)],
) -> (bool, Vec<usize>) {
    let reply_of = |u: &ReadUnit| done.iter().find(|(d, _)| d.same_request(u)).map(|(_, r)| r);
    let mut changed = false;
    let mut replaced_ids: Vec<String> = Vec::new();
    let mut new_ids: Vec<String> = Vec::new();
    let mut resolved: Vec<usize> = Vec::new();
    for group in groups {
        let mut fresh: Vec<RegionRead> = Vec::new();
        let mut whole = true;
        for &a in group {
            let mut parts: Vec<(&RegionRead, bool)> = Vec::new();
            for u in planned
                .iter()
                .filter(|u| u.listed.iter().any(|(x, _)| *x == a))
            {
                match reply_of(u).and_then(|r| r.regions.iter().find(|r| r.anchor == Some(a))) {
                    Some(r) => parts.push((r, u.after_gap)),
                    None => whole = false,
                }
            }
            if parts.is_empty() || !whole {
                whole = false;
                break;
            }
            let clipped = planned
                .iter()
                .any(|u| u.listed.iter().any(|&(x, c)| x == a && c));
            if parts.len() == 1 && !clipped {
                fresh.push(parts[0].0.clone());
            } else {
                let norms: Vec<(Normalized, bool)> =
                    parts.iter().map(|(r, g)| (r.norm.clone(), *g)).collect();
                let (norm, _) = stitch_parts(&norms);
                fresh.push(RegionRead {
                    norm,
                    legibility: parts.iter().map(|(p, _)| p.legibility).fold(1.0, f32::min),
                    handwriting: parts.iter().any(|(p, _)| p.handwriting),
                    stitched: true,
                    ..parts[0].0.clone()
                });
            }
        }
        if !whole {
            continue;
        }
        resolved.extend(group.iter().copied());
        let at = read
            .regions
            .iter()
            .position(|r| r.anchor.is_some_and(|x| group.contains(&x)));
        let old_words = at.map_or(0, |i| read.regions[i].norm.word_count());
        let new_words: usize = fresh.iter().map(|r| r.norm.word_count()).sum();
        if new_words <= old_words {
            continue;
        }
        let at = match at {
            Some(i) => {
                let old = read.regions.remove(i);
                replaced_ids.push(old.id);
                i
            }
            None => read
                .regions
                .iter()
                .position(|r| r.anchor.is_some_and(|x| x > group[0]))
                .unwrap_or(read.regions.len()),
        };
        for (k, r) in fresh.into_iter().enumerate() {
            replaced_ids.push(r.id.clone());
            new_ids.push(r.id.clone());
            read.regions.insert(at + k, r);
        }
        changed = true;
    }
    // Regions the model added, from every complete reply of the round.
    for reply in planned.iter().filter_map(reply_of) {
        for e in reply.regions.iter().filter(|r| r.anchor.is_none()) {
            let (cx, cy) = geom::center(&e.bbox);
            if read
                .regions
                .iter()
                .any(|r| r.id == e.id || geom::contains_point(&r.bbox, cx, cy))
            {
                continue;
            }
            let pos = read
                .regions
                .iter()
                .rposition(|r| {
                    r.bbox.y0 <= e.bbox.y0
                        || (geom::y_overlap(&r.bbox, &e.bbox) > 0 && r.bbox.x0 <= e.bbox.x0)
                })
                .map(|p| p + 1)
                .unwrap_or(0);
            new_ids.push(e.id.clone());
            read.regions.insert(pos, e.clone());
            changed = true;
        }
    }
    if !changed {
        return (false, resolved);
    }
    read.key_values
        .retain(|kv| !replaced_ids.contains(&kv.region));
    for reply in planned.iter().filter_map(reply_of) {
        for kv in &reply.key_values {
            if new_ids.contains(&kv.region) && !read.key_values.contains(kv) {
                read.key_values.push(kv.clone());
            }
        }
        for l in &reply.languages {
            if !read.languages.contains(l) {
                read.languages.push(l.clone());
            }
        }
        for sc in &reply.scripts {
            if !read.scripts.contains(sc) {
                read.scripts.push(sc.clone());
            }
        }
        read.table_reshaped |= reply.table_reshaped;
    }
    (true, resolved)
}

/// The truncation re-read (plan §6.6, length vs ink density). Only the
/// regions that are missing are read again: those listed in an image that
/// stopped early, and regions reading clearly fewer words than measured.
/// They go one step up the chain when that step differs; otherwise (no
/// next step, or an identical one) an identical request would only stop
/// early again, so an image whose request was already made is halved (its
/// regions into two groups, or one region at a line gap) instead. Up to
/// [`COMPLETION_ROUNDS`] rounds, while a round has a new request to make; a
/// region is replaced only by a complete read with more words.
#[allow(clippy::too_many_arguments)]
pub async fn complete(
    caller: &mut Caller<'_>,
    page: &PreparedPage,
    page_no: u32,
    total: Option<u32>,
    read: &mut PageRead,
    escalation: usize,
    has_next: bool,
    tiling: &TilingOptions,
    min_word_ratio: f64,
) -> Completion {
    let role = Role::Transcribe;
    let mut out = Completion::default();
    let Ok((first, _)) = caller.step(role, escalation) else {
        out.unresolved = true;
        return out;
    };
    let mut step = first.clone();
    if has_next
        && let Ok((next, _)) = caller.step(role, escalation + 1)
        && next != first
    {
        step = next;
        out.escalated = true;
    }
    let tiles = plan_tiles(page, step.image_long_edge, &tiling_for(tiling, &step));
    let (assignment, _) = assign(page, &tiles);
    // Requests already made at this step: the first read's images.
    let mut sent: Vec<ReadUnit> = Vec::new();
    if !out.escalated && !read.consensus {
        sent.extend(tiles.iter().zip(&assignment).map(|(t, l)| ReadUnit {
            tile: *t,
            bbox: *t,
            listed: l.clone(),
            after_gap: false,
        }));
    }
    let mut done: Vec<(ReadUnit, TileReply)> = Vec::new();
    let mut id_base = 1000;
    if out.escalated {
        caller.stats.escalations += 1;
    }
    // Anchors with a complete re-read are final: a later round does not
    // read them again.
    let mut settled: Vec<usize> = Vec::new();
    for round in 0..COMPLETION_ROUNDS {
        let mut groups = completion_targets(page, read, min_word_ratio, round == 0);
        groups.retain(|g| !g.iter().all(|a| settled.contains(a)));
        if groups.is_empty() {
            break;
        }
        let targets: Vec<usize> = groups.iter().flatten().copied().collect();
        let mut planned = Vec::new();
        for (tile, listing) in tiles.iter().zip(&assignment) {
            let listed: Vec<(usize, bool)> = listing
                .iter()
                .filter(|(a, _)| targets.contains(a))
                .copied()
                .collect();
            if listed.is_empty() {
                continue;
            }
            let bbox = if listed.len() == listing.len() {
                *tile
            } else {
                crop_around(page, tile, &listed)
            };
            let unit = ReadUnit {
                tile: *tile,
                bbox,
                listed,
                after_gap: false,
            };
            plan_unit(page, unit, &sent, &done, 0, &mut planned);
        }
        let to_send: Vec<ReadUnit> = planned
            .iter()
            .filter(|u| !done.iter().any(|(d, _)| d.same_request(u)))
            .cloned()
            .collect();
        if to_send.is_empty() {
            break;
        }
        let (outcomes, _, bookings) = read_units(
            caller, page, page_no, total, role, &step, &to_send, id_base, false,
        )
        .await;
        id_base += to_send.len();
        for (b, e) in bookings {
            out.budget_out |= e
                .as_ref()
                .is_some_and(|e| e.kind == ModelErrorKind::BudgetExceeded);
            caller.book(role, b, e.as_ref());
        }
        for (unit, outcome) in to_send.into_iter().zip(outcomes) {
            if let UnitOutcome::Read {
                reply,
                complete: true,
            } = outcome
            {
                done.push((unit.clone(), reply));
            }
            sent.push(unit);
        }
        let (progress, resolved) = apply_round(read, &groups, &planned, &done);
        read.incomplete.retain(|a| !resolved.contains(a));
        settled.extend(resolved);
        read.truncated = !read.incomplete.is_empty();
        out.improved |= progress;
        if out.budget_out {
            break;
        }
    }
    out.unresolved = !read.incomplete.is_empty();
    out
}

/// Joins consecutive regions that each hold only pipe-table rows with the
/// same column count (a borderless table whose rows the geometry found as
/// separate regions) into one table region.
pub fn join_table_rows(read: &mut PageRead) {
    let only_table = |r: &RegionRead| -> Option<usize> {
        match r.norm.blocks.as_slice() {
            [b] if b.kind == MdKind::Table => b.table.as_ref().map(|t| t.cols),
            _ => None,
        }
    };
    let mut out: Vec<RegionRead> = Vec::with_capacity(read.regions.len());
    for r in std::mem::take(&mut read.regions) {
        if let (Some(prev), Some(cols)) = (out.last_mut(), only_table(&r))
            && only_table(prev) == Some(cols)
            && r.anchor.is_some()
            && prev.anchor.is_some()
        {
            let (pb, rb) = (&mut prev.norm.blocks[0], &r.norm.blocks[0]);
            let (pt, rt) = (
                pb.table.as_mut().expect("table"),
                rb.table.as_ref().expect("table"),
            );
            pt.rows.extend(rt.rows.iter().cloned());
            pb.lines.extend(rb.lines.iter().cloned());
            prev.bbox = prev.bbox.union(&r.bbox);
            prev.extra_anchors.push(r.anchor.expect("anchor"));
            prev.extra_anchors.extend(r.extra_anchors.iter().copied());
            prev.legibility = prev.legibility.min(r.legibility);
            prev.agreement.clear();
            prev.reread_agreement.clear();
            continue;
        }
        out.push(r);
    }
    read.regions = out;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn norm(text: &str) -> Normalized {
        normalize::normalize(text)
    }

    #[test]
    fn stitch_keeps_overlap_words_once_and_line_structure() {
        let a = norm("Coffee 3.50\nBagel 2.25\nJuice 4.00\nMuffin 2.75");
        let b = norm("Juice 4.00\nMuffin 2.75\nTea 1.80\nTotal 14.30");
        let (s, ok) = stitch(&[a, b]);
        assert!(ok);
        let lines: Vec<String> = s.lines().map(MdLine::text).collect();
        assert_eq!(
            lines,
            vec![
                "Coffee 3.50",
                "Bagel 2.25",
                "Juice 4.00",
                "Muffin 2.75",
                "Tea 1.80",
                "Total 14.30"
            ]
        );
    }

    #[test]
    fn stitch_survives_a_misread_cut_line() {
        let a = norm("one two three\nfour five six\nseven elght");
        let b = norm("four five six\nseven eight nine\nten eleven");
        let (s, ok) = stitch(&[a, b]);
        assert!(ok);
        let text: Vec<String> = s.lines().map(MdLine::text).collect();
        assert_eq!(
            text.join(" | "),
            "one two three | four five six | seven eight nine | ten eleven"
        );
    }

    #[test]
    fn parts_cut_at_line_gaps_join_without_alignment_and_keep_one_table() {
        let top = norm("# Prices\n\n| Item | Price |\n|---|---|\n| Tea | 1.80 |\n| Tea | 1.80 |");
        // The lower part of a table repeats a row the upper part ends with
        // (the same item twice): cut at a gap, nothing is aligned away.
        let low = norm("| Tea | 1.80 |\n|---|---|\n| Cake | 3.10 |");
        let (s, ok) = stitch_parts(&[(top, false), (low, true)]);
        assert!(ok);
        let kinds: Vec<MdKind> = s.blocks.iter().map(|b| b.kind).collect();
        assert_eq!(kinds, vec![MdKind::Heading(1), MdKind::Table]);
        let rows = &s.blocks[1].table.as_ref().unwrap().rows;
        assert_eq!(
            rows.iter().map(|r| r.join("|")).collect::<Vec<_>>(),
            vec![
                "Item|Price",
                "Tea|1.80",
                "Tea|1.80",
                "Tea|1.80",
                "Cake|3.10"
            ]
        );
    }

    #[test]
    fn a_single_region_is_halved_at_the_line_gap_nearest_its_middle() {
        use ocr_eval::synth::{FontLibrary, Layout, SynthScript, SynthSpec, generate};
        let page = generate(
            &SynthSpec {
                seed: 640,
                layout: Layout::SingleColumn,
                script: SynthScript::Latin,
                dpi: 200.0,
                degradations: vec![],
            },
            &FontLibrary::load_default(),
        )
        .unwrap();
        let prepared = crate::prepare::prepare(&page.image, &Default::default());
        let (a, region) = prepared
            .layout
            .regions
            .iter()
            .enumerate()
            .max_by_key(|(_, r)| r.lines.len())
            .unwrap();
        assert!(region.lines.len() >= 3);
        let tile = PixelBox {
            x0: 0,
            y0: 0,
            x1: prepared.frame.corrected.0,
            y1: prepared.frame.corrected.1,
        };
        let listed = vec![(a, false)];
        let unit = ReadUnit {
            tile,
            bbox: crop_around(&prepared, &tile, &listed),
            listed,
            after_gap: false,
        };
        let halves = split_unit(&prepared, &unit);
        assert_eq!(halves.len(), 2);
        assert_eq!(
            halves.iter().map(|h| h.after_gap).collect::<Vec<_>>(),
            vec![false, true]
        );
        assert!(halves.iter().all(|h| h.listed == vec![(a, true)]));
        assert!(halves[0].bbox.y1 <= halves[1].bbox.y0);
        // Every line lies wholly inside exactly one half, and both halves
        // hold some.
        let inside = |h: &ReadUnit, l: &crate::prepare::GeoLine| {
            l.bbox.y0 >= h.bbox.y0 && l.bbox.y1 <= h.bbox.y1
        };
        for l in &region.lines {
            assert_eq!(
                halves.iter().filter(|h| inside(h, l)).count(),
                1,
                "{:?}",
                l.bbox
            );
        }
        assert!(
            halves
                .iter()
                .all(|h| region.lines.iter().any(|l| inside(h, l)))
        );
        // The same request is never planned twice: halving is deterministic,
        // and a half already asked is halved again rather than repeated.
        assert_eq!(split_unit(&prepared, &unit), halves);
        let mut planned = Vec::new();
        plan_unit(
            &prepared,
            unit.clone(),
            &[unit.clone(), halves[0].clone()],
            &[],
            0,
            &mut planned,
        );
        assert!(
            !planned
                .iter()
                .any(|p| p.same_request(&unit) || p.same_request(&halves[0]))
        );
        assert!(planned.iter().any(|p| p.same_request(&halves[1])));
    }

    #[test]
    fn stitch_does_not_lock_onto_look_alike_lines() {
        // Items repeat every 12 lines at other prices: a shift of 36 lines
        // matches most words but no whole line.
        let lines: Vec<String> = (0..120)
            .map(|i| {
                format!(
                    "Item{} {} x {}.{:02}",
                    i % 12,
                    1 + i % 4,
                    2 + (i * 37) % 19,
                    (i * 53) % 100
                )
            })
            .collect();
        let part = |a: usize, b: usize| norm(&lines[a..b].join("\n"));
        let (n, ok) = stitch(&[part(0, 46), part(39, 86), part(79, 120)]);
        assert!(ok);
        assert_eq!(n.lines().map(MdLine::text).collect::<Vec<_>>(), lines);
    }
}
