//! CPU stages for a page with pixels: raster (decode the reference image),
//! preprocess (perspective, orientation, deskew, with the map back to the
//! original recorded) and layout (ocr-vision regions, lines, words,
//! checkboxes and ruling grids), plus the anchor regions the read is
//! anchored to.
//!
//! Anchor regions are ocr-vision's XY-cut regions with two adjustments the
//! read needs: single-line regions on one baseline (a form label and its
//! value, the cells of a borderless table row) become one row region unless
//! a column gutter separates them, and regions are put in reading order by a
//! recursive cut at the widest whitespace gap (column gutters weigh more),
//! so multi-column pages read column by column.

use image::GrayImage;
use image::imageops::FilterType;
use ocr_core::{OcrError, OcrErrorCode, OcrResult, PixelBox, Projective};
use ocr_models::{ImageMediaType, ImagePart};
use ocr_vision::{
    AnalyzeOptions, Binary, Components, Gray, InkMap, PreprocessOptions, RegionKind, Segment,
    analyze_page, check_blank, find_grids, preprocess,
};
use serde::{Deserialize, Serialize};

use crate::geom::{self, Frame};
use crate::options::{PreprocessSettings, ScriptHint};

/// Decodes a page image (PNG, JPEG, ...) to greyscale.
pub fn decode_gray(bytes: &[u8]) -> OcrResult<Gray> {
    let rgb = ocr_raster::decode_first_frame(bytes)?;
    let g = ocr_raster::to_gray(&rgb);
    let (w, h) = g.dimensions();
    Gray::from_raw(w, h, g.into_raw())
        .ok_or_else(|| OcrError::new(OcrErrorCode::InternalError, "image size"))
}

/// A text line found in the ink, with its word boxes (corrected pixels).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GeoLine {
    pub bbox: PixelBox,
    pub words: Vec<PixelBox>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnchorKind {
    Text,
    /// Inside a grid of ruling lines.
    Table,
    Figure,
    /// In the outer margin band (running headers, footers, page numbers).
    Margin,
}

impl AnchorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            AnchorKind::Text => "text",
            AnchorKind::Table => "table",
            AnchorKind::Figure => "figure",
            AnchorKind::Margin => "margin",
        }
    }
}

/// A region the read is anchored to, in reading order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AnchorRegion {
    /// `r1`, `r2`, ... in reading order.
    pub id: String,
    pub kind: AnchorKind,
    pub bbox: PixelBox,
    pub lines: Vec<GeoLine>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheckboxGeom {
    pub bbox: PixelBox,
    pub selected: bool,
    pub confidence: f32,
}

/// A ruled grid with the positions of its lines.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GridGeom {
    pub bbox: PixelBox,
    /// Horizontal rule segments inside the grid.
    pub h_segments: Vec<PixelBox>,
    /// Vertical rule segments inside the grid.
    pub v_segments: Vec<PixelBox>,
}

/// Everything the layout stage measured (corrected frame, pixels).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PageLayout {
    pub width: u32,
    pub height: u32,
    pub text_height: f64,
    pub regions: Vec<AnchorRegion>,
    pub checkboxes: Vec<CheckboxGeom>,
    pub grids: Vec<GridGeom>,
    pub word_count: usize,
}

impl PageLayout {
    pub fn region(&self, id: &str) -> Option<&AnchorRegion> {
        self.regions.iter().find(|r| r.id == id)
    }
}

/// The preprocessed page and its measured geometry.
pub struct PreparedPage {
    pub frame: Frame,
    pub rotation: u16,
    /// How sure the measured orientation is (0..=1); 1 when it was given.
    pub orientation_confidence: f64,
    /// What the geometry measured (its cues), when orientation was measured.
    pub orientation: Option<ocr_vision::Orientation>,
    /// The upscale the page was analysed at (1 = none; the corrected frame
    /// is that many times the upload's resolution).
    pub scale: u32,
    pub skew_degrees: f64,
    pub perspective: bool,
    pub corrected: Gray,
    /// Ink without ruling lines (word evidence).
    pub ink_binary: Binary,
    pub ink: InkMap,
    pub components: Components,
    pub layout: PageLayout,
    /// QF-9607: where a book spread's fold is on the corrected page (its two
    /// pages are read as two images, left then right), when it is one.
    pub spread_cut: Option<u32>,
}

