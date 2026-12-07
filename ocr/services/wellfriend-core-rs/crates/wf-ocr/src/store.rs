//! OCR object keys. Everything OCR stores lives under `ocr/{userId}/{jobId}/`
//! (architecture §2.3): `input/` holds the upload, `pages/` page images,
//! `stages/` the worker's stage checkpoints (plan §2.6), `result/` the
//! canonical document and rendered outputs.
//! Deletion refuses any prefix outside `ocr/` (architecture §15.5).

use wf_foundation::storage::{ObjectStorage, StorageError};

use crate::error::{ApiResult, OcrApiError};

/// The root every OCR object lives under.
pub const ROOT: &str = "ocr/";

fn safe_segment(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `ocr/{userId}/{jobId}/`.
pub fn job_prefix(user_id: &str, job_id: &str) -> ApiResult<String> {
    if !safe_segment(user_id) || !safe_segment(job_id) {
        return Err(OcrApiError::internal("unsafe OCR object key segment"));
    }
    Ok(format!("{ROOT}{user_id}/{job_id}/"))
}

/// `ocr/{userId}/`: everything one person's jobs stored (account erasure,
/// architecture §15.5).
pub fn user_prefix(user_id: &str) -> ApiResult<String> {
    if !safe_segment(user_id) {
        return Err(OcrApiError::internal("unsafe OCR object key segment"));
    }
    Ok(format!("{ROOT}{user_id}/"))
}

pub fn input_key(user_id: &str, job_id: &str, file_name: &str) -> ApiResult<String> {
    Ok(format!("{}input/{file_name}", job_prefix(user_id, job_id)?))
}

/// The stage whose checkpoint holds a page as intake read it
/// (`ocr_core::PageUnit`, with the page's reference image): the worker's
/// `intake_key`, read back by `GET /jobs/{id}/pages/{page}/image`
/// ([`crate::page_image`]).
pub const INTAKE_STAGE: &str = "intake";

/// The first bytes of an intake checkpoint in its binary layout
/// ([`encode_intake_unit`]). A checkpoint without them is the earlier layout:
/// the whole `PageUnit` as JSON, its image base64 inside (33 % larger, and
/// encoded and decoded on every write and read). Those stay readable for
/// their 24 hours ([`decode_intake_unit`], [`intake_image`]).
pub const INTAKE_UNIT_MAGIC: &[u8; 8] = b"WFUNIT\x00\x01";

/// The content type an intake checkpoint is stored with.
pub const INTAKE_UNIT_MEDIA_TYPE: &str = "application/vnd.wellfriend.ocr-unit";

const INTAKE_HEAD: usize = INTAKE_UNIT_MAGIC.len() + 4;

/// A page as intake read it, as one object: [`INTAKE_UNIT_MAGIC`], the
/// length of the JSON head (u32, big-endian), the head (the `PageUnit`
/// without its image bytes: `"bytes": ""`), then the reference image's own
/// bytes (PNG or JPEG) to the end. One object, one write and one read per
/// page, the image never base64-encoded; the page-image route serves the
/// tail as it is ([`intake_image`]).
pub fn encode_intake_unit(mut unit: ocr_core::PageUnit) -> serde_json::Result<Vec<u8>> {
    let image = unit
        .image
        .as_mut()
        .map(|image| std::mem::take(&mut image.bytes))
        .unwrap_or_default();
    let head = serde_json::to_vec(&unit)?;
    let length = u32::try_from(head.len()).map_err(|_| {
        <serde_json::Error as serde::ser::Error>::custom("intake unit head over 4 GiB")
    })?;
    let mut out = Vec::with_capacity(INTAKE_HEAD + head.len() + image.len());
    out.extend_from_slice(INTAKE_UNIT_MAGIC);
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(&head);
    out.extend_from_slice(&image);
    Ok(out)
}

/// The JSON head and the image tail of a binary intake checkpoint, or `None`
/// for the earlier (JSON) layout. `Err` for a binary one that is cut short.
fn split_intake(stored: &[u8]) -> Result<Option<(&[u8], usize)>, String> {
    let Some(rest) = stored.strip_prefix(INTAKE_UNIT_MAGIC.as_slice()) else {
        return Ok(None);
    };
    let length = rest
        .get(..4)
        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize)
        .ok_or("intake checkpoint: truncated head length")?;
    let head = rest
        .get(4..4 + length)
        .ok_or("intake checkpoint: truncated head")?;
    Ok(Some((head, INTAKE_HEAD + length)))
}

