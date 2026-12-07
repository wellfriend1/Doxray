//! The synthetic test set (plan §9.1): pages rendered from known text with
//! exact ground truth, deterministic from a seed.
//!
//! A [`SynthSpec`] names a layout, a script, a resolution and degradations.
//! [`generate`] renders the clean page (rustybuzz shaping, glyph-raster
//! rasterization), records every word and symbol box from the ink actually
//! drawn, applies the degradations and maps the truth through them. The
//! result carries:
//!
//! * the degraded image;
//! * the truth as an `ocr_core::Page` on that image (page-relative boxes and
//!   polygons; `size.rotation` and `size.skew_degrees` are the corrections a
//!   reader should apply);
//! * the clean-page truth in pixels and the clean-to-output homography, so
//!   results can be scored in the clean frame;
//! * the clean text-ink mask (glyph coverage at least 50 %), for checking
//!   that binarization keeps the text.

pub mod degrade;
pub mod fonts;
pub mod layout;
pub mod render;
pub mod rng;
pub mod text;

use std::path::Path;

use ocr_core::{
    AlignmentQuality, Block, BoxN, Cell, Direction, Geometry, Line, Page, PageKind, PageSize,
    Paragraph, PointN, Provenance, SelectionElement, SourceRef, Symbol, Table, TextSource,
    TextType, Word, WordRef,
};
use ocr_vision::{Binary, Gray, Homography};
use serde::{Deserialize, Serialize};

pub use degrade::Degradation;
pub use fonts::{FontLibrary, SynthScript};
pub use layout::{GtPage, Layout};
use render::{INK_COVERAGE, Rect};
use rng::Rng;

/// What to generate.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SynthSpec {
    pub seed: u64,
    pub layout: Layout,
    pub script: SynthScript,
    pub dpi: f64,
    #[serde(default)]
    pub degradations: Vec<Degradation>,
}

impl SynthSpec {
    pub fn clean(seed: u64, layout: Layout, dpi: f64) -> SynthSpec {
        SynthSpec {
            seed,
            layout,
            script: SynthScript::Latin,
            dpi,
            degradations: Vec::new(),
        }
    }

    /// The page turned by these clockwise degrees (90, 180, 270), if any.
    pub fn rotation(&self) -> u16 {
        self.degradations
            .iter()
            .map(|d| {
                if let Degradation::Rotate { degrees } = d {
                    *degrees
                } else {
                    0
                }
            })
            .sum::<u16>()
            % 360
    }

    /// The skew applied, in degrees.
    pub fn skew(&self) -> f64 {
        self.degradations
            .iter()
            .map(|d| {
                if let Degradation::Skew { degrees } = d {
                    *degrees
                } else {
                    0.0
                }
            })
            .sum()
    }

    pub fn is_clean(&self) -> bool {
        self.degradations.is_empty()
    }
}

/// A generated page.
#[derive(Clone, Debug)]
pub struct SynthPage {
    pub spec: SynthSpec,
    pub image: Gray,
    pub truth: Page,
    /// Truth on the clean page, in pixels.
    pub clean: GtPage,
    pub clean_size: (u32, u32),
    /// Clean-page pixels to output pixels.
    pub to_output: Homography,
    /// Clean-page text ink (glyph coverage of at least 50 %).
    pub text_ink: Binary,
}

impl SynthPage {
    /// Clean-page word boxes in reading order.
    pub fn clean_word_boxes(&self) -> Vec<Rect> {
        self.clean.words().map(|w| w.rect).collect()
    }
}

/// A4 (210 x 297 mm) at `dpi`: 2480 x 3508 at 300 dpi.
pub fn a4(dpi: f64) -> (u32, u32) {
    (
        (210.0 / 25.4 * dpi).round() as u32,
        (297.0 / 25.4 * dpi).round() as u32,
    )
}

