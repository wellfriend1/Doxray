//! Source-bound, provider-free PDF page triage in the actual rendered frame.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use wellfriendpdf_engine::{ContentEngine, render::Viewport, text::TextSemanticOptions};

use crate::contracts::SourceFormat;
use crate::research::recognition::{Budget, Line, ReadAction, Rect, Selection, select};
use crate::research::{segment, templates};
use crate::store::Result;
use crate::{RunError, Workspace};

pub(crate) const PIXELS: u64 = 4_000_000;
const CELL: usize = 256;
const PAD: usize = 12;
pub(crate) const MAX_PACKET: usize = segment::MAX_CUE_PAGES;
pub(crate) const TABLE_HEADER_ROLE: &str = "table_header";

#[derive(Serialize)]
pub struct Crop {
    pub id: String,
    pub rect: [u32; 4],
    pub pdf_bounds: [f64; 4],
    pub foreground: u64,
    pub covered_foreground: u64,
}

#[derive(Serialize)]
pub struct PagePlan {
    pub occurrence: u64,
    pub source_sha256: String,
    pub page: u32,
    pub dpi: u32,
    pub source_size: [u32; 2],
    pub viewport_box: [f64; 4],
    pub rotation: u32,
    pub user_unit: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped_render_objects: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub render_skip_reason: Option<String>,
    pub native_foreground_fraction: Option<f64>,
    pub suggested_crops: Vec<Crop>,
    pub first_pick: Selection,
    pub provisional: bool,
}

pub(crate) fn viewport(engine: &ContentEngine, page: usize) -> Result<Viewport> {
    if page == 0 {
        return Err(RunError::Invalid("PDF page numbers start at one".into()));
    }
    [144, 96, 72, 48]
        .into_iter()
        .filter_map(|dpi| engine.page_viewport(page, dpi).ok())
        .find(|view| {
            view.width_px > 0
                && view.height_px > 0
                && u64::from(view.width_px) * u64::from(view.height_px) <= PIXELS
        })
        .ok_or_else(|| {
            RunError::Invalid(
                "PDF page is absent, unreadable, or beyond the bounded raster frame".into(),
            )
        })
}