impl PreparedPage {
    /// SHA-256 over the corrected pixels and the layout: keys the read.
    pub fn content_hash(&self) -> String {
        let mut bytes = Vec::with_capacity(self.corrected.data.len() + 1024);
        bytes.extend_from_slice(&self.corrected.width.to_be_bytes());
        bytes.extend_from_slice(&self.corrected.height.to_be_bytes());
        bytes.extend_from_slice(&self.corrected.data);
        bytes.extend_from_slice(&serde_json::to_vec(&self.layout).unwrap_or_default());
        bytes.extend_from_slice(&serde_json::to_vec(&self.frame).unwrap_or_default());
        ocr_core::sha256_hex(&bytes)
    }

    /// The whole page or a crop of it (corrected frame), downscaled to fit
    /// `long_edge` and never enlarged beyond `max_scale` times the upload's
    /// resolution (a page analysed on an upscale is not sent enlarged: the
    /// upscale adds no detail, only image tokens), as a JPEG model image.
    /// Returns the image and the scale applied to the corrected frame.
    pub fn model_image(
        &self,
        crop: Option<PixelBox>,
        long_edge: u32,
        max_scale: f64,
    ) -> OcrResult<(ImagePart, f64)> {
        let b = crop.unwrap_or(PixelBox {
            x0: 0,
            y0: 0,
            x1: self.corrected.width,
            y1: self.corrected.height,
        });
        let sub = self.corrected.crop(b);
        model_jpeg(&sub, long_edge, max_scale / self.scale.max(1) as f64)
    }
}

/// Encodes a greyscale image as a model JPEG within `long_edge` pixels.
pub fn model_jpeg(img: &Gray, long_edge: u32, max_scale: f64) -> OcrResult<(ImagePart, f64)> {
    let long = img.width.max(img.height).max(1) as f64;
    let scale = (long_edge as f64 / long).min(max_scale);
    let (w, h) = (
        ((img.width as f64 * scale).round() as u32).max(1),
        ((img.height as f64 * scale).round() as u32).max(1),
    );
    let src = GrayImage::from_raw(img.width, img.height, img.data.clone())
        .ok_or_else(|| OcrError::new(OcrErrorCode::InternalError, "crop size"))?;
    let resized = if (w, h) == (img.width, img.height) {
        src
    } else {
        image::imageops::resize(&src, w, h, FilterType::Lanczos3)
    };
    let bytes = ocr_raster::encode_jpeg_gray(&resized, ocr_raster::MODEL_JPEG_QUALITY)?;
    Ok((ImagePart::new(ImageMediaType::Jpeg, bytes, w, h), scale))
}

/// Runs preprocess and layout on a decoded reference image.
pub fn prepare(gray: &Gray, settings: &PreprocessSettings) -> PreparedPage {
    prepare_rotated(gray, settings, None)
}

