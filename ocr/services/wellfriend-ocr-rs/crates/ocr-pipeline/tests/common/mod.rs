//! Test fixtures for the phase C exit checks: synthetic pages from ocr-eval
//! (or text drawn with the synthetic set's painter) as fixtures for the
//! ground-truth model in `ocr_pipeline::testing`, which the tests, the CLI's
//! `--mock-truth` and the worker's end-to-end test share.

#![allow(dead_code)]

use std::sync::OnceLock;

use ocr_core::{BlockKind, BoxN, PageImage, PageUnit, Projective, SourceRef};
use ocr_eval::synth::render::{Canvas, TextPainter};
use ocr_eval::synth::{FontLibrary, GtPage, SynthPage};
pub use ocr_pipeline::testing::*;
use ocr_vision::Gray;

pub fn fonts() -> &'static FontLibrary {
    static LIB: OnceLock<FontLibrary> = OnceLock::new();
    LIB.get_or_init(FontLibrary::load_default)
}

pub fn from_synth(p: &SynthPage) -> Fixture {
    let mut f = from_gt(
        &p.clean,
        p.image.clone(),
        Projective { m: p.to_output.m },
        p.spec.dpi as f32,
    );
    f.rotation = Some(p.truth.size.rotation);
    f
}

fn from_gt(gt: &GtPage, gray: Gray, to_output: Projective, dpi: f32) -> Fixture {
    let mut blocks: Vec<TBlock> = Vec::new();
    for (bi, b) in gt.blocks.iter().enumerate() {
        let table = gt
            .tables
            .iter()
            .find(|t| t.cells.iter().any(|c| c.block == bi));
        let mut lines = Vec::new();
        for (pi, p) in b.paragraphs.iter().enumerate() {
            let cell = table
                .and_then(|t| t.cells.iter().find(|c| c.block == bi && c.paragraph == pi))
                .map(|c| (c.row, c.col));
            for l in p {
                if l.words.is_empty() {
                    continue;
                }
                lines.push(TLine {
                    words: l
                        .words
                        .iter()
                        .map(|w| TWord {
                            text: w.text.clone(),
                            rect: w.rect,
                        })
                        .collect(),
                    cell,
                });
            }
        }
        blocks.push(TBlock {
            kind: b.kind,
            lines,
            header_row: table.is_some(),
        });
    }
    Fixture {
        gray,
        blocks,
        tables: gt
            .tables
            .iter()
            .map(|t| (t.rect, t.rows, t.cols, t.ruled))
            .collect(),
        checkboxes: gt.checkboxes.iter().map(|c| (c.rect, c.selected)).collect(),
        to_output,
        dpi,
        rotation: None,
    }
}

/// Draws paragraphs of text (each paragraph a list of lines) on white
/// paper and records every word's ink box.
pub fn draw_text(
    paragraphs: &[Vec<String>],
    width: u32,
    height: u32,
    dpi: f64,
    size_pt: f64,
    line_spacing: f64,
) -> Fixture {
    let lib = fonts();
    let mut painter = TextPainter::new(lib);
    let mut canvas = Canvas::new(width, height);
    let size = size_pt * dpi / 72.0;
    let margin = dpi * 0.4;
    let line_h = size * line_spacing;
    let space = painter.shape(0, " ", size).advance.max(size * 0.25);
    let mut y = margin;
    let mut blocks = Vec::new();
    for para in paragraphs {
        let mut lines = Vec::new();
        for text in para {
            let baseline = y + size * 0.85;
            let mut x = margin;
            let mut words = Vec::new();
            for w in text.split_whitespace() {
                let shaped = painter.shape(0, w, size);
                let glyphs = painter.draw(&mut canvas, &shaped, x, baseline);
                let rect = glyphs
                    .iter()
                    .filter_map(|g| g.1)
                    .fold(None::<Rect>, |a, r| {
                        Some(a.map_or(r, |a| {
                            [
                                a[0].min(r[0]),
                                a[1].min(r[1]),
                                a[2].max(r[2]),
                                a[3].max(r[3]),
                            ]
                        }))
                    });
                if let Some(rect) = rect {
                    words.push(TWord {
                        text: w.to_owned(),
                        rect,
                    });
                }
                x += shaped.advance + space;
            }
            lines.push(TLine { words, cell: None });
            y += line_h;
        }
        blocks.push(TBlock {
            kind: BlockKind::Text,
            lines,
            header_row: false,
        });
        y += line_h * 0.9;
    }
    Fixture {
        gray: Gray {
            width,
            height,
            data: canvas.gray(),
        },
        blocks,
        tables: vec![],
        checkboxes: vec![],
        to_output: Projective::IDENTITY,
        dpi: dpi as f32,
        rotation: Some(0),
    }
}

/// A PNG page unit for a fixture.
pub fn unit(page_no: u32, name: &str, f: &Fixture) -> PageUnit {
    let img =
        ocr_raster::GrayImage::from_raw(f.gray.width, f.gray.height, f.gray.data.clone()).unwrap();
    let bytes = ocr_raster::encode_png_gray(&img).unwrap();
    PageUnit {
        page_no,
        source: SourceRef {
            file_name: name.into(),
            path_in_archive: None,
            file_index: 0,
            page_in_file: 1,
        },
        image: Some(PageImage {
            media_type: "image/png".into(),
            bytes,
            width: f.gray.width,
            height: f.gray.height,
            dpi: Some(f.dpi),
            pdf_points: None,
        }),
        native_words: None,
        cells: None,
        image_sha256: None,
        text_sha256: None,
    }
}

/// Word match between pipeline output and truth, by text sequence.
pub struct Score {
    pub truth_words: usize,
    pub out_words: usize,
    pub matched: usize,
    pub iou_ge_half: usize,
    pub iou_sum: f64,
    pub text_equal: bool,
}

pub fn score(f: &Fixture, page: &ocr_core::Page) -> Score {
    let truth: Vec<(String, BoxN)> = f
        .words()
        .iter()
        .map(|w| (w.text.clone(), f.output_box(&w.rect)))
        .collect();
    let out: Vec<(String, BoxN)> = page
        .words()
        .map(|(_, w)| (w.text.clone(), w.geometry.bbox))
        .collect();
    let tt: Vec<String> = truth.iter().map(|t| t.0.clone()).collect();
    let ot: Vec<String> = out.iter().map(|t| t.0.clone()).collect();
    let pairs = ocr_pipeline::seqalign::needleman_wunsch(&tt, &ot);
    let mut s = Score {
        truth_words: tt.len(),
        out_words: ot.len(),
        matched: 0,
        iou_ge_half: 0,
        iou_sum: 0.0,
        text_equal: tt == ot,
    };
    for (a, b) in pairs {
        if let (Some(i), Some(j)) = (a, b)
            && tt[i] == ot[j]
        {
            s.matched += 1;
            let iou = truth[i].1.iou(&out[j].1) as f64;
            s.iou_sum += iou;
            if iou >= 0.5 {
                s.iou_ge_half += 1;
            }
        }
    }
    s
}