pub fn plan_page(
    workspace: &Workspace,
    occurrence: u64,
    page: u32,
    pixel_budget: u64,
) -> Result<PagePlan> {
    let (engine, source_sha256) = pdf_source(workspace, occurrence)?;
    let view = viewport(&engine, page as usize)?;
    let page_layout = layout(&engine, page as usize)?;
    let (image, omissions) = engine
        .render_page_with_omissions(page as usize, view.dpi)
        .map_err(pdf_error)?;
    let skipped = omissions.skipped_objects;
    let colors = image.to_rgba_bytes();
    let (width, height) = (view.width_px as usize, view.height_px as usize);
    if colors.len() != width * height * 4 {
        return Err(RunError::Invalid(
            "rendered page and viewport frames disagree".into(),
        ));
    }
    let mut mask = vec![0_i32; (width + 1) * (height + 1)];
    let stride = width + 1;
    for word in page_layout
        .blocks
        .iter()
        .flat_map(|block| &block.lines)
        .flat_map(|line| &line.words)
    {
        if word.provenance_summary.hidden_or_invisible > 0
            || word.provenance_summary.unknown_unmapped > 0
        {
            continue;
        }
        let quad = word.quad;
        if let Some([x0, y0, x1, y1]) = displayed(&view, [quad.x0, quad.y0, quad.x1, quad.y1]) {
            for (x, y, delta) in [(x0, y0, 1), (x1, y0, -1), (x0, y1, -1), (x1, y1, 1)] {
                mask[y * stride + x] += delta;
            }
        }
    }
    let columns = width.div_ceil(CELL);
    let mut tiles = vec![(0_u64, 0_u64); columns * height.div_ceil(CELL)];
    for row in 0..height {
        let mut running = 0;
        for column in 0..width {
            let index = row * stride + column;
            running += mask[index];
            mask[index] = running + if row == 0 { 0 } else { mask[index - stride] };
            let pixel = 4 * (row * width + column);
            let color = &colors[pixel..pixel + 4];
            let gray =
                54 * u32::from(color[0]) + 183 * u32::from(color[1]) + 19 * u32::from(color[2]);
            if color[3] >= 128 && gray < 210 * 256 {
                let count = &mut tiles[(row / CELL) * columns + column / CELL];
                count.0 += 1;
                count.1 += (mask[index] > 0) as u64;
            }
        }
    }
    let total: u64 = tiles.iter().map(|tile| tile.0).sum();
    let covered: u64 = tiles.iter().map(|tile| tile.1).sum();
    let mut regions = Vec::new();
    let mut actions = Vec::new();
    let mut required = BTreeSet::new();
    for (index, (foreground, within)) in tiles.into_iter().enumerate() {
        let unexplained = foreground - within;
        if unexplained < 16 {
            continue;
        }
        let x = (index % columns) * CELL;
        let y = (index / columns) * CELL;
        let (left, top) = (x.saturating_sub(PAD), y.saturating_sub(PAD));
        let (right, bottom) = ((x + CELL + PAD).min(width), (y + CELL + PAD).min(height));
        let id = format!("{page:04}:{:04}:{:04}", y, x);
        let pixels = ((right - left) * (bottom - top)) as u64;
        required.insert(id.clone());
        actions.push(ReadAction {
            id: id.clone(),
            gain: unexplained as i64,
            cost: pixels,
            pixels,
            // This is a raster plan, before an operator supplies a qualified
            // provider with its own admission, context and budget calculation.
            tokens: 0,
            charge: 0,
            attempts: vec![id.clone()],
            allowed: true,
        });
        regions.push(Crop {
            id,
            rect: [
                left as u32,
                top as u32,
                (right - left) as u32,
                (bottom - top) as u32,
            ],
            pdf_bounds: original_bounds(&view, [left, top, right, bottom]),
            foreground,
            covered_foreground: within,
        });
    }
    let first_pick = select(
        &required,
        &actions,
        Budget {
            pixels: pixel_budget,
            tokens: 0,
            charge: 0,
        },
    )?;
    Ok(PagePlan {
        occurrence,
        source_sha256,
        page,
        dpi: view.dpi,
        source_size: [view.width_px, view.height_px],
        viewport_box: view.media_box,
        rotation: view.rotation,
        user_unit: view.user_unit,
        skipped_render_objects: (skipped > 0).then_some(skipped),
        render_skip_reason: omissions.first_reason,
        native_foreground_fraction: (skipped == 0 && total > 0)
            .then(|| covered as f64 / total as f64),
        suggested_crops: regions,
        first_pick,
        provisional: true,
    })
}

#[derive(Serialize)]
pub struct PacketPreview {
    pub occurrence: u64,
    pub source_sha256: String,
    pub pages: Vec<segment::PageCues>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub margin_changes: Vec<u32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub folio_resets: Vec<u32>,
    #[cfg(feature = "providers")]
    #[serde(skip)]
    pub(crate) multiple_identifiers: BTreeSet<u32>,
    pub partitions: Option<segment::Partition>,
    pub provisional: bool,
}

#[derive(Serialize)]
pub struct PageInstances {
    pub occurrence: u64,
    pub source_sha256: String,
    pub page: u32,
    pub regions: Vec<[f64; 4]>,
    pub disposition: &'static str,
    pub provisional: bool,
}

const DEFAULT_IDENTIFIERS: &[&str] = &["document id", "document number"];

/// Try one axis-aligned whitespace cut with a distinct visible identifier on
/// each side. Competing partitions remain unresolved.
pub fn preview_instances(
    workspace: &Workspace,
    occurrence: u64,
    page: u32,
) -> Result<PageInstances> {
    preview_instances_with_labels(workspace, occurrence, page, None)
}

pub fn preview_instances_with_labels(
    workspace: &Workspace,
    occurrence: u64,
    page: u32,
    identity_labels: Option<&[String]>,
) -> Result<PageInstances> {
    let identifiers = normalize_labels(identity_labels, DEFAULT_IDENTIFIERS)?;
    let (engine, source_sha256) = pdf_source(workspace, occurrence)?;
    let view = viewport(&engine, page as usize)?;
    let lines = native_lines(&engine, page, &view)?;
    let (len, bounds) = instance_regions(&lines, &identifiers)?;
    let regions = bounds
        .into_iter()
        .flatten()
        .map(|bounds| original_bounds(&view, bounds.map(|value| value as usize)))
        .collect();
    let disposition = match len {
        0 => "insufficient_separation",
        1 => "two_candidate_instances",
        _ => "competing_partitions",
    };
    Ok(PageInstances {
        occurrence,
        source_sha256,
        page,
        regions,
        disposition,
        provisional: true,
    })
}