/// [`prepare`] with a confirmed quarter turn instead of the measured one.
pub fn prepare_rotated(
    gray: &Gray,
    settings: &PreprocessSettings,
    rotation: Option<u16>,
) -> PreparedPage {
    let opts = PreprocessOptions {
        perspective: settings.perspective,
        orientation: settings.orientation,
        deskew: settings.deskew,
        rotation,
        updown_hint: settings.script.updown(),
        ..PreprocessOptions::default()
    };
    let pre = preprocess(gray, &opts);
    let orientation_confidence = match (rotation, &pre.orientation) {
        (Some(_), _) => 1.0,
        (None, Some(o)) => o.confidence,
        (None, None) => 1.0,
    };
    let h = pre.to_original;
    let frame = Frame {
        corrected: (pre.image.width, pre.image.height),
        original: (gray.width, gray.height),
        to_original: Projective { m: h.m },
    };
    let analysis = analyze_page(&pre.image, &AnalyzeOptions::default());
    let ink_binary = analysis.ruling.remove_from(&analysis.binary);
    let ink = InkMap::new(&ink_binary);
    let th = analysis.text_height.max(1.0);
    let grids = find_grids(&analysis.ruling, (th / 2.0).round() as u32 + 2)
        .into_iter()
        .map(|g| {
            let inside = |s: &&Segment| {
                geom::overlap(&s.bbox, &geom::pad(&g.bbox, 2, u32::MAX, u32::MAX)) > 0
            };
            GridGeom {
                bbox: g.bbox,
                h_segments: analysis
                    .ruling
                    .horizontal
                    .iter()
                    .filter(inside)
                    .map(|s| s.bbox)
                    .collect(),
                v_segments: analysis
                    .ruling
                    .vertical
                    .iter()
                    .filter(inside)
                    .map(|s| s.bbox)
                    .collect(),
            }
        })
        .collect();
    let checkboxes = analysis
        .checkboxes
        .iter()
        .map(|c| CheckboxGeom {
            bbox: c.bbox,
            selected: c.selected,
            confidence: c.confidence as f32,
        })
        .collect();
    let regions = anchor_regions(&analysis, th);
    let layout = PageLayout {
        width: analysis.width,
        height: analysis.height,
        text_height: analysis.text_height,
        word_count: analysis.words.len(),
        regions,
        checkboxes,
        grids,
    };
    // QF-9607: the fold is found on the page as uploaded (one deskew for the
    // whole spread leaves one page leaning) and carried into the corrected frame.
    let spread_cut = if pre.rotation % 360 == 0 {
        crate::photo_lines::fold_cut(gray).map(|x| corrected_x(&frame, f64::from(x)))
    } else {
        crate::photo_lines::fold_cut(&pre.image)
    };
    PreparedPage {
        frame,
        rotation: pre.rotation,
        orientation_confidence,
        orientation: pre.orientation,
        scale: pre.scale,
        skew_degrees: pre.skew_degrees,
        perspective: pre.perspective_quad.is_some(),
        corrected: pre.image,
        ink_binary,
        ink,
        components: analysis.components,
        layout,
        spread_cut,
    }
}

/// The corrected-frame column whose middle maps to the original column `x`
/// (the map back is monotone across the page).
fn corrected_x(frame: &Frame, x: f64) -> u32 {
    let (w, h) = frame.corrected;
    let mid = f64::from(h) / 2.0;
    let (mut lo, mut hi) = (0.0f64, f64::from(w));
    for _ in 0..40 {
        let m = (lo + hi) / 2.0;
        if frame.to_original.apply(m, mid).0 < x {
            lo = m;
        } else {
            hi = m;
        }
    }
    (lo.round() as u32).min(w)
}

/// Whether the model should confirm which way up the page is: orientation
/// is on, the measured confidence is under the setting's threshold (or the
/// letters alone decided it), it is not [`upright_by_agreeing_cues`], and
/// the page is not blank: three words, [`lies_on_its_side`], or any ink
/// that [`check_blank`] (triage's own test) does not call blank.
pub fn orientation_unsure(page: &PreparedPage, settings: &PreprocessSettings) -> bool {
    settings.orientation
        && settings.confirm_orientation_below > 0.0
        && (page.orientation_confidence < settings.confirm_orientation_below
            || decided_by_letters_alone(page, settings))
        && !upright_by_agreeing_cues(page, settings)
        && (page.layout.word_count >= 3 || lies_on_its_side(page) || !blank(page))
}

