//! Bounded PDF grouping and recognition decisions used by general extraction.

use crate::Workspace;
use crate::contracts::{EvidenceBlock, EvidenceRef, Locator, ReportRecord, SourceFormat};
use crate::research::recognition::{self, Budget, ReadAction};
use crate::store::Result;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct LogicalDocument {
    pub id: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_page: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_page: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub whole_source: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<[f64; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region_space: Option<RegionSpace>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub boundary_windows: Vec<BoundaryWindow>,
}

impl LogicalDocument {
    pub(crate) fn pages(&self) -> Option<std::ops::RangeInclusive<u32>> {
        self.first_page.zip(self.last_page).map(|(first, last)| first..=last)
    }

    pub(crate) fn single_page(&self) -> Option<u32> {
        self.first_page.filter(|first| Some(*first) == self.last_page)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RegionSpace {
    OrientedRasterPixels,
}

/// Different reliable identifiers surround an unknown sequence of pages.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct BoundaryWindow {
    pub previous_identifier_page: u32,
    pub next_identifier_page: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provisional_cut_before: Option<u32>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct BoundarySuggestion {
    pub before_page: u32,
    pub provisional: bool,
    pub evidence: [crate::extraction::Citation; 2],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub basis: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct StitchedRow {
    pub document: u32,
    pages: [u32; 2],
    pub columns: Vec<Option<EvidenceRef>>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    continuation_basis: Option<String>,
}

/// Explicit continuation markers that produced no stitched row. They are kept
/// so an unresolved cross-page line item reaches review instead of vanishing.
#[derive(Default)]
pub(crate) struct StitchReport {
    pub rows: Vec<StitchedRow>,
    pub unresolved: Vec<UnresolvedStitch>,
}

pub(crate) struct UnresolvedStitch {
    pub pages: [u32; 2],
    pub reason: &'static str,
}

impl StitchReport {
    /// Stable, bounded finding text sorted by page pair.
    pub(crate) fn finding(&self) -> Option<String> {
        if self.unresolved.is_empty() {
            return None;
        }
        let mut reasons: Vec<&str> = self.unresolved.iter().map(|row| row.reason).collect();
        reasons.sort_unstable();
        reasons.dedup();
        let mut pairs: Vec<[u32; 2]> = self.unresolved.iter().map(|row| row.pages).collect();
        pairs.sort_unstable();
        let pages: Vec<String> = pairs
            .iter()
            .take(4)
            .map(|pair| format!("{}-{}", pair[0], pair[1]))
            .collect();
        Some(format!(
            "cross_page_row_unresolved: {} declared continuation(s) did not resolve ({}) [{}]",
            self.unresolved.len(),
            reasons.join(","),
            pages.join(" "),
        ))
    }
}

pub(crate) fn stitched_rows(
    workspace: &Workspace,
    record: &ReportRecord,
    documents: &[LogicalDocument],
    blocks: &[EvidenceBlock],
) -> Result<StitchReport> {
    use crate::research::segment::{Column, table_continuation};
    use wellfriendpdf_engine::analysis::tables::Table;
    if record
        .source
        .as_ref()
        .is_none_or(|source| source.bytes > 16 << 20)
        || !documents
            .iter()
            .any(|doc| doc.status == "bounded" && doc.pages().is_some_and(|pages| pages.start() < pages.end()))
    {
        return Ok(StitchReport::default());
    }
    let explicit_pages: BTreeSet<_> = blocks
        .iter()
        .filter_map(|block| {
            let Locator::PdfLine { page, .. } = &block.locator else {
                return None;
            };
            matches!(
                block.text.trim().to_ascii_lowercase().as_str(),
                "row continues" | "row continued on next page"
            )
            .then_some(*page)
        })
        .collect();
    let pairs = documents
        .iter()
        .filter(|doc| doc.status == "bounded" && doc.region.is_none())
        .filter_map(|doc| doc.pages().map(|pages| (doc.id, pages)))
        .flat_map(|(id, pages)| (*pages.start()..*pages.end()).map(move |page| (id, page)))
        .map(|(document, page)| (document, page, explicit_pages.contains(&page)));
    // Preserve the bounded table-reading budget and prioritize declared splits.
    let candidates: Vec<_> = pairs
        .clone()
        .filter(|&(_, _, explicit)| explicit)
        .chain(pairs.filter(|&(_, _, explicit)| !explicit))
        .take(16)
        .collect();
    if candidates.is_empty() {
        return Ok(StitchReport::default());
    }
    let (engine, _) = crate::coverage::pdf_source(workspace, record.occurrence)?;
    let mut report = StitchReport::default();
    // Anchor each column on the header text itself. A cell's band is inferred
    // from every item on the page, so a sparse continuation row changes the
    // last band's width and would shift an otherwise identical header.
    let signatures = |table: &Table, frame: [f64; 4], page: u32| -> Option<Vec<Column>> {
        let width = frame[2] - frame[0];
        let count = table.num_cols();
        if !width.is_finite()
            || width <= 0.0
            || !(2..=32).contains(&count)
            || !(2..=128).contains(&table.num_rows())
        {
            return None;
        }
        let mut output = Vec::new();
        for column in 0..count {
            let cell = table.cells.iter().find(|cell| {
                cell.row == 0
                    && cell.col == column
                    && cell.is_header
                    && cell.colspan == 1
                    && cell.rowspan == 1
            })?;
            let text_bounds = blocks.iter().find_map(|block| {
                let Locator::PdfLine {
                    page: at,
                    bounds,
                    ..
                } = &block.locator
                else {
                    return None;
                };
                (*at == page
                    && block.text.trim() == cell.text.trim()
                    && contains(cell.bbox, *bounds))
                .then_some(*bounds)
            });
            let bounds = text_bounds.unwrap_or(cell.bbox);
            let center = (bounds[0].midpoint(bounds[2]) - frame[0]) * 10_000.0 / width;
            if !(0.0..=10_000.0).contains(&center)
                || cell.text.trim().is_empty()
                || cell.text.len() > 80
            {
                return None;
            }
            output.push(Column {
                label: cell.text.trim().into(),
                unit: String::new(),
                center: center.round() as u16,
            });
        }
        Some(output)
    };
    for (document, left_page, explicit) in candidates {
        let right_page = left_page + 1;
        let mut unresolved = |reason| {
            if explicit {
                report.unresolved.push(UnresolvedStitch {
                    pages: [left_page, right_page],
                    reason,
                });
            }
        };
        let (Ok(left_view), Ok(right_view)) = (
            crate::coverage::viewport(&engine, left_page as usize),
            crate::coverage::viewport(&engine, right_page as usize),
        ) else {
            unresolved("page_geometry_unavailable");
            continue;
        };
        if left_view.rotation != 0 || right_view.rotation != 0 {
            unresolved("rotated_page");
            continue;
        }
        let left = engine.extract_table_candidates(left_page as usize).ok();
        let right = engine.extract_table_candidates(right_page as usize).ok();
        let (Some([left]), Some([right])) = (left.as_deref(), right.as_deref()) else {
            unresolved("no_single_table");
            continue;
        };
        let (Some(l_columns), Some(r_columns)) = (
            signatures(left, left_view.media_box, left_page),
            signatures(right, right_view.media_box, right_page),
        ) else {
            unresolved("no_header_signature");
            continue;
        };
        let left_row = left.rows.len() - 1;
        let right_row = 1;
        if !explicit {
            // Without a declaration, require the nonempty row fragments to
            // sit near the page break before considering complementary cells.
            let left_at_break = left.cells.iter().any(|cell| {
                cell.row == left_row
                    && !cell.text.trim().is_empty()
                    && crate::coverage::displayed(&left_view, cell.bbox).is_some_and(
                        |[_, top, _, _]| top >= (left_view.height_px as usize) * 3 / 4,
                    )
            });
            let right_at_break = right.cells.iter().any(|cell| {
                cell.row == right_row
                    && !cell.text.trim().is_empty()
                    && crate::coverage::displayed(&right_view, cell.bbox).is_some_and(
                        |[_, _, _, bottom]| bottom <= (right_view.height_px as usize) / 3,
                    )
            });
            if !(left_at_break && right_at_break) {
                continue;
            }
        }
        let mut cells = Vec::new();
        let mut sides = [false; 2];
        let mut conflict = false;
        for column in 0..l_columns.len() {
            let lhs = left.rows[left_row]
                .get(column)
                .map_or("", |text| text.trim());
            let rhs = right.rows[right_row]
                .get(column)
                .map_or("", |text| text.trim());
            let (page, table, row, value) = match split_side(lhs, rhs) {
                SplitSide::Left => {
                    sides[0] = true;
                    (left_page, left, left_row, lhs)
                }
                SplitSide::Right => {
                    sides[1] = true;
                    (right_page, right, right_row, rhs)
                }
                SplitSide::Empty => {
                    cells.push(None);
                    continue;
                }
                // Both sides carry text: the cell was split inside its value,
                // so neither page holds the whole item.
                SplitSide::Conflict => {
                    conflict = true;
                    break;
                }
            };
            let Some(cell) = table.cells.iter().find(|cell| {
                cell.row == row
                    && cell.col == column
                    && !cell.is_header
                    && cell.rowspan == 1
                    && cell.colspan == 1
            }) else {
                conflict = true;
                break;
            };
            let mut candidates = blocks.iter().filter_map(|block| {
                let Locator::PdfLine {
                    page: index,
                    bounds,
                    ..
                } = &block.locator
                else {
                    return None;
                };
                if *index != page || !contains(cell.bbox, *bounds) || block.text.trim() != value {
                    return None;
                }
                let start = block.text.find(value)?;
                block.cite(start, start + value.len())
            });
            let Some(reference) = candidates.next().filter(|_| candidates.next().is_none()) else {
                conflict = true;
                break;
            };
            cells.push(Some(reference));
        }
        if conflict {
            unresolved("row_conflict");
            continue;
        }
        if table_continuation(
            &l_columns,
            &r_columns,
            true,
            sides == [true, true] && cells.len() == l_columns.len(),
            140,
        )?
        .is_none()
        {
            unresolved("continuation_signature");
            continue;
        }
        report.rows.push(StitchedRow {
            document,
            pages: [left_page, right_page],
            columns: cells,
            status: "review_required".into(),
            continuation_basis: (!explicit).then(|| "aligned_page_edges".into()),
        });
    }
    Ok(report)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SplitSide {
    Left,
    Right,
    Empty,
    Conflict,
}

/// Where a continued row's column value came from. Text on both pages means a
/// value was cut mid-string, which no single page can cite completely.
fn split_side(left: &str, right: &str) -> SplitSide {
    match (left.is_empty(), right.is_empty()) {
        (false, true) => SplitSide::Left,
        (true, false) => SplitSide::Right,
        (true, true) => SplitSide::Empty,
        (false, false) => SplitSide::Conflict,
    }
}

pub(crate) fn group(
    workspace: &Workspace,
    record: &ReportRecord,
    blocks: &[EvidenceBlock],
    labels: Option<&[String]>,
    raster_frames: bool,
    whole_sources: bool,
) -> Result<(Vec<LogicalDocument>, Vec<Option<u32>>)> {
    let pdf = record
        .source
        .as_ref()
        .is_some_and(|source| source.format == SourceFormat::Pdf);
    if raster_frames
        && record.source.as_ref().is_some_and(|source| source.format == SourceFormat::Other)
        && record.findings.iter().any(|finding| finding.code == "recognition_required")
        && let Some(frames) = record.analysis.as_ref().and_then(|summary| summary.physical_units)
        && frames > 0
    {
        return Ok((
            vec![LogicalDocument {
                id: 1,
                first_page: Some(1),
                last_page: Some(frames),
                whole_source: false,
                region: None,
                region_space: None,
                status: if frames == 1 {
                    "bounded"
                } else {
                    "uncertain_boundary"
                }
                .into(),
                boundary_windows: Vec::new(),
            }],
            vec![None; blocks.len()],
        ));
    }
    if whole_sources
        && !blocks.is_empty()
        && record.source.as_ref().is_some_and(|source| source.format == SourceFormat::Other)
    {
        return Ok((
            vec![LogicalDocument {
                id: 1,
                first_page: None,
                last_page: None,
                whole_source: true,
                region: None,
                region_space: None,
                status: "provisional_source".into(),
                boundary_windows: Vec::new(),
            }],
            vec![Some(1); blocks.len()],
        ));
    }
    let Some(pages) = record
        .analysis
        .as_ref()
        .and_then(|analysis| analysis.physical_units)
        .filter(|_| pdf)
    else {
        return Ok((Vec::new(), vec![None; blocks.len()]));
    };
    if !(1..=crate::coverage::MAX_PACKET as u32).contains(&pages) {
        return Err(crate::RunError::Invalid(format!(
            "packet boundary coverage is limited to {} physical pages",
            crate::coverage::MAX_PACKET
        )));
    }
    let chunk = if pages > 1024 { 32 } else { 8 };
    let preview =
        crate::coverage::preview_packet_with_labels(workspace, record.occurrence, chunk, labels)?;
    if preview.pages.len() != pages as usize
        || record
            .source
            .as_ref()
            .is_none_or(|source| source.sha256 != preview.source_sha256)
    {
        return Ok((Vec::new(), vec![None; blocks.len()]));
    }
    // A page with competing identifiers needs its own region decision.
    // Otherwise only distinct explicit identifiers confirm a proposed cut.
    let cuts: BTreeSet<_> = preview
        .partitions
        .into_iter()
        .flat_map(|partition| partition.start_pages)
        .map(|page| page as u32)
        .collect();
    let corroboration: BTreeSet<_> = preview
        .folio_resets
        .into_iter()
        .chain(preview.margin_changes)
        .filter(|page| cuts.contains(page))
        .collect();
    let mut spans = Vec::new();
    let mut start = 1_u32;
    for next in 2..=pages {
        let left = &preview.pages[(next - 2) as usize];
        let right = &preview.pages[(next - 1) as usize];
        if preview.multiple_identifiers.contains(&(next - 1))
            || preview.multiple_identifiers.contains(&next)
            || (cuts.contains(&next)
                && left
                    .document_key
                    .as_ref()
                    .zip(right.document_key.as_ref())
                    .is_some_and(|(left, right)| left != right))
        {
            spans.push((start, next - 1));
            start = next;
        }
    }
    spans.push((start, pages));
    let mut documents = Vec::new();
    for (first, last) in spans {
        let competing = preview.multiple_identifiers.contains(&first);
        if competing {
            let instances = crate::coverage::preview_instances_with_labels(
                workspace,
                record.occurrence,
                first,
                labels,
            );
            if let Ok(instances) = instances
                && instances.regions.len() == 2
            {
                for region in instances.regions {
                    documents.push(LogicalDocument {
                        id: documents.len() as u32 + 1,
                        first_page: Some(first),
                        last_page: Some(last),
                        whole_source: false,
                        region: Some(region),
                        region_space: None,
                        status: "provisional_region".into(),
                        boundary_windows: Vec::new(),
                    });
                }
                continue;
            }
        }
        let mut keys = BTreeSet::<&String>::new();
        let mut complete = true;
        let mut previous_identifier = None;
        let mut boundary_windows = Vec::new();
        for (offset, cues) in preview.pages[(first - 1) as usize..last as usize]
            .iter()
            .enumerate()
        {
            complete &= cues.readable && cues.document_key.is_some();
            if let Some(key) = &cues.document_key {
                let page = first + offset as u32;
                if let Some((previous_page, previous_key)) = previous_identifier
                    && previous_key != key
                    && previous_page + 1 < page
                {
                    let mut possible = corroboration.range(previous_page + 1..=page);
                    let cut = possible.next().copied().filter(|_| possible.next().is_none());
                    boundary_windows.push(BoundaryWindow {
                        previous_identifier_page: previous_page,
                        next_identifier_page: page,
                        provisional_cut_before: cut,
                    });
                }
                previous_identifier = Some((page, key));
                keys.insert(key);
            }
        }
        let status = if !competing && (first == last || (complete && keys.len() == 1)) {
            "bounded"
        } else {
            "uncertain_boundary"
        };
        documents.push(LogicalDocument {
            id: documents.len() as u32 + 1,
            first_page: Some(first),
            last_page: Some(last),
            whole_source: false,
            region: None,
            region_space: None,
            status: status.into(),
            boundary_windows,
        });
    }

    let assignments = blocks
        .iter()
        .map(|block| {
            let Locator::PdfLine { page, bounds, .. } = &block.locator else {
                return None;
            };
            let mut candidates = documents.iter().filter(|doc| {
                doc.pages().is_some_and(|pages| pages.contains(page))
                    && doc.region.is_none_or(|region| contains(region, *bounds))
                    && doc.status != "uncertain_boundary"
            });
            let first = candidates.next()?;
            candidates.next().is_none().then_some(first.id)
        })
        .collect();
    Ok((documents, assignments))
}

fn contains(outer: [f64; 4], inner: [f64; 4]) -> bool {
    let [a, b, c, d] = outer;
    let [x, y, z, w] = inner;
    x >= a.min(c) - 1.0 && z <= a.max(c) + 1.0 && y >= b.min(d) - 1.0 && w <= b.max(d) + 1.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::SourceRole;
    use wellfriendpdf_engine::authoring::{PageSize, PdfBuilder, StandardFont, TextStyle};

    #[test]
    fn isolates_a_page_with_competing_document_identifiers_from_its_neighbors() {
        let root = tempfile::tempdir().unwrap();
        let workspace = Workspace::open(root.path().join("workspace")).unwrap();
        let input = root.path().join("packet.pdf");
        let mut pdf = PdfBuilder::new();
        let style = TextStyle::standard(StandardFont::Helvetica, 12.0);
        for number in 1..=3 {
            let page = pdf.add_page(PageSize::LETTER);
            page.draw_text_from_top(&format!("Document ID: {number}"), 40.0, 42.0, &style)
                .unwrap();
            if number == 2 {
                page.draw_text_from_top("Document ID: another", 40.0, 51.0, &style)
                    .unwrap();
            }
        }
        std::fs::write(&input, pdf.to_bytes().unwrap()).unwrap();
        workspace
            .admit("packet", SourceRole::Document, &input)
            .unwrap();
        workspace.seal().unwrap();
        workspace.publish().unwrap();
        let report = workspace.report(1).unwrap();
        let (documents, _) = group(&workspace, &report.records[0], &[], None, false, false).unwrap();
        assert_eq!(
            documents
                .iter()
                .map(|document| {
                    (
                        document.first_page,
                        document.last_page,
                        document.status.as_str(),
                    )
                })
                .collect::<Vec<_>>(),
            [
                (Some(1), Some(1), "bounded"),
                (Some(2), Some(2), "uncertain_boundary"),
                (Some(3), Some(3), "bounded")
            ]
        );
    }

    fn continued_packet(left: [&str; 4], right: [&str; 4]) -> StitchReport {
        let root = tempfile::tempdir().unwrap();
        let workspace = Workspace::open(root.path().join("workspace")).unwrap();
        let input = root.path().join("continued.pdf");
        let mut pdf = PdfBuilder::new();
        let style = TextStyle::standard(StandardFont::Helvetica, 12.0);
        let header = ["Document ID: 4711", "Qty", "Price", "Note"];
        let columns = [40.0, 250.0, 330.0, 420.0];
        for row in [&left, &right] {
            let page = pdf.add_page(PageSize::LETTER);
            for (text, x) in header.iter().zip(columns) {
                page.draw_text_from_top(*text, x, 40.0, &style).unwrap();
            }
            for (text, x) in row.iter().zip(columns) {
                if !text.is_empty() {
                    page.draw_text_from_top(*text, x, 60.0, &style).unwrap();
                }
            }
        }
        std::fs::write(&input, pdf.to_bytes().unwrap()).unwrap();
        workspace
            .admit("continued", SourceRole::Document, &input)
            .unwrap();
        workspace.seal().unwrap();
        workspace.publish().unwrap();
        let record = workspace.report(1).unwrap().records[0].clone();
        let (_, file) = workspace.open_artifact(1, "evidence.json").unwrap();
        let blocks: Vec<EvidenceBlock> = serde_json::from_reader(std::io::BufReader::new(file)).unwrap();
        let blocks: Vec<_> = blocks
            .into_iter()
            .filter(|block| block.occurrence == record.occurrence && !block.text.is_empty())
            .collect();
        let (documents, _) = group(&workspace, &record, &blocks, None, false, false).unwrap();
        assert_eq!(documents.len(), 1);
        assert_eq!(documents[0].status, "bounded");
        stitched_rows(&workspace, &record, &documents, &blocks).unwrap()
    }

    #[test]
    fn a_continued_row_is_only_stitchable_when_each_value_has_one_owner_page() {
        assert_eq!(split_side("Widget", ""), SplitSide::Left);
        assert_eq!(split_side("", "19.00"), SplitSide::Right);
        assert_eq!(split_side("", ""), SplitSide::Empty);
        assert_eq!(split_side("Widget", "large"), SplitSide::Conflict);
    }

    #[test]
    fn a_continued_table_row_that_splits_inside_a_cell_is_reported_not_dropped() {
        let split = continued_packet(
            ["Widget A", "", "", "row continues"],
            ["", "2", "19.00", ""],
        );
        assert_eq!(
            split.rows.len(),
            1,
            "{:?}",
            split.unresolved.iter().map(|row| row.reason).collect::<Vec<_>>()
        );
        assert!(split.unresolved.is_empty());
        assert_eq!(split.rows[0].columns.len(), 4);

        let conflict = continued_packet(
            ["Widget", "", "", "row continues"],
            ["large", "2", "19.00", ""],
        );
        assert!(conflict.rows.is_empty(), "a split cell cannot be stitched");
        assert_eq!(conflict.unresolved.len(), 1);
        assert_eq!(conflict.unresolved[0].reason, "row_conflict");
        let finding = conflict.finding().unwrap();
        assert!(finding.starts_with("cross_page_row_unresolved: 1 "), "{finding}");
        assert!(finding.contains("(row_conflict) [1-2]"), "{finding}");
    }

    #[test]
    fn unresolved_continuations_produce_a_bounded_deterministic_finding() {
        let mut report = StitchReport::default();
        assert!(report.finding().is_none());
        for (pages, reason) in [
            ([3, 4], "row_conflict"),
            ([1, 2], "no_single_table"),
            ([5, 6], "row_conflict"),
            ([7, 8], "rotated_page"),
            ([9, 10], "no_header_signature"),
        ] {
            report.unresolved.push(UnresolvedStitch { pages, reason });
        }
        let finding = report.finding().unwrap();
        assert!(finding.starts_with("cross_page_row_unresolved: 5 "), "{finding}");
        assert!(
            finding.contains("(no_header_signature,no_single_table,rotated_page,row_conflict)"),
            "{finding}"
        );
        assert!(finding.contains("[1-2 3-4 5-6 7-8]"), "{finding}");
        assert!(!finding.contains("9-10"), "{finding}");
        report.unresolved.truncate(1);
        assert_eq!(
            report.finding().unwrap(),
            "cross_page_row_unresolved: 1 declared continuation(s) did not resolve (row_conflict) [3-4]"
        );
    }
}

/// Relative cost weights, in equivalent microseconds. They rank actions,
/// while request, pixel and provider ledgers remain the hard limits.
#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RecognitionCosts {
    pub fixed_call_micros: u64,
    pub cpu_micros_per_megapixel: u64,
    pub io_micros_per_megapixel: u64,
    pub weighted_micros_per_thousand_tokens: u64,
    pub prompt_tokens: u64,
}

impl Default for RecognitionCosts {
    fn default() -> Self {
        Self {
            fixed_call_micros: 40_000,
            cpu_micros_per_megapixel: 8_000,
            io_micros_per_megapixel: 3_000,
            weighted_micros_per_thousand_tokens: 10_000,
            prompt_tokens: 640,
        }
    }
}

impl RecognitionCosts {
    pub(crate) fn validate(self) -> Result<Self> {
        if self.fixed_call_micros == 0
            || [
                self.fixed_call_micros,
                self.cpu_micros_per_megapixel,
                self.io_micros_per_megapixel,
                self.weighted_micros_per_thousand_tokens,
            ]
            .into_iter()
            .any(|cost| cost > 1_000_000_000)
            || self.prompt_tokens > 16_384
        {
            return Err(crate::RunError::Invalid("invalid recognition cost weights".into()));
        }
        Ok(self)
    }

    fn estimate(self, raster_pixels: u64, payload_pixels: u64) -> (u64, u64) {
        // An accounting proxy, not a provider tokenization or charge quote.
        let submitted_pixels =
            payload_pixels.min(u64::from(crate::providers::MAX_IMAGE_EDGE).pow(2));
        let tokens = self.prompt_tokens + submitted_pixels.div_ceil(32 * 32);
        let raster = raster_pixels
            .saturating_mul(self.cpu_micros_per_megapixel)
            .div_ceil(1_000_000);
        let transfer = (submitted_pixels * self.io_micros_per_megapixel).div_ceil(1_000_000);
        let model = (tokens * self.weighted_micros_per_thousand_tokens).div_ceil(1_000);
        let cost = self.fixed_call_micros + raster + transfer + model;
        (cost, tokens)
    }
}

pub(crate) struct Recognition {
    crops: BTreeMap<String, crate::coverage::Crop>,
    crop_fields: Option<BTreeMap<String, Vec<String>>>,
    whole_pending: bool,
    crops_attempted: usize,
    pixels: u64,
    whole_pixels: u64,
    costs: Option<RecognitionCosts>,
}

impl Recognition {
    pub(crate) fn new(plan: Option<crate::coverage::PagePlan>) -> Self {
        let (crops, pixels) = plan.map_or_else(
            || (BTreeMap::new(), crate::coverage::PIXELS),
            |plan| {
                let pixels = u64::from(plan.source_size[0]) * u64::from(plan.source_size[1]);
                let crops = plan
                    .suggested_crops
                    .into_iter()
                    .map(|crop| (crop.id.clone(), crop))
                    .collect();
                (crops, pixels)
            },
        );
        Self {
            crops,
            crop_fields: None,
            whole_pending: true,
            crops_attempted: 0,
            pixels: pixels.saturating_mul(2),
            whole_pixels: pixels,
            costs: None,
        }
    }

    pub(crate) fn set_costs(&mut self, costs: Option<RecognitionCosts>) {
        self.costs = costs;
    }

    fn estimate(&self, pixels: u64) -> (u64, u64) {
        // The renderer reads the full PDF page even when egress uses a crop.
        self.costs.map_or((pixels.max(1) + 20_000, 0), |costs| {
            costs.estimate(self.whole_pixels, pixels)
        })
    }

    pub(crate) fn prefer_fields(&mut self, anchors: &BTreeMap<String, [f64; 4]>) {
        self.bind_fields(anchors, |crop| crop.pdf_bounds);
    }

    pub(crate) fn after_whole_page(
        plan: crate::coverage::PagePlan,
        anchors: &BTreeMap<String, [f64; 4]>,
    ) -> Self {
        let mut selection = Self::new(Some(plan));
        selection.whole_pending = false;
        selection.pixels = selection.whole_pixels;
        selection.bind_fields(anchors, |crop| {
            let [x, y, w, h] = crop.rect.map(f64::from);
            [x, y, x + w, y + h]
        });
        selection
    }

    fn bind_fields(
        &mut self,
        anchors: &BTreeMap<String, [f64; 4]>,
        bounds: impl Fn(&crate::coverage::Crop) -> [f64; 4],
    ) {
        let nearby = self
            .crops
            .iter()
            .map(|(id, crop)| {
                let fields = anchors
                    .iter()
                    .filter(|(_, anchor)| near_anchor(bounds(crop), **anchor))
                    .map(|(field, _)| field.clone())
                    .collect();
                (id.clone(), fields)
            })
            .collect();
        self.crop_fields = Some(nearby);
    }

    pub(crate) fn next(
        &mut self,
        missing_fields: usize,
        request_slots: usize,
        unresolved: &BTreeSet<&str>,
    ) -> Result<Option<Option<[u32; 4]>>> {
        if request_slots == 0 {
            return Ok(None);
        }
        let mut actions = Vec::new();
        let whole_pixels = self.whole_pixels;
        let mut required = BTreeSet::new();
        if self.whole_pending {
            let (cost, tokens) = self.estimate(whole_pixels);
            actions.push(ReadAction {
                id: "whole".into(),
                gain: 1000_i64 * (missing_fields as i64 + 1),
                cost,
                pixels: whole_pixels,
                tokens,
                charge: 0,
                attempts: vec!["page".into()],
                allowed: true,
            });
            if self.crops_attempted > 0 || request_slots < 4 {
                required.insert("page".into());
            }
        }
        let available = if self.whole_pending {
            self.pixels.saturating_sub(whole_pixels)
        } else {
            self.pixels
        };
        let slots = if self.whole_pending { 4 } else { 2 };
        if request_slots >= slots && missing_fields != 0 && self.crops_attempted < 3 {
            for (id, crop) in &self.crops {
                let ink = crop
                    .foreground
                    .saturating_sub(crop.covered_foreground)
                    .min(1000);
                let gain = if let Some(fields) = &self.crop_fields {
                    let count = fields[id]
                        .iter()
                        .filter(|field| unresolved.contains(field.as_str()))
                        .count();
                    if count == 0 {
                        continue;
                    }
                    // Foreground breaks ties; field obligations dominate.
                    (count as i64) * 2000 + ink as i64
                } else {
                    ink as i64
                };
                let pixels = u64::from(crop.rect[2]) * u64::from(crop.rect[3]);
                let (cost, tokens) = self.estimate(pixels);
                actions.push(ReadAction {
                    id: id.clone(),
                    gain,
                    cost,
                    pixels,
                    tokens,
                    charge: 0,
                    attempts: vec![id.clone()],
                    allowed: pixels <= available,
                });
            }
        }
        let selected = recognition::select(
            &required,
            &actions,
            Budget {
                pixels: self.pixels,
                tokens: u64::MAX,
                charge: 0,
            },
        )?
        .selected;
        match selected.as_deref() {
            Some("whole") => {
                self.whole_pending = false;
                self.pixels -= whole_pixels;
                Ok(Some(None))
            }
            Some(id) => {
                let crop = self.crops.remove(id).expect("selected crop exists");
                self.crops_attempted += 1;
                self.pixels = self
                    .pixels
                    .saturating_sub(u64::from(crop.rect[2]) * u64::from(crop.rect[3]));
                Ok(Some(Some(crop.rect)))
            }
            None => Ok(None),
        }
    }

    pub(crate) fn reserved_requests(&self) -> usize {
        if self.whole_pending { 2 } else { 0 }
    }
}

pub(crate) fn recognition_anchors(
    blocks: &[&EvidenceBlock],
    fields: &[crate::extraction::Field],
) -> BTreeMap<String, [f64; 4]> {
    field_anchors(
        blocks.iter().filter_map(|block| match &block.locator {
            Locator::PdfLine { bounds, .. } => Some((block.text.as_str(), *bounds)),
            _ => None,
        }),
        fields,
    )
}

pub(crate) fn field_anchors<'a>(
    lines: impl Iterator<Item = (&'a str, [f64; 4])>,
    fields: &[crate::extraction::Field],
) -> BTreeMap<String, [f64; 4]> {
    let label = |text: &str| {
        text.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    let mut matches = BTreeMap::new();
    for (text, bounds) in lines {
        let text = label(text.split_once(':').map_or(text, |(left, _)| left));
        matches
            .entry(text)
            .and_modify(|unique| *unique = None)
            .or_insert(Some(bounds));
    }
    fields
        .iter()
        .filter_map(|field| {
            let mut candidates = std::iter::once(&field.label).chain(&field.aliases)
                .filter_map(|alias| matches.get(&label(alias)));
            let candidate = *candidates.next()?;
            (candidates.next().is_none()).then_some(candidate).flatten()
                .map(|bounds| (field.id.clone(), bounds))
        })
        .collect()
}

fn near_anchor(crop: [f64; 4], anchor: [f64; 4]) -> bool {
    let [left, top, right, bottom] = crop;
    let [x0, y0, x1, y1] = anchor;
    let line_height = (y0 - y1).abs().clamp(4.0, 24.0);
    left.min(right) <= x0.max(x1) + 3.0 * line_height
        && left.max(right) >= x0.min(x1) - 3.0 * line_height
        && top.min(bottom) <= y0.max(y1) + 2.0 * line_height
        && top.max(bottom) >= y0.min(y1) - 2.0 * line_height
}
