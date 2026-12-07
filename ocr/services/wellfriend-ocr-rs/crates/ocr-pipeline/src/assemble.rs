//! Builds the canonical `ocr_core::Page` from the verified read: the final
//! (strict) alignment, blocks in reading order, tables, key-value pairs,
//! checkboxes and per-word confidence. Every box is mapped from the
//! corrected frame back to the original image through the recorded
//! preprocessing map before it enters the canonical model.

use ocr_core::{
    AlignmentQuality, Block, BlockKind, BoxN, Direction, Geometry, Line, NativeWord, Page,
    PageFlag, PageKind, PageSize, PageUnit, Paragraph, Provenance, Symbol, Table, TextSource,
    TextType, Word,
};

use crate::align::{AlignedLine, AlignedRegion, Rect};
use crate::confidence::{ConfidenceModel, WordFeatures, plausibility};
use crate::geom::Frame;
use crate::normalize::{ILLEGIBLE, MarkKind, MdBlock, MdKind, MdLine, Zone};
use crate::prepare::{AnchorKind, PreparedPage};
use crate::read::{PageRead, ReadSource, RegionRead};
use crate::script;
use crate::tables::{self, Row};
use crate::verify;

fn round4(v: f32) -> f32 {
    (v * 10_000.0).round() / 10_000.0
}

pub fn page_number_like(text: &str) -> bool {
    let t = text.trim().to_lowercase();
    let t = t.trim_matches(|c: char| c == '-' || c == '–' || c.is_whitespace());
    let t = t.strip_prefix("page").map(str::trim).unwrap_or(t);
    let mut parts = t.split_whitespace();
    let first = parts.next().unwrap_or("");
    let numeric =
        |s: &str| !s.is_empty() && s.chars().all(|c| c.is_numeric() || c == '-' || c == '–');
    match (parts.next(), parts.next(), parts.next()) {
        (None, ..) => numeric(first.trim_matches('-')),
        (Some("of" | "/"), Some(n), None) => numeric(first) && numeric(n),
        _ => false,
    }
}

fn block_kind(
    md: &MdBlock,
    region: &RegionRead,
    anchor: Option<AnchorKind>,
    text: &str,
) -> BlockKind {
    match md.kind {
        MdKind::Mark(MarkKind::Signature) => BlockKind::Signature,
        MdKind::Mark(MarkKind::Stamp) => BlockKind::Stamp,
        MdKind::Mark(MarkKind::Logo) => BlockKind::Logo,
        MdKind::Mark(MarkKind::Image) => BlockKind::Figure,
        MdKind::Table => BlockKind::Table,
        _ if md.zone == Zone::Header => BlockKind::Header,
        _ if md.zone == Zone::Footer => {
            if page_number_like(text) {
                BlockKind::PageNumber
            } else {
                BlockKind::Footer
            }
        }
        MdKind::Heading(1) => BlockKind::Title,
        MdKind::Heading(_) => BlockKind::SectionHeader,
        MdKind::List => BlockKind::List,
        MdKind::Paragraph => match region.kind.as_str() {
            "title" => BlockKind::Title,
            "section_header" => BlockKind::SectionHeader,
            "key_value" => BlockKind::KeyValue,
            "header" => BlockKind::Header,
            "footer" => BlockKind::Footer,
            "page_number" => BlockKind::PageNumber,
            "handwriting" => BlockKind::Handwriting,
            "list" => BlockKind::List,
            _ if anchor == Some(AnchorKind::Margin) && page_number_like(text) => {
                BlockKind::PageNumber
            }
            _ if region.handwriting => BlockKind::Handwriting,
            _ => BlockKind::Text,
        },
    }
}

fn union(a: &Rect, b: &Rect) -> Rect {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

fn bounds(g: impl IntoIterator<Item = BoxN>) -> Option<BoxN> {
    g.into_iter().reduce(|a, b| a.union(&b))
}

/// Stroke-width likelihood at or above which a word is handwriting even
/// without the model's mark.
pub const HANDWRITING_LIKELIHOOD: f64 = 0.85;

/// Whether a word's ink reads as handwriting by stroke-width variance
/// (`ocr_vision::handwriting`). Only on pages analysed at their own
/// resolution: an upscaled low-resolution page shows blurred blobs whose
/// widths say nothing about the pen.
pub fn geometric_handwriting(page: &PreparedPage, rect: &Rect) -> bool {
    page.scale <= 1
        && ocr_vision::handwriting_likelihood(&page.ink_binary, crate::align::to_px(rect))
            .is_some_and(|l| l >= HANDWRITING_LIKELIHOOD)
}

/// Everything assembly needs about the page besides the read.
pub struct PageMeta<'a> {
    pub page_no: u32,
    pub unit: &'a PageUnit,
}

