//! Separate owned post-provider protocol. It neither grants image admission
//! nor authorizes provider execution, retries, fallback, credits or READY.
use crate::{Failure, MAX_INPUT, MAX_OUTPUT, Receipt, Result, ai_image_edit, ai_selection, codec, digest, managed, mime, options, snapshot};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{fs, io::Write, path::{Component, Path, PathBuf}};

pub const AI_IMAGE_PROFILE: &str = "raster-ai-image-v1";

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum ImageMode { LocalUpscale, ProviderUpscale, FaceRegions, SelectedArea }

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AIImageAsset {
    path: PathBuf,
    sha256: String,
    size_bytes: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AIImageCommand {
    profile: String,
    tool: String,
    mode: ImageMode,
    storage_root: PathBuf,
    input_path: PathBuf,
    output_path: PathBuf,
    input_sha256: String,
    input_size_bytes: u64,
    params: Map<String, Value>,
    provider_image: Option<AIImageAsset>,
    max_provider_bytes: u64,
    faces: Vec<ai_image_edit::FaceRegion>,
    #[serde(default)]
    selection_mask: Option<AIImageAsset>,
    #[serde(default)]
    max_mask_bytes: u64,
}

fn hash(value: &str) -> Result<()> {
    if value.len() != 64 || !value.bytes().all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f')) {
        return Err(Failure("INVALID_COMMAND"));
    }
    Ok(())
}

fn output_path(path: &Path, root: &Path, parent: &Path) -> Result<PathBuf> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(Failure("INVALID_EXECUTION_PATH"));
    }
    if managed(path.parent().ok_or(Failure("INVALID_EXECUTION_PATH"))?, root)? != parent {
        return Err(Failure("INVALID_EXECUTION_PATH"));
    }
    let output = parent.join(path.file_name().ok_or(Failure("INVALID_EXECUTION_PATH"))?);
    match fs::symlink_metadata(&output) {
        Ok(_) => Err(Failure("OUTPUT_EXISTS")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(output),
        Err(_) => Err(Failure("INVALID_EXECUTION_PATH")),
    }
}

fn unchanged(path: &Path, root: &Path, expected: &str, size: u64, maximum: u64) -> Result<()> {
    if managed(path, root)? != path { return Err(Failure("SOURCE_CHANGED")); }
    let bytes = snapshot(path, maximum)?;
    if bytes.len() as u64 != size || digest(&bytes) != expected {
        return Err(Failure("SOURCE_CHANGED"));
    }
    Ok(())
}

fn persist(parent: &Path, output: &Path, bytes: &[u8]) -> Result<()> {
    if bytes.is_empty() || bytes.len() as u64 > MAX_OUTPUT { return Err(Failure("IMAGE_TOO_LARGE")); }
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(|_| Failure("OUTPUT_WRITE_FAILED"))?;
    temporary.write_all(bytes).map_err(|_| Failure("OUTPUT_WRITE_FAILED"))?;
    temporary.as_file().sync_all().map_err(|_| Failure("OUTPUT_WRITE_FAILED"))?;
    temporary.persist_noclobber(output).map_err(|error| {
        if error.error.kind() == std::io::ErrorKind::AlreadyExists { Failure("OUTPUT_EXISTS") }
        else { Failure("OUTPUT_WRITE_FAILED") }
    })?;
    Ok(())
}

fn selected_area(params: &Map<String, Value>) -> bool {
    let first = ["selectionMode", "areaMode", "maskMode", "editMode"].iter().find_map(|key| {
        params.get(*key).filter(|value| match value {
            Value::Null => false, Value::Bool(v) => *v,
            Value::String(v) => !v.is_empty(), Value::Number(v) => v.as_f64().is_some_and(|n| n != 0.0),
            _ => true,
        })
    });
    matches!(options::string(first, "auto").to_lowercase().as_str(), "manual" | "selected" | "selected-area" | "blur-selected" | "blur-selected-area")
}