/// The `PageUnit` an intake checkpoint holds, in either layout; `None` when
/// the bytes are neither (the worker then re-runs intake's page).
pub fn decode_intake_unit(stored: &[u8]) -> Option<ocr_core::PageUnit> {
    match split_intake(stored).ok()? {
        None => serde_json::from_slice(stored).ok(),
        Some((head, tail)) => {
            let mut unit: ocr_core::PageUnit = serde_json::from_slice(head).ok()?;
            let image = &stored[tail..];
            match unit.image.as_mut() {
                Some(slot) => slot.bytes = image.to_vec(),
                None if image.is_empty() => {}
                None => return None,
            }
            Some(unit)
        }
    }
}

/// The reference image an intake checkpoint holds, as (media type, bytes),
/// in either layout; `Ok(None)` for a page without one. The binary layout's
/// image is a slice of `stored` (no copy, no base64).
pub fn intake_image(stored: &bytes::Bytes) -> Result<Option<(String, bytes::Bytes)>, String> {
    #[derive(serde::Deserialize)]
    struct Head {
        #[serde(default)]
        image: Option<ImageHead>,
    }
    #[derive(serde::Deserialize)]
    struct ImageHead {
        media_type: String,
    }
    #[derive(serde::Deserialize)]
    struct Whole {
        #[serde(default)]
        image: Option<ocr_core::PageImage>,
    }
    match split_intake(stored)? {
        Some((head, tail)) => {
            let head: Head = serde_json::from_slice(head)
                .map_err(|error| format!("intake checkpoint: {error}"))?;
            Ok(head
                .image
                .map(|image| (image.media_type, stored.slice(tail..))))
        }
        None => {
            let whole: Whole = serde_json::from_slice(stored)
                .map_err(|error| format!("intake checkpoint: {error}"))?;
            Ok(whole
                .image
                .map(|image| (image.media_type, bytes::Bytes::from(image.bytes))))
        }
    }
}

/// A stage checkpoint: `stages/{page}/{stage}-{inputHash}`. The stage is a
/// short lowercase name and the hash lowercase hex, so neither can leave the
/// job's prefix.
pub fn stage_key(
    user_id: &str,
    job_id: &str,
    page_no: u32,
    stage: &str,
    input_hash: &str,
) -> ApiResult<String> {
    let stage_ok = !stage.is_empty()
        && stage.len() <= 32
        && stage
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    let hash_ok = (16..=128).contains(&input_hash.len())
        && input_hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !stage_ok || !hash_ok {
        return Err(OcrApiError::internal("unsafe OCR stage checkpoint key"));
    }
    Ok(format!(
        "{}stages/{page_no}/{stage}-{input_hash}",
        job_prefix(user_id, job_id)?
    ))
}

/// The canonical document the worker writes when a job finishes.
pub fn document_key(user_id: &str, job_id: &str) -> ApiResult<String> {
    Ok(format!(
        "{}result/document.json",
        job_prefix(user_id, job_id)?
    ))
}

/// A rendered output format, with its file extension and content type.
pub fn output(format: &str) -> Option<(&'static str, &'static str)> {
    Some(match format {
        "json" => ("json", "application/json"),
        "textract_json" => ("textract.json", "application/json"),
        "vision_json" => ("vision.json", "application/json"),
        "hocr" => ("hocr.html", "text/html; charset=utf-8"),
        "alto" => ("alto.xml", "application/xml"),
        "searchable_pdf" => ("pdf", "application/pdf"),
        "txt" => ("txt", "text/plain; charset=utf-8"),
        "markdown" => ("md", "text/markdown; charset=utf-8"),
        "docx" => (
            "docx",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        ),
        "xlsx" => (
            "xlsx",
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        ),
        "csv" => ("csv", "text/csv; charset=utf-8"),
        "html" => ("html", "text/html; charset=utf-8"),
        _ => return None,
    })
}

