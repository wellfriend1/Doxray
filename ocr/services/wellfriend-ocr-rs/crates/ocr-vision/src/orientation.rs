//! Page orientation (0, 90, 180 or 270 degrees).
//!
//! 1. **Line axis.** The projection-profile search of [`estimate_skew`] runs
//!    on the page and on the page turned 90°: text lines give a sharp
//!    profile peak only across their own axis, so the axis with the stronger
//!    peak ("line-projection energy") is the line direction. Because the
//!    search covers ±15°, skewed pages are judged correctly too. The plain
//!    row and column box-profile energies are reported alongside.
//! 2. **Up or down.** Within each line the ink-per-row profile has a dense
//!    core (the x-height band). Latin and most scripts put more ink above the
//!    core (ascenders, capitals, dots) than below it (descenders), so upright
//!    lines score positive and upside-down lines negative. A line where one
//!    row carries at least three times the mean ink, away from the middle,
//!    is a headline script (Devanagari, Bengali, Gurmukhi: the row hangs at
//!    the top when upright) or a baseline script (Arabic: the row sits at the
//!    bottom). An upside-down headline line looks like an upright baseline
//!    line, so such lines abstain unless the caller knows the script
//!    ([`UpDownHint`], from a text layer or the model's report); the model
//!    confirms unsure pages (architecture §6.3). The profile is
//!    taken after shearing out the measured skew, so skewed lines do not
//!    blur into each other.

use crate::components::{Components, connected_components, estimate_text_height, is_text_like};
use crate::deskew::{SkewEstimate, estimate_skew};
use crate::image::Binary;

/// What the caller knows about the page's script, for the up/down test.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UpDownHint {
    /// Ascender/descender asymmetry; lines dominated by one row abstain.
    #[default]
    Auto,
    /// A headline script: the dominant row is at the top when upright.
    Headline,
    /// A baseline script (Arabic, Syriac): the dominant row is at the bottom.
    Baseline,
    /// An alphabet whose lowercase drops below the baseline more often
    /// than it rises above the x-height (Cyrillic: р у д ц щ ф against б):
    /// the rising and dropping letter cues are read the other way round.
    Cyrillic,
}

/// The detected orientation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Orientation {
    /// Clockwise rotation to apply to the page to make the text upright.
    pub rotation: u16,
    /// 0..=1. Below about 0.3 the page should be read as-is.
    pub confidence: f64,
    /// Normalized variance of the row and column box profiles.
    pub row_energy: f64,
    pub column_energy: f64,
    /// Peak sharpness of the skew search across rows and across columns.
    pub horizontal_peak: f64,
    pub vertical_peak: f64,
    /// The up/down vote on the chosen axis: positive = upright.
    pub updown_score: f64,
    /// The cues behind it.
    pub updown: UpDownEvidence,
    /// Skew of the lines once turned by `rotation`, in degrees.
    pub skew_degrees: f64,
    /// Two independent cues agree on the up/down answer: at least six
    /// headlines on a headline page, nine in ten of them on the same side,
    /// or at least eight punctuation marks, nine in ten on the same edge,
    /// with the rising and dropping letters (read for the hinted alphabet)
    /// on the same side. Such an answer is trusted even when measured on a
    /// strong upscale.
    pub corroborated: bool,
}

/// Whether the up/down answer `score` rests on two agreeing cues (see
/// [`Orientation::corroborated`]).
pub fn updown_corroborated(e: &UpDownEvidence, hint: UpDownHint, score: f64) -> bool {
    if hint == UpDownHint::Auto && e.headline_lines >= 2.0 && e.headline_share >= 0.5 {
        return e.headline_lines >= 6.0 && e.headline_score.abs() >= 0.9;
    }
    if !matches!(hint, UpDownHint::Auto | UpDownHint::Cyrillic) {
        return false;
    }
    let (letters, conf) = match hint {
        UpDownHint::Cyrillic => {
            let (s, c) = letter_decision(e, UpDownHint::Auto);
            (-s, c)
        }
        h => letter_decision(e, h),
    };
    e.punct_count >= 8.0
        && e.punct_score.abs() >= 0.9
        && e.punct_score * score > 0.0
        && letters * score > 0.0
        && conf >= 0.3
}

fn normalized_variance(profile: &[u32]) -> f64 {
    let first = profile.iter().position(|&v| v > 0);
    let last = profile.iter().rposition(|&v| v > 0);
    let (Some(a), Some(b)) = (first, last) else {
        return 0.0;
    };
    let span = &profile[a..=b];
    let n = span.len() as f64;
    let mean = span.iter().map(|&v| v as f64).sum::<f64>() / n;
    if mean == 0.0 {
        return 0.0;
    }
    let var = span.iter().map(|&v| (v as f64 - mean).powi(2)).sum::<f64>() / n;
    var / (mean * mean)
}

