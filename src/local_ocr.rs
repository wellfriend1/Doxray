//! Positioned, replayable OCR from operator-installed local engines.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wellfriendpdf_engine::{OcrEngine, OcrImage, OcrOptions, OcrPage};
use wellfriendpdf_ocr_tesseract::TesseractEngine;

use crate::contracts::{SourceVersion, digest};
use crate::ocr_languages;
use crate::providers::{check_complete_raster, recognition_crop, recognition_frame};
use crate::store::{Result, read_optional_json, replace_json};
use crate::{RunError, Workspace};

mod ppocr;
mod reading_order;

const WHOLE_PSM: u32 = 3;
const CROP_PSM: u32 = 6;
const VERTICAL_PSM: u32 = 5;
const SPARSE_PSM: u32 = 11;
const MAX_EDGE: u32 = 3600;
const COMPACT_TESSERACT_EDGE: u32 = 1600;
const MAX_WORDS: usize = 4096;
const MAX_TEXT_BYTES: usize = 64 * 1024;
pub(crate) const MAX_RECEIPT_BYTES_PER_SOURCE: usize = 4 * 1024 * 1024;
pub(crate) const MAX_RECEIPT_BYTES_PER_JOB: usize = 32 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Profile {
    recipe: u32,
    engine_version: String,
    binary_sha256: String,
    language: String,
    traineddata_sha256: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    additional_languages: Vec<LanguageData>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ppocr_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    ppocr_column_order: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    hybrid_ppocr: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    issuer_graph_ppocr: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    tesseract_model_only_tsv: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    compact_tesseract: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct LanguageData {
    language: String,
    traineddata_sha256: String,
}

pub(crate) struct Engine {
    engine: TesseractEngine,
    pub profile: Profile,
    cache: PathBuf,
    languages: Vec<String>,
    ppocr: Option<ppocr::Engine>,
}

impl Engine {
    pub(crate) fn open(
        cache: PathBuf, selection: &[String], recognition_profile: u32, receipt_layout: bool,
    ) -> Result<Option<Self>> {
        ocr_languages::validate(selection)?;
        let binary = ocr_languages::binary();
        let data = ocr_languages::data_directory();
        let defaults = [ocr_languages::DEFAULT.to_owned()];
        let languages = if selection.is_empty() { &defaults } else { selection };
        if !binary.try_exists()? {
            if !selection.is_empty() {
                return Err(RunError::Conflict("Tesseract is unavailable for the selected OCR languages".into()));
            }
            return Ok(None);
        }
        let mut packs = Vec::with_capacity(languages.len());
        for language in languages {
            let path = data.join(format!("{language}.traineddata"));
            if !path.try_exists()? {
                if selection.is_empty() {
                    return Ok(None);
                }
                return Err(RunError::Conflict(format!("OCR language pack is not installed: {language}")));
            }
            packs.push(LanguageData {
                language: language.clone(),
                traineddata_sha256: file_hash(&path, 64 * 1024 * 1024)?,
            });
        }
        // Older builds could cache empty reads for model-only directories.
        let tesseract_model_only_tsv = !data.join("configs/tsv").try_exists()?;
        let mut engine = TesseractEngine::with_path(&binary)
            .map_err(|_| RunError::Invalid("configured Tesseract executable could not start".into()))?
            .with_tessdata(data);
        if recognition_profile >= 14 || !selection.is_empty() {
            engine = engine.with_selected_languages_only();
        }
        if recognition_profile >= 14 {
            engine = engine.with_timeout(std::time::Duration::from_secs(30));
        }
        let primary = packs.remove(0);
        let ppocr = if recognition_profile >= 16 {
            ppocr::Engine::open(languages, recognition_profile >= 19 && !receipt_layout)?
        } else {
            None
        };
        let compact_tesseract = match std::env::var("DOXRAY_TESSERACT_COMPACT").as_deref() {
            Ok("1") => ppocr.is_none(),
            Ok("0") | Err(std::env::VarError::NotPresent) => false,
            _ => return Err(RunError::Invalid("DOXRAY_TESSERACT_COMPACT must be 0 or 1".into())),
        };
        let profile = Profile {
            recipe: match recognition_profile {
                16.. => 4,
                14..=15 => 3,
                _ if selection.is_empty() => 1,
                _ => 2,
            },
            engine_version: engine.version().unwrap_or_else(|| "unknown".into()),
            binary_sha256: file_hash(&binary, 32 * 1024 * 1024)?,
            language: primary.language,
            traineddata_sha256: primary.traineddata_sha256,
            additional_languages: packs,
            ppocr_sha256: ppocr.as_ref().map(|engine| engine.fingerprint.clone()),
            ppocr_column_order: recognition_profile >= 17 && ppocr.is_some() && !receipt_layout,
            hybrid_ppocr: ppocr.as_ref().is_some_and(ppocr::Engine::uses_receipt_arithmetic),
            issuer_graph_ppocr: ppocr.as_ref().is_some_and(ppocr::Engine::uses_issuer_graph),
            tesseract_model_only_tsv,
            compact_tesseract,
        };
        Ok(Some(Self { engine, profile, cache, languages: languages.to_vec(), ppocr }))
    }

    pub(crate) fn read(
        &self,
        input: &Input,
        page: u32,
        crop: Option<[u32; 4]>,
    ) -> Result<Receipt> {
        let key = digest(serde_json::to_vec(&(
            &self.profile, input.occurrence, &input.source.sha256, page, crop,
        ))?);
        let path = self.cache.join(format!("{key}.json"));
        if let Some(receipt) = read_optional_json::<Receipt>(&path)? {
            receipt.verify(input.occurrence, &input.source.sha256)?;
            let expected_crop = crop.unwrap_or([0, 0, receipt.size[0], receipt.size[1]]);
            if receipt.body.profile != self.profile || receipt.page != page || receipt.crop != expected_crop {
                return Err(RunError::Invalid("local OCR checkpoint does not match its request".into()));
            }
            return Ok(receipt);
        }
        let start = Instant::now();
        let (frame, locator, omissions) = recognition_frame(&input.path, input.source.format, page)?;
        check_complete_raster(&omissions)?;
        let size = [frame.width(), frame.height()];
        let (region, bounds) = recognition_crop(frame, crop)?;
        let long = region.width().max(region.height());
        let adaptive = self.profile.recipe >= 3;
        let neural = self.ppocr.as_ref().filter(|_| crop.is_none());
        let edge = if crop.is_none() && self.profile.compact_tesseract {
            long.min(COMPACT_TESSERACT_EDGE)
        } else if neural.is_none() && adaptive && region.width().min(region.height()) < 1100 {
            long.saturating_mul(2).min(MAX_EDGE)
        } else {
            long.min(MAX_EDGE)
        };
        let raster = ocr_raster::prepare::rescale_long_edge(&region, edge);
        let raster_size = [raster.width(), raster.height()];
        let (result, raster_sha256, mut pass, regions) = if let Some(engine) = neural {
            let read = engine.recognize(raster.width(), raster.height(), raster.as_raw())?;
            let reader = if engine.tiny { ReadEngine::PpocrV6Tiny } else { ReadEngine::PpocrV5Latin };
            (read.page, digest(raster.as_raw()), Some(ReadPass {
                attempts: 1, segmentation_mode: None, engine: Some(reader), layout_order: None,
            }), read.regions)
        } else {
            let gray = ocr_raster::to_gray(&raster).into_raw();
            let image = OcrImage { width: raster.width(), height: raster.height(), gray };
            let (page, pass) = self.read_tesseract(&image, &locator, bounds[2], crop.is_some())?;
            (page, digest(&image.gray), pass, None)
        };
        let mut lines = positioned_lines(result, raster_size, bounds)?;
        let layout_order = regions.as_ref().map(|regions| {
            reading_order::learned(
                &mut lines, regions, size, raster_size,
                neural.is_some_and(|engine| engine.region_geometry),
                neural.is_some_and(ppocr::Engine::uses_xycut),
            )
        });
        if let Some(pass) = &mut pass {
            pass.layout_order = layout_order;
        }
        if layout_order != Some(true) && self.profile.ppocr_column_order && neural.is_some() {
            reading_order::recover(&mut lines, size);
        }
        let body = Body {
            profile: self.profile.clone(),
            occurrence: input.occurrence,
            source_sha256: input.source.sha256.clone(),
            page,
            size,
            crop: bounds,
            locator,
            raster_sha256,
            raster_size,
            lines,
            pass,
        };
        let id = digest(serde_json::to_vec(&body)?);
        let receipt = Receipt {
            id,
            body,
            elapsed_micros: start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64,
        };
        fs::create_dir_all(&self.cache)?;
        replace_json(&path, &receipt)?;
        Ok(receipt)
    }

    fn read_tesseract(
        &self, image: &OcrImage, locator: &Value, source_width: u32, cropped: bool,
    ) -> Result<(OcrPage, Option<ReadPass>)> {
        let dpi = locator["dpi"].as_u64().and_then(|dpi| u32::try_from(dpi).ok()).unwrap_or(300);
        let mut opts = OcrOptions {
            languages: self.languages.clone(),
            dpi: ((u64::from(dpi) * u64::from(image.width)) / u64::from(source_width)).clamp(70, 1200) as u32,
            psm: Some(if self.profile.language.ends_with("_vert") {
                VERTICAL_PSM
            } else if cropped {
                CROP_PSM
            } else {
                WHOLE_PSM
            }),
        };
        let adaptive = self.profile.recipe >= 3;
        let mut result = self.engine.recognize(image, &opts);
        let mut adopted_psm = opts.psm;
        let mut attempts = 1;
        if adaptive && !cropped && !self.profile.compact_tesseract && adopted_psm != Some(VERTICAL_PSM)
            && result.as_ref().is_ok_and(|page| needs_reread(page, self.profile.recipe))
        {
            opts.psm = Some(if self.profile.recipe >= 4 { CROP_PSM } else { SPARSE_PSM });
            attempts += 1;
            if let Ok(alternate) = self.engine.recognize(image, &opts) {
                let initial = result.as_ref().map_or(0, quality_score);
                if quality_score(&alternate) > initial.saturating_add(initial / 8)
                    && (self.profile.recipe < 4 || reliable_word_count(&alternate) * 3 >= alternate.words.len() * 2)
                {
                    result = Ok(alternate);
                    adopted_psm = opts.psm;
                }
            }
        }
        Ok((result.map_err(ocr_error)?, adaptive.then(|| ReadPass {
            attempts, segmentation_mode: adopted_psm, engine: None, layout_order: None,
        })))
    }
}

fn reliable_word_count(page: &OcrPage) -> usize {
    page.words.iter().filter(|word| word.confidence >= 0.65).count()
}

fn needs_reread(page: &OcrPage, recipe: u32) -> bool {
    let reliable = reliable_word_count(page);
    if recipe >= 4 {
        return reliable < 12;
    }
    reliable < 24 || reliable * 3 < page.words.len() * 2
}

fn quality_score(page: &OcrPage) -> usize {
    page.words.iter().filter(|word| word.confidence >= 0.65)
        .map(|word| word.text.chars().filter(|character| character.is_alphanumeric()).count().min(24))
        .sum()
}

fn ocr_error(error: wellfriendpdf_engine::WellfriendError) -> RunError {
    use wellfriendpdf_engine::WellfriendError;
    RunError::Conflict(match error {
        WellfriendError::Cancelled(_) => "local_ocr_timeout",
        WellfriendError::ResourceLimit(_) => "local_ocr_output_limit",
        _ => "local_ocr_engine_error",
    }.into())
}

fn file_hash(path: &Path, limit: u64) -> Result<String> {
    let file = File::open(path)?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(RunError::Invalid("local OCR installation exceeds fingerprint limit".into()));
    }
    Ok(digest(bytes))
}