/// [`check_blank`] on the prepared page. A page under three words that the
/// geometry cannot orient (no line axis found, no letter measured, a note
/// of two lines blurred at 50 dpi, a word list lying on its side whose
/// columns read as two tall words) used to be read as it lay, never asked:
/// 19 page turns on the synthetic sets, every one wrong. Only blank pages
/// stay unasked; the pipeline's triage returns those before the question,
/// and this check (run only for an unsure page under three words) keeps
/// the rule whole for every other caller.
fn blank(page: &PreparedPage) -> bool {
    check_blank(&page.corrected).blank
}

/// The measured answer rests on the rising and dropping letters alone: no
/// headlines decided it, the baseline punctuation does not confirm it (at
/// least four marks, at least 0.6 net on its side, as `updown_decision`
/// counts a confirmation) and no two cues corroborate it, on a page
/// without a script hint. Lowercase Cyrillic turned upside down rises
/// like Latin, so such an answer is as likely to be upside-down Cyrillic
/// as upright Latin however confident the letters are: plain lowercase
/// Russian, Ukrainian and Serbian word lists with no punctuation were
/// read the wrong way up (or turned upside down when upright) at up to
/// 1.00 without asking. A hint naming only Latin-script languages rules
/// that out; a Cyrillic hint reads the letters the right way round.
pub fn decided_by_letters_alone(page: &PreparedPage, settings: &PreprocessSettings) -> bool {
    let Some(o) = page.orientation else {
        return false;
    };
    let e = &o.updown;
    let headline = e.headline_lines >= 2.0 && e.headline_share >= 0.5;
    let side = if o.updown_score >= 0.0 { 1.0 } else { -1.0 };
    let punctuation = e.punct_count >= 4.0 && e.punct_score * side >= 0.6;
    settings.script.is_auto() && !headline && !punctuation && !o.corroborated
}

/// Text lines the geometry found running across the page as it will be
/// read (on a clear axis, with letters measured along them) while the turn
/// was too unsure to apply. Such a page reads as a few tall "words" (a
/// short note lying on its side), so the word count alone would read it
/// sideways without asking. On the synthetic sets (Latin, Cyrillic,
/// Devanagari, Arabic; 200, 100 and 50 dpi; each page turned four ways)
/// this adds the question to 20 sideways pages under three words, every
/// one of them otherwise read wrong, and to no other page.
pub fn lies_on_its_side(page: &PreparedPage) -> bool {
    let Some(o) = page.orientation else {
        return false;
    };
    o.rotation % 180 != page.rotation % 180
        && axis_clarity(&o) >= 0.5
        && (o.updown.ink_weight > 0.0 || o.updown.glyph_count > 0.0)
}

/// QF-9605: the clarity of the measured line axis above which a quarter turn
/// that would stand the lines on end is refused, whoever proposes it.
pub const TURN_GUARD_AXIS_CLARITY: f64 = 0.5;

/// Whether turning by `turn` would put the text lines on the other axis than
/// the one the geometry measured, on a clear axis. `measured` is the turn the
/// geometry measured (its axis: 0/180 lines across, 90/270 lines down).
pub fn turn_crosses_clear_axis(measured: u16, clarity: f64, turn: u16) -> bool {
    turn % 180 != measured % 180 && clarity >= TURN_GUARD_AXIS_CLARITY
}

/// QF-9605: a model's answer to "which way up" that would stand the measured
/// text lines on end. On 2026-12-07 an upright exam-paper photo (lines across,
/// 11 degrees of tilt) was turned 270 degrees on the model's answer and read
/// sideways (10-18 words of a full page). Horizontal scripts only (Auto or
/// Latin); vertical writing keeps the model's answer.
pub fn turn_against_clear_axis(
    page: &PreparedPage,
    settings: &PreprocessSettings,
    turn: u16,
) -> bool {
    let Some(o) = page.orientation else {
        return false;
    };
    matches!(settings.script, ScriptHint::Auto | ScriptHint::Latin)
        && turn_crosses_clear_axis(o.rotation, axis_clarity(&o), turn)
}