fn text_components(comps: &Components) -> Vec<usize> {
    (0..comps.len())
        .filter(|&i| is_text_like(&comps.components[i], comps.width, comps.height))
        .collect()
}

/// Row and column line-projection energies of the text-like component boxes.
pub fn line_energies(comps: &Components) -> (f64, f64) {
    let mut rows = vec![0i64; comps.height as usize + 1];
    let mut cols = vec![0i64; comps.width as usize + 1];
    for i in text_components(comps) {
        let b = comps.components[i].bbox;
        rows[b.y0 as usize] += 1;
        rows[b.y1 as usize] -= 1;
        cols[b.x0 as usize] += 1;
        cols[b.x1 as usize] -= 1;
    }
    let integrate = |d: Vec<i64>| {
        let mut acc = 0i64;
        d.into_iter()
            .map(|v| {
                acc += v;
                acc.max(0) as u32
            })
            .collect::<Vec<u32>>()
    };
    (
        normalized_variance(&integrate(rows)),
        normalized_variance(&integrate(cols)),
    )
}

/// Ascender/descender asymmetry of horizontal lines skewed by
/// `skew_degrees`: (score, weight), with score in -1..=1 (positive =
/// upright) and weight the ink measured.
pub fn updown_score(comps: &Components, skew_degrees: f64, hint: UpDownHint) -> (f64, f64) {
    let e = updown_evidence(comps, skew_degrees, hint);
    (e.ink_score, e.ink_weight)
}

/// The up/down cues of a page whose lines run horizontally.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct UpDownEvidence {
    /// Ink above the x-height core minus ink below it, over both (-1..=1,
    /// positive = upright).
    pub ink_score: f64,
    pub ink_weight: f64,
    /// Glyphs rising above the core minus glyphs dropping below it, over
    /// both (-1..=1, positive = upright): Latin, Cyrillic, Greek and Arabic
    /// letters, capitals and digits rise far more often than they descend.
    /// Counting glyphs instead of ink keeps serif baselines and bold strokes
    /// from tipping the balance.
    pub glyph_score: f64,
    pub glyph_count: f64,
    /// Share of the measured line ink in lines dominated by one row (a
    /// headline or baseline script, where up and down look alike).
    pub dominated_share: f64,
    /// Headline lines (one row near the top or bottom inking at least 95 %
    /// of the line's inked columns, at least 2.3 times the line's mean
    /// row, while no row in the opposite two fifths inks over 82 %: a line
    /// of Latin words blurred into blobs is flat at both edges):
    /// the headline vote (-1..=1, positive = the stroke on top, upright for
    /// Devanagari, Bengali and Gurmukhi), their count and their share of
    /// the measured line ink. An Arabic baseline breaks at every
    /// non-joining letter and inks 60-90 % of the columns.
    pub headline_score: f64,
    pub headline_lines: f64,
    pub headline_share: f64,
    /// Punctuation marks (periods, commas: small marks inside the x-height
    /// band, standing apart from every other glyph of a single line) at its
    /// bottom minus those at its top, over both (-1..=1, positive =
    /// upright), and their count. Unlike rising and dropping letters, which
    /// depend on the alphabet (lowercase Cyrillic drops more than it
    /// rises), these sit on the baseline in Latin, Cyrillic and Greek
    /// alike. Dots over or under a letter (i, j, ё, ї, Arabic letters) and
    /// lines merged into one band (columns whose baselines do not line up)
    /// are left out: counted, they made upright Latin and upside-down
    /// Russian pages look the other way up.
    pub punct_score: f64,
    pub punct_count: f64,
}

/// Total length of the union of half-open intervals.
fn covered_len(iv: &mut [(u32, u32)]) -> u64 {
    iv.sort_unstable();
    let (mut total, mut end) = (0u64, 0u32);
    let mut start = None::<u32>;
    for &(a, b) in iv.iter() {
        match start {
            Some(_) if a <= end => end = end.max(b),
            Some(s) => {
                total += (end - s) as u64;
                start = Some(a);
                end = b;
            }
            None => {
                start = Some(a);
                end = b;
            }
        }
    }
    if let Some(s) = start {
        total += (end - s) as u64;
    }
    total
}

