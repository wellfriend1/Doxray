//! One page through the stage DAG (plan §6):
//!
//! ```text
//! unit → raster → triage ─┬─ cells → native table                    (no model call)
//!                         ├─ born-digital → text-layer words          (no model call)
//!                         ├─ blank → listed, not charged              (no model call)
//!                         └─ scanned → preprocess → layout → read → verify ⇄ reread/consensus
//!                                      → align → tables/forms → confidence → Page
//! ```
//!
//! Triage runs on the reference image before preprocessing: blank and
//! born-digital pages never need the corrections, so they are not computed.
//! CPU stages run on rayon; model calls are async. Each stage's output is
//! checkpointed by content hash: the page itself, the read and the verified
//! read are stored; raster, preprocess and layout are deterministic and
//! recomputed, and their output hash keys the stages after them.

use std::sync::Arc;
use std::time::Instant;

use ocr_core::{FailedPage, OcrError, OcrErrorCode, Page, PageUnit, TextSource};
use ocr_models::{CallContext, Engine, ModelErrorKind, QualityTier};
use ocr_vision::{Gray, check_blank};
use serde::{Deserialize, Serialize};

use crate::assemble::{self, PageMeta};
use crate::calls::{CallStats, Caller};
use crate::checkpoint::{CheckpointKey, Checkpoints, StageRecord, json_hash};
use crate::options::PipelineOptions;
use crate::orient;
use crate::prepare::{self, PreparedPage};
use crate::read::{self, PageRead, ReadFailure};
use crate::verify;

/// What running one page produced.
#[derive(Clone, Debug, PartialEq)]
pub struct PageOutcome {
    pub page_no: u32,
    pub result: Result<Page, FailedPage>,
    /// Stages in order, with whether each came from a checkpoint.
    pub trace: Vec<StageRecord>,
    /// Model calls made for this page (internal only).
    pub stats: CallStats,
}

/// Runs a CPU stage on the rayon pool and awaits it; a panic becomes an
/// internal error for the page, never a crashed worker.
pub async fn cpu<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, OcrError> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    rayon::spawn(move || {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        let _ = tx.send(r);
    });
    match rx.await {
        Ok(Ok(v)) => Ok(v),
        _ => Err(OcrError::new(
            OcrErrorCode::InternalError,
            "a page stage failed",
        )),
    }
}

#[derive(Serialize, Deserialize)]
struct ReadCheckpoint {
    read: PageRead,
    escalation: usize,
    has_next: bool,
}

#[derive(Serialize, Deserialize)]
struct VerifyCheckpoint {
    read: PageRead,
    flags: Vec<ocr_core::PageFlag>,
}

fn failed(page_no: u32, code: OcrErrorCode) -> FailedPage {
    FailedPage {
        page_no,
        code: code.as_str().into(),
        retryable: code.retryable(),
    }
}

/// A unit as `PageUnit` serializes, without its image bytes, borrowed (the
/// page image and a sheet's cells are never copied to hash them).
#[derive(Serialize)]
struct UnitIdentity<'a> {
    page_no: u32,
    source: &'a ocr_core::SourceRef,
    #[serde(skip_serializing_if = "Option::is_none")]
    image: Option<ImageIdentity<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    native_words: Option<&'a Vec<ocr_core::NativeWord>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cells: Option<&'a Vec<Vec<String>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    image_sha256: Option<&'a String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text_sha256: Option<&'a String>,
}

/// `PageImage` with its bytes left empty (they serialize as `""`).
#[derive(Serialize)]
struct ImageIdentity<'a> {
    media_type: &'a str,
    bytes: &'static str,
    width: u32,
    height: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    dpi: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pdf_points: Option<[f32; 2]>,
}