/// How much sharper the line profile is across the measured line axis than
/// across the other one (0..=1).
fn axis_clarity(o: &ocr_vision::Orientation) -> f64 {
    let (hi, lo) = if o.rotation.is_multiple_of(180) {
        (o.horizontal_peak, o.vertical_peak)
    } else {
        (o.vertical_peak, o.horizontal_peak)
    };
    if hi > 0.0 { (hi - lo) / hi } else { 0.0 }
}

/// A page the geometry found upright, and kept upright, on two independent
/// cues that agree with margin, measured at the upload's resolution or
/// twice it: the rising and dropping letters (ink above the x-height core
/// at least 0.3 over below it, at least 30 glyphs at least 0.3 net
/// rising) and the punctuation on the baseline (at least 8 marks, at least
/// 0.3 net at the bottom), on a clear line axis (the across-lines peak at
/// least twice the other) without headline lines. Such a page is unsure
/// only because its sample is small (a short invoice), and the model's
/// answer cannot change it.
///
/// Measured with the `ocr-pipeline` example `orientation_cues` on the
/// golden example, the 200, 100 and 50 dpi synthetic sets and the Cyrillic
/// sets (`ocr-eval synth --scripts ru,uk,sr`: pure Russian prose, mixed
/// Ukrainian and Serbian, long and short pages, in Liberation, DejaVu and
/// FreeSerif), every page turned 0, 90, 180 and 270 degrees: no page the
/// rule skips was wrong. Left out on purpose, because the sets show no
/// margin there: pages upscaled 3x or more (punctuation blurs away, and a
/// pure Russian page read upside down on a 3x upscale scores 0.79 before
/// the low-resolution cap), pages whose punctuation disagrees with the
/// letters (lowercase Cyrillic read upside down rises like Latin: its
/// letters alone point the wrong way with full confidence at every
/// resolution, and only its baseline punctuation tells), short pages
/// with fewer marks or glyphs (one stray mark would decide them), turned
/// pages (they keep the model's check before the page is read on its
/// side) and pages with a script hint.
pub fn upright_by_agreeing_cues(page: &PreparedPage, settings: &PreprocessSettings) -> bool {
    let Some(o) = page.orientation else {
        return false;
    };
    let e = &o.updown;
    let axis = o.rotation.is_multiple_of(180) && axis_clarity(&o) >= 0.5;
    matches!(settings.script, ScriptHint::Auto | ScriptHint::Latin)
        && page.rotation == 0
        && o.rotation == 0
        && page.scale <= 2
        && axis
        && e.ink_weight > 0.0
        && e.ink_score >= 0.3
        && e.glyph_count >= 30.0
        && e.glyph_score >= 0.3
        && e.punct_count >= 8.0
        && e.punct_score >= 0.3
        && e.dominated_share <= 0.2
        && e.headline_lines < 2.0
}

struct Proto {
    kind: AnchorKind,
    bbox: PixelBox,
    lines: Vec<GeoLine>,
}

fn anchor_regions(a: &ocr_vision::PageAnalysis, th: f64) -> Vec<AnchorRegion> {
    let mut protos: Vec<Proto> = Vec::new();
    for r in &a.regions {
        let lines: Vec<GeoLine> = a
            .lines
            .iter()
            .enumerate()
            .filter(|(_, l)| l.region == r.id)
            .map(|(li, l)| GeoLine {
                bbox: l.line.bbox,
                words: a
                    .words
                    .iter()
                    .filter(|w| w.line == li as u32)
                    .map(|w| w.bbox)
                    .collect(),
            })
            .collect();
        let kind = match r.kind {
            RegionKind::Text => AnchorKind::Text,
            RegionKind::TableCandidate => AnchorKind::Table,
            RegionKind::Figure => AnchorKind::Figure,
            RegionKind::Margin => AnchorKind::Margin,
        };
        if kind != AnchorKind::Figure && lines.is_empty() {
            continue;
        }
        let lines = merge_mark_lines(lines, th);
        protos.push(Proto {
            kind,
            bbox: r.bbox,
            lines,
        });
    }
    let protos = merge_rows(protos, th);
    let order = reading_order(&protos.iter().map(|p| p.bbox).collect::<Vec<_>>(), th);
    order
        .into_iter()
        .enumerate()
        .map(|(i, k)| {
            let p = &protos[k];
            AnchorRegion {
                id: format!("r{}", i + 1),
                kind: p.kind,
                bbox: p.bbox,
                lines: p.lines.clone(),
            }
        })
        .collect()
}