/// Generates one page. `None` when the library has no font for the script.
pub fn generate(spec: &SynthSpec, lib: &FontLibrary) -> Option<SynthPage> {
    if !lib.has_script(spec.script) || !lib.has_script(SynthScript::Latin) {
        return None;
    }
    let mut rng = Rng::new(spec.seed);
    let (w, h) = a4(spec.dpi);
    let mut composer = layout::Composer::new(lib, w, h, spec.dpi, spec.script, rng.fork());
    composer.compose(
        if spec.script.is_cased() || !Layout::ALL.contains(&spec.layout) {
            spec.layout
        } else {
            Layout::SingleColumn
        },
    );
    let clean_gray = Gray {
        width: w,
        height: h,
        data: composer.canvas.gray(),
    };
    let text_ink = Binary {
        width: w,
        height: h,
        data: composer
            .canvas
            .text
            .iter()
            .map(|&c| (c >= INK_COVERAGE) as u8)
            .collect(),
    };
    let clean = composer.page;
    let (image, to_output) = degrade::apply(clean_gray, &spec.degradations, &mut rng.fork());
    let truth = to_page(spec, &clean, &to_output, (image.width, image.height));
    Some(SynthPage {
        spec: spec.clone(),
        image,
        truth,
        clean,
        clean_size: (w, h),
        to_output,
        text_ink,
    })
}

fn geometry(r: &Rect, h: &Homography, size: (u32, u32)) -> Geometry {
    let (w, ht) = (size.0.max(1) as f64, size.1.max(1) as f64);
    let polygon: Vec<PointN> = [(r[0], r[1]), (r[2], r[1]), (r[2], r[3]), (r[0], r[3])]
        .iter()
        .map(|&(x, y)| {
            let (u, v) = h.apply(x, y);
            PointN {
                x: (u / w) as f32,
                y: (v / ht) as f32,
            }
        })
        .collect();
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in &polygon {
        x0 = x0.min(p.x);
        y0 = y0.min(p.y);
        x1 = x1.max(p.x);
        y1 = y1.max(p.y);
    }
    Geometry {
        bbox: BoxN::new(x0, y0, x1, y1),
        polygon: polygon.into(),
    }
}

fn bounds(rects: impl Iterator<Item = Rect>) -> Rect {
    rects.fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |a, r| {
        [
            a[0].min(r[0]),
            a[1].min(r[1]),
            a[2].max(r[2]),
            a[3].max(r[3]),
        ]
    })
}