fn instance_regions(
    lines: &[Line],
    identifiers: &BTreeSet<String>,
) -> Result<(usize, Option<[[f64; 4]; 2]>)> {
    if lines.len() > 512 {
        return Err(RunError::Invalid(
            "same-page preview exceeds its positioned line limit".into(),
        ));
    }
    let mut partitions: BTreeMap<Vec<usize>, [[f64; 4]; 2]> = BTreeMap::new();
    for axis in 0..2 {
        let mut sorted: Vec<_> = lines.iter().enumerate().collect();
        sorted.sort_by(|a, b| a.1.bounds.0[axis].total_cmp(&b.1.bounds.0[axis]));
        let mut stop = 0.0_f64;
        for (position, item) in sorted.iter().enumerate() {
            stop = stop.max(item.1.bounds.0[axis + 2]);
            let Some(next) = sorted.get(position + 1) else {
                break;
            };
            if next.1.bounds.0[axis] - stop < 16.0 {
                continue;
            }
            let (left, right) = sorted.split_at(position + 1);
            let (Some(left_key), Some(right_key)) = (
                instance_key(left, identifiers),
                instance_key(right, identifiers),
            ) else {
                continue;
            };
            if left_key == right_key {
                continue;
            }
            let groups = if left.iter().any(|(index, _)| *index == 0) {
                [left, right]
            } else {
                [right, left]
            };
            let mut identities: Vec<_> = groups[0].iter().map(|(index, _)| *index).collect();
            identities.sort_unstable();
            let regions = groups.map(|group| {
                group.iter().fold(
                    [
                        f64::INFINITY,
                        f64::INFINITY,
                        f64::NEG_INFINITY,
                        f64::NEG_INFINITY,
                    ],
                    |[l, t, r, b], (_, line)| {
                        let [x0, y0, x1, y1] = line.bounds.0;
                        [l.min(x0), t.min(y0), r.max(x1), b.max(y1)]
                    },
                )
            });
            partitions.entry(identities).or_insert(regions);
        }
    }
    let len = partitions.len();
    let regions = (len == 1).then(|| partitions.into_values().next()).flatten();
    Ok((len, regions))
}

#[cfg(feature = "providers")]
pub(crate) fn ocr_instance_regions(
    lines: &[Line],
    identity_label: &str,
) -> Result<Option<[[f64; 4]; 2]>> {
    let labels = normalize_labels(Some(&[identity_label.to_owned()]), &[])?;
    instance_regions(lines, &labels).map(|(_, regions)| regions)
}

fn instance_key<'a>(
    group: &[(usize, &'a Line)],
    identifiers: &BTreeSet<String>,
) -> Option<&'a str> {
    if group.len() < 2 {
        return None;
    }
    unique_identifier(
        group.iter().map(|&(_, line)| line.text.as_str()),
        identifiers,
    )
}

pub fn preview_packet(
    workspace: &Workspace,
    occurrence: u64,
    chunk: usize,
) -> Result<PacketPreview> {
    preview_packet_with_labels(workspace, occurrence, chunk, None)
}