/// Measures [`UpDownEvidence`] on lines skewed by `skew_degrees`.
pub fn updown_evidence(comps: &Components, skew_degrees: f64, hint: UpDownHint) -> UpDownEvidence {
    let text = text_components(comps);
    if text.is_empty() {
        return UpDownEvidence::default();
    }
    let mut is_text = vec![false; comps.len()];
    for &i in &text {
        is_text[i] = true;
    }
    // Shear out the skew: a point (x, y) sits on the row y - x tan(a).
    let t = skew_degrees.to_radians().tan();
    let pad = (comps.width as f64 * t.abs()).ceil() as i64 + 1;
    let rows = comps.height as i64 + 2 * pad + 2;
    let row_of = |x: f64, y: f64| -> usize {
        ((y - x * t).round() as i64 + pad).clamp(0, rows - 1) as usize
    };
    let mut diff = vec![0i64; rows as usize + 1];
    for &i in &text {
        let c = &comps.components[i];
        let b = c.bbox;
        diff[row_of(c.cx, b.y0 as f64)] += 1;
        diff[row_of(c.cx, b.y1 as f64)] -= 1;
    }
    let mut bands: Vec<(usize, usize)> = Vec::new();
    let mut acc = 0i64;
    let mut start = None;
    for (y, d) in diff.iter().enumerate() {
        acc += d;
        match (acc > 0, start) {
            (true, None) => start = Some(y),
            (false, Some(s)) => {
                bands.push((s, y));
                start = None;
            }
            _ => {}
        }
    }
    if bands.is_empty() {
        return UpDownEvidence::default();
    }
    let mut heights: Vec<usize> = bands.iter().map(|(a, b)| b - a).collect();
    heights.sort_unstable();
    let median_band = heights[heights.len() / 2].max(1);
    // Ink per sheared row from the runs of text components.
    let mut row_ink = vec![0u64; rows as usize];
    for r in &comps.runs {
        if is_text[r.label as usize] {
            let cx = (r.x0 + r.x1) as f64 / 2.0;
            row_ink[row_of(cx, r.y as f64 + 0.5)] += (r.x1 - r.x0) as u64;
        }
    }
    // Runs per band, for the headline's column coverage.
    let mut band_runs: Vec<Vec<(usize, u32, u32)>> = vec![Vec::new(); bands.len()];
    for r in &comps.runs {
        if is_text[r.label as usize] {
            let cx = (r.x0 + r.x1) as f64 / 2.0;
            let y = row_of(cx, r.y as f64 + 0.5);
            let k = bands.partition_point(|b| b.1 <= y);
            if k < bands.len() && bands[k].0 <= y {
                band_runs[k].push((y, r.x0, r.x1));
            }
        }
    }
    // Glyphs by the band they start in (sheared rows).
    // (start row, top, bottom, width, centre x, left, right)
    let mut glyphs: Vec<(usize, f64, f64, f64, f64, u32, u32)> = text
        .iter()
        .map(|&i| {
            let c = &comps.components[i];
            (
                row_of(c.cx, c.bbox.y0 as f64),
                row_of(c.cx, c.bbox.y0 as f64) as f64,
                row_of(c.cx, c.bbox.y1 as f64) as f64,
                c.width() as f64,
                c.cx,
                c.bbox.x0,
                c.bbox.x1,
            )
        })
        .collect();
    glyphs.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let (mut num, mut den) = (0.0f64, 0.0f64);
    let (mut rise, mut drop) = (0.0f64, 0.0f64);
    let (mut dominated, mut measured) = (0.0f64, 0.0f64);
    let (mut hl_num, mut hl_ink, mut hl_lines) = (0.0f64, 0.0f64, 0.0f64);
    let (mut p_up, mut p_down) = (0.0f64, 0.0f64);
    for (bi, &(a, b)) in bands.iter().enumerate() {
        let hgt = b - a;
        if hgt * 2 < median_band || hgt * 10 > median_band * 22 || hgt < 6 {
            continue;
        }
        let band = &row_ink[a..b];
        let max = *band.iter().max().unwrap_or(&0);
        if max == 0 {
            continue;
        }
        let total: u64 = band.iter().sum();
        measured += total as f64;
        let mean = total as f64 / band.len() as f64;
        let peak_row = band.iter().position(|&v| v == max).unwrap_or(0);
        let peak = peak_row as f64 / (band.len() - 1).max(1) as f64;
        // A headline: the peak row (with its neighbours, for residual skew)
        // inks nearly every inked column of the line.
        if max as f64 >= 2.3 * mean && !(0.4..=0.6).contains(&peak) {
            let runs = &mut band_runs[bi];
            runs.sort_unstable();
            let runs = &*runs;
            let mut all: Vec<(u32, u32)> = runs.iter().map(|r| (r.1, r.2)).collect();
            let inked = covered_len(&mut all) as f64;
            // Runs sorted by row: a row and its neighbours are one slice.
            let cover = |row: usize| -> f64 {
                let lo = runs.partition_point(|r| r.0 + 1 < row);
                let hi = runs.partition_point(|r| r.0 <= row + 1);
                let mut at: Vec<(u32, u32)> = runs[lo..hi].iter().map(|r| (r.1, r.2)).collect();
                covered_len(&mut at) as f64 / inked.max(1.0)
            };
            // The letters' other edge is ragged (separate stems and bowls);
            // a line of blurred Latin words is flat at both.
            let outer = (band.len() * 2 / 5).max(1);
            let other = if peak < 0.5 {
                (band.len() - outer..band.len())
                    .map(|r| cover(a + r))
                    .fold(0.0, f64::max)
            } else {
                (0..outer).map(|r| cover(a + r)).fold(0.0, f64::max)
            };
            if inked > 0.0 && cover(a + peak_row) >= 0.95 && other <= 0.82 {
                hl_num += if peak < 0.5 {
                    total as f64
                } else {
                    -(total as f64)
                };
                hl_ink += total as f64;
                hl_lines += 1.0;
            }
        }
        if max as f64 >= 3.0 * mean && !(0.4..=0.6).contains(&peak) {
            dominated += total as f64;
            let top = peak < 0.5;
            let vote = match hint {
                UpDownHint::Auto | UpDownHint::Cyrillic => continue,
                UpDownHint::Headline => {
                    if top {
                        1.0
                    } else {
                        -1.0
                    }
                }
                UpDownHint::Baseline => {
                    if top {
                        -1.0
                    } else {
                        1.0
                    }
                }
            };
            num += vote * total as f64;
            den += total as f64;
            continue;
        }
        let core_first = band.iter().position(|&v| v * 2 >= max).unwrap_or(0);
        let core_last = band
            .iter()
            .rposition(|&v| v * 2 >= max)
            .unwrap_or(band.len() - 1);
        let above: u64 = band[..core_first].iter().sum();
        let below: u64 = band[core_last + 1..].iter().sum();
        num += above as f64 - below as f64;
        den += (above + below) as f64;
        // The glyph count measures against a core found from the typical
        // row (the 80th percentile of row ink), so one dense row (a serif
        // baseline, an underline stroke) does not shrink it.
        let mut sorted = band.to_vec();
        sorted.sort_unstable();
        let typical = sorted[sorted.len() * 8 / 10].max(1);
        let cf = band.iter().position(|&v| v * 2 >= typical).unwrap_or(0);
        let cl = band
            .iter()
            .rposition(|&v| v * 2 >= typical)
            .unwrap_or(band.len() - 1);
        let (top, bottom) = ((a + cf) as f64, (a + cl + 1) as f64);
        let margin = 0.2 * (bottom - top).max(1.0);
        let core = (bottom - top).max(1.0);
        let mut marks: Vec<(f64, bool)> = Vec::new();
        let first = glyphs.partition_point(|g| g.0 < a);
        let line = &glyphs[first..first + glyphs[first..].partition_point(|g| g.0 < b)];
        // Punctuation is read on single lines only: a band of two lines
        // whose baselines are offset (two columns) has no one core, and
        // its letters would pass for marks.
        let single = hgt * 2 <= median_band * 3;
        for (k, g) in line.iter().enumerate() {
            if g.2 > b as f64 {
                continue;
            }
            // Punctuation: a small mark (under 0.35 of the core tall and
            // wide) inside the core and resting on its bottom edge (a
            // period, a comma) or, upside down, hanging from its top. Dots
            // and accents above the core (i, ё, é) end before it starts,
            // and below it upside down start after it ends. A mark standing
            // over or under another glyph of the line is a diacritic (the
            // dot of i or j, the dots of ё or ї, an Arabic letter's dots)
            // wherever the core's edge was found, never punctuation.
            if single
                && g.2 - g.1 <= 0.35 * core
                && g.3 <= 0.35 * core
                && !line
                    .iter()
                    .enumerate()
                    .any(|(j, o)| j != k && o.5 < g.6 && g.5 < o.6)
            {
                let (t, u) = ((g.1 - top) / core, (g.2 - top) / core);
                if (0.5..=1.0).contains(&t) && u >= 0.75 {
                    marks.push((g.4, true));
                } else if (0.0..=0.5).contains(&u) && t <= 0.25 {
                    marks.push((g.4, false));
                }
            }
            if top - g.1 > margin {
                rise += 1.0;
            }
            if g.2 - bottom > margin {
                drop += 1.0;
            }
        }
        // A colon or semicolon is a mark at each edge, one above the other:
        // no vote. Two marks side by side on the same edge are the two dots
        // of a diaeresis on a narrow letter (ї, ï, ÿ: the dots stand beside
        // the stem, not over it) or part of an ellipsis: no vote either.
        marks.sort_by(|x, y| x.0.total_cmp(&y.0));
        let mut k = 0;
        while k < marks.len() {
            if k + 1 < marks.len() {
                let gap = marks[k + 1].0 - marks[k].0;
                let same = marks[k].1 == marks[k + 1].1;
                if (!same && gap < 0.3 * core) || (same && gap < 0.6 * core) {
                    k += 2;
                    continue;
                }
            }
            if marks[k].1 {
                p_up += 1.0;
            } else {
                p_down += 1.0;
            }
            k += 1;
        }
    }
    UpDownEvidence {
        ink_score: if den == 0.0 { 0.0 } else { num / den },
        ink_weight: den,
        glyph_score: if rise + drop == 0.0 {
            0.0
        } else {
            (rise - drop) / (rise + drop)
        },
        glyph_count: rise + drop,
        dominated_share: if measured == 0.0 {
            0.0
        } else {
            dominated / measured
        },
        headline_score: if hl_ink == 0.0 { 0.0 } else { hl_num / hl_ink },
        headline_lines: hl_lines,
        headline_share: if measured == 0.0 {
            0.0
        } else {
            hl_ink / measured
        },
        punct_score: if p_up + p_down == 0.0 {
            0.0
        } else {
            (p_up - p_down) / (p_up + p_down)
        },
        punct_count: p_up + p_down,
    }
}