/// The ground truth as a canonical page on the output image.
fn to_page(spec: &SynthSpec, gt: &GtPage, h: &Homography, size: (u32, u32)) -> Page {
    let direction = if spec.script == SynthScript::Arabic {
        Direction::Rtl
    } else {
        Direction::Ltr
    };
    let provenance = Provenance {
        source: TextSource::Native,
        reads: 1,
        agreement: 1.0,
    };
    let word = |w: &layout::GtWord| Word {
        text: w.text.clone(),
        geometry: geometry(&w.rect, h, size),
        confidence: 1.0,
        text_type: TextType::Printed,
        symbols: w
            .symbols
            .iter()
            .map(|s| Symbol {
                text: s.text.clone(),
                geometry: geometry(&s.rect, h, size),
                confidence: 1.0,
            })
            .collect(),
        provenance: provenance.clone(),
    };
    let mut blocks = Vec::new();
    for (bi, b) in gt.blocks.iter().enumerate() {
        let mut paragraphs = Vec::new();
        for p in &b.paragraphs {
            let lines: Vec<Line> = p
                .iter()
                .filter(|l| !l.words.is_empty())
                .map(|l| Line {
                    geometry: geometry(&bounds(l.words.iter().map(|w| w.rect)), h, size),
                    words: l.words.iter().map(word).collect(),
                    direction,
                })
                .collect();
            let rect = bounds(p.iter().flat_map(|l| l.words.iter().map(|w| w.rect)));
            paragraphs.push(Paragraph {
                geometry: geometry(&rect, h, size),
                lines,
            });
        }
        let rect = bounds(
            b.paragraphs
                .iter()
                .flat_map(|p| p.iter().flat_map(|l| l.words.iter().map(|w| w.rect))),
        );
        blocks.push(Block {
            id: format!("p1-b{bi}"),
            kind: b.kind,
            geometry: geometry(&rect, h, size),
            paragraphs,
            confidence: 1.0,
            label: None,
        });
    }
    let tables = gt
        .tables
        .iter()
        .map(|t| Table {
            geometry: geometry(&t.rect, h, size),
            rows: t.rows,
            cols: t.cols,
            has_ruling: t.ruled,
            confidence: 1.0,
            cells: t
                .cells
                .iter()
                .map(|c| {
                    let lines = &gt.blocks[c.block].paragraphs[c.paragraph];
                    let word_refs: Vec<WordRef> = lines
                        .iter()
                        .take(1)
                        .flat_map(|l| {
                            (0..l.words.len()).map(|wi| WordRef {
                                block: c.block as u32,
                                paragraph: c.paragraph as u32,
                                line: 0,
                                word: wi as u32,
                            })
                        })
                        .collect();
                    Cell {
                        row: c.row,
                        col: c.col,
                        row_span: 1,
                        col_span: 1,
                        header: c.header,
                        text: lines
                            .iter()
                            .flat_map(|l| l.words.iter().map(|w| w.text.clone()))
                            .collect::<Vec<_>>()
                            .join(" "),
                        word_refs,
                        geometry: geometry(&c.rect, h, size),
                        confidence: 1.0,
                    }
                })
                .collect(),
        })
        .collect();
    let selection_elements = gt
        .checkboxes
        .iter()
        .map(|c| SelectionElement {
            geometry: geometry(&c.rect, h, size),
            selected: c.selected,
            confidence: 1.0,
        })
        .collect();
    Page {
        page_no: 1,
        source: SourceRef {
            file_name: format!("synth-{}.png", spec.seed),
            path_in_archive: None,
            file_index: 0,
            page_in_file: 1,
        },
        kind: PageKind::Scanned,
        size: PageSize {
            width_px: size.0,
            height_px: size.1,
            dpi: Some(spec.dpi as f32),
            rotation: (360 - spec.rotation()) % 360,
            skew_degrees: spec.skew() as f32,
            pdf_points: None,
        },
        languages: vec![spec.script.language().into()],
        language_tier: ocr_core::language_tier(&[spec.script.language().into()]),
        scripts: vec![spec.script.code().into()],
        direction,
        blocks,
        tables,
        key_values: vec![],
        selection_elements,
        alignment: AlignmentQuality::Exact,
        confidence: 1.0,
        flags: vec![],
        charged: true,
    }
}

/// Degradation profiles of the standard set, in order.
pub fn profiles(rng: &mut Rng) -> Vec<Vec<Degradation>> {
    let skew = |rng: &mut Rng| {
        let s = rng.range(1.0, 7.0);
        if rng.chance(0.5) { s } else { -s }
    };
    vec![
        vec![],
        vec![
            Degradation::Noise {
                sigma: rng.range(6.0, 14.0),
            },
            Degradation::Jpeg {
                quality: 30 + rng.below(30) as u8,
            },
        ],
        vec![Degradation::Blur {
            sigma: rng.range(0.7, 1.3),
        }],
        vec![Degradation::Skew { degrees: skew(rng) }],
        vec![Degradation::Rotate {
            degrees: [90, 180, 270][rng.below(3)],
        }],
        vec![Degradation::Perspective {
            strength: rng.range(0.4, 1.0),
        }],
        vec![Degradation::Illumination {
            strength: rng.range(0.3, 0.55),
        }],
        vec![Degradation::LowContrast {
            ink: 110 + rng.below(40) as u8,
            paper: 205 + rng.below(30) as u8,
        }],
        vec![
            Degradation::Skew { degrees: skew(rng) },
            Degradation::Noise {
                sigma: rng.range(5.0, 10.0),
            },
            Degradation::Blur { sigma: 0.8 },
            Degradation::Jpeg { quality: 50 },
        ],
    ]
}

