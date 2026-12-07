//! Native image execution. Go retains job, authorization and settlement authority.
mod ai_image_edit;
mod ai_selection;
mod ai_image_command;
pub use ai_image_command::{AIImageCommand, AI_IMAGE_PROFILE, execute_ai_image_command};
mod avif;
mod avif_alpha;
mod avif_auxiliary;
mod avif_color;
mod avif_color_route;
mod avif_grid;
mod avif_items;
mod avif_planes;
mod avif_transforms;
mod codec;
mod inspection;
pub mod options;
mod palette;
mod raster_bitmap_watermark;
mod raster_cmyk;
mod raster_color_graph;
mod raster_color_watermark;
mod raster_ebdt_watermark;
mod raster_geometry;
mod raster_profiles;
mod raster_samples;
mod raster_sbix_watermark;
mod raster_svg_watermark;
mod raster_text_watermark;
pub use raster_text_watermark::{
    TextRasterLimits, TextWatermarkEvidence, WatermarkFontInput, WatermarkFontPack,
    prepare_native_text_watermark, rasterize_text_watermark,
};
mod raster_watermark;
pub use raster_watermark::{
    PreparedWatermark, TextWatermarkLayout, WatermarkArithmetic, WatermarkMode, WatermarkPlan,
    WatermarkRaster, execute_watermark, prepare_image_watermark, prepare_text_watermark,
    watermark_plan,
};
mod resize;
mod watermark_command;
pub use codec::Decoded as CanonicalRaster;

/// The rebuild stage of an image given to Compress (tools-worker
/// `image_compression`, batch 11; r61.15): the bounded encoders and the decoder
/// that write the engine's output back in the image's own format, without the
/// transform command. There is no raster compress command (QF-7201).
pub mod rebuild {
    use image::RgbaImage;

    /// Encodes RGBA pixels as `format` (png, webp, avif, jpeg, tiff);
    /// `compress` with a quality below 90 selects the PNG palette encoder.
    pub fn encode(
        pixels: &RgbaImage,
        format: &str,
        quality: u8,
        has_alpha: bool,
        compress: bool,
    ) -> crate::Result<Vec<u8>> {
        crate::codec::encode(pixels, format, quality, [255, 255, 255], compress, has_alpha)
    }

    /// Decodes an image (AVIF included) as stored, without turning it.
    pub fn decode(bytes: &[u8]) -> crate::Result<(RgbaImage, bool)> {
        let decoded = crate::codec::decode(bytes, false)?;
        Ok((decoded.pixels, decoded.has_alpha))
    }
}
pub use inspection::{InspectionCommand, inspect};
pub use watermark_command::{WatermarkCommand, execute_watermark_command};

// Internal canonical-representation receiver. The original image remains the
// immutable source; callers own conversion/publication and cannot obtain READY.
pub fn decode_canonical_raster(bytes: &[u8]) -> Result<CanonicalRaster> {
    codec::decode_bounded(bytes, true, 8_000_000, 32 << 20, 65536)
}

/// OCR intake (services/wellfriend-ocr-rs, ocr-raster): the canonical decoder
/// with EXIF orientation applied and a caller-supplied pixel cap, checked
/// before any pixel is decoded. The decoded-size budget covers the 16-bit
/// path (12 bytes per pixel); ICC profiles up to 4 MB are honoured.
pub fn decode_canonical_raster_with_pixel_cap(
    bytes: &[u8],
    max_pixels: u64,
) -> Result<CanonicalRaster> {
    let max_decoded = max_pixels.saturating_mul(12).max(32 << 20);
    codec::decode_bounded(bytes, true, max_pixels, max_decoded, 4 << 20)
}