/// Folds bands made only of small marks (i-dots, accents, Arabic dots and
/// diacritics above a large title) into the text line they sit on
/// (architecture §19.3: small blobs join the nearest word before matching).
pub fn merge_mark_lines(mut lines: Vec<GeoLine>, th: f64) -> Vec<GeoLine> {
    let gap = |a: &PixelBox, b: &PixelBox| -> f64 {
        if a.y1 <= b.y0 {
            (b.y0 - a.y1) as f64
        } else if b.y1 <= a.y0 {
            (a.y0 - b.y1) as f64
        } else {
            0.0
        }
    };
    // A band is marks when it is short in absolute terms or next to a line
    // more than three times taller (dots over a large title).
    let pair = |lines: &[GeoLine]| -> Option<(usize, usize)> {
        let mut best: Option<(usize, usize, f64)> = None;
        for i in 0..lines.len() {
            let hi = lines[i].bbox.height() as f64;
            for j in 0..lines.len() {
                let hj = lines[j].bbox.height() as f64;
                if i == j || hj <= hi || geom::x_overlap(&lines[i].bbox, &lines[j].bbox) == 0 {
                    continue;
                }
                let g = gap(&lines[i].bbox, &lines[j].bbox);
                let marks = hi < 0.45 * th || hi < 0.3 * hj;
                if marks && g <= 0.6 * th.max(hi) && best.is_none_or(|b| g < b.2) {
                    best = Some((i, j, g));
                }
            }
        }
        best.map(|b| (b.0, b.1))
    };
    while let Some((i, j)) = pair(&lines) {
        let marks = lines.remove(i);
        let j = if j > i { j - 1 } else { j };
        let t = &mut lines[j];
        t.bbox = t.bbox.union(&marks.bbox);
        for m in marks.words {
            let near = t
                .words
                .iter()
                .enumerate()
                .map(|(k, w)| {
                    (
                        k,
                        if geom::x_overlap(w, &m) > 0 {
                            0
                        } else {
                            w.x0.saturating_sub(m.x1).max(m.x0.saturating_sub(w.x1))
                        },
                    )
                })
                .min_by_key(|x| x.1);
            match near {
                Some((k, d)) if (d as f64) <= 0.5 * th => t.words[k] = t.words[k].union(&m),
                _ => {
                    t.words.push(m);
                    t.words.sort_by_key(|w| (w.x0, w.y0));
                }
            }
        }
    }
    lines
}