pub(crate) struct Input {
    occurrence: u64,
    source: SourceVersion,
    path: PathBuf,
}

impl Input {
    pub(crate) fn open(workspace: &Workspace, occurrence: u64, source: &SourceVersion) -> Result<Self> {
        let (receipt, path) = workspace.open_source(occurrence)?;
        if receipt.source.as_ref() != Some(source) {
            return Err(RunError::Invalid("local OCR source differs from the pinned report".into()));
        }
        Ok(Self { occurrence, source: source.clone(), path })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Receipt {
    pub id: String,
    #[serde(flatten)]
    body: Body,
    pub elapsed_micros: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Body {
    profile: Profile,
    occurrence: u64,
    source_sha256: String,
    pub page: u32,
    pub size: [u32; 2],
    pub crop: [u32; 4],
    locator: Value,
    raster_sha256: String,
    raster_size: [u32; 2],
    pub lines: Vec<Line>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pass: Option<ReadPass>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct ReadPass {
    attempts: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    segmentation_mode: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    engine: Option<ReadEngine>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    layout_order: Option<bool>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ReadEngine {
    PpocrV5Latin,
    PpocrV6Tiny,
}

impl std::ops::Deref for Receipt {
    type Target = Body;

    fn deref(&self) -> &Self::Target {
        &self.body
    }
}

impl Receipt {
    pub(crate) fn uses_issuer_graph(&self) -> bool {
        self.body.profile.issuer_graph_ppocr && self.body.pass.as_ref().is_some_and(|pass| pass.engine.is_some())
    }

    pub(crate) fn uses_hybrid_ppocr(&self) -> bool {
        self.body.profile.hybrid_ppocr && self.body.pass.as_ref().is_some_and(|pass| pass.engine.is_some())
    }

    pub(crate) fn verify(&self, occurrence: u64, source_sha256: &str) -> Result<()> {
        if self.occurrence != occurrence
            || self.source_sha256 != source_sha256
            || self.id != digest(serde_json::to_vec(&self.body)?)
        {
            return Err(RunError::Invalid("local OCR receipt does not match its pinned source".into()));
        }
        Ok(())
    }

    pub(crate) fn frame_locator(&self) -> Value {
        json!({"occurrence": self.occurrence, "source_sha256": self.source_sha256,
            "region": {"frame": self.locator, "source_size": self.size, "crop": self.crop}})
    }

    pub(crate) fn is_readable(&self) -> bool {
        !self.lines.is_empty() && self.lines.iter().filter(|line| line.confidence >= 65).count() * 2 >= self.lines.len()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Line {
    pub text: String,
    pub bounds: [u32; 4],
    pub confidence: u8,
    pub words: Vec<Word>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Word {
    pub start: usize,
    pub end: usize,
    pub bounds: [u32; 4],
    pub confidence: u8,
}

fn positioned_lines(page: OcrPage, size: [u32; 2], [x, y, width, height]: [u32; 4]) -> Result<Vec<Line>> {
    if page.words.len() > MAX_WORDS || page.words.iter().map(|word| word.text.len()).sum::<usize>() > MAX_TEXT_BYTES {
        return Err(RunError::Conflict("local_ocr_output_limit".into()));
    }
    let mut lines: Vec<Line> = Vec::new();
    let mut previous = None;
    for word in page.words {
        if word.text.trim().is_empty() || word.text.chars().any(char::is_control) {
            continue;
        }
        let [left, top, right, bottom] = word.bbox;
        if word.bbox.iter().any(|value| !value.is_finite())
            || left < 0.0 || top < 0.0 || right > f64::from(size[0]) || bottom > f64::from(size[1])
            || left >= right || top >= bottom
        {
            continue;
        }
        let sx = f64::from(width) / f64::from(size[0]);
        let sy = f64::from(height) / f64::from(size[1]);
        let bounds = [
            x + (left * sx).floor() as u32, y + (top * sy).floor() as u32,
            x + (right * sx).ceil() as u32, y + (bottom * sy).ceil() as u32,
        ];
        let confidence = (word.confidence.clamp(0.0, 1.0) * 100.0).round() as u8;
        if lines.is_empty() || word.line_id.is_none() || word.line_id != previous {
            lines.push(Line { text: String::new(), bounds, confidence, words: Vec::new() });
        }
        previous = word.line_id;
        let line = lines.last_mut().ok_or_else(|| io::Error::other("missing local OCR line"))?;
        if !line.text.is_empty() {
            line.text.push(' ');
        }
        let start = line.text.len();
        line.text.push_str(&word.text);
        line.words.push(Word { start, end: line.text.len(), bounds, confidence });
        line.bounds[0] = line.bounds[0].min(bounds[0]);
        line.bounds[1] = line.bounds[1].min(bounds[1]);
        line.bounds[2] = line.bounds[2].max(bounds[2]);
        line.bounds[3] = line.bounds[3].max(bounds[3]);
        line.confidence = line.confidence.min(confidence);
    }
    Ok(lines)
}