fn page_size(unit: &PageUnit, width: u32, height: u32, rotation: u16, skew: f32) -> PageSize {
    PageSize {
        width_px: width,
        height_px: height,
        dpi: unit.image.as_ref().and_then(|i| i.dpi),
        rotation,
        skew_degrees: skew,
        pdf_points: unit.image.as_ref().and_then(|i| i.pdf_points),
    }
}

/// The canonical page for a scanned page.
pub fn scanned_page(
    meta: &PageMeta<'_>,
    page: &PreparedPage,
    read: &PageRead,
    mut flags: Vec<PageFlag>,
    model: &ConfidenceModel,
) -> Page {
    let frame = &page.frame;
    let th = page.layout.text_height.max(1.0);
    let aligned: Vec<AlignedRegion> = read
        .regions
        .iter()
        .map(|r| verify::align(page, r, true))
        .collect();
    // Typical ink density of a measured word, for the ink-match feature.
    let mut inks: Vec<f64> = aligned
        .iter()
        .flat_map(|a| a.lines.iter().flat_map(|l| l.words.iter()))
        .filter(|w| w.exact)
        .map(|w| page.ink.ink_fraction(crate::align::to_px(&w.rect)))
        .collect();
    inks.sort_by(f64::total_cmp);
    let typical = inks.get(inks.len() / 2).copied().unwrap_or(0.2).max(0.02);

    let mut blocks: Vec<Block> = Vec::new();
    let mut tables: Vec<Table> = Vec::new();
    let mut region_blocks: Vec<(String, Vec<u32>)> = Vec::new();
    let mut marked: Vec<(AlignedLine, MdLine)> = Vec::new();
    let mut qualities: Vec<AlignmentQuality> = Vec::new();
    let mut confidences: Vec<f32> = Vec::new();
    let mut rtl_lines = 0usize;
    let mut ltr_lines = 0usize;
    for (r, a) in read.regions.iter().zip(&aligned) {
        let anchor = r.anchor.map(|i| page.layout.regions[i].kind);
        let mut mine = Vec::new();
        let mut flat = 0usize;
        if a.lines.iter().any(|l| !l.words.is_empty()) {
            qualities.push(a.quality);
        }
        for md in &r.norm.blocks {
            let first_line = flat;
            flat += md.lines.len();
            let text = md
                .lines
                .iter()
                .map(MdLine::text)
                .collect::<Vec<_>>()
                .join(" ");
            let kind = block_kind(md, r, anchor, &text);
            let bi = blocks.len() as u32;
            if let MdKind::Mark(_) = md.kind {
                let g = md
                    .box_hint
                    .map(|b| frame.geometry(&frame.to_px(&b)))
                    .unwrap_or_else(|| frame.geometry(&r.bbox));
                blocks.push(Block {
                    id: format!("p{}-b{bi}", meta.page_no),
                    kind,
                    geometry: g,
                    paragraphs: vec![],
                    confidence: round4(r.legibility),
                    label: md.label.clone(),
                });
                mine.push(bi);
                continue;
            }
            let mut lines_out: Vec<(Line, &AlignedLine, &MdLine)> = Vec::new();
            for (k, mdl) in md.lines.iter().enumerate() {
                let li = first_line + k;
                let Some(al) = a.lines.iter().find(|l| l.model_line == li) else {
                    continue;
                };
                if al.words.is_empty() {
                    continue;
                }
                if al.rtl {
                    rtl_lines += 1;
                } else {
                    ltr_lines += 1;
                }
                let illegible_nearby = mdl.has_illegible();
                let mut words = Vec::with_capacity(al.words.len());
                for w in &al.words {
                    // The model word this aligned word comes from (a
                    // dictionary word of an unspaced run shares it).
                    let wi = w.source;
                    let ink = page.ink.ink_fraction(crate::align::to_px(&w.rect));
                    let f = WordFeatures {
                        consensus_agreement: r.word_agreement(li, wi),
                        reread_agreement: r.reread_agreement(li, wi),
                        alignment_cost: w.cost,
                        ink_match: (ink / typical).min(1.0) as f32,
                        illegible_nearby,
                        legibility: r.legibility,
                        plausibility: plausibility(&w.text),
                        estimated_box: !w.exact,
                    };
                    let conf = if w.text == ILLEGIBLE {
                        0.0
                    } else {
                        model.score(&f)
                    };
                    confidences.push(conf);
                    let hand = r.handwriting
                        || mdl.handwritten.get(wi).copied().unwrap_or(false)
                        || geometric_handwriting(page, &w.rect);
                    words.push(Word {
                        text: w.text.clone(),
                        geometry: frame.geometry_f(w.rect),
                        confidence: conf,
                        text_type: if hand {
                            TextType::Handwriting
                        } else {
                            TextType::Printed
                        },
                        symbols: w
                            .symbols
                            .iter()
                            .map(|s| Symbol {
                                text: s.text.clone(),
                                geometry: frame.geometry_f(s.rect),
                                confidence: conf,
                            })
                            .collect(),
                        provenance: Provenance {
                            source: match r.source {
                                ReadSource::ModelRead => TextSource::ModelRead,
                                ReadSource::Reread => TextSource::Reread,
                                ReadSource::Consensus => TextSource::Consensus,
                            },
                            reads: r.reads.max(1),
                            agreement: round4(r.word_agreement(li, wi)),
                        },
                    });
                }
                let lr = al
                    .words
                    .iter()
                    .map(|w| w.rect)
                    .reduce(|x, y| union(&x, &y))
                    .unwrap_or(al.rect);
                let line = Line {
                    geometry: frame.geometry_f(lr),
                    words,
                    direction: if al.rtl {
                        Direction::Rtl
                    } else {
                        Direction::Ltr
                    },
                };
                if !mdl.marks.is_empty() {
                    marked.push((al.clone(), mdl.clone()));
                }
                lines_out.push((line, al, mdl));
            }
            if lines_out.is_empty() {
                continue;
            }
            // A text block whose every word is handwriting is a handwriting block.
            let kind = if kind == BlockKind::Text
                && lines_out
                    .iter()
                    .all(|(l, ..)| l.words.iter().all(|w| w.text_type == TextType::Handwriting))
            {
                BlockKind::Handwriting
            } else {
                kind
            };
            let block_conf = {
                let ws: Vec<f32> = lines_out
                    .iter()
                    .flat_map(|(l, ..)| l.words.iter().map(|w| w.confidence))
                    .collect();
                round4(ws.iter().sum::<f32>() / ws.len().max(1) as f32)
            };
            if kind == BlockKind::Table {
                let rows: Vec<Row<'_>> = lines_out
                    .iter()
                    .map(|(_, al, mdl)| Row {
                        aligned: al,
                        md: mdl,
                    })
                    .collect();
                let grid = page.layout.grids.iter().find(|g| {
                    crate::geom::overlap(&g.bbox, &r.bbox) * 2
                        >= crate::geom::area(&r.bbox).min(crate::geom::area(&g.bbox))
                });
                let built = match grid {
                    Some(g) => {
                        tables::ruled(frame, g, th, bi, &rows, md.table.as_ref(), block_conf)
                    }
                    None => tables::borderless(frame, bi, &rows, md.table.as_ref(), block_conf),
                };
                if built.reshaped && !flags.contains(&PageFlag::TableReshaped) {
                    flags.push(PageFlag::TableReshaped);
                }
                tables.push(built.table);
            }
            let paragraphs: Vec<Paragraph> = if kind == BlockKind::Table {
                lines_out
                    .into_iter()
                    .map(|(l, ..)| Paragraph {
                        geometry: l.geometry.clone(),
                        lines: vec![l],
                    })
                    .collect()
            } else {
                let lines: Vec<Line> = lines_out.into_iter().map(|(l, ..)| l).collect();
                let g = bounds(lines.iter().map(|l| l.geometry.bbox))
                    .map(Geometry::from_box)
                    .unwrap_or_else(|| frame.geometry(&r.bbox));
                vec![Paragraph { geometry: g, lines }]
            };
            let g = bounds(paragraphs.iter().map(|p| p.geometry.bbox))
                .map(Geometry::from_box)
                .unwrap_or_else(|| frame.geometry(&r.bbox));
            blocks.push(Block {
                id: format!("p{}-b{bi}", meta.page_no),
                kind,
                geometry: g,
                paragraphs,
                confidence: block_conf,
                label: None,
            });
            mine.push(bi);
        }
        region_blocks.push((r.id.clone(), mine));
    }
    // Key-value pairs grounded to word boxes; their blocks become key-value blocks.
    let (key_values, dropped) = tables::key_values(&blocks, &read.key_values, &region_blocks);
    if dropped && !flags.contains(&PageFlag::UnverifiedText) {
        flags.push(PageFlag::UnverifiedText);
    }
    for kv in &key_values {
        if let Some(r) = kv.key_refs.first()
            && blocks[r.block as usize].kind == BlockKind::Text
        {
            blocks[r.block as usize].kind = BlockKind::KeyValue;
        }
    }
    let marked_refs: Vec<(&AlignedLine, &MdLine)> = marked.iter().map(|(a, m)| (a, m)).collect();
    let selection_elements =
        tables::selection_elements(frame, &page.layout.checkboxes, &marked_refs, th);
    if confidences.contains(&0.0) && !flags.contains(&PageFlag::Illegible) {
        flags.push(PageFlag::Illegible);
    }
    let alignment =
        if qualities.is_empty() || qualities.iter().all(|q| *q == AlignmentQuality::Exact) {
            AlignmentQuality::Exact
        } else if qualities.iter().all(|q| *q == AlignmentQuality::Block) {
            AlignmentQuality::Block
        } else {
            AlignmentQuality::Partial
        };
    if page.rotation != 0 && !flags.contains(&PageFlag::RotatedForReading) {
        flags.push(PageFlag::RotatedForReading);
    }
    if page.perspective && !flags.contains(&PageFlag::PerspectiveCorrected) {
        flags.push(PageFlag::PerspectiveCorrected);
    }
    if read.tiles > 1 && !flags.contains(&PageFlag::Tiled) {
        flags.push(PageFlag::Tiled);
    }
    let text: String = blocks
        .iter()
        .flat_map(|b| {
            b.paragraphs.iter().flat_map(|p| {
                p.lines
                    .iter()
                    .flat_map(|l| l.words.iter().map(|w| w.text.as_str()))
            })
        })
        .collect::<Vec<_>>()
        .join(" ");
    let scripts = if read.scripts.is_empty() {
        script::scripts_by_share(&text)
    } else {
        read.scripts.clone()
    };
    let direction = match read.direction.as_deref() {
        Some("rtl") => Direction::Rtl,
        Some("mixed") => Direction::Mixed,
        Some("vertical") => Direction::Vertical,
        Some("ltr") => Direction::Ltr,
        _ if rtl_lines > 0 && ltr_lines > 0 => Direction::Mixed,
        _ if rtl_lines > 0 => Direction::Rtl,
        _ => Direction::Ltr,
    };
    flags.sort_by_key(|f| format!("{f:?}"));
    flags.dedup();
    Page {
        page_no: meta.page_no,
        source: meta.unit.source.clone(),
        kind: PageKind::Scanned,
        size: page_size(
            meta.unit,
            frame.original.0,
            frame.original.1,
            page.rotation,
            page.skew_degrees as f32,
        ),
        languages: read.languages.clone(),
        language_tier: ocr_core::language_tier(&read.languages),
        scripts,
        direction,
        blocks,
        tables,
        key_values,
        selection_elements,
        alignment,
        confidence: round4(if confidences.is_empty() {
            1.0
        } else {
            confidences.iter().sum::<f32>() / confidences.len() as f32
        }),
        flags,
        charged: true,
    }
}