/// Displayed width and height of an image another engine already produced
/// (EXIF orientation applied), read from the header without decoding pixels.
/// Describing a finished output must never apply the canonical decode budget:
/// that refused every compressed photo over 8 MP and every paid upscale
/// (QF-2372). `max_pixels` is the tool's real output ceiling.
pub fn probe_dimensions(bytes: &[u8], max_pixels: u64) -> Result<(u32, u32)> {
    use image::{ImageDecoder, ImageFormat, ImageReader, metadata::Orientation};
    let format = image::guess_format(bytes).map_err(|_| Failure("INVALID_IMAGE"))?;
    let (width, height) = if format == ImageFormat::Avif {
        let decoded = codec::decode_bounded(bytes, true, max_pixels, 4 << 30, 16 << 20)?;
        (decoded.pixels.width(), decoded.pixels.height())
    } else {
        let mut decoder = ImageReader::with_format(std::io::Cursor::new(bytes), format)
            .into_decoder()
            .map_err(|_| Failure("INVALID_IMAGE"))?;
        let (width, height) = decoder.dimensions();
        match decoder.orientation().unwrap_or(Orientation::NoTransforms) {
            Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH => (height, width),
            _ => (width, height),
        }
    };
    if width == 0 || height == 0 {
        return Err(Failure("INVALID_IMAGE_DIMENSIONS"));
    }
    if u64::from(width) * u64::from(height) > max_pixels {
        return Err(Failure("IMAGE_TOO_LARGE"));
    }
    Ok((width, height))
}

/// ReportLab's original watermark image reader does not apply EXIF orientation.
/// Keep this separate from document canonicalization and image transforms.
pub fn decode_pdf_watermark_raster(bytes: &[u8]) -> Result<CanonicalRaster> {
    codec::decode_bounded(bytes, false, 8_000_000, 32 << 20, 65536)
}
/// Browser captures (html-to-image): the screenshot is decoded under the
/// capture ceiling and re-encoded the way the image worker's `writeEncoded`
/// did, so metadata never survives. Returns the bytes and the dimensions.
pub fn encode_capture_raster(
    screenshot: &[u8],
    format: &str,
    quality: u8,
    background: [u8; 3],
) -> Result<(Vec<u8>, u32, u32)> {
    let decoded = codec::decode_bounded(screenshot, false, 28_000_000, 128 << 20, 65536)?;
    let alpha = decoded.has_alpha && format != "jpeg";
    let bytes = codec::encode(&decoded.pixels, format, quality, background, false, alpha)?;
    Ok((bytes, decoded.pixels.width(), decoded.pixels.height()))
}

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};