/// Glyphs rising or dropping that make a full-strength up/down vote.
pub const FULL_EVIDENCE_GLYPHS: f64 = 100.0;

/// Up or down from the evidence: (score, confidence). Positive = upright.
///
/// The two cues vote; when they agree the ink cue's confidence counts, at
/// half weight unless the glyph cue is clear too, when they disagree the ink cue decides and the confidence
/// stays low (the model confirms the page, architecture §6.3). Pages whose lines are mostly dominated by one
/// row (headline or baseline scripts) look alike both ways up, so their
/// confidence is scaled down unless the caller named the script.
pub fn updown_decision(e: &UpDownEvidence, hint: UpDownHint) -> (f64, f64) {
    // A headline page: the headlines decide (the ascender and descender
    // cues read Devanagari upside down).
    if hint == UpDownHint::Auto && e.headline_lines >= 2.0 && e.headline_share >= 0.5 {
        let s = e.headline_score;
        let sample = (e.headline_lines / 8.0).clamp(0.25, 1.0);
        return (s, (s * s * sample).clamp(0.0, 1.0));
    }
    let (score, conf) = match hint {
        UpDownHint::Cyrillic => {
            let (s, c) = letter_decision(e, UpDownHint::Auto);
            (-s, c)
        }
        h => letter_decision(e, h),
    };
    if !matches!(hint, UpDownHint::Auto | UpDownHint::Cyrillic) || e.punct_count < 4.0 {
        return (score, conf);
    }
    // Punctuation confirms the letters (and makes a short page's vote
    // count), or, when it clearly disagrees, overrules them: an alphabet
    // whose letters drop more than they rise (lowercase Cyrillic) reads
    // upside down by the letters alone. Unclear punctuation that disagrees
    // leaves the page unsure (the model confirms it).
    let p = e.punct_score;
    let punct_conf = p.abs() * (e.punct_count / 12.0).min(1.0);
    if p * score > 0.0 && p.abs() >= 0.6 {
        (score, conf.max(punct_conf))
    } else if p * score < 0.0 && p.abs() >= 0.8 && e.punct_count >= 6.0 {
        (p, punct_conf * 0.8)
    } else if p * score < 0.0 && p.abs() >= 0.4 && e.punct_count >= 6.0 {
        (score, conf.min(0.2))
    } else {
        (score, conf)
    }
}