/// Joins single-line text regions that share a baseline into one row region,
/// unless a column gutter of multi-line regions separates them.
fn merge_rows(protos: Vec<Proto>, th: f64) -> Vec<Proto> {
    let n = protos.len();
    let single =
        |p: &Proto| matches!(p.kind, AnchorKind::Text | AnchorKind::Margin) && p.lines.len() == 1;
    let multi: Vec<PixelBox> = protos
        .iter()
        .filter(|p| p.kind == AnchorKind::Text && p.lines.len() >= 2)
        .map(|p| p.bbox)
        .collect();
    let column_of = |b: &PixelBox| -> Vec<usize> {
        multi
            .iter()
            .enumerate()
            .filter(|(_, m)| geom::x_overlap(m, b) as f64 >= 0.5 * b.width().max(1) as f64)
            .map(|(i, _)| i)
            .collect()
    };
    let separated = |a: &PixelBox, b: &PixelBox| {
        let (ca, cb) = (column_of(a), column_of(b));
        ca.iter().any(|&i| {
            cb.iter()
                .any(|&j| i != j && geom::x_overlap(&multi[i], &multi[j]) == 0)
        })
    };
    let mut parent: Vec<usize> = (0..n).collect();
    fn root(p: &mut [usize], mut x: usize) -> usize {
        while p[x] != x {
            p[x] = p[p[x]];
            x = p[x];
        }
        x
    }
    for i in 0..n {
        if !single(&protos[i]) {
            continue;
        }
        for j in i + 1..n {
            if !single(&protos[j]) {
                continue;
            }
            let (a, b) = (&protos[i].lines[0].bbox, &protos[j].lines[0].bbox);
            let min_h = a.height().min(b.height()).max(1) as f64;
            let (ca, cb) = (geom::center(a).1, geom::center(b).1);
            let same_band = geom::y_overlap(a, b) as f64 >= 0.6 * min_h
                && (ca - cb).abs() <= 0.5 * min_h.max(th * 0.5);
            if same_band && geom::x_overlap(a, b) == 0 && !separated(a, b) {
                let (ri, rj) = (root(&mut parent, i), root(&mut parent, j));
                if ri != rj {
                    parent[rj.max(ri)] = rj.min(ri);
                }
            }
        }
    }
    let mut groups: Vec<(usize, Vec<usize>)> = Vec::new();
    for i in 0..n {
        let r = root(&mut parent, i);
        match groups.iter_mut().find(|(k, _)| *k == r) {
            Some((_, v)) => v.push(i),
            None => groups.push((r, vec![i])),
        }
    }
    let mut protos: Vec<Option<Proto>> = protos.into_iter().map(Some).collect();
    groups
        .into_iter()
        .map(|(_, members)| {
            if members.len() == 1 {
                return protos[members[0]].take().expect("each region once");
            }
            let parts: Vec<Proto> = members
                .iter()
                .map(|&m| protos[m].take().expect("each region once"))
                .collect();
            let kind = if parts.iter().all(|p| p.kind == AnchorKind::Margin) {
                AnchorKind::Margin
            } else {
                AnchorKind::Text
            };
            let bbox = geom::union_all(parts.iter().map(|p| &p.bbox)).expect("non-empty");
            let line_box =
                geom::union_all(parts.iter().map(|p| &p.lines[0].bbox)).expect("non-empty");
            let mut words: Vec<PixelBox> = parts
                .iter()
                .flat_map(|p| p.lines[0].words.iter().copied())
                .collect();
            words.sort_by_key(|w| (w.x0, w.y0));
            Proto {
                kind,
                bbox,
                lines: vec![GeoLine {
                    bbox: line_box,
                    words,
                }],
            }
        })
        .collect()
}

/// Reading order by recursive cuts at the widest whitespace gap between
/// region boxes. Vertical gaps (column gutters) weigh 1.25 times
/// horizontal ones. Without a gap the boxes go top to bottom, left to right.
pub fn reading_order(boxes: &[PixelBox], th: f64) -> Vec<usize> {
    let mut out = Vec::with_capacity(boxes.len());
    let idx: Vec<usize> = (0..boxes.len()).collect();
    cut(boxes, idx, th, &mut out);
    out
}

fn largest_gap(intervals: &mut [(i64, i64)]) -> Option<(i64, i64)> {
    intervals.sort_unstable();
    let mut best: Option<(i64, i64)> = None;
    let mut end = intervals.first()?.1;
    for &(s, e) in intervals.iter().skip(1) {
        if s > end && best.is_none_or(|(a, b)| s - end > b - a) {
            best = Some((end, s));
        }
        end = end.max(e);
    }
    best
}