pub fn execute_ai_image_command(command: AIImageCommand) -> Result<Receipt> {
    if command.profile != AI_IMAGE_PROFILE || command.faces.len() > 80 {
        return Err(Failure("INVALID_COMMAND"));
    }
    if !matches!(command.mode, ImageMode::SelectedArea) && (command.selection_mask.is_some() || command.max_mask_bytes != 0) {
        return Err(Failure("INVALID_COMMAND"));
    }
    match command.mode {
        ImageMode::LocalUpscale if command.tool == "upscale-image" && command.provider_image.is_none() && command.faces.is_empty() && command.max_provider_bytes == 0 => {},
        ImageMode::ProviderUpscale if command.tool == "upscale-image" && command.provider_image.is_some() && command.faces.is_empty()
            && command.max_provider_bytes > 0 && command.max_provider_bytes <= MAX_OUTPUT => {},
        ImageMode::FaceRegions if command.tool == "blur-face" && command.provider_image.is_none() && command.max_provider_bytes == 0 => {
            if selected_area(&command.params) { return Err(Failure("INVALID_COMMAND")); }
        },
        ImageMode::SelectedArea if command.tool == "blur-face" && command.provider_image.is_none()
            && command.max_provider_bytes == 0 && command.faces.is_empty() && selected_area(&command.params) => {
            if command.max_mask_bytes > MAX_INPUT || command.selection_mask.is_some() && command.max_mask_bytes == 0 { return Err(Failure("INVALID_COMMAND")); }
        },
        _ => return Err(Failure("INVALID_COMMAND")),
    }
    hash(&command.input_sha256)?;
    if command.input_size_bytes == 0 || command.input_size_bytes > MAX_INPUT { return Err(Failure("IMAGE_TOO_LARGE")); }
    let root = fs::canonicalize(&command.storage_root).map_err(|_| Failure("INVALID_EXECUTION_PATH"))?;
    // Canonicalizing a caller-supplied root must not silently admit a root link.
    managed(&command.storage_root, &root)?;
    let input = managed(&command.input_path, &root)?;
    let parent = managed(command.output_path.parent().ok_or(Failure("INVALID_EXECUTION_PATH"))?, &root)?;
    let output = output_path(&command.output_path, &root, &parent)?;
    let input_bytes = snapshot(&input, MAX_INPUT)?;
    if input_bytes.len() as u64 != command.input_size_bytes || digest(&input_bytes) != command.input_sha256 {
        return Err(Failure("SOURCE_CHANGED"));
    }
    let source = codec::decode(&input_bytes, true)?;
    let format = ai_image_edit::output_format(&command.params,
        if command.tool == "upscale-image" || source.format != "jpeg" { "png" } else { "jpeg" });
    let mut provider_fact = None;
    let mut mask_fact = None;
    let mut prepared_mask = None;
    let (mut pixels, faces, scale, output_has_alpha) = match command.mode {
        ImageMode::LocalUpscale => {
            let scale = ai_image_edit::scale(&command.params, &source)?;
            (ai_image_edit::local_upscale(&source, scale)?, 0usize, Some(scale), source.has_alpha)
        },
        ImageMode::ProviderUpscale => {
            let scale = ai_image_edit::scale(&command.params, &source)?;
            let asset = command.provider_image.as_ref().ok_or(Failure("INVALID_COMMAND"))?;
            hash(&asset.sha256)?;
            if asset.size_bytes == 0 || asset.size_bytes > command.max_provider_bytes { return Err(Failure("AI_PROVIDER_OUTPUT_TOO_LARGE")); }
            let path = managed(&asset.path, &root)?;
            if path == input || path == output || path.parent() != Some(parent.as_path()) { return Err(Failure("INVALID_EXECUTION_PATH")); }
            let bytes = snapshot(&path, command.max_provider_bytes)?;
            if bytes.len() as u64 != asset.size_bytes || digest(&bytes) != asset.sha256 { return Err(Failure("SOURCE_CHANGED")); }
            // The original provider-buffer encoder does not apply EXIF rotate.
            let provider = codec::decode(&bytes, false)?;
            provider_fact = Some((path, asset.sha256.clone(), asset.size_bytes, provider.format));
            (provider.pixels, 0usize, Some(scale), provider.has_alpha)
        },
        ImageMode::FaceRegions => {
            let (pixels, count) = ai_image_edit::blur_faces(&source, &command.params, &command.faces, &format)?;
            (pixels, count, None, true)
        },
        ImageMode::SelectedArea => {
            let asset = command.selection_mask.as_ref().ok_or(Failure("MASK_REQUIRED"))?;
            hash(&asset.sha256)?;
            if asset.size_bytes == 0 { return Err(Failure("AI_MASK_UNREADABLE")); }
            if asset.size_bytes > command.max_mask_bytes { return Err(Failure("AI_MASK_TOO_LARGE")); }
            let path = managed(&asset.path, &root)?;
            if path == input || path == output || path.parent() != Some(parent.as_path()) { return Err(Failure("INVALID_EXECUTION_PATH")); }
            let bytes = snapshot(&path, command.max_mask_bytes)?;
            if bytes.len() as u64 != asset.size_bytes || digest(&bytes) != asset.sha256 { return Err(Failure("SOURCE_CHANGED")); }
            let mask = ai_selection::prepare_mask(&bytes, &source)?;
            let pixels = ai_selection::blur_selected(&source, &command.params, &mask, &format)?;
            mask_fact = Some((path, asset.sha256.clone(), asset.size_bytes));
            prepared_mask = Some(mask);
            (pixels, 0usize, None, true)
        },
    };
    if scale.is_some() {
        ai_image_edit::validate_upscale(&source, &pixels)?;
        // writeBufferImage quality88 does not request JPEG flatten: dropping
        // alpha retains RGB. Face blur's white flatten is a different stage.
        if format == "jpeg" { for pixel in pixels.pixels_mut() { pixel[3] = 255; } }
    }
    let output_bytes = codec::encode(&pixels, &format, 88, [255; 3], false, output_has_alpha)?;
    drop(pixels);
    // Re-open the bounded emitted bytes as inspectOutput does. Admission and
    // final original job receiving still happen in Go, outside this process.
    let verified = codec::decode(&output_bytes, false)?;
    if verified.format != format { return Err(Failure("INVALID_NATIVE_OUTPUT")); }
    if scale.is_some() { ai_image_edit::validate_upscale(&source, &verified.pixels)?; }
    let saved = command.input_size_bytes as i64 - output_bytes.len() as i64;
    let percent = ((saved as f64 / command.input_size_bytes as f64 * 1000.0) + 0.5).floor() / 10.0;
    let mut metadata = json!({
        "originalSizeBytes":command.input_size_bytes,"outputSizeBytes":output_bytes.len(),
        "originalSize":options::format_bytes(command.input_size_bytes),"outputSize":options::format_bytes(output_bytes.len() as u64),
        "bytesSaved":saved,"percentSaved":percent,"originalWidth":source.width,"originalHeight":source.height,
        "outputWidth":verified.pixels.width(),"outputHeight":verified.pixels.height(),
        "inputFormat":options::display_format(source.format),"outputFormat":options::display_format(&format),
        "metadataRemoved":true,"warnings":[],"nativeEngine":"wellfriend-raster-jobs-rs",
        "nativeDecoder":codec::decoder_identity(source.format),"nativeOutputEncoder":codec::encoder_identity(&format),
        "sourceOrientation":source.orientation,"nativeReceivingRequired":true
    });
    // Only metadata/owned bytes are needed after execution. Avoid retaining the
    // full oriented source through the separate original difference decoder.
    drop(source);
    if let Some(scale) = scale {
        let megapixels = u64::from(verified.pixels.width()) * u64::from(verified.pixels.height());
        metadata["scaleFactor"] = json!(format!("{scale}x"));
        metadata["outputMegapixels"] = json!((megapixels as f64 / 100_000.0 + 0.5).floor() / 10.0);
        metadata["nativeExecutionMode"] = json!(if provider_fact.is_some() { "provider-upscale" } else { "local-upscale" });
    } else {
        metadata["facesDetected"] = json!(faces);
        metadata["blurStrength"] = json!(options::string(command.params.get("strength"), "medium"));
        metadata["blurMode"] = json!(options::string(command.params.get("blurMode"), "blur"));
        metadata["result"] = json!(if prepared_mask.is_some() { "Selected area blurred" } else { "Face blur applied" });
        metadata["nativeExecutionMode"] = json!(if prepared_mask.is_some() { "selected-area" } else { "face-regions" });
        metadata["nativeEditEngine"] = json!("wellfriend-raster-jobs-rs");
    }
    if let Some(mask) = &prepared_mask {
        let score = ai_selection::change_score(&input_bytes, &verified, mask)?;
        if !score.is_finite() || score < 0.15 { return Err(Failure("AI_SELECTED_OUTPUT_UNCHANGED")); }
        metadata["nativeSelectedChangeScore"] = json!(score);
        metadata["nativeSelectionCoverage"] = json!(mask.coverage);
        metadata["providerKey"] = json!("local_image_edit");
        metadata["providerJobId"] = json!("");
        // The original selected-area metadata omits facesDetected.
        metadata.as_object_mut().ok_or(Failure("INVALID_NATIVE_OUTPUT"))?.remove("facesDetected");
    }
    if let Some((path, expected, size, input_format)) = &provider_fact {
        unchanged(path, &root, expected, *size, command.max_provider_bytes)?;
        metadata["nativeProviderInputSHA256"] = json!(expected);
        metadata["nativeProviderInputBytes"] = json!(size);
        metadata["nativeProviderInputDecoder"] = json!(codec::decoder_identity(input_format));
    }
    if let Some((path, expected, size)) = &mask_fact {
        unchanged(path, &root, expected, *size, command.max_mask_bytes)?;
        metadata["nativeSelectionMaskSHA256"] = json!(expected);
        metadata["nativeSelectionMaskBytes"] = json!(size);
    }
    drop(verified);
    drop(prepared_mask);
    drop(input_bytes);
    unchanged(&input, &root, &command.input_sha256, command.input_size_bytes, MAX_INPUT)?;
    if managed(&parent, &root)? != parent { return Err(Failure("SOURCE_CHANGED")); }
    if output_path(&command.output_path, &root, &parent)? != output { return Err(Failure("SOURCE_CHANGED")); }
    let output_sha256 = digest(&output_bytes);
    persist(&parent, &output, &output_bytes)?;
    Ok(Receipt {
        ok:true, output_path:output, file_name:ai_image_edit::filename(&command.params, &command.tool, &format),
        mime_type:mime(&format),size_bytes:output_bytes.len() as u64,input_sha256:command.input_sha256,
        output_sha256, profile:AI_IMAGE_PROFILE,metadata,retryable:false,
    })
}
