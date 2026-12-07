//! Separate owned multi-input protocol. It does not expand public tool admission.
use crate::{
    Failure, MAX_INPUT, MAX_OUTPUT, PROFILE, Receipt, Result, TextRasterLimits,
    WatermarkArithmetic, WatermarkFontInput, WatermarkFontPack, WatermarkMode, codec, digest,
    execute_watermark, managed, mime, options, prepare_image_watermark,
    prepare_native_text_watermark, snapshot, watermark_plan,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    fs,
    io::Write,
    path::{Component, Path, PathBuf},
    sync::atomic::AtomicBool,
};

const PROTOCOL: &str = "raster-watermark-v1";
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WatermarkAsset {
    path: PathBuf,
    sha256: String,
    size_bytes: u64,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WatermarkFont {
    path: PathBuf,
    identity: String,
    sha256: String,
    face_index: u32,
    size_bytes: u64,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WatermarkCommand {
    profile: String,
    tool: String,
    storage_root: PathBuf,
    input_path: PathBuf,
    output_path: PathBuf,
    overlay_path: PathBuf,
    input_sha256: String,
    params: Map<String, Value>,
    asset: Option<WatermarkAsset>,
    fonts: Vec<WatermarkFont>,
    font_pack_sha256: String,
    arithmetic: String,
}
fn sha(raw: &str) -> Result<[u8; 32]> {
    if raw.len() != 64
        || !raw
            .bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
    {
        return Err(Failure("INVALID_COMMAND"));
    }
    let mut out = [0; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&raw[i * 2..i * 2 + 2], 16)
            .map_err(|_| Failure("INVALID_COMMAND"))?;
    }
    Ok(out)
}
fn hex(raw: &[u8; 32]) -> String {
    raw.iter().map(|b| format!("{b:02x}")).collect()
}
fn output_path(path: &Path, root: &Path, parent: &Path) -> Result<PathBuf> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(Failure("INVALID_EXECUTION_PATH"));
    }
    let actual_parent = managed(
        path.parent().ok_or(Failure("INVALID_EXECUTION_PATH"))?,
        root,
    )?;
    if actual_parent != parent {
        return Err(Failure("INVALID_EXECUTION_PATH"));
    }
    let result = actual_parent.join(path.file_name().ok_or(Failure("INVALID_EXECUTION_PATH"))?);
    match fs::symlink_metadata(&result) {
        Ok(_) => Err(Failure("OUTPUT_EXISTS")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(result),
        Err(_) => Err(Failure("INVALID_EXECUTION_PATH")),
    }
}
fn persist(parent: &Path, path: &Path, bytes: &[u8]) -> Result<()> {
    if bytes.is_empty() || bytes.len() as u64 > MAX_OUTPUT {
        return Err(Failure("IMAGE_TOO_LARGE"));
    }
    let mut temporary =
        tempfile::NamedTempFile::new_in(parent).map_err(|_| Failure("OUTPUT_WRITE_FAILED"))?;
    temporary
        .write_all(bytes)
        .map_err(|_| Failure("OUTPUT_WRITE_FAILED"))?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|_| Failure("OUTPUT_WRITE_FAILED"))?;
    temporary.persist_noclobber(path).map_err(|e| {
        if e.error.kind() == std::io::ErrorKind::AlreadyExists {
            Failure("OUTPUT_EXISTS")
        } else {
            Failure("OUTPUT_WRITE_FAILED")
        }
    })?;
    Ok(())
}
fn unchanged(path: &Path, root: &Path, expected: &str, maximum: u64) -> Result<()> {
    if managed(path, root)? != path || digest(&snapshot(path, maximum)?) != expected {
        return Err(Failure("SOURCE_CHANGED"));
    }
    Ok(())
}
pub fn execute_watermark_command(command: WatermarkCommand) -> Result<Receipt> {
    if command.profile != PROTOCOL || command.tool != "watermark-image" {
        return Err(Failure("INVALID_COMMAND"));
    }
    sha(&command.input_sha256)?;
    let arithmetic = match command.arithmetic.as_str() {
        "rgba-float" => WatermarkArithmetic::RgbaFloat,
        "scalar-double" => WatermarkArithmetic::ScalarDouble,
        _ => return Err(Failure("INVALID_COMMAND")),
    };
    let root =
        fs::canonicalize(&command.storage_root).map_err(|_| Failure("INVALID_EXECUTION_PATH"))?;
    let input = managed(&command.input_path, &root)?;
    let parent = managed(
        command
            .output_path
            .parent()
            .ok_or(Failure("INVALID_EXECUTION_PATH"))?,
        &root,
    )?;
    let output = output_path(&command.output_path, &root, &parent)?;
    let overlay_path = output_path(&command.overlay_path, &root, &parent)?;
    if output == overlay_path || output == input || overlay_path == input {
        return Err(Failure("INVALID_EXECUTION_PATH"));
    }
    let bytes = snapshot(&input, MAX_INPUT)?;
    if digest(&bytes) != command.input_sha256 {
        return Err(Failure("SOURCE_CHANGED"));
    }
    let decoded = codec::decode(&bytes, true)?;
    let plan = watermark_plan(
        &command.params,
        decoded.width,
        decoded.height,
        decoded.format,
    )?;
    let input_format = decoded.format;
    let input_orientation = decoded.orientation;
    let wide_base = decoded.wide_pixels.is_some();
    let asset_bytes = if let Some(asset) = &command.asset {
        sha(&asset.sha256)?;
        let path = managed(&asset.path, &root)?;
        if path == input || path == output || path == overlay_path {
            return Err(Failure("INVALID_EXECUTION_PATH"));
        }
        let bytes = snapshot(&path, MAX_INPUT)?;
        if bytes.len() as u64 != asset.size_bytes || digest(&bytes) != asset.sha256 {
            return Err(Failure("SOURCE_CHANGED"));
        }
        Some((path, bytes))
    } else {
        None
    };
    let cancel = AtomicBool::new(false); // Go cancellation kills the supervised tree.
    let limits = TextRasterLimits {
        max_font_bytes: 8 << 20,
        max_total_font_bytes: 32 << 20,
        max_fonts: 32,
        max_glyphs: 4096,
        max_pixels: 8_000_000,
        max_outline_commands: 4096,
        max_cells_per_glyph: 1024 * 1024,
        max_scratch_bytes: 128 << 20,
    };
    if command.fonts.len() > 32 {
        return Err(Failure("TEXT_RASTER_LIMIT"));
    }
    let mut font_bytes = Vec::new();
    let mut total = 0usize;
    for font in &command.fonts {
        sha(&font.sha256)?;
        if font.face_index > 65535 {
            return Err(Failure("INVALID_COMMAND"));
        }
        let path = managed(&font.path, &root)?;
        if path == input
            || path == output
            || path == overlay_path
            || asset_bytes.as_ref().is_some_and(|(p, _)| p == &path)
        {
            return Err(Failure("INVALID_EXECUTION_PATH"));
        }
        let bytes = snapshot(&path, 8 << 20)?;
        total = total
            .checked_add(bytes.len())
            .ok_or(Failure("TEXT_RASTER_LIMIT"))?;
        if total > 32 << 20 {
            return Err(Failure("TEXT_RASTER_LIMIT"));
        }
        if bytes.len() as u64 != font.size_bytes || digest(&bytes) != font.sha256 {
            return Err(Failure("WATERMARK_FONT_CHANGED"));
        }
        font_bytes.push((path, bytes));
    }
    let (overlay, text_evidence) = match plan.mode {
        WatermarkMode::Image => {
            if !command.fonts.is_empty() || !command.font_pack_sha256.is_empty() {
                return Err(Failure("INVALID_COMMAND"));
            }
            let (_, bytes) = asset_bytes
                .as_ref()
                .ok_or(Failure("WATERMARK_FILE_REQUIRED"))?;
            (prepare_image_watermark(bytes, &plan)?, None)
        }
        WatermarkMode::Text => {
            let expected = sha(&command.font_pack_sha256)?;
            let inputs = command
                .fonts
                .iter()
                .zip(&font_bytes)
                .map(|(font, (_, bytes))| {
                    Ok(WatermarkFontInput {
                        bytes,
                        sha256: sha(&font.sha256)?,
                        face_index: font.face_index,
                        identity: &font.identity,
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            let pack = WatermarkFontPack::from_trusted_fonts(inputs, limits, &cancel)?;
            if pack.binding_sha256() != expected {
                return Err(Failure("WATERMARK_FONT_CHANGED"));
            }
            let (prepared, evidence) =
                prepare_native_text_watermark(&plan, &pack, limits, &cancel)?;
            (prepared, Some(evidence))
        }
    };
    let ow = overlay.pixels().width();
    let oh = overlay.pixels().height();
    let scaled = overlay.scaled();
    let overlay_bytes = codec::encode(overlay.pixels(), "png", 100, [0, 0, 0], false, true)?;
    let base =
        crate::raster_samples::watermark_base(decoded, plan.format == "jpeg", plan.background);
    let result = execute_watermark(base, overlay, &plan, arithmetic)?;
    let output_bytes = codec::encode(
        &result.pixels,
        &plan.format,
        plan.quality,
        plan.background,
        false,
        plan.format != "jpeg",
    )?;
    if output_bytes.len() as u64 > MAX_OUTPUT || overlay_bytes.len() as u64 > MAX_OUTPUT {
        return Err(Failure("IMAGE_TOO_LARGE"));
    }
    let verified = codec::decode(&output_bytes, false)?;
    if verified.format != plan.format || verified.pixels.dimensions() != (plan.width, plan.height) {
        return Err(Failure("INVALID_NATIVE_OUTPUT"));
    }
    unchanged(&input, &root, &command.input_sha256, MAX_INPUT)?;
    if let (Some(asset), Some((path, _))) = (&command.asset, &asset_bytes) {
        unchanged(path, &root, &asset.sha256, MAX_INPUT)?;
    }
    for (font, (path, _)) in command.fonts.iter().zip(&font_bytes) {
        unchanged(path, &root, &font.sha256, 8 << 20)?;
    }
    if managed(&parent, &root)? != parent {
        return Err(Failure("INVALID_EXECUTION_PATH"));
    }
    // Overlay first: an uncertain second publication leaves owned evidence for
    // the Go attempt owner. No blind Rust cleanup deletes committed artifacts.
    persist(&parent, &overlay_path, &overlay_bytes)?;
    persist(&parent, &output, &output_bytes)?;
    unchanged(&input, &root, &command.input_sha256, MAX_INPUT)?;
    if let (Some(asset), Some((path, _))) = (&command.asset, &asset_bytes) {
        unchanged(path, &root, &asset.sha256, MAX_INPUT)?;
    }
    for (font, (path, _)) in command.fonts.iter().zip(&font_bytes) {
        unchanged(path, &root, &font.sha256, 8 << 20)?;
    }
    let saved = bytes.len() as i64 - output_bytes.len() as i64;
    let mut metadata = result.metadata;
    let extra = json!({"originalSizeBytes":bytes.len(),"outputSizeBytes":output_bytes.len(),
        "originalSize":options::format_bytes(bytes.len() as u64),"outputSize":options::format_bytes(output_bytes.len() as u64),
        "bytesSaved":saved,"percentSaved":(saved as f64/bytes.len() as f64*1000.0+0.5).floor()/10.0,
        "originalWidth":plan.width,"originalHeight":plan.height,"outputWidth":plan.width,"outputHeight":plan.height,
        "inputFormat":options::display_format(input_format),"outputFormat":options::display_format(&plan.format),
        "metadataRemoved":true,"originalRetained":false,"sourceOrientation":input_orientation,
        "nativeEngine":"wellfriend-raster-jobs-rs","nativeJPEGEncoder":"jpeg-encoder-0.6.1",
        "nativeDecoder":codec::decoder_identity(input_format),"nativeCandidateEncoder":codec::encoder_identity(&plan.format),
        "nativeOutputEncoder":codec::encoder_identity(&plan.format),"nativeWatermarkProtocol":PROTOCOL,
        "nativeWatermarkArithmetic":command.arithmetic,"watermarkOverlaySha256":digest(&overlay_bytes),
        "watermarkOverlaySizeBytes":overlay_bytes.len(),"watermarkOverlayWidth":ow,"watermarkOverlayHeight":oh,
        "watermarkOverlayScaled":scaled,"nativeWatermarkBaseStage":if wide_base {"wide-flatten-shift-srgb-v1"} else {"u8-flatten-srgb-v1"}});
    metadata
        .as_object_mut()
        .ok_or(Failure("INVALID_NATIVE_OUTPUT"))?
        .extend(extra.as_object().unwrap().clone());
    if let Some(asset) = &command.asset {
        metadata["watermarkAssetSha256"] = json!(asset.sha256);
    }
    if let Some(evidence) = text_evidence {
        metadata["watermarkFontPackSha256"] = json!(hex(&evidence.font_pack_sha256));
        metadata["watermarkTextSha256"] = json!(hex(&evidence.text_sha256));
        metadata["watermarkGlyphCount"] = json!(evidence.glyph_count);
        metadata["watermarkSelectedFontIndices"] = json!(evidence.selected_font_indices);
        metadata["watermarkTextAdvance"] = json!(evidence.advance);
        metadata["watermarkTextBaseline"] = json!(evidence.baseline);
    }
    Ok(Receipt {
        ok: true,
        output_path: output,
        file_name: options::filename(&command.params, &input, "watermark-image", &plan.format),
        mime_type: mime(&plan.format),
        size_bytes: output_bytes.len() as u64,
        input_sha256: command.input_sha256,
        output_sha256: digest(&output_bytes),
        profile: PROFILE,
        metadata,
        retryable: false,
    })
}