pub const PROFILE: &str = "raster-image-v1";
pub const MAX_INPUT: u64 = 300 << 20;
pub const MAX_OUTPUT: u64 = 512 << 20;
#[derive(Debug)]
pub struct Failure(pub &'static str);
pub type Result<T> = std::result::Result<T, Failure>;
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Command {
    pub profile: String,
    pub tool: String,
    pub storage_root: PathBuf,
    pub input_path: PathBuf,
    pub output_path: PathBuf,
    pub input_sha256: String,
    pub params: Map<String, Value>,
    #[serde(default)]
    pub inspect_only: bool,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Receipt {
    pub ok: bool,
    pub output_path: PathBuf,
    pub file_name: String,
    pub mime_type: &'static str,
    pub size_bytes: u64,
    pub input_sha256: String,
    pub output_sha256: String,
    pub profile: &'static str,
    pub metadata: Value,
    pub retryable: bool,
}
pub fn tool_supported(tool: &str) -> bool {
    matches!(
        tool,
        "resize-image"
            | "crop-image"
            | "rotate-image"
            | "convert-to-jpg"
            | "convert-from-jpg"
    )
}
pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn managed(path: &Path, root: &Path) -> Result<PathBuf> {
    if !path.is_absolute() || path.components().any(|p| matches!(p, Component::ParentDir)) {
        return Err(Failure("INVALID_EXECUTION_PATH"));
    }
    let resolved = fs::canonicalize(path).map_err(|_| Failure("INVALID_EXECUTION_PATH"))?;
    if !resolved.starts_with(root) {
        return Err(Failure("INVALID_EXECUTION_PATH"));
    }
    let mut cursor = path.to_path_buf();
    loop {
        if fs::symlink_metadata(&cursor)
            .map_err(|_| Failure("INVALID_EXECUTION_PATH"))?
            .file_type()
            .is_symlink()
        {
            return Err(Failure("INVALID_EXECUTION_PATH"));
        }
        if fs::canonicalize(&cursor).map_err(|_| Failure("INVALID_EXECUTION_PATH"))? == root {
            break;
        }
        if !cursor.pop() {
            return Err(Failure("INVALID_EXECUTION_PATH"));
        }
    }
    Ok(resolved)
}
fn snapshot(path: &Path, max: u64) -> Result<Vec<u8>> {
    let mut file = File::open(path).map_err(|_| Failure("INVALID_IMAGE"))?;
    let stat = file.metadata().map_err(|_| Failure("INVALID_IMAGE"))?;
    if !stat.is_file() {
        return Err(Failure("INVALID_IMAGE"));
    }
    if stat.len() > max {
        return Err(Failure("IMAGE_TOO_LARGE"));
    }
    let mut data = Vec::new();
    (&mut file)
        .take(max + 1)
        .read_to_end(&mut data)
        .map_err(|_| Failure("INVALID_IMAGE"))?;
    if data.len() as u64 > max {
        return Err(Failure("IMAGE_TOO_LARGE"));
    }
    if data.is_empty() {
        return Err(Failure("INVALID_IMAGE"));
    }
    Ok(data)
}
pub fn mime(format: &str) -> &'static str {
    match format {
        "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "tiff" => "image/tiff",
        _ => "application/octet-stream",
    }
}
// ECMAScript's decimal/exponent thresholds differ from Rust Display. Preserve
// finite binary64 coercion for numeric options before parseInt sees the string.
pub fn js_number(value: f64) -> String {
    if value == 0.0 {
        return "0".into();
    }
    if !value.is_finite() {
        return value.to_string();
    }
    let raw = value.abs().to_string();
    let (mantissa, explicit_exp) = raw
        .split_once(['e', 'E'])
        .map(|(m, e)| (m, e.parse::<i32>().unwrap_or(0)))
        .unwrap_or((&raw, 0));
    let point = mantissa.find('.').unwrap_or(mantissa.len()) as i32;
    let digits = mantissa.replace('.', "");
    let leading = digits.bytes().take_while(|c| *c == b'0').count();
    let digits = digits[leading..].trim_end_matches('0');
    if digits.is_empty() {
        return "0".into();
    }
    let exponent = point + explicit_exp - leading as i32 - 1;
    let sign = if value < 0.0 { "-" } else { "" };
    if !(-6..21).contains(&exponent) {
        let fraction = if digits.len() > 1 {
            format!(".{}", &digits[1..])
        } else {
            String::new()
        };
        return format!(
            "{sign}{}{fraction}e{}{exponent}",
            &digits[..1],
            if exponent >= 0 { "+" } else { "" }
        );
    }
    let split = exponent + 1;
    let body = if split <= 0 {
        format!("0.{}{digits}", "0".repeat((-split) as usize))
    } else if split as usize >= digits.len() {
        format!("{digits}{}", "0".repeat(split as usize - digits.len()))
    } else {
        format!(
            "{}.{}",
            &digits[..split as usize],
            &digits[split as usize..]
        )
    };
    format!("{sign}{body}")
}
pub fn execute(command: Command) -> Result<Receipt> {
    if command.profile != PROFILE
        || !tool_supported(&command.tool)
        || command.input_sha256.len() != 64
        || !command
            .input_sha256
            .bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
    {
        return Err(Failure("INVALID_COMMAND"));
    }
    // The original JS transforms ignore unused parameter keys. Known options
    // are read explicitly; none may alter the trusted profile or filesystem root.
    let root =
        fs::canonicalize(&command.storage_root).map_err(|_| Failure("INVALID_EXECUTION_PATH"))?;
    let input = managed(&command.input_path, &root)?;
    let bytes = snapshot(
        &input,
        if command.inspect_only {
            MAX_OUTPUT
        } else {
            MAX_INPUT
        },
    )?;
    if digest(&bytes) != command.input_sha256 {
        return Err(Failure("SOURCE_CHANGED"));
    }
    let decoded = codec::decode(&bytes, true)?;
    if command.inspect_only {
        return Ok(Receipt {
            ok: true,
            output_path: input,
            file_name: String::new(),
            mime_type: mime(decoded.format),
            size_bytes: bytes.len() as u64,
            input_sha256: command.input_sha256.clone(),
            output_sha256: command.input_sha256,
            profile: PROFILE,
            metadata: json!({"nativeEngine":"wellfriend-raster-jobs-rs","nativeDecoder":codec::decoder_identity(decoded.format),"inspectionOnly":true,"inputFormat":options::display_format(decoded.format),"width":decoded.pixels.width(),"height":decoded.pixels.height(),"normalizedWidth":decoded.width,"normalizedHeight":decoded.height,"hasAlpha":decoded.has_alpha,"orientation":decoded.orientation}),
            retryable: false,
        });
    }
    let parent = managed(
        command
            .output_path
            .parent()
            .ok_or(Failure("INVALID_EXECUTION_PATH"))?,
        &root,
    )?;
    if !command.output_path.is_absolute()
        || command
            .output_path
            .components()
            .any(|p| matches!(p, Component::ParentDir))
    {
        return Err(Failure("INVALID_EXECUTION_PATH"));
    }
    let mut format = decoded.format.to_owned();
    let mut warnings = Vec::new();
    let mut extra = Map::new();
    let mut pixels = decoded.pixels;
    let mut wide_pixels = decoded.wide_pixels;
    match command.tool.as_str() {
        "resize-image" => {
            format = options::output_format(&command.params, &format);
            let plan = resize::plan(&command.params, decoded.width, decoded.height)?;
            if let Some(mut wide) = wide_pixels.take() {
                if format == "jpeg" && decoded.has_alpha {
                    raster_samples::flatten(&mut wide, options::background(&command.params));
                }
                wide_pixels = Some(resize::execute16(
                    &wide,
                    &plan,
                    decoded.has_alpha && format != "jpeg",
                )?);
            } else {
                if format == "jpeg" && decoded.has_alpha {
                    codec::flatten(&mut pixels, options::background(&command.params));
                }
                pixels = resize::execute(&pixels, &plan)?;
            }
            warnings = plan.warnings;
            extra.insert("resizeMode".into(), json!(plan.mode));
            extra.insert("fitMode".into(), json!(plan.fit));
            extra.insert("resamplingKernel".into(), json!(plan.kernel));
        }
        "crop-image" => {
            format = options::output_format(&command.params, &format);
            let plan = raster_geometry::crop_plan(&command.params, decoded.width, decoded.height)?;
            if let Some(mut wide) = wide_pixels.take() {
                if format == "jpeg" && decoded.has_alpha {
                    raster_samples::flatten(&mut wide, options::background(&command.params));
                }
                wide_pixels = Some(raster_geometry::crop16(&wide, &plan)?);
            } else {
                if format == "jpeg" && decoded.has_alpha {
                    codec::flatten(&mut pixels, options::background(&command.params));
                }
                pixels = raster_geometry::crop8(&pixels, &plan)?;
            }
            extra.insert("cropX".into(), json!(plan.left));
            extra.insert("cropY".into(), json!(plan.top));
            extra.insert("cropWidth".into(), json!(plan.width));
            extra.insert("cropHeight".into(), json!(plan.height));
        }
        "rotate-image" => {
            format = options::output_format(&command.params, &format);
            let plan = raster_geometry::rotation_plan(&command.params);
            let background = options::background(&command.params);
            if let Some(mut wide) = wide_pixels.take() {
                if format == "jpeg" && decoded.has_alpha {
                    raster_samples::flatten(&mut wide, background);
                }
                wide_pixels = Some(raster_geometry::rotate16(
                    &wide,
                    &plan,
                    background,
                    decoded.has_alpha && format != "jpeg",
                )?);
            } else {
                if format == "jpeg" && decoded.has_alpha {
                    codec::flatten(&mut pixels, background);
                }
                pixels = raster_geometry::rotate8(
                    &pixels,
                    &plan,
                    background,
                    decoded.has_alpha && format != "jpeg",
                )?;
            }
            extra.insert("rotationApplied".into(), plan.applied);
        }
        "convert-to-jpg" => {
            format = "jpeg".into();
            if decoded.has_alpha {
                warnings.push(
                    "Transparent areas were flattened because JPG does not support transparency."
                        .into(),
                );
            }
            extra.insert(
                "qualityPreset".into(),
                json!(options::string(command.params.get("preset"), "recommended")),
            );
        }
        "convert-from-jpg" => {
            if decoded.format != "jpeg" {
                return Err(Failure("JPG_INPUT_REQUIRED"));
            }
            let target = options::string(command.params.get("targetFormat"), "png");
            if !matches!(target.as_str(), "png" | "webp" | "avif" | "tiff") {
                return Err(Failure("UNSUPPORTED_OUTPUT_FORMAT"));
            }
            format = target;
            warnings.push(
                "Converting from JPG cannot restore detail lost in the original image.".into(),
            );
            extra.insert(
                "targetFormat".into(),
                json!(options::display_format(&format)),
            );
        }
        _ => return Err(Failure("INVALID_COMMAND")),
    }
    if let Some(mut wide) = wide_pixels {
        if format == "jpeg" && command.tool == "convert-to-jpg" && decoded.has_alpha {
            raster_samples::flatten(&mut wide, options::background(&command.params));
        }
        pixels = raster_samples::narrow(&wide);
    }
    let quality = options::quality(
        &command.params,
        &format,
        if format == "avif" { 55 } else { 82 },
    );
    extra.insert("quality".into(), json!(quality));
    let output_bytes = codec::encode(
        &pixels,
        &format,
        quality,
        options::background(&command.params),
        false,
        decoded.has_alpha && format != "jpeg",
    )?;
    let retained = false;
    let verified = codec::decode(&output_bytes, false)?;
    if verified.format != format {
        return Err(Failure("INVALID_NATIVE_OUTPUT"));
    }
    let mut name = command
        .output_path
        .file_stem()
        .ok_or(Failure("INVALID_EXECUTION_PATH"))?
        .to_os_string();
    name.push(".");
    name.push(if format == "jpeg" { "jpg" } else { &format });
    let output = parent.join(name);
    if output == input {
        return Err(Failure("INVALID_EXECUTION_PATH"));
    }
    if fs::symlink_metadata(&output).is_ok() {
        return Err(Failure("OUTPUT_EXISTS"));
    }
    if digest(&snapshot(&input, MAX_INPUT)?) != command.input_sha256 {
        return Err(Failure("SOURCE_CHANGED"));
    }
    let mut temporary =
        tempfile::NamedTempFile::new_in(&parent).map_err(|_| Failure("OUTPUT_WRITE_FAILED"))?;
    temporary
        .write_all(&output_bytes)
        .map_err(|_| Failure("OUTPUT_WRITE_FAILED"))?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|_| Failure("OUTPUT_WRITE_FAILED"))?;
    let output_hash = digest(&output_bytes);
    temporary.persist_noclobber(&output).map_err(|e| {
        if e.error.kind() == std::io::ErrorKind::AlreadyExists {
            Failure("OUTPUT_EXISTS")
        } else {
            Failure("OUTPUT_WRITE_FAILED")
        }
    })?;
    let saved = bytes.len() as i64 - output_bytes.len() as i64;
    let percent = (saved as f64 / bytes.len() as f64 * 1000.0 + 0.5).floor() / 10.0;
    let mut metadata = json!({"originalSizeBytes":bytes.len(),"outputSizeBytes":output_bytes.len(),"originalSize":options::format_bytes(bytes.len() as u64),"outputSize":options::format_bytes(output_bytes.len() as u64),"bytesSaved":saved,"percentSaved":percent,"originalWidth":decoded.width,"originalHeight":decoded.height,"outputWidth":verified.pixels.width(),"outputHeight":verified.pixels.height(),"inputFormat":options::display_format(decoded.format),"outputFormat":options::display_format(&format),"metadataRemoved":true,"warnings":warnings,"nativeEngine":"wellfriend-raster-jobs-rs","nativeJPEGEncoder":"jpeg-encoder-0.6.1","originalRetained":retained,"sourceOrientation":decoded.orientation});
    metadata.as_object_mut().unwrap().extend(extra);
    metadata["nativeDecoder"] = json!(codec::decoder_identity(decoded.format));
    let candidate_encoder = codec::candidate_encoder_identity(&format, false, quality);
    metadata["nativeCandidateEncoder"] = json!(candidate_encoder);
    metadata["nativeOutputEncoder"] = json!(if retained {
        "original-retained-bytes"
    } else {
        candidate_encoder
    });
    Ok(Receipt {
        ok: true,
        output_path: output,
        file_name: options::filename(&command.params, &input, &command.tool, &format),
        mime_type: mime(&format),
        size_bytes: output_bytes.len() as u64,
        input_sha256: command.input_sha256,
        output_sha256: output_hash,
        profile: PROFILE,
        metadata,
        retryable: false,
    })
}
pub fn public_error(code: &str) -> (&str, &str) {
    match code {
        "MASK_REQUIRED" => (code, "Draw a selection before starting this job."),
        "AI_MASK_TOO_LARGE" => ("INVALID_MASK", "The selected area is too large to process safely."),
        "AI_MASK_UNREADABLE" => ("INVALID_MASK", "The selected area could not be read."),
        "AI_MASK_DIMENSIONS" => ("INVALID_MASK", "The selected area no longer matches the image size."),
        "EMPTY_MASK" => (code, "Draw a visible selected area before starting this job."),
        "AI_SELECTED_OUTPUT_UNCHANGED" => ("AI_OUTPUT_INVALID", "The selected blur did not change the image enough."),
        "INVALID_SCALE" => (code, "Choose 2x or 4x upscaling."),
        "AI_UPSCALE_REQUEST_TOO_LARGE" => ("OUTPUT_TOO_LARGE", "This upscale would exceed the maximum supported output size."),
        "AI_UPSCALE_OUTPUT_TOO_LARGE" => ("OUTPUT_TOO_LARGE", "The output exceeded the maximum supported size."),
        "AI_PROVIDER_OUTPUT_TOO_LARGE" => ("OUTPUT_TOO_LARGE", "The output image is too large."),
        "AI_UPSCALE_NOT_ENLARGED" => ("AI_OUTPUT_INVALID", "The output image was not enlarged enough."),
        "NO_FACE_DETECTED" => (code, "No faces were detected in this image."),
        "INVALID_WATERMARK_MODE" => (code, "Choose text or image watermark."),
        "WATERMARK_FILE_REQUIRED" => (code, "Upload a watermark image."),
        "WATERMARK_TEXT_REQUIRED" => (code, "Enter watermark text up to 160 characters."),
        "TILE_TOO_DENSE" => (code, "Use wider tile spacing."),
        "INVALID_IMAGE" => (
            code,
            "This image could not be opened. It may be damaged or unsupported.",
        ),
        "UNSUPPORTED_IMAGE_TYPE" => (code, "This image type is not supported for this tool."),
        "JPG_INPUT_REQUIRED" => (
            "UNSUPPORTED_IMAGE_TYPE",
            "Upload a JPG image for this conversion.",
        ),
        "ANIMATED_IMAGE_UNSUPPORTED" => (
            code,
            "Animated images are not supported in this workspace yet.",
        ),
        "INVALID_CROP_BOX" => (code, "The crop area must stay inside the image."),
        "INVALID_DIMENSIONS" => (code, "Enter output dimensions within the supported range."),
        "INVALID_IMAGE_DIMENSIONS" => (
            "INVALID_DIMENSIONS",
            "This image does not have valid dimensions.",
        ),
        "IMAGE_TOO_LARGE" => (
            code,
            "This image is too large to process safely. Try a smaller image or reduce its dimensions first.",
        ),
        "UNSUPPORTED_OUTPUT_FORMAT" => (code, "Choose a supported output format."),
        _ => (code, "The native image operation could not be completed."),
    }
}