pub fn output_key(user_id: &str, job_id: &str, format: &str) -> ApiResult<String> {
    let (extension, _) = output(format).ok_or_else(|| OcrApiError::invalid("Unknown format."))?;
    Ok(format!(
        "{}result/output.{extension}",
        job_prefix(user_id, job_id)?
    ))
}

/// The CSV of a result with more than one table is a zip of one CSV file per
/// table (`ocr-render`): it is stored, named and served as a zip.
pub const CSV_ZIP: (&str, &str) = ("csv.zip", "application/zip");

/// The extension and content type of a rendered file, by the media type the
/// renderer gave it: a zipped CSV bundle is `.csv.zip`, `application/zip`;
/// everything else is [`output`].
pub fn output_variant(format: &str, media_type: &str) -> Option<(&'static str, &'static str)> {
    if format == "csv" && media_type.trim().starts_with("application/zip") {
        return Some(CSV_ZIP);
    }
    output(format)
}

/// Where the worker stores a rendered file ([`output_variant`]).
pub fn output_key_for(
    user_id: &str,
    job_id: &str,
    format: &str,
    media_type: &str,
) -> ApiResult<String> {
    let (extension, _) = output_variant(format, media_type)
        .ok_or_else(|| OcrApiError::invalid("Unknown format."))?;
    Ok(format!(
        "{}result/output.{extension}",
        job_prefix(user_id, job_id)?
    ))
}

/// Every object a format may be stored as, with its extension and content
/// type, in the order to look for them (a CSV result is either one `.csv`
/// or a `.csv.zip` bundle).
pub fn output_candidates(
    user_id: &str,
    job_id: &str,
    format: &str,
) -> ApiResult<Vec<(String, &'static str, &'static str)>> {
    let (extension, content_type) =
        output(format).ok_or_else(|| OcrApiError::invalid("Unknown format."))?;
    let prefix = job_prefix(user_id, job_id)?;
    let mut out = Vec::new();
    if format == "csv" {
        out.push((
            format!("{prefix}result/output.{}", CSV_ZIP.0),
            CSV_ZIP.0,
            CSV_ZIP.1,
        ));
    }
    out.push((
        format!("{prefix}result/output.{extension}"),
        extension,
        content_type,
    ));
    Ok(out)
}