pub fn preview_packet_with_labels(
    workspace: &Workspace,
    occurrence: u64,
    chunk: usize,
    identity_labels: Option<&[String]>,
) -> Result<PacketPreview> {
    let identifiers = normalize_labels(identity_labels, DEFAULT_IDENTIFIERS)?;
    let (engine, source_sha256) = pdf_source(workspace, occurrence)?;
    let count = engine.page_count().map_err(pdf_error)?;
    if !(1..=MAX_PACKET).contains(&count) {
        return Err(RunError::Invalid(format!(
            "packet preview requires 1–{MAX_PACKET} physical pages"
        )));
    }
    let mut pages = Vec::with_capacity(count);
    let mut margins = Vec::with_capacity(count);
    let mut folios = Vec::with_capacity(count);
    #[cfg(feature = "providers")]
    let mut multiple_identifiers = BTreeSet::new();
    for page in 1..=count {
        let current = layout(&engine, page).ok();
        let mut running = [BTreeSet::new(), BTreeSet::new()];
        let mut folio = None;
        let mut cues = segment::PageCues {
            document_key: None,
            page_number: None,
            static_labels: Vec::new(),
            readable: false,
        };
        if let Some(current) = current.filter(|page| {
            !page
                .diagnostics
                .iter()
                .any(|item| item.code.ends_with("_cap"))
        }) {
            let labels = label_lines(&current);
            cues.readable = current.counters.words > 0;
            #[cfg(feature = "providers")]
            if labels
                .iter()
                .filter(|(label, _)| identifiers.contains(*label))
                .flat_map(|(_, lines)| lines)
                .take(2)
                .count()
                == 2
            {
                multiple_identifiers.insert(page as u32);
            }
            cues.document_key = unique_identifier(
                labels.values().flatten().map(|line| line.text.as_str()),
                &identifiers,
            )
            .map(crate::contracts::digest);
            cues.page_number = unique_printed_page(
                current
                    .blocks
                    .iter()
                    .flat_map(|block| &block.lines)
                    .filter(|line| reliable(line))
                    .map(|line| line.text.as_str()),
            );
            cues.static_labels = labels.into_keys().take(96).collect();
            if count >= 4
                && cues.readable
                && let Ok(view) = engine.page_viewport(page, 72)
            {
                running = running_margins(&current, &view);
                folio = unique_footer_folio(&current, &view);
            }
        }
        pages.push(cues);
        margins.push(running);
        folios.push(folio);
    }
    let mut margin_changes = vec![false; count - 1];
    let mut folio_resets = Vec::new();
    for (start, window) in margins.windows(4).enumerate() {
        margin_changes[start + 1] = changed_running_margin(window);
        if has_footer_reset(&folios[start..start + 4], &pages[start..start + 4]) {
            folio_resets.push(start as u32 + 3);
        }
    }
    let mut boundary_cues = margin_changes.clone();
    for &page in &folio_resets {
        boundary_cues[page as usize - 2] = true;
    }
    let packet = segment::cue_packet_with_boundary_cues(&pages, &boundary_cues)?;
    let partitions = packet.chunked(chunk, Some(workspace.root()))?;
    if packet.serial()? != partitions {
        return Err(RunError::Invalid(
            "packet scoring disagrees with the serial oracle".into(),
        ));
    }
    Ok(PacketPreview {
        occurrence,
        source_sha256,
        pages,
        margin_changes: margin_changes
            .into_iter()
            .enumerate()
            .filter_map(|(index, change)| change.then_some(index as u32 + 2))
            .collect(),
        folio_resets,
        #[cfg(feature = "providers")]
        multiple_identifiers,
        partitions,
        provisional: true,
    })
}

#[derive(Clone, Copy)]
struct FooterFolio {
    number: u32,
    x: usize,
    y: usize,
}

fn unique_footer_folio(
    page: &wellfriendpdf_engine::text::TextSemanticPage,
    view: &Viewport,
) -> Option<FooterFolio> {
    let height = view.height_px as usize;
    let width = view.width_px as usize;
    let mut candidates = page
        .blocks
        .iter()
        .flat_map(|block| &block.lines)
        .filter(|line| reliable(line))
        .filter_map(|line| {
            let text = line.text.trim();
            if text.len() > 3 || !text.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            let number = text.parse().ok().filter(|&number| number > 0)?;
            let quad = line.quad;
            let [left, top, right, bottom] = displayed(view, [quad.x0, quad.y0, quad.x1, quad.y1])?;
            (top >= height * 90 / 100 && bottom < height && right - left <= width / 16).then(|| {
                FooterFolio {
                    number,
                    x: left.midpoint(right) * 1000 / width,
                    y: top.midpoint(bottom) * 1000 / height,
                }
            })
        });
    let first = candidates.next()?;
    candidates.next().is_none().then_some(first)
}