/// A blank page: listed, never charged.
pub fn blank_page(page_no: u32, unit: &PageUnit, width: u32, height: u32) -> Page {
    Page {
        page_no,
        source: unit.source.clone(),
        kind: PageKind::Blank,
        size: page_size(unit, width, height, 0, 0.0),
        languages: vec![],
        language_tier: None,
        scripts: vec![],
        direction: Direction::Ltr,
        blocks: vec![],
        tables: vec![],
        key_values: vec![],
        selection_elements: vec![],
        alignment: AlignmentQuality::Exact,
        confidence: 1.0,
        flags: vec![],
        charged: false,
    }
}

/// Groups text-layer words into lines (same baseline band, in stream order)
/// and lines into blocks (vertical gaps over 1.2 line heights).
pub fn text_layer_page(
    page_no: u32,
    unit: &PageUnit,
    words: &[NativeWord],
    source: TextSource,
    width: u32,
    height: u32,
) -> Page {
    let mut lines: Vec<Vec<&NativeWord>> = Vec::new();
    for w in words.iter().filter(|w| !w.text.trim().is_empty()) {
        let same = lines.last().is_some_and(|l| {
            let last = l[l.len() - 1];
            let (a, b) = (&last.bbox, &w.bbox);
            let overlap = a.y1.min(b.y1) - a.y0.max(b.y0);
            overlap > 0.5 * a.height().min(b.height()) && b.x0 >= a.x0 - 0.01
        });
        if same {
            lines.last_mut().expect("non-empty").push(w);
        } else {
            lines.push(vec![w]);
        }
    }
    let provenance = Provenance {
        source,
        reads: 1,
        agreement: 1.0,
    };
    let mut blocks: Vec<Block> = Vec::new();
    let mut current: Vec<Line> = Vec::new();
    let mut last_box: Option<BoxN> = None;
    let flush = |current: &mut Vec<Line>, blocks: &mut Vec<Block>| {
        if current.is_empty() {
            return;
        }
        let lines = std::mem::take(current);
        let g = Geometry::from_box(bounds(lines.iter().map(|l| l.geometry.bbox)).expect("lines"));
        let bi = blocks.len();
        blocks.push(Block {
            id: format!("p{page_no}-b{bi}"),
            kind: BlockKind::Text,
            geometry: g.clone(),
            paragraphs: vec![Paragraph { geometry: g, lines }],
            confidence: 1.0,
            label: None,
        });
    };
    for l in lines {
        let lb = bounds(l.iter().map(|w| w.bbox)).expect("words");
        if let Some(prev) = last_box
            && (lb.y0 - prev.y1 > 1.2 * prev.height().max(lb.height()) || lb.y1 < prev.y0)
        {
            flush(&mut current, &mut blocks);
        }
        last_box = Some(lb);
        let text: String = l
            .iter()
            .map(|w| w.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let rtl = script::dominant_script(&text).is_some_and(script::is_rtl);
        current.push(Line {
            geometry: Geometry::from_box(lb),
            words: l
                .iter()
                .map(|w| Word {
                    text: w.text.clone(),
                    geometry: Geometry::from_box(w.bbox),
                    confidence: 1.0,
                    text_type: TextType::Printed,
                    symbols: vec![],
                    provenance: provenance.clone(),
                })
                .collect(),
            direction: if rtl { Direction::Rtl } else { Direction::Ltr },
        });
    }
    flush(&mut current, &mut blocks);
    let text: String = words
        .iter()
        .map(|w| w.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    Page {
        page_no,
        source: unit.source.clone(),
        kind: PageKind::BornDigital,
        size: page_size(unit, width, height, 0, 0.0),
        languages: vec![],
        language_tier: None,
        scripts: script::scripts_by_share(&text),
        direction: Direction::Ltr,
        blocks,
        tables: vec![],
        key_values: vec![],
        selection_elements: vec![],
        alignment: AlignmentQuality::Exact,
        confidence: 1.0,
        flags: vec![],
        charged: true,
    }
}

/// Spreadsheet cells: one table, words on an even grid (no image to measure).
/// Empty slots get no cell and empty rows no paragraph (the table's `rows`
/// and `cols` keep the grid, and renderers fill missing slots empty), so a
/// sparse sheet costs what it holds, not its extent; the first row keeps
/// its empty slots so it still reads as the header row.
pub fn cells_page(page_no: u32, unit: &PageUnit, cells: &[Vec<String>]) -> Page {
    let rows = cells.len().max(1);
    let cols = cells.iter().map(Vec::len).max().unwrap_or(1).max(1);
    let (cw, rh) = (1.0 / cols as f32, 1.0 / rows as f32);
    let provenance = Provenance {
        source: TextSource::Native,
        reads: 1,
        agreement: 1.0,
    };
    let mut paragraphs = Vec::new();
    let mut table_cells = Vec::new();
    for (r, row) in cells.iter().enumerate() {
        let mut words = Vec::new();
        // The paragraph this row's words land in, if it has any.
        let paragraph = paragraphs.len() as u32;
        for (c, cell) in row.iter().enumerate() {
            if r > 0 && cell.trim().is_empty() {
                continue;
            }
            let cb = BoxN::new(
                c as f32 * cw,
                r as f32 * rh,
                (c + 1) as f32 * cw,
                (r + 1) as f32 * rh,
            );
            let toks: Vec<&str> = cell.split_whitespace().collect();
            let start = words.len();
            let n = toks.len().max(1) as f32;
            for (k, t) in toks.iter().enumerate() {
                let wb = BoxN::new(
                    cb.x0 + cb.width() * k as f32 / n,
                    cb.y0,
                    cb.x0 + cb.width() * (k + 1) as f32 / n,
                    cb.y1,
                );
                words.push(Word {
                    text: (*t).to_owned(),
                    geometry: Geometry::from_box(wb),
                    confidence: 1.0,
                    text_type: TextType::Printed,
                    symbols: vec![],
                    provenance: provenance.clone(),
                });
            }
            table_cells.push(ocr_core::Cell {
                row: r as u32,
                col: c as u32,
                row_span: 1,
                col_span: 1,
                header: r == 0,
                text: toks.join(" "),
                word_refs: (start..words.len())
                    .map(|w| ocr_core::WordRef {
                        block: 0,
                        paragraph,
                        line: 0,
                        word: w as u32,
                    })
                    .collect(),
                geometry: Geometry::from_box(cb),
                confidence: 1.0,
            });
        }
        if words.is_empty() {
            continue;
        }
        let rb = BoxN::new(0.0, r as f32 * rh, 1.0, (r + 1) as f32 * rh);
        paragraphs.push(Paragraph {
            geometry: Geometry::from_box(rb),
            lines: vec![Line {
                geometry: Geometry::from_box(rb),
                words,
                direction: Direction::Ltr,
            }],
        });
    }
    let all = Geometry::from_box(BoxN::new(0.0, 0.0, 1.0, 1.0));
    Page {
        page_no,
        source: unit.source.clone(),
        kind: PageKind::Cells,
        size: PageSize {
            width_px: (cols * 100) as u32,
            height_px: (rows * 20) as u32,
            dpi: None,
            rotation: 0,
            skew_degrees: 0.0,
            pdf_points: None,
        },
        languages: vec![],
        language_tier: None,
        scripts: vec![],
        direction: Direction::Ltr,
        blocks: vec![Block {
            id: format!("p{page_no}-b0"),
            kind: BlockKind::Table,
            geometry: all.clone(),
            paragraphs,
            confidence: 1.0,
            label: None,
        }],
        tables: vec![Table {
            geometry: all,
            rows: rows as u32,
            cols: cols as u32,
            cells: table_cells,
            has_ruling: false,
            confidence: 1.0,
        }],
        key_values: vec![],
        selection_elements: vec![],
        alignment: AlignmentQuality::Exact,
        confidence: 1.0,
        flags: vec![],
        charged: true,
    }
}

/// The frame of a page with no preprocessing.
pub fn identity_frame(width: u32, height: u32) -> Frame {
    Frame::identity(width, height)
}

/// QF-9602: on a read page that also carries live text (a photo with a
/// printed header or footer), the words read where that live text is are
/// marked as the PDF's own text (`TextSource::TextLayer`): the searchable PDF
/// keeps the original page with that text live and does not write those
/// words a second time. A word counts as live when the centre of its box is
/// inside a live word's box (grown by a fifth of its height on every side).
/// Returns how many words were marked.
pub fn mark_live_text(page: &mut Page, native: &[NativeWord]) -> usize {
    if native.is_empty() {
        return 0;
    }
    let live: Vec<BoxN> = native
        .iter()
        .filter(|w| !w.text.trim().is_empty())
        .map(|w| {
            let pad = w.bbox.height() * 0.2;
            BoxN::new(
                w.bbox.x0 - pad,
                w.bbox.y0 - pad,
                w.bbox.x1 + pad,
                w.bbox.y1 + pad,
            )
        })
        .collect();
    let mut marked = 0;
    for block in &mut page.blocks {
        for para in &mut block.paragraphs {
            for line in &mut para.lines {
                for word in &mut line.words {
                    let c = word.geometry.bbox.center();
                    if live
                        .iter()
                        .any(|b| c.x >= b.x0 && c.x <= b.x1 && c.y >= b.y0 && c.y <= b.y1)
                    {
                        word.provenance.source = TextSource::TextLayer;
                        marked += 1;
                    }
                }
            }
        }
    }
    marked
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocr_core::SourceRef;

    #[test]
    fn words_read_over_live_text_are_marked_as_the_pdfs_own() {
        // QF-9602: a photo page with a live header; the header words read off the raster are the PDF's own text.
        let unit = PageUnit {
            page_no: 1,
            source: SourceRef {
                file_name: "paper.pdf".into(),
                path_in_archive: None,
                file_index: 0,
                page_in_file: 1,
            },
            image: None,
            native_words: None,
            cells: None,
            image_sha256: None,
            text_sha256: None,
        };
        let read = |text: &str, b: BoxN| NativeWord {
            text: text.into(),
            bbox: b,
        };
        let words = vec![
            read("2024", BoxN::new(0.034, 0.012, 0.075, 0.022)),
            read("Electronics", BoxN::new(0.10, 0.012, 0.20, 0.022)),
            read("Circuit", BoxN::new(0.30, 0.50, 0.40, 0.52)),
        ];
        let mut page = text_layer_page(1, &unit, &words, TextSource::ModelRead, 100, 100);
        let native = vec![
            read("2024", BoxN::new(0.034, 0.011, 0.076, 0.023)),
            read("Electronics", BoxN::new(0.10, 0.011, 0.20, 0.023)),
        ];
        assert_eq!(mark_live_text(&mut page, &native), 2);
        let sources: Vec<(String, TextSource)> = page
            .words()
            .map(|(_, w)| (w.text.clone(), w.provenance.source))
            .collect();
        assert!(sources.contains(&("2024".into(), TextSource::TextLayer)));
        assert!(sources.contains(&("Electronics".into(), TextSource::TextLayer)));
        assert!(
            sources.contains(&("Circuit".into(), TextSource::ModelRead)),
            "the photo's words stay read: {sources:?}"
        );
        assert_eq!(mark_live_text(&mut page, &[]), 0);
    }

    #[test]
    fn page_numbers_are_recognized() {
        for t in ["7", "Page 3", "page 3 of 12", "- 4 -", "3 / 9"] {
            assert!(page_number_like(t), "{t}");
        }
        for t in ["Page", "Total 3", "Chapter 3 begins"] {
            assert!(!page_number_like(t), "{t}");
        }
    }

    #[test]
    fn text_layer_words_group_into_lines_and_blocks() {
        let w = |t: &str, x0: f32, y0: f32| NativeWord {
            text: t.into(),
            bbox: BoxN::new(x0, y0, x0 + 0.08, y0 + 0.02),
        };
        let words = vec![
            w("Hello", 0.1, 0.1),
            w("world", 0.2, 0.1),
            w("again", 0.1, 0.13),
            w("Far", 0.1, 0.5),
        ];
        let unit = PageUnit {
            page_no: 1,
            source: SourceRef {
                file_name: "a.pdf".into(),
                path_in_archive: None,
                file_index: 0,
                page_in_file: 1,
            },
            image: None,
            native_words: Some(words.clone()),
            cells: None,
            image_sha256: None,
            text_sha256: None,
        };
        let p = text_layer_page(1, &unit, &words, TextSource::TextLayer, 100, 100);
        assert_eq!(p.text(), "Hello world\nagain\n\nFar");
        assert_eq!(p.kind, PageKind::BornDigital);
    }
}