/// [`updown_decision`] from the rising and dropping letters alone.
fn letter_decision(e: &UpDownEvidence, hint: UpDownHint) -> (f64, f64) {
    let ink = (e.ink_weight > 0.0).then_some(e.ink_score);
    let glyph = (e.glyph_count >= 12.0 && hint == UpDownHint::Auto).then_some(e.glyph_score);
    let (score, conf) = match (ink, glyph) {
        (Some(a), Some(b)) if a * b > 0.0 => (
            (a + b) / 2.0,
            (a.abs() * 3.0).min(1.0) * (0.5 + 0.5 * (b.abs() * 4.0).min(1.0)),
        ),
        // Disagreement: the ink cue (the better one on alphabetic print)
        // decides, with little confidence.
        (Some(a), Some(b)) => (a, (a.abs() - b.abs()).abs().min(0.2)),
        (Some(a), None) => (a, (a.abs() * 3.0).min(1.0)),
        (None, Some(b)) => (b, (b.abs() * 2.0).min(0.8)),
        (None, None) => (0.0, 0.0),
    };
    let conf = if hint == UpDownHint::Auto {
        // Few glyphs (a short page, a few lines) make a weak vote: scripts
        // differ in how many letters rise and drop (Cyrillic has more
        // descenders than Latin), and a handful of lines can tip either way.
        let sample = (e.glyph_count / FULL_EVIDENCE_GLYPHS).clamp(0.25, 1.0);
        conf * (1.0 - e.dominated_share).clamp(0.0, 1.0).powi(2) * sample
    } else {
        conf
    };
    (score, conf.clamp(0.0, 1.0))
}