fn has_footer_reset(folios: &[Option<FooterFolio>], pages: &[segment::PageCues]) -> bool {
    let [Some(before), Some(left), Some(right), Some(after)] = folios else {
        return false;
    };
    let comparable =
        |a: &FooterFolio, b: &FooterFolio| a.x.abs_diff(b.x) <= 20 && a.y.abs_diff(b.y) <= 12;
    before.number + 1 == left.number
        && right.number == 1
        && after.number == 2
        && left.number >= 2
        && comparable(before, left)
        && comparable(right, after)
        && pages.iter().zip(folios).all(|(page, folio)| {
            page.page_number
                .is_none_or(|number| folio.is_some_and(|folio| folio.number == number))
        })
}

fn running_margins(
    page: &wellfriendpdf_engine::text::TextSemanticPage,
    view: &Viewport,
) -> [BTreeSet<String>; 2] {
    let mut bands = [BTreeSet::new(), BTreeSet::new()];
    let height = view.height_px as usize;
    for line in page
        .blocks
        .iter()
        .flat_map(|block| &block.lines)
        .filter(|line| reliable(line))
    {
        if line.text.len() > 160
            || printed_page(&line.text).is_some()
            || line
                .text
                .split_whitespace()
                .filter(|word| word.chars().any(char::is_alphabetic))
                .take(2)
                .count()
                < 2
        {
            continue;
        }
        let quad = line.quad;
        let Some([_, top, _, bottom]) = displayed(view, [quad.x0, quad.y0, quad.x1, quad.y1])
        else {
            continue;
        };
        let band = if bottom <= height * 12 / 100 {
            &mut bands[0]
        } else if top >= height * 88 / 100 {
            &mut bands[1]
        } else {
            continue;
        };
        if band.len() < 24 {
            band.insert(
                line.text
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase(),
            );
        }
    }
    bands
}

fn changed_running_margin(window: &[[BTreeSet<String>; 2]]) -> bool {
    let [before, left, right, after] = window else {
        return false;
    };
    (0..2).any(|band| {
        let previous: BTreeSet<_> = before[band].intersection(&left[band]).collect();
        let next: BTreeSet<_> = right[band].intersection(&after[band]).collect();
        !previous.is_empty()
            && !next.is_empty()
            && previous.is_disjoint(&next)
            && previous
                .iter()
                .all(|&line| !right[band].contains(line) && !after[band].contains(line))
            && next
                .iter()
                .all(|&line| !before[band].contains(line) && !left[band].contains(line))
    })
}

fn unique_printed_page<'a>(lines: impl Iterator<Item = &'a str>) -> Option<u32> {
    let mut numbers = lines.filter_map(printed_page);
    let first = numbers.next()?;
    numbers.all(|number| number == first).then_some(first)
}

fn printed_page(line: &str) -> Option<u32> {
    printed_page_numbering(line).map(|(number, _)| number)
}

pub(crate) fn printed_page_numbering(line: &str) -> Option<(u32, Option<u32>)> {
    let mut words = line.split_whitespace();
    let label = words.next()?;
    if !label
        .strip_suffix(':')
        .unwrap_or(label)
        .eq_ignore_ascii_case("page")
    {
        return None;
    }
    let count = |word: &str| {
        (!word.is_empty() && word.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| word.parse::<u32>().ok())
            .flatten()
            .filter(|&count| count > 0)
    };
    let page = count(words.next()?)?;
    let Some(of) = words.next() else {
        return Some((page, None));
    };
    let total = count(words.next()?)?;
    (of.eq_ignore_ascii_case("of") && total >= page && words.next().is_none())
        .then_some((page, Some(total)))
}

#[cfg(test)]
mod packet_cue_tests {
    use super::{preview_packet, unique_printed_page};
    use crate::{Workspace, contracts::SourceRole};
    use wellfriendpdf_engine::authoring::{PageSize, PdfBuilder, StandardFont, TextStyle};

    #[test]
    fn printed_page_cues_require_a_standalone_number_and_agreement() {
        assert_eq!(
            unique_printed_page(["Heading", "Page 2 of 7"].into_iter()),
            Some(2)
        );
        assert_eq!(
            unique_printed_page(["PAGE: 2", "Page 2 of 7"].into_iter()),
            Some(2)
        );
        assert_eq!(
            unique_printed_page(["Page 2", "Page 1 of 7"].into_iter()),
            None
        );
        assert_eq!(
            unique_printed_page(["Page 8 of 7", "Page 1 refers to a footnote"].into_iter()),
            None
        );
    }