/// The standard set: `count` pages cycling through every layout and every
/// degradation profile, with Devanagari and Arabic pages mixed in when
/// fonts for them exist.
pub fn standard_set(count: usize, seed: u64, dpi: f64, lib: &FontLibrary) -> Vec<SynthSpec> {
    let mut rng = Rng::new(seed);
    (0..count)
        .map(|i| {
            let mut page_rng = rng.fork();
            let layout = Layout::ALL[i % Layout::ALL.len()];
            let profs = profiles(&mut page_rng);
            let degradations = profs[(i / Layout::ALL.len()) % profs.len()].clone();
            let script = match i % 11 {
                7 if lib.has_script(SynthScript::Devanagari) => SynthScript::Devanagari,
                9 if lib.has_script(SynthScript::Arabic) => SynthScript::Arabic,
                _ => SynthScript::Latin,
            };
            SynthSpec {
                seed: page_rng.next_u64(),
                layout,
                script,
                dpi,
                degradations,
            }
        })
        .collect()
}

/// A set of `count` pages in the given scripts and layouts, cycling
/// through every script, then every layout, then every degradation profile
/// (shifted each round so each script and layout meets every profile).
/// `ocr-eval synth --scripts ru,uk,sr --layouts ...` writes it; the
/// Cyrillic orientation evidence (`ocr-pipeline` example
/// `orientation_cues`) is measured on it.
pub fn script_set(
    count: usize,
    seed: u64,
    dpi: f64,
    scripts: &[SynthScript],
    layouts: &[Layout],
) -> Vec<SynthSpec> {
    let mut rng = Rng::new(seed);
    let (s, l) = (scripts.len().max(1), layouts.len().max(1));
    (0..count)
        .map(|i| {
            let mut page_rng = rng.fork();
            let profs = profiles(&mut page_rng);
            let profile = (i / s + i / (s * l)) % profs.len();
            SynthSpec {
                seed: page_rng.next_u64(),
                layout: layouts.get((i / s) % l).copied().unwrap_or(Layout::Short),
                script: scripts.get(i % s).copied().unwrap_or(SynthScript::Latin),
                dpi,
                degradations: profs[profile].clone(),
            }
        })
        .collect()
}

/// The metadata written next to each page.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SynthMeta {
    pub spec: SynthSpec,
    pub clean_size: (u32, u32),
    /// Clean-page pixels to output pixels, row-major 3x3.
    pub to_output: [f64; 9],
    pub words: usize,
    pub checkboxes: Vec<(Rect, bool)>,
}

/// Writes `<stem>.png`, `<stem>.truth.json` and `<stem>.meta.json`.
pub fn write_page(page: &SynthPage, dir: &Path, stem: &str) -> std::io::Result<()> {
    let gray = ocr_raster::GrayImage::from_raw(
        page.image.width,
        page.image.height,
        page.image.data.clone(),
    )
    .unwrap_or_default();
    let png =
        ocr_raster::encode_png_gray(&gray).map_err(|e| std::io::Error::other(e.to_string()))?;
    std::fs::write(dir.join(format!("{stem}.png")), png)?;
    std::fs::write(
        dir.join(format!("{stem}.truth.json")),
        serde_json::to_vec_pretty(&page.truth)?,
    )?;
    let meta = SynthMeta {
        spec: page.spec.clone(),
        clean_size: page.clean_size,
        to_output: page.to_output.m,
        words: page.clean.words().count(),
        checkboxes: page
            .clean
            .checkboxes
            .iter()
            .map(|c| (c.rect, c.selected))
            .collect(),
    };
    std::fs::write(
        dir.join(format!("{stem}.meta.json")),
        serde_json::to_vec_pretty(&meta)?,
    )?;
    Ok(())
}