fn skew_of(comps: &Components) -> SkewEstimate {
    let h = estimate_text_height(comps).unwrap_or(10.0);
    estimate_skew(comps, h)
}

/// Detects the page orientation from a binarized page (any skew up to ±15°).
pub fn detect_orientation(binary: &Binary) -> Orientation {
    let comps = connected_components(binary);
    detect_orientation_with(binary, &comps, UpDownHint::Auto)
}

/// [`detect_orientation`] reusing already-labelled components of `binary`.
pub fn detect_orientation_with(
    binary: &Binary,
    comps: &Components,
    hint: UpDownHint,
) -> Orientation {
    let (row_energy, column_energy) = line_energies(comps);
    let turned = connected_components(&binary.rotate90s(90));
    let sh = skew_of(comps);
    let sv = skew_of(&turned);
    let horizontal = sh.confidence >= sv.confidence;
    let (axis_comps, skew, rot_up, rot_down) = if horizontal {
        (comps, sh, 0u16, 180u16)
    } else {
        (&turned, sv, 90u16, 270u16)
    };
    let evidence = updown_evidence(axis_comps, skew.degrees, hint);
    let (score, updown_conf) = updown_decision(&evidence, hint);
    let rotation = if score >= 0.0 { rot_up } else { rot_down };
    let (hi, lo) = if horizontal {
        (sh.confidence, sv.confidence)
    } else {
        (sv.confidence, sh.confidence)
    };
    let axis_conf = if hi > 0.0 {
        ((hi - lo) / hi * 2.0).min(1.0)
    } else {
        0.0
    };
    Orientation {
        rotation,
        confidence: (axis_conf * updown_conf).clamp(0.0, 1.0),
        row_energy,
        column_energy,
        horizontal_peak: sh.confidence,
        vertical_peak: sv.confidence,
        updown_score: score,
        updown: evidence,
        skew_degrees: skew.degrees,
        corroborated: updown_corroborated(&evidence, hint, score),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lines of "glyphs": a 10x10 core, every third glyph with an ascender
    /// and every seventh with a descender, like Latin text.
    fn page() -> Binary {
        let (w, h) = (600u32, 400u32);
        let mut b = Binary::new(w, h);
        for line in 0..8 {
            let base = 60 + line * 40;
            for k in 0..40u32 {
                let x0 = 40 + k * 13;
                let top = if k % 3 == 0 { base - 18 } else { base - 10 };
                let bottom = if k % 7 == 0 { base + 6 } else { base };
                for y in top..bottom {
                    for x in x0..x0 + 8 {
                        // Ascenders and descenders are thin stems.
                        let stem = y < base - 10 || y >= base;
                        if !stem || x < x0 + 2 {
                            b.set(x, y, true);
                        }
                    }
                }
            }
        }
        b
    }

    #[test]
    fn all_four_orientations_are_detected() {
        let upright = page();
        for turned_by in [0u16, 90, 180, 270] {
            // The page was turned clockwise by `turned_by`; fixing it needs
            // the remaining turn.
            let scanned = upright.rotate90s(turned_by);
            let o = detect_orientation(&scanned);
            assert_eq!(
                o.rotation,
                (360 - turned_by) % 360,
                "turned by {turned_by}: {o:?}"
            );
            assert!(o.confidence > 0.3, "{o:?}");
        }
    }

    /// A headline-script page: words of letters hanging from a 2-px
    /// headline (vowel signs above on some words), eight lines.
    fn headline_page() -> Binary {
        let mut b = Binary::new(700, 420);
        for line in 0..8u32 {
            let top = 50 + line * 44;
            let mut x = 40;
            for (k, letters) in [3u32, 2, 4, 1, 3, 5, 2, 3, 2, 4].into_iter().enumerate() {
                let w = letters * 13;
                for y in top..top + 2 {
                    for xx in x..x + w {
                        b.set(xx, y, true);
                    }
                }
                for l in 0..letters {
                    let cx = x + l * 13;
                    for y in top..top + 20 {
                        b.set(cx + 10, y, true);
                        b.set(cx + 11, y, true);
                    }
                    for y in top + 10..top + 18 {
                        b.set(cx + 1, y, true);
                        b.set(cx + 2, y, true);
                    }
                    // (the bowl's foot: the letters' bottom edge is ragged)
                    for xx in cx + 1..cx + 6 {
                        b.set(xx, top + 17, true);
                        b.set(xx, top + 18, true);
                    }
                }
                if k % 3 == 0 {
                    for y in top - 8..top {
                        b.set(x + 2, y, true);
                        b.set(x + 3, y, true);
                    }
                }
                x += w + 9;
            }
        }
        b
    }

    #[test]
    fn headline_pages_orient_by_their_headlines() {
        let upright = headline_page();
        for turned_by in [0u16, 90, 180, 270] {
            let o = detect_orientation(&upright.rotate90s(turned_by));
            assert_eq!(
                o.rotation,
                (360 - turned_by) % 360,
                "turned by {turned_by}: {o:?}"
            );
            assert!(o.updown.headline_lines >= 6.0, "{o:?}");
            // Up or down is sure (the page axis of this small sample is weaker).
            assert!(
                updown_decision(&o.updown, UpDownHint::Auto).1 >= 0.9 && o.corroborated,
                "{o:?}"
            );
        }
    }

    /// Lines of letters that drop more often than they rise (lowercase
    /// Cyrillic), with a period after every sixth letter.
    fn descending_page() -> Binary {
        let (w, h) = (640u32, 400u32);
        let mut b = Binary::new(w, h);
        for line in 0..8 {
            let base = 60 + line * 40;
            for k in 0..40u32 {
                let x0 = 30 + k * 14;
                if k % 6 == 5 {
                    // A period on the baseline.
                    for y in base - 3..base {
                        for x in x0..x0 + 3 {
                            b.set(x, y, true);
                        }
                    }
                    continue;
                }
                let top = if k % 9 == 0 { base - 18 } else { base - 10 };
                let bottom = if k % 3 == 0 { base + 6 } else { base };
                for y in top..bottom {
                    for x in x0..x0 + 8 {
                        let stem = y < base - 10 || y >= base;
                        if !stem || x < x0 + 2 {
                            b.set(x, y, true);
                        }
                    }
                }
            }
        }
        b
    }

    #[test]
    fn punctuation_on_the_baseline_overrules_letters_that_drop_more_than_they_rise() {
        let upright = descending_page();
        for turned_by in [0u16, 180] {
            let scanned = upright.rotate90s(turned_by);
            let comps = connected_components(&scanned);
            let want = (360 - turned_by) % 360;
            // The letters alone point the wrong way.
            let e = updown_evidence(&comps, 0.0, UpDownHint::Auto);
            let (letters, _) = letter_decision(&e, UpDownHint::Auto);
            assert!((letters > 0.0) == (turned_by == 180), "{e:?}");
            assert!(e.punct_count >= 8.0 && e.punct_score.abs() >= 0.9, "{e:?}");
            let o = detect_orientation_with(&scanned, &comps, UpDownHint::Auto);
            assert_eq!(o.rotation, want, "turned by {turned_by}: {o:?}");
            // Told the alphabet, the letters agree with the punctuation.
            let hinted = detect_orientation_with(&scanned, &comps, UpDownHint::Cyrillic);
            assert_eq!(hinted.rotation, want, "{hinted:?}");
            assert!(hinted.corroborated, "{hinted:?}");
        }
    }

    /// Lines of Latin-like glyphs (as [`page`]) where every fifth glyph is
    /// an "i" whose dot sits at the top of the x-height band over its
    /// stem, and every tenth is a period on the baseline.
    fn dotted_page() -> Binary {
        let mut b = Binary::new(600, 400);
        for line in 0..8 {
            let base = 60 + line * 40;
            for k in 0..40u32 {
                let x0 = 40 + k * 13;
                if k % 10 == 9 {
                    for y in base - 3..base {
                        for x in x0..x0 + 3 {
                            b.set(x, y, true);
                        }
                    }
                } else if k % 5 == 2 {
                    for x in x0 + 3..x0 + 6 {
                        for y in base - 6..base {
                            b.set(x, y, true);
                        }
                        for y in base - 10..base - 7 {
                            b.set(x, y, true);
                        }
                    }
                } else {
                    let top = if k % 3 == 0 { base - 18 } else { base - 10 };
                    let bottom = if k % 7 == 0 { base + 6 } else { base };
                    for y in top..bottom {
                        for x in x0..x0 + 8 {
                            let stem = y < base - 10 || y >= base;
                            if !stem || x < x0 + 2 {
                                b.set(x, y, true);
                            }
                        }
                    }
                }
            }
        }
        b
    }

    #[test]
    fn dots_over_letters_are_not_punctuation_either_way_up() {
        // The dot of an i (or of ё, ї, an Arabic letter) inside the edge of
        // the x-height band stands over its letter; a period stands alone.
        // Counted as marks, the dots outvoted the periods and the page's
        // punctuation pointed the wrong way.
        for turned_by in [0u16, 180] {
            let scanned = dotted_page().rotate90s(turned_by);
            let comps = connected_components(&scanned);
            let e = updown_evidence(&comps, 0.0, UpDownHint::Auto);
            let want = if turned_by == 0 { 1.0 } else { -1.0 };
            assert_eq!(e.punct_count, 32.0, "turned by {turned_by}: {e:?}");
            assert_eq!(e.punct_score, want, "turned by {turned_by}: {e:?}");
            let o = detect_orientation_with(&scanned, &comps, UpDownHint::Auto);
            assert_eq!(o.rotation, (360 - turned_by) % 360, "{o:?}");
            assert!(o.corroborated, "{o:?}");
        }
    }

    /// Six single lines of glyphs with four periods each, and three lines
    /// set side by side in columns whose baselines step down 14 px, so
    /// their rows merge into one band: 30 glyphs in the top line, 10 in
    /// the bottom one.
    fn offset_columns_page() -> Binary {
        let mut b = Binary::new(820, 420);
        let glyph = |b: &mut Binary, x0: u32, base: u32, k: u32| {
            let top = if k.is_multiple_of(3) {
                base - 18
            } else {
                base - 10
            };
            let bottom = if k.is_multiple_of(7) { base + 6 } else { base };
            for y in top..bottom {
                for x in x0..x0 + 8 {
                    let stem = y < base - 10 || y >= base;
                    if !stem || x < x0 + 2 {
                        b.set(x, y, true);
                    }
                }
            }
        };
        for line in 0..6u32 {
            let base = 60 + line * 40 + if line >= 3 { 70 } else { 0 };
            for k in 0..40u32 {
                let x0 = 40 + k * 13;
                if k % 10 == 9 {
                    for y in base - 3..base {
                        for x in x0..x0 + 3 {
                            b.set(x, y, true);
                        }
                    }
                } else {
                    glyph(&mut b, x0, base, k);
                }
            }
        }
        let base = 60 + 3 * 40;
        for (x_start, step, count) in [(40u32, 0u32, 30u32), (450, 14, 10), (640, 28, 10)] {
            for k in 0..count {
                glyph(&mut b, x_start + k * 13, base + step, k + 1);
            }
        }
        b
    }

    #[test]
    fn letters_of_offset_lines_merged_into_one_band_are_not_punctuation() {
        // Two columns whose baselines do not line up merge into one tall
        // band with no single x-height core: against it whole letters look
        // like small marks at its top and bottom edges.
        for turned_by in [0u16, 180] {
            let scanned = offset_columns_page().rotate90s(turned_by);
            let comps = connected_components(&scanned);
            let e = updown_evidence(&comps, 0.0, UpDownHint::Auto);
            let want = if turned_by == 0 { 1.0 } else { -1.0 };
            assert_eq!(e.punct_count, 24.0, "turned by {turned_by}: {e:?}");
            assert_eq!(e.punct_score, want, "turned by {turned_by}: {e:?}");
        }
    }

    #[test]
    fn the_dots_of_a_diaeresis_beside_a_narrow_stem_are_not_punctuation() {
        // ї: a dotless stem with one dot on each side of it at the top of
        // the x-height band; neither dot stands over the stem, so only
        // their pairing tells them from periods.
        let mut b = Binary::new(600, 400);
        for line in 0..8 {
            let base = 60 + line * 40;
            for k in 0..40u32 {
                let x0 = 40 + k * 13;
                if k % 10 == 9 {
                    for y in base - 3..base {
                        for x in x0..x0 + 3 {
                            b.set(x, y, true);
                        }
                    }
                } else if k % 5 == 2 {
                    for y in base - 6..base {
                        for x in x0 + 3..x0 + 5 {
                            b.set(x, y, true);
                        }
                    }
                    for y in base - 10..base - 7 {
                        for x in (x0..x0 + 3).chain(x0 + 5..x0 + 8) {
                            b.set(x, y, true);
                        }
                    }
                } else {
                    let top = if k % 3 == 0 { base - 18 } else { base - 10 };
                    let bottom = if k % 7 == 0 { base + 6 } else { base };
                    for y in top..bottom {
                        for x in x0..x0 + 8 {
                            let stem = y < base - 10 || y >= base;
                            if !stem || x < x0 + 2 {
                                b.set(x, y, true);
                            }
                        }
                    }
                }
            }
        }
        for turned_by in [0u16, 180] {
            let comps = connected_components(&b.rotate90s(turned_by));
            let e = updown_evidence(&comps, 0.0, UpDownHint::Auto);
            let want = if turned_by == 0 { 1.0 } else { -1.0 };
            assert_eq!(e.punct_count, 32.0, "turned by {turned_by}: {e:?}");
            assert_eq!(e.punct_score, want, "turned by {turned_by}: {e:?}");
        }
    }
}