    #[test]
    fn stable_margin_change_is_provisional_and_respects_explicit_continuation() {
        let root = tempfile::tempdir().unwrap();
        let workspace = Workspace::open(root.path().join("workspace")).unwrap();
        let style = TextStyle::standard(StandardFont::Helvetica, 12.0);
        for continuous in [false, true] {
            let name = if continuous { "continuous" } else { "packet" };
            let input = root.path().join(format!("{name}.pdf"));
            let mut pdf = PdfBuilder::new();
            for page_no in 1..=5 {
                let page = pdf.add_page(PageSize::LETTER);
                let margin = if page_no <= 2 {
                    "Alpha issue"
                } else {
                    "Beta issue"
                };
                page.draw_text_from_top(margin, 40.0, 38.0, &style).unwrap();
                if continuous {
                    page.draw_text_from_top("Document ID: same", 40.0, 200.0, &style)
                        .unwrap();
                }
            }
            std::fs::write(&input, pdf.to_bytes().unwrap()).unwrap();
            let receipt = workspace.admit(name, SourceRole::Document, &input).unwrap();
            for chunk in 1..=5 {
                let preview = preview_packet(&workspace, receipt.occurrence, chunk).unwrap();
                assert!(preview.provisional);
                assert_eq!(preview.margin_changes, [3]);
                let starts = preview.partitions.unwrap().start_pages;
                if continuous {
                    assert_eq!(starts, [1]);
                } else {
                    assert_eq!(starts, [1, 3]);
                }
            }
        }
    }

    #[test]
    fn lone_footer_numbers_need_two_aligned_sequences_to_suggest_a_reset() {
        let root = tempfile::tempdir().unwrap();
        let workspace = Workspace::open(root.path().join("workspace")).unwrap();
        let style = TextStyle::standard(StandardFont::Helvetica, 12.0);
        for (index, end_x) in [54.0, 340.0].into_iter().enumerate() {
            let input = root.path().join(format!("folio-{index}.pdf"));
            let mut pdf = PdfBuilder::new();
            for (slot, number) in [5, 6, 1, 2].into_iter().enumerate() {
                let page = pdf.add_page(PageSize::LETTER);
                page.draw_text_from_top(
                    "Main body remains independent of pagination",
                    45.0,
                    180.0,
                    &style,
                )
                .unwrap();
                let x = if slot == 3 { end_x } else { 54.0 };
                page.draw_text_from_top(&number.to_string(), x, 760.0, &style)
                    .unwrap();
            }
            std::fs::write(&input, pdf.to_bytes().unwrap()).unwrap();
            let receipt = workspace
                .admit(&format!("folio-{index}"), SourceRole::Document, &input)
                .unwrap();
            for chunk in 1..=4 {
                let preview = preview_packet(&workspace, receipt.occurrence, chunk).unwrap();
                assert!(preview.provisional);
                assert!(preview.pages.iter().all(|page| page.page_number.is_none()));
                let starts = preview.partitions.unwrap().start_pages;
                if index == 0 {
                    assert_eq!(preview.folio_resets, [3]);
                    assert_eq!(starts, [1, 3]);
                } else {
                    assert!(preview.folio_resets.is_empty());
                    assert_eq!(starts, [1]);
                }
            }
        }
    }
}

pub fn pdf_anchors(
    workspace: &Workspace,
    occurrence: u64,
    page: u32,
) -> Result<Vec<templates::Anchor>> {
    pdf_anchors_with_labels(workspace, occurrence, page, None)
}

pub fn pdf_anchors_with_labels(
    workspace: &Workspace,
    occurrence: u64,
    page: u32,
    required_labels: Option<&[String]>,
) -> Result<Vec<templates::Anchor>> {
    pdf_layout_anchors(workspace, occurrence, page, required_labels, false, None)
}