fn cut(boxes: &[PixelBox], idx: Vec<usize>, th: f64, out: &mut Vec<usize>) {
    if idx.len() <= 1 {
        out.extend(idx);
        return;
    }
    let shrink = (0.3 * th).round() as i64;
    let mut ys: Vec<(i64, i64)> = idx
        .iter()
        .map(|&i| (boxes[i].y0 as i64, boxes[i].y1 as i64))
        .collect();
    let mut xs: Vec<(i64, i64)> = idx
        .iter()
        .map(|&i| {
            let (a, b) = (boxes[i].x0 as i64 + shrink, boxes[i].x1 as i64 - shrink);
            if a < b {
                (a, b)
            } else {
                (boxes[i].x0 as i64, boxes[i].x1 as i64)
            }
        })
        .collect();
    let hg = largest_gap(&mut ys);
    let vg = largest_gap(&mut xs);
    let hs = hg.map(|(a, b)| (b - a) as f64).unwrap_or(-1.0);
    let vs = vg.map(|(a, b)| (b - a) as f64 * 1.25).unwrap_or(-1.0);
    if hs < 0.0 && vs < 0.0 {
        let mut idx = idx;
        idx.sort_by_key(|&i| (boxes[i].y0, boxes[i].x0));
        out.extend(idx);
        return;
    }
    let (first, second): (Vec<usize>, Vec<usize>) = if vs > hs {
        let (a, b) = vg.expect("vertical gap");
        let mid = (a + b) as f64 / 2.0;
        idx.into_iter()
            .partition(|&i| (boxes[i].x0 as f64 + boxes[i].x1 as f64) / 2.0 < mid)
    } else {
        let (a, b) = hg.expect("horizontal gap");
        let mid = (a + b) as f64 / 2.0;
        idx.into_iter()
            .partition(|&i| (boxes[i].y0 as f64 + boxes[i].y1 as f64) / 2.0 < mid)
    };
    if first.is_empty() || second.is_empty() {
        let mut all: Vec<usize> = first.into_iter().chain(second).collect();
        all.sort_by_key(|&i| (boxes[i].y0, boxes[i].x0));
        out.extend(all);
        return;
    }
    cut(boxes, first, th, out);
    cut(boxes, second, th, out);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::px;

    #[test]
    fn two_columns_read_column_by_column_with_title_first_and_footer_last() {
        // Title over column 1, two columns whose paragraph gaps line up,
        // a centred page number.
        let boxes = vec![
            px(187, 157, 870, 216),   // 0 title
            px(184, 273, 761, 473),   // 1 col1 para1
            px(864, 274, 1451, 480),  // 2 col2 para1
            px(184, 532, 739, 739),   // 3 col1 para2
            px(863, 533, 1468, 783),  // 4 col2 para2
            px(184, 792, 789, 1042),  // 5 col1 para3
            px(863, 835, 1414, 1173), // 6 col2 para3
            px(784, 2164, 871, 2189), // 7 page number
        ];
        assert_eq!(reading_order(&boxes, 17.0), vec![0, 1, 3, 5, 2, 4, 6, 7]);
    }

    #[test]
    fn row_regions_read_top_down() {
        // Rows already joined across their cells (merge_rows) read top down.
        let boxes = vec![
            px(100, 300, 900, 330),
            px(100, 100, 900, 130),
            px(120, 200, 860, 230),
        ];
        assert_eq!(reading_order(&boxes, 17.0), vec![1, 2, 0]);
    }

    #[test]
    fn a_band_of_dots_above_a_title_joins_the_title_line() {
        let dots = GeoLine {
            bbox: px(291, 165, 850, 173),
            words: vec![px(291, 165, 293, 168), px(307, 165, 315, 173)],
        };
        let title = GeoLine {
            bbox: px(199, 167, 906, 212),
            words: vec![px(199, 167, 293, 209), px(305, 172, 360, 212)],
        };
        let body = GeoLine {
            bbox: px(199, 260, 900, 280),
            words: vec![px(199, 260, 900, 280)],
        };
        let lines = merge_mark_lines(vec![dots, title, body], 14.0);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].bbox, px(199, 165, 906, 212));
        assert_eq!(
            lines[0].words,
            vec![px(199, 165, 293, 209), px(305, 165, 360, 212)]
        );
    }
}