/// The stored object of a format, if any: (key, extension, content type).
pub async fn find_output(
    storage: &dyn ObjectStorage,
    user_id: &str,
    job_id: &str,
    format: &str,
) -> Result<Option<(String, &'static str, &'static str)>, StorageError> {
    let Ok(candidates) = output_candidates(user_id, job_id, format) else {
        return Ok(None);
    };
    for candidate in candidates {
        if storage.head_object(&candidate.0).await?.is_some() {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

/// The listing prefix of a directory prefix: object stores list by key
/// path, and a trailing `/` is an empty path segment the VPS-local store
/// refuses as unsafe (QF-2592). The returned keys are still filtered by the
/// full directory prefix.
fn listing(prefix: &str) -> &str {
    prefix.strip_suffix('/').unwrap_or(prefix)
}

/// Deletes every object under `prefix`, which must be an OCR prefix.
/// Returns how many objects were deleted.
pub async fn delete_prefix(
    storage: &dyn ObjectStorage,
    prefix: &str,
) -> Result<usize, StorageError> {
    if !prefix.starts_with(ROOT)
        || prefix.contains("..")
        || !prefix.ends_with('/')
        || prefix.matches('/').count() < 3
    {
        return Err(StorageError::Invalid(
            "OCR deletes only below ocr/{userId}/{jobId}/",
        ));
    }
    let mut deleted = 0;
    for _ in 0..1_000 {
        let inventory = storage
            .list_objects(Some(listing(prefix)), Some(1_000))
            .await?;
        let keys: Vec<String> = inventory
            .objects
            .into_iter()
            .map(|object| object.key)
            .filter(|key| key.starts_with(prefix))
            .collect();
        if keys.is_empty() {
            break;
        }
        for key in &keys {
            storage.delete_object(key).await?;
            deleted += 1;
        }
        if !inventory.truncated {
            break;
        }
    }
    Ok(deleted)
}

/// Deletes every object under `ocr/{userId}/` (account erasure). Returns how
/// many objects were deleted.
pub async fn delete_user_objects(
    storage: &dyn ObjectStorage,
    user_id: &str,
) -> Result<usize, StorageError> {
    let prefix = user_prefix(user_id)
        .map_err(|_| StorageError::Invalid("OCR erases only below ocr/{userId}/"))?;
    let mut deleted = 0;
    for _ in 0..10_000 {
        let inventory = storage
            .list_objects(Some(listing(&prefix)), Some(1_000))
            .await?;
        let keys: Vec<String> = inventory
            .objects
            .into_iter()
            .map(|object| object.key)
            .filter(|key| key.starts_with(&prefix))
            .collect();
        if keys.is_empty() {
            break;
        }
        for key in &keys {
            storage.delete_object(key).await?;
            deleted += 1;
        }
    }
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    fn unit_with_image(bytes: Vec<u8>) -> ocr_core::PageUnit {
        serde_json::from_value(serde_json::json!({
            "page_no": 3,
            "source": { "file_name": "scan.pdf", "file_index": 0, "page_in_file": 3 },
            "image": {
                "media_type": "image/png",
                "bytes": "",
                "width": 1700,
                "height": 2200,
                "dpi": 200.0,
                "pdf_points": [612.0, 792.0]
            },
            "image_sha256": "ab".repeat(32),
        }))
        .map(|mut unit: ocr_core::PageUnit| {
            unit.image.as_mut().unwrap().bytes = bytes;
            unit
        })
        .unwrap()
    }

    #[test]
    fn an_intake_checkpoint_keeps_the_image_as_its_own_bytes_and_reads_the_old_layout() {
        let png: Vec<u8> = (0..150_000u32).map(|i| (i * 31 % 251) as u8).collect();
        let unit = unit_with_image(png.clone());
        let old = serde_json::to_vec(&unit).unwrap();
        let new = super::encode_intake_unit(unit.clone()).unwrap();
        assert!(new.starts_with(super::INTAKE_UNIT_MAGIC));
        assert!(
            new.ends_with(&png),
            "the image is stored as it is, not base64"
        );
        assert!(
            new.len() < png.len() + 1_000 && old.len() > png.len() * 4 / 3,
            "binary {} bytes, JSON {} bytes for a {}-byte image",
            new.len(),
            old.len(),
            png.len()
        );
        // Both layouts read back to the same unit.
        assert_eq!(super::decode_intake_unit(&new).as_ref(), Some(&unit));
        assert_eq!(super::decode_intake_unit(&old).as_ref(), Some(&unit));
        // The page-image route's read: the new layout's image is a slice of
        // the stored object.
        let stored = bytes::Bytes::from(new);
        let (media, image) = super::intake_image(&stored).unwrap().unwrap();
        assert_eq!((media.as_str(), &image[..]), ("image/png", &png[..]));
        assert_eq!(
            image.as_ptr(),
            stored[stored.len() - png.len()..].as_ptr(),
            "no copy"
        );
        let (media, image) = super::intake_image(&bytes::Bytes::from(old))
            .unwrap()
            .unwrap();
        assert_eq!((media.as_str(), &image[..]), ("image/png", &png[..]));
        // A page without an image (a spreadsheet's cells), in both layouts.
        let mut cells = unit.clone();
        cells.image = None;
        for stored in [
            super::encode_intake_unit(cells.clone()).unwrap(),
            serde_json::to_vec(&cells).unwrap(),
        ] {
            assert_eq!(super::decode_intake_unit(&stored).as_ref(), Some(&cells));
            assert_eq!(
                super::intake_image(&bytes::Bytes::from(stored)).unwrap(),
                None
            );
        }
        // Cut short, or neither layout: never a unit.
        let whole = super::encode_intake_unit(unit).unwrap();
        for cut in [9, 12, 40] {
            assert_eq!(super::decode_intake_unit(&whole[..cut]), None, "{cut}");
            assert!(super::intake_image(&bytes::Bytes::copy_from_slice(&whole[..cut])).is_err());
        }
        assert_eq!(super::decode_intake_unit(b"not a unit"), None);
    }

    use super::*;

    #[test]
    fn keys_live_under_ocr_user_job() {
        assert_eq!(
            job_prefix("usr1", "ocrjob_abc").unwrap(),
            "ocr/usr1/ocrjob_abc/"
        );
        assert_eq!(
            input_key("u", "j", "scan.pdf").unwrap(),
            "ocr/u/j/input/scan.pdf"
        );
        assert_eq!(
            document_key("u", "j").unwrap(),
            "ocr/u/j/result/document.json"
        );
        assert_eq!(
            output_key("u", "j", "searchable_pdf").unwrap(),
            "ocr/u/j/result/output.pdf"
        );
        assert_eq!(
            stage_key("u", "j", 3, "intake", &"ab".repeat(32)).unwrap(),
            format!("ocr/u/j/stages/3/intake-{}", "ab".repeat(32))
        );
        for (stage, hash) in [
            ("", "ab12ab12ab12ab12"),
            ("a/b", "ab12ab12ab12ab12"),
            ("Read", "ab12ab12ab12ab12"),
            ("page", "../x"),
            ("page", "AB12AB12AB12AB12"),
        ] {
            assert!(
                stage_key("u", "j", 1, stage, hash).is_err(),
                "{stage} {hash}"
            );
        }
        assert_eq!(user_prefix("usr1").unwrap(), "ocr/usr1/");
        for bad in ["", "../x", "a/b", "a b"] {
            assert!(user_prefix(bad).is_err(), "{bad}");
            assert!(job_prefix(bad, "j").is_err(), "{bad}");
            assert!(job_prefix("u", bad).is_err(), "{bad}");
        }
        for format in crate::options::OUTPUTS {
            assert!(output(format).is_some(), "{format}");
        }
    }

    #[test]
    fn a_multi_table_csv_is_a_zip_by_name_and_type() {
        assert_eq!(
            output_variant("csv", "application/zip"),
            Some(("csv.zip", "application/zip"))
        );
        assert_eq!(
            output_variant("csv", "text/csv; charset=utf-8"),
            Some(("csv", "text/csv; charset=utf-8"))
        );
        assert_eq!(
            output_variant("json", "application/zip"),
            output("json"),
            "only CSV has a bundle"
        );
        assert_eq!(
            output_key_for("u", "j", "csv", "application/zip").unwrap(),
            "ocr/u/j/result/output.csv.zip"
        );
        assert_eq!(
            output_key_for("u", "j", "csv", "text/csv; charset=utf-8").unwrap(),
            "ocr/u/j/result/output.csv"
        );
        let candidates = output_candidates("u", "j", "csv").unwrap();
        assert_eq!(
            candidates
                .iter()
                .map(|c| (c.0.as_str(), c.1, c.2))
                .collect::<Vec<_>>(),
            [
                (
                    "ocr/u/j/result/output.csv.zip",
                    "csv.zip",
                    "application/zip"
                ),
                (
                    "ocr/u/j/result/output.csv",
                    "csv",
                    "text/csv; charset=utf-8"
                )
            ]
        );
        assert_eq!(output_candidates("u", "j", "txt").unwrap().len(), 1);
    }
}