pub(crate) fn pdf_layout_anchors(
    workspace: &Workspace,
    occurrence: u64,
    page: u32,
    required_labels: Option<&[String]>,
    include_table_headers: bool,
    expected_headers: Option<&BTreeSet<String>>,
) -> Result<Vec<templates::Anchor>> {
    let required = normalize_labels(required_labels, &[])?;
    let (engine, _) = pdf_source(workspace, occurrence)?;
    let view = viewport(&engine, page as usize)?;
    let layout_page = layout(&engine, page as usize)?;
    let words = label_lines(&layout_page);
    let view = &view;
    let required = &required;
    let mut anchors: Vec<_> = words
        .into_iter()
        .flat_map(|(label, lines)| {
            lines.into_iter().filter_map(move |line| {
                let box_ = line.quad;
                let [left, top, _, _] = displayed(view, [box_.x0, box_.y0, box_.x1, box_.y1])?;
                let x = (left as u64 * 10_000 / u64::from(view.width_px)) as u16;
                let y = (top as u64 * 10_000 / u64::from(view.height_px)) as u16;
                Some(templates::Anchor {
                    label: label.clone(),
                    role: "label".into(),
                    zone: (y / 2500) as u8,
                    x,
                    y,
                    required: required.contains(&label),
                })
            })
        })
        .take(96)
        .collect();
    if include_table_headers {
        let tables = engine.extract_table_candidates(page as usize).map_err(pdf_error)?;
        let lines: Vec<_> = layout_page.blocks.iter().flat_map(|block| &block.lines)
            .filter(|line| reliable(line))
            .collect();
        for cell in tables.iter().flat_map(|table| &table.cells).filter(|cell| {
            cell.is_header && cell.row == 0 && cell.rowspan == 1 && cell.colspan == 1
        }) {
            let label = templates::normalize_label(&cell.text);
            if label.is_empty() || label.len() > 80 || label.chars().any(char::is_control)
                || expected_headers.is_some_and(|expected| !expected.contains(&label))
            {
                continue;
            }
            let [left, bottom, right, top] = cell.bbox;
            let mut matching = lines.iter().filter(|line| {
                let quad = line.quad;
                quad.x0 >= left.min(right) - 1.0 && quad.x1 <= left.max(right) + 1.0
                    && quad.y0 >= bottom.min(top) - 1.0 && quad.y1 <= bottom.max(top) + 1.0
                    && templates::normalize_label(&line.text) == label
            });
            let Some(line) = matching.next().filter(|_| matching.next().is_none()) else {
                continue;
            };
            let quad = line.quad;
            let Some([x, y, _, _]) = displayed(view, [quad.x0, quad.y0, quad.x1, quad.y1]) else {
                continue;
            };
            let x = (x as u64 * 10_000 / u64::from(view.width_px)) as u16;
            let y = (y as u64 * 10_000 / u64::from(view.height_px)) as u16;
            if anchors.iter().any(|anchor| {
                anchor.role == TABLE_HEADER_ROLE && anchor.label == label && anchor.x == x && anchor.y == y
            }) {
                continue;
            }
            anchors.push(templates::Anchor {
                required: required.contains(&label),
                label,
                role: TABLE_HEADER_ROLE.into(),
                zone: (y / 2500) as u8,
                x,
                y,
            });
            if anchors.len() > 96 {
                return Err(RunError::Invalid("PDF layout exceeds the anchor budget".into()));
            }
        }
    }
    Ok(anchors)
}

fn normalize_labels(labels: Option<&[String]>, defaults: &[&str]) -> Result<BTreeSet<String>> {
    let Some(labels) = labels else {
        return Ok(defaults.iter().map(|label| (*label).to_owned()).collect());
    };
    if labels.len() > 32 {
        return Err(RunError::Invalid("PDF cue labels exceed the limit".into()));
    }
    labels
        .iter()
        .map(|label| {
            normalize_label(label).ok_or_else(|| RunError::Invalid("invalid PDF cue label".into()))
        })
        .collect()
}

fn normalize_label(label: &str) -> Option<String> {
    let label = label.trim();
    (!label.is_empty() && label.len() <= 80 && !label.chars().any(char::is_control))
        .then(|| label.to_lowercase())
}

fn unique_identifier<'a>(
    lines: impl Iterator<Item = &'a str>,
    labels: &BTreeSet<String>,
) -> Option<&'a str> {
    let mut values = lines.filter_map(|line| {
        let (label, value) = line.split_once(':')?;
        labels
            .contains(&normalize_label(label)?)
            .then_some(value.trim())
    });
    let value = values.next()?;
    (!value.is_empty() && value.len() <= 128 && values.next().is_none()).then_some(value)
}