/// The identity of a unit: its content and where it came from. The image
/// is identified by its hash (intake's `image_sha256` when present), not
/// serialized as base64.
fn unit_hash(unit: &PageUnit) -> String {
    let PageUnit {
        page_no,
        source,
        image,
        native_words,
        cells,
        image_sha256,
        text_sha256,
    } = unit;
    let view = UnitIdentity {
        page_no: *page_no,
        source,
        image: image.as_ref().map(|i| ImageIdentity {
            media_type: &i.media_type,
            bytes: "",
            width: i.width,
            height: i.height,
            dpi: i.dpi,
            pdf_points: i.pdf_points,
        }),
        native_words: native_words.as_ref(),
        cells: cells.as_ref(),
        image_sha256: image_sha256.as_ref(),
        text_sha256: text_sha256.as_ref(),
    };
    let image_hash = image.as_ref().map(|_| image_hash(unit));
    json_hash(&(view, image_hash))
}

/// What assembly reads of a unit (its source and the image's size facts):
/// a copy without the image bytes, the text layer or the cells.
fn unit_meta(unit: &PageUnit) -> PageUnit {
    PageUnit {
        page_no: unit.page_no,
        source: unit.source.clone(),
        image: unit.image.as_ref().map(|i| ocr_core::PageImage {
            media_type: i.media_type.clone(),
            bytes: Vec::new(),
            width: i.width,
            height: i.height,
            dpi: i.dpi,
            pdf_points: i.pdf_points,
        }),
        native_words: None,
        cells: None,
        image_sha256: unit.image_sha256.clone(),
        text_sha256: unit.text_sha256.clone(),
    }
}

fn routes_fingerprint(engine: &Engine, ctx: &CallContext<'_>) -> String {
    // The routes that serve this call: the saved table, else the job's
    // model's defaults (QF-6400), so a page read on another model is read again.
    let routes = engine
        .routes_for(ctx)
        .map(|table| table.to_json())
        .unwrap_or_default();
    ocr_core::sha256_hex(
        format!("{}|{:?}|{}", routes, ctx.tier(), ctx.tenant.unwrap_or("")).as_bytes(),
    )
}

/// Runs one page. `total` is the job's page count (for "Page N of M" hints).
pub async fn run_page(
    unit: &PageUnit,
    total: Option<u32>,
    options: &PipelineOptions,
    engine: &Arc<Engine>,
    ctx: &CallContext<'_>,
) -> PageOutcome {
    let store = options.checkpoints.as_deref();
    let mut cp = Checkpoints::new(store);
    let page_no = unit.page_no;
    let uh = unit_hash(unit);
    let routes = routes_fingerprint(engine, ctx);
    let fingerprint = options.page_fingerprint();
    let page_key = CheckpointKey::new(
        "page",
        &[
            uh.as_bytes(),
            &fingerprint,
            routes.as_bytes(),
            &total.unwrap_or(0).to_be_bytes(),
        ],
    );
    let t = Instant::now();
    let cached = cp.get::<Page>(&page_key);
    cp.time("page", t);
    if let Some(page) = cached {
        return PageOutcome {
            page_no,
            result: Ok(page),
            trace: cp.trace,
            stats: CallStats::default(),
        };
    }
    let mut caller = Caller::new(engine, ctx, uh.clone());
    caller.language_hints = crate::options::language_hints(&options.languages);
    let result = run_stages(unit, total, options, &mut caller, &mut cp, &uh, &routes).await;
    if let Ok(page) = &result {
        cp.put(&page_key, page);
    }
    PageOutcome {
        page_no,
        result,
        trace: cp.trace,
        stats: caller.stats,
    }
}