fn label_lines(
    page: &wellfriendpdf_engine::text::TextSemanticPage,
) -> BTreeMap<String, Vec<&wellfriendpdf_engine::text::TextSemanticLine>> {
    let mut labels = BTreeMap::<_, Vec<_>>::new();
    for line in page.blocks.iter().flat_map(|block| &block.lines) {
        if !reliable(line) {
            continue;
        }
        if let Some((key, _)) = line.text.split_once(':') {
            if let Some(key) = normalize_label(key) {
                labels.entry(key).or_default().push(line);
            }
        }
    }
    labels
}

pub(crate) fn pdf_source(
    workspace: &Workspace,
    occurrence: u64,
) -> Result<(ContentEngine, String)> {
    let (receipt, path) = workspace.open_source(occurrence)?;
    let source = receipt.source.expect("stored source is available");
    if source.format != SourceFormat::Pdf {
        return Err(RunError::Invalid(
            "PDF analysis requires a PDF occurrence".into(),
        ));
    }
    Ok((crate::adapters::open_analysis_pdf(&path)?, source.sha256))
}

pub(crate) fn native_lines(
    engine: &ContentEngine,
    page: u32,
    view: &Viewport,
) -> Result<Vec<Line>> {
    let page_layout = layout(engine, page as usize)?;
    Ok(page_layout
        .blocks
        .into_iter()
        .flat_map(|block| block.lines)
        .filter(reliable)
        .filter_map(|line| {
            let quad = line.quad;
            let bounds =
                Rect(displayed(view, [quad.x0, quad.y0, quad.x1, quad.y1])?.map(|n| n as f64));
            Some(Line {
                page,
                bounds,
                text: line.text,
                direction: format!("{:?}", line.direction),
            })
        })
        .collect())
}

fn layout(
    engine: &ContentEngine,
    page: usize,
) -> Result<wellfriendpdf_engine::text::TextSemanticPage> {
    let options = TextSemanticOptions {
        include_structure: false,
        include_chars: false,
        prefer_actual_text: false,
        max_chunks_per_page: 4_096,
        max_chars_per_page: 32_768,
        ..TextSemanticOptions::visible_text()
    };
    engine
        .extract_text_semantic_model(&[page], options)
        .map_err(pdf_error)?
        .pages
        .into_iter()
        .next()
        .ok_or_else(|| RunError::Invalid("PDF reader did not return the requested page".into()))
}

fn reliable(line: &wellfriendpdf_engine::text::TextSemanticLine) -> bool {
    line.provenance_summary.hidden_or_invisible == 0
        && line.provenance_summary.unknown_unmapped == 0
}

pub(crate) fn displayed(view: &Viewport, [x0, y0, x1, y1]: [f64; 4]) -> Option<[usize; 4]> {
    let points =
        [(x0, y0), (x0, y1), (x1, y0), (x1, y1)].map(|(x, y)| view.page_to_pixel_f64(x, y));
    if points.iter().any(|(x, y)| !x.is_finite() || !y.is_finite()) {
        return None;
    }
    let (l, t, r, b) = points.into_iter().fold(
        (
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ),
        |(l, t, r, b), (x, y)| (l.min(x), t.min(y), r.max(x), b.max(y)),
    );
    let width = f64::from(view.width_px);
    let height = f64::from(view.height_px);
    let (l, t, r, b) = (
        l.floor().clamp(0.0, width),
        t.floor().clamp(0.0, height),
        r.ceil().clamp(0.0, width),
        b.ceil().clamp(0.0, height),
    );
    (l < r && t < b).then_some([l as usize, t as usize, r as usize, b as usize])
}

pub(crate) fn original_bounds(view: &Viewport, [l, t, r, b]: [usize; 4]) -> [f64; 4] {
    [(l, t), (l, b), (r, t), (r, b)]
        .into_iter()
        .map(|(x, y)| view.pixel_to_page(x as i32, y as i32))
        .fold(
            [
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ],
            |[l, t, r, b], (x, y)| [l.min(x), t.min(y), r.max(x), b.max(y)],
        )
}

fn pdf_error(error: impl std::fmt::Display) -> RunError {
    RunError::Invalid(format!("PDF analysis could not read the page: {error}"))
}