async fn run_stages(
    unit: &PageUnit,
    total: Option<u32>,
    options: &PipelineOptions,
    caller: &mut Caller<'_>,
    cp: &mut Checkpoints<'_>,
    uh: &str,
    routes: &str,
) -> Result<Page, FailedPage> {
    let page_no = unit.page_no;
    let fail = |e: OcrError| failed(page_no, e.code);
    // Cells: native, no model.
    if let Some(cells) = &unit.cells {
        cp.computed("triage", "cells");
        return Ok(assemble::cells_page(page_no, unit, cells));
    }
    let native: Vec<ocr_core::NativeWord> = unit.native_words.clone().unwrap_or_default();
    let native_text = native
        .iter()
        .map(|w| w.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let from_pdf = unit.source.file_name.to_lowercase().ends_with(".pdf")
        || unit.image.as_ref().is_some_and(|i| i.pdf_points.is_some());
    let layer_source = if from_pdf {
        TextSource::TextLayer
    } else {
        TextSource::Native
    };
    let Some(image) = &unit.image else {
        // Nothing to read but the text (Office files): the text is the page.
        cp.computed("triage", "native_text");
        if native.is_empty() {
            return Ok(assemble::blank_page(page_no, unit, 0, 0));
        }
        return Ok(assemble::text_layer_page(
            page_no,
            unit,
            &native,
            layer_source,
            0,
            0,
        ));
    };
    // Raster.
    let t = Instant::now();
    let bytes = image.bytes.clone();
    let gray: Gray = cpu(move || prepare::decode_gray(&bytes))
        .await
        .and_then(|r| r)
        .map_err(fail)?;
    cp.computed("raster", &image_hash(unit));
    cp.time("raster", t);
    let t = Instant::now();
    let (w, h) = (gray.width, gray.height);
    let gray = Arc::new(gray);
    // Triage: born-digital, then blank.
    if !native.is_empty() {
        let g = gray.clone();
        let boxes: Vec<ocr_core::BoxN> = native.iter().map(|w| w.bbox).collect();
        let text = native_text.clone();
        let decision = cpu(move || {
            ocr_vision::triage::decide(
                &text,
                0,
                ocr_vision::triage::coverage_from_word_boxes(&g, &boxes),
            )
        })
        .await
        .map_err(fail)?;
        if decision.born_digital {
            cp.computed("triage", "born_digital");
            cp.time("triage", t);
            return Ok(assemble::text_layer_page(
                page_no,
                unit,
                &native,
                layer_source,
                w,
                h,
            ));
        }
    }
    let g = gray.clone();
    let blank = cpu(move || check_blank(&g)).await.map_err(fail)?;
    if blank.blank {
        cp.computed("triage", "blank");
        cp.time("triage", t);
        return Ok(assemble::blank_page(page_no, unit, w, h));
    }
    cp.computed("triage", "scanned");
    cp.time("triage", t);
    // Preprocess and layout.
    let t_layout = Instant::now();
    let mut settings = options.preprocess;
    settings.script = crate::options::script_hint(&caller.language_hints);
    let g = gray.clone();
    let mut page: Arc<PreparedPage> = Arc::new(
        cpu(move || prepare::prepare(&g, &settings))
            .await
            .map_err(fail)?,
    );
    // Orientation the geometry is unsure of: the model confirms it.
    let mut asked = std::time::Duration::ZERO;
    if prepare::orientation_unsure(&page, &settings) {
        let t = Instant::now();
        let key = CheckpointKey::new(
            "orientation",
            &[
                uh.as_bytes(),
                routes.as_bytes(),
                &serde_json::to_vec(&settings).unwrap_or_default(),
            ],
        );
        let answer = match cp.get::<Option<orient::OrientationAnswer>>(&key) {
            Some(a) => a,
            None => match orient::ask(caller, &gray, page_no, total).await {
                Ok(a) => {
                    cp.put(&key, &a);
                    a
                }
                // No answer keeps the measured orientation; an outage
                // surfaces at the read.
                Err(_) => None,
            },
        };
        let note = match orient::decide(answer) {
            // QF-9605: a turn that would stand clearly measured lines on end is not applied.
            Some(r)
                if r != page.rotation && prepare::turn_against_clear_axis(&page, &settings, r) =>
            {
                "unconfirmed"
            }
            Some(r) if r != page.rotation => {
                let g = gray.clone();
                page = Arc::new(
                    cpu(move || prepare::prepare_rotated(&g, &settings, Some(r)))
                        .await
                        .map_err(fail)?,
                );
                "changed"
            }
            Some(_) => "confirmed",
            None => "unconfirmed",
        };
        cp.computed("rotation", note);
        cp.time("orientation", t);
        asked = t.elapsed();
    }
    let prepared_hash = page.content_hash();
    cp.computed("layout", &prepared_hash);
    // Preprocess and layout, without the orientation question's own time.
    cp.time("layout", t_layout + asked);
    // Read.
    let t = Instant::now();
    let high = caller.ctx.tier() == QualityTier::High;
    let read_key = CheckpointKey::new(
        "read",
        &[
            prepared_hash.as_bytes(),
            routes.as_bytes(),
            &serde_json::to_vec(&(
                options.tiling,
                &options.consensus,
                high,
                page_no,
                total,
                &caller.language_hints,
            ))
            .unwrap_or_default(),
        ],
    );
    let first: ReadCheckpoint = match cp.get::<ReadCheckpoint>(&read_key) {
        Some(r) => r,
        None => {
            let pass = read::first_read(
                caller,
                &page,
                page_no,
                total,
                &options.tiling,
                &options.consensus,
                high,
            )
            .await
            .map_err(|f| match f {
                ReadFailure::Refused => failed(page_no, OcrErrorCode::ContentRefused),
                ReadFailure::Model(e) if e.kind == ModelErrorKind::BudgetExceeded => {
                    failed(page_no, OcrErrorCode::CostLimitReached)
                }
                ReadFailure::Model(e) => failed(page_no, e.code()),
            })?;
            let r = ReadCheckpoint {
                read: pass.read,
                escalation: pass.escalation,
                has_next: pass.has_next,
            };
            cp.put(&read_key, &r);
            r
        }
    };
    cp.time("read", t);
    let t = Instant::now();
    // Verify. A text layer under the scan (not trusted for the words) still
    // says which script the page is printed in.
    let layer_script = crate::script::dominant_script(&native_text);
    let read_hash = json_hash(&first.read);
    let verify_key = CheckpointKey::new(
        "verify",
        &[
            read_hash.as_bytes(),
            prepared_hash.as_bytes(),
            routes.as_bytes(),
            &serde_json::to_vec(&(
                options.verify,
                &options.consensus,
                options.tiling,
                page_no,
                total,
            ))
            .unwrap_or_default(),
            uh.as_bytes(),
        ],
    );
    let verified: VerifyCheckpoint = match cp.get::<VerifyCheckpoint>(&verify_key) {
        Some(v) => v,
        None => {
            let mut read = first.read;
            read::join_table_rows(&mut read);
            let mut flags = Vec::new();
            if first.escalation > 0 {
                flags.push(ocr_core::PageFlag::Escalated);
            }
            let v = verify::verify(
                caller,
                &page,
                page_no,
                total,
                &mut read,
                first.escalation,
                first.has_next,
                &options.verify,
                &options.consensus,
                &options.tiling,
                layer_script,
            )
            .await;
            read::join_table_rows(&mut read);
            for f in v.flags {
                if !flags.contains(&f) {
                    flags.push(f);
                }
            }
            let out = VerifyCheckpoint { read, flags };
            cp.put(&verify_key, &out);
            out
        }
    };
    cp.time("verify", t);
    let t = Instant::now();
    // Align, tables and forms, confidence, assembly.
    let unit_owned = unit_meta(unit);
    let model = options.confidence.clone();
    let p = page.clone();
    let mut page_out = cpu(move || {
        let meta = PageMeta {
            page_no,
            unit: &unit_owned,
        };
        assemble::scanned_page(&meta, &p, &verified.read, verified.flags, &model)
    })
    .await
    .map_err(fail)?;
    // QF-9602: a read page with a little live text (a photo under a printed
    // header) stays a read page; the words over that live text are the PDF's
    // own, so the searchable PDF does not write them twice.
    // QF-9606: words left with estimated boxes on a page read upright (a
    // photo whose measured layout failed) are laid on the text lines measured
    // from the pixels, when those are clearly better.
    if page_out.alignment != ocr_core::AlignmentQuality::Exact && page_out.size.rotation % 360 == 0
    {
        let g = gray.clone();
        let found = cpu(move || crate::photo_lines::find(&g))
            .await
            .map_err(fail)?;
        crate::photo_lines::reflow(&mut page_out, &found);
    }
    assemble::mark_live_text(&mut page_out, &native);
    cp.computed("assemble", &json_hash(&page_out));
    cp.time("assemble", t);
    Ok(page_out)
}

fn image_hash(unit: &PageUnit) -> String {
    unit.image_sha256.clone().unwrap_or_else(|| {
        unit.image
            .as_ref()
            .map(|i| ocr_core::sha256_hex(&i.bytes))
            .unwrap_or_default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocr_core::{BoxN, NativeWord, PageImage, SourceRef};

    /// The identity as it was computed before: a clone of the unit with
    /// the image bytes cleared, and the bytes' hash.
    fn unit_hash_by_clone(unit: &PageUnit) -> String {
        let mut u = unit.clone();
        let image_hash = u.image.as_ref().map(|i| ocr_core::sha256_hex(&i.bytes));
        if let Some(img) = u.image.as_mut() {
            img.bytes.clear();
        }
        json_hash(&(u, image_hash))
    }

    fn full_unit() -> PageUnit {
        let bytes = vec![7u8; 4096];
        PageUnit {
            page_no: 3,
            source: SourceRef {
                file_name: "scan.pdf".into(),
                path_in_archive: Some("in/scan.pdf".into()),
                file_index: 1,
                page_in_file: 2,
            },
            image: Some(PageImage {
                media_type: "image/png".into(),
                width: 640,
                height: 480,
                dpi: Some(150.0),
                pdf_points: Some([612.0, 792.0]),
                bytes: bytes.clone(),
            }),
            native_words: Some(vec![NativeWord {
                text: "Total".into(),
                bbox: BoxN::new(0.1, 0.1, 0.2, 0.15),
            }]),
            cells: Some(vec![vec!["a".into(), String::new()], vec!["b".into()]]),
            image_sha256: Some(ocr_core::sha256_hex(&bytes)),
            text_sha256: Some("t".repeat(64)),
        }
    }

    #[test]
    fn a_unit_is_identified_without_copying_its_image_and_as_before() {
        let unit = full_unit();
        // The same key as before for every field (checkpoints stay valid).
        assert_eq!(unit_hash(&unit), unit_hash_by_clone(&unit));
        let mut bare = unit.clone();
        bare.native_words = None;
        bare.cells = None;
        bare.image_sha256 = None;
        bare.text_sha256 = None;
        bare.image.as_mut().unwrap().dpi = None;
        bare.image.as_mut().unwrap().pdf_points = None;
        assert_eq!(unit_hash(&bare), unit_hash_by_clone(&bare));
        bare.image = None;
        assert_eq!(unit_hash(&bare), unit_hash_by_clone(&bare));
        // Intake's image hash is used, not recomputed from the bytes.
        let mut stated = unit.clone();
        stated.image_sha256 = Some("f".repeat(64));
        assert_ne!(unit_hash(&stated), unit_hash(&unit));
        // Assembly gets the unit's facts without its bytes, words or cells.
        let meta = unit_meta(&unit);
        assert!(meta.image.as_ref().unwrap().bytes.is_empty());
        assert!(meta.native_words.is_none() && meta.cells.is_none());
        let size = |u: &PageUnit| {
            let i = u.image.as_ref().unwrap();
            (i.width, i.height, i.dpi, i.pdf_points, u.source.clone())
        };
        assert_eq!(size(&meta), size(&unit));
    }
}
