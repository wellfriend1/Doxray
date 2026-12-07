//! Reading a job request: a multipart upload (`file` + an `options` JSON
//! field) or a JSON body (`url` + options). Bodies are read with a hard cap
//! before anything is parsed, and the file type is sniffed from its bytes
//! (never from its name or declared type). Full intake checks (page counts,
//! decompression bombs, passwords) run in the worker's intake stage.

use axum::body::Body;
use axum::http::{HeaderMap, header};
use bytes::{Bytes, BytesMut};
use http_body_util::BodyExt;
use ocr_core::OcrErrorCode;
use serde_json::Value;
use wf_foundation::multipart::{SharedFormValue, extract_mime_type, parse_multipart_shared};

use std::sync::{Arc, OnceLock};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::error::{ApiCode, ApiResult, OcrApiError};

/// QF-4742 (security assessment 2026-11-10 WF-26): the bytes of OCR request
/// bodies and URL downloads the process holds at once. A request reserves
/// its declared length (or its cap) before one byte is read and keeps it
/// until it is answered; when the budget is spent the request is answered
/// `503 engine_busy` at once instead of being buffered.
/// `WELLFRIEND_OCR_UPLOAD_INFLIGHT_MB` (default 400) sets it.
#[derive(Debug)]
pub struct UploadBudget {
    semaphore: Arc<Semaphore>,
    kib: u32,
}

/// One request's share of the [`UploadBudget`], returned when dropped.
#[derive(Debug)]
pub struct UploadPermit(#[allow(dead_code)] OwnedSemaphorePermit);

pub const DEFAULT_INFLIGHT_MB: usize = 400;

impl UploadBudget {
    pub fn new(bytes: usize) -> Arc<Self> {
        let kib = u32::try_from(bytes.div_ceil(1024).max(1)).unwrap_or(u32::MAX >> 4);
        Arc::new(UploadBudget { semaphore: Arc::new(Semaphore::new(kib as usize)), kib })
    }

    /// The process's budget (every router and route shares it).
    pub fn process() -> Arc<Self> {
        static PROCESS: OnceLock<Arc<UploadBudget>> = OnceLock::new();
        PROCESS
            .get_or_init(|| {
                let mb = std::env::var("WELLFRIEND_OCR_UPLOAD_INFLIGHT_MB")
                    .ok()
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .filter(|mb| *mb > 0)
                    .unwrap_or(DEFAULT_INFLIGHT_MB);
                UploadBudget::new(mb.saturating_mul(1024 * 1024))
            })
            .clone()
    }

    /// Reserves `bytes` (at most the whole budget, so one request of any
    /// size can run when nothing else is held), or refuses at once.
    pub fn reserve(&self, bytes: usize) -> ApiResult<UploadPermit> {
        let kib = u32::try_from(bytes.div_ceil(1024).max(1))
            .unwrap_or(u32::MAX)
            .min(self.kib);
        self.semaphore
            .clone()
            .try_acquire_many_owned(kib)
            .map(UploadPermit)
            .map_err(|_| {
                OcrApiError::new(ApiCode::EngineBusy)
                    .message("Too many uploads are in progress right now; retry shortly.")
                    .with("reason", "uploads_in_flight")
            })
    }

    /// Reserves what a request body may hold: its declared `Content-Length`
    /// when it is within `max_body`, else `max_body`.
    pub fn reserve_request(&self, headers: &HeaderMap, max_body: usize) -> ApiResult<UploadPermit> {
        let declared = headers
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<usize>().ok());
        self.reserve(declared.map_or(max_body, |length| length.min(max_body)))
    }

    /// KiB free now (tests and diagnostics).
    pub fn available_kib(&self) -> usize {
        self.semaphore.available_permits()
    }
}

/// The largest body [`read_job_request`] reads for an upload cap of `max_file`.
pub fn max_request_bytes(max_file: usize) -> usize {
    max_file + MULTIPART_OVERHEAD
}

/// Room for the multipart framing and the options field around the file.
const MULTIPART_OVERHEAD: usize = 256 * 1024;
const JSON_LIMIT: usize = 128 * 1024;

#[derive(Clone, Debug)]
pub struct UploadedFile {
    pub name: String,
    pub bytes: Bytes,
    pub media_type: &'static str,
}

#[derive(Clone, Debug)]
pub struct JobRequest {
    pub options: Value,
    pub file: Option<UploadedFile>,
}

fn too_large(limit: usize) -> OcrApiError {
    OcrApiError::new(ApiCode::Engine(OcrErrorCode::FileTooLarge))
        .message(format!(
            "The file is larger than {} MB.",
            limit / (1024 * 1024)
        ))
        .with("max_bytes", limit as u64)
}

/// [`read_limited`] refused the body: it is over the limit or could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BodyRefused;

/// Reads at most `limit` bytes, refusing a larger declared length first.
///
/// The body is held once: each frame is copied into one buffer (sized from
/// `Content-Length` when declared) and dropped as it arrives, never all
/// frames kept and then copied together (which held a 50 MB upload twice).
/// A body that arrives in one frame is kept as it is.
pub async fn read_limited(headers: &HeaderMap, body: Body, limit: usize) -> Result<Bytes, BodyRefused> {
    let declared = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok());
    if declared.is_some_and(|length| length > limit as u64) {
        return Err(BodyRefused);
    }
    let mut body = body;
    let mut first: Option<Bytes> = None;
    let mut joined: Option<BytesMut> = None;
    let mut total = 0_usize;
    while let Some(frame) = body.frame().await {
        let Ok(data) = frame.map_err(|_| BodyRefused)?.into_data() else {
            continue; // trailers
        };
        total = total.saturating_add(data.len());
        if total > limit {
            return Err(BodyRefused);
        }
        if let Some(buffer) = joined.as_mut() {
            buffer.extend_from_slice(&data);
        } else if let Some(held) = first.take() {
            let capacity = declared
                .and_then(|length| usize::try_from(length).ok())
                .unwrap_or(0)
                .max(total);
            let mut buffer = BytesMut::with_capacity(capacity);
            buffer.extend_from_slice(&held);
            buffer.extend_from_slice(&data);
            joined = Some(buffer);
        } else if !data.is_empty() {
            first = Some(data);
        }
    }
    Ok(match (joined, first) {
        (Some(buffer), _) => buffer.freeze(),
        (None, Some(only)) => only,
        (None, None) => Bytes::new(),
    })
}

/// The request's options and file. `max_file` is the endpoint's upload cap.
pub async fn read_job_request(
    headers: &HeaderMap,
    body: Body,
    max_file: usize,
) -> ApiResult<JobRequest> {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok());
    let mime = extract_mime_type(content_type);
    match mime.as_ref().map(|m| m.essence.as_str()) {
        Some("multipart/form-data") => {
            let mime = mime.expect("matched");
            let bytes = read_limited(headers, body, max_file + MULTIPART_OVERHEAD)
                .await
                .map_err(|_| too_large(max_file))?;
            // The file is a slice of the body, not a copy of it.
            let entries = parse_multipart_shared(&bytes, &mime)
                .map_err(|_| OcrApiError::invalid("The multipart body could not be read."))?;
            let mut options = Value::Null;
            let mut file = None;
            for entry in entries {
                match (entry.name.as_str(), entry.value) {
                    ("file", SharedFormValue::File { name, bytes, .. }) if file.is_none() => {
                        if bytes.len() > max_file {
                            return Err(too_large(max_file));
                        }
                        let media_type = sniff(&bytes)?;
                        file = Some(UploadedFile {
                            name: clean_name(&name),
                            bytes,
                            media_type,
                        });
                    }
                    ("file", _) => {
                        return Err(OcrApiError::invalid(
                            "Send exactly one file in the \"file\" field.",
                        )
                        .with("param", "file"));
                    }
                    ("options", SharedFormValue::Text(text)) => {
                        options = serde_json::from_str(&text).map_err(|_| {
                            OcrApiError::invalid("The options field must be JSON.")
                                .with("param", "options")
                        })?;
                    }
                    (other, _) => {
                        return Err(OcrApiError::invalid(format!(
                            "Unknown form field {other:?}; send \"file\" and \"options\"."
                        ))
                        .with("param", other));
                    }
                }
            }
            if file.is_none() {
                return Err(
                    OcrApiError::invalid("Attach the document in the \"file\" field.")
                        .with("param", "file"),
                );
            }
            Ok(JobRequest { options, file })
        }
        Some("application/json") => {
            let bytes = read_limited(headers, body, JSON_LIMIT)
                .await
                .map_err(|_| OcrApiError::invalid("The JSON body is too large."))?;
            let options: Value = serde_json::from_slice(&bytes)
                .map_err(|_| OcrApiError::invalid("The body is not valid JSON."))?;
            Ok(JobRequest {
                options,
                file: None,
            })
        }
        _ => Err(OcrApiError::invalid(
            "Send multipart/form-data with a file, or application/json.",
        )),
    }
}

/// A file name safe to keep in an object key and to show back.
pub fn clean_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(120)
        .collect();
    let cleaned = cleaned.trim_start_matches('.').to_owned();
    if cleaned.is_empty() {
        "upload".to_owned()
    } else {
        cleaned
    }
}

/// Whether a compound file names the Outlook message streams (the OCR
/// worker's intake reads the file properly; this only admits it).
fn outlook_message(bytes: &[u8]) -> bool {
    let utf16 =
        |name: &str| -> Vec<u8> { name.encode_utf16().flat_map(u16::to_le_bytes).collect() };
    let contains = |needle: &[u8]| bytes.windows(needle.len()).any(|w| w == needle);
    bytes.starts_with(b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1")
        && contains(&utf16("__properties_version1.0"))
        && contains(&utf16("__substg1.0_"))
}

/// The media type from the file's bytes: exactly the upload types intake
/// reads (`ocr_core::file_types::UPLOAD_TYPES`), checked in intake's order
/// (`ocr_intake::sniff::sniff`). HEIC and legacy Office files, which intake
/// does not read, are `unsupported_file_type`; an encrypted Office file is
/// `file_encrypted`. The worker's test `tests/upload_types.rs` runs both
/// sniffers over the same files.
pub fn sniff(bytes: &[u8]) -> ApiResult<&'static str> {
    use ocr_core::file_types::{csv_delimiter, looks_like_email};
    if bytes.is_empty() {
        return Err(OcrApiError::new(ApiCode::Engine(OcrErrorCode::FileCorrupt))
            .message("The file is empty."));
    }
    let unsupported = || OcrApiError::new(ApiCode::Engine(OcrErrorCode::UnsupportedFileType));
    let starts = |magic: &[u8]| bytes.starts_with(magic);
    // A PDF header may follow up to 1 KB of junk, but a file that starts
    // with an image, ZIP or OLE signature is that format, even when its
    // first kilobyte mentions `%PDF-` (metadata, an entry name), as intake
    // decides.
    let strong_magic = starts(b"\xff\xd8\xff")
        || starts(b"\x89PNG\r\n\x1a\n")
        || (bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP")
        || starts(b"II*\0")
        || starts(b"MM\0*")
        || (starts(b"BM") && bytes.len() >= 26)
        || starts(b"GIF87a")
        || starts(b"GIF89a")
        || (bytes.len() >= 12
            && &bytes[4..8] == b"ftyp"
            && matches!(&bytes[8..12], b"avif" | b"avis"))
        || starts(b"PK\x03\x04")
        || starts(b"PK\x05\x06")
        || starts(b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1");
    let found = if starts(b"%PDF-")
        || (!strong_magic
            && bytes[..1024.min(bytes.len())]
                .windows(5)
                .any(|w| w == b"%PDF-"))
    {
        "application/pdf"
    } else if bytes.len() >= 12
        && &bytes[4..8] == b"ftyp"
        && matches!(
            &bytes[8..12],
            b"heic" | b"heix" | b"heim" | b"heis" | b"hevc" | b"hevx" | b"mif1" | b"msf1"
        )
    {
        // HEIC/HEIF photos need a HEVC decoder intake does not have yet.
        return Err(unsupported());
    } else if starts(b"\xff\xd8\xff") {
        "image/jpeg"
    } else if starts(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else if starts(b"II*\0") || starts(b"MM\0*") {
        "image/tiff"
    } else if starts(b"BM") && bytes.len() >= 26 {
        "image/bmp"
    } else if starts(b"GIF87a") || starts(b"GIF89a") {
        "image/gif"
    } else if bytes.len() >= 12
        && &bytes[4..8] == b"ftyp"
        && matches!(&bytes[8..12], b"avif" | b"avis")
    {
        "image/avif"
    } else if starts(b"PK\x03\x04") || starts(b"PK\x05\x06") {
        "application/zip"
    } else if starts(b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1") {
        if outlook_message(bytes) {
            "application/vnd.ms-outlook"
        } else if encrypted_office(bytes) {
            return Err(
                OcrApiError::new(ApiCode::Engine(OcrErrorCode::FileEncrypted)).message(
                    "The file is password-protected. Remove the password and upload it again.",
                ),
            );
        } else {
            // Legacy .doc, .xls and .ppt: not read yet.
            return Err(unsupported());
        }
    } else if looks_like_email(bytes) {
        "message/rfc822"
    } else if csv_delimiter(bytes).is_some() {
        "text/csv"
    } else {
        return Err(unsupported());
    };
    Ok(found)
}

/// Whether a compound file holds an encrypted Office package.
fn encrypted_office(bytes: &[u8]) -> bool {
    let marker: Vec<u8> = "EncryptedPackage"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    bytes.windows(marker.len()).any(|w| w == marker.as_slice())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_or_archive_mentioning_pdf_in_its_first_kilobyte_keeps_its_own_type() {
        let with_pdf_text = |head: &[u8]| {
            let mut bytes = head.to_vec();
            bytes.extend_from_slice(b"....tEXtComment\0see %PDF-1.7 attached....");
            bytes.resize(2048, 0);
            bytes
        };
        for (head, expected) in [
            (b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".as_slice(), "image/png"),
            (b"\xff\xd8\xff\xe0\0\x10JFIF\0".as_slice(), "image/jpeg"),
            (b"GIF89a\x01\0\x01\0".as_slice(), "image/gif"),
            (b"II*\0\x08\0\0\0".as_slice(), "image/tiff"),
        ] {
            assert_eq!(sniff(&with_pdf_text(head)).unwrap(), expected);
        }
        // A ZIP whose first entry is named `%PDF-notes.txt` is not a PDF.
        let zip = with_pdf_text(b"PK\x03\x04\x14\0\0\0\x08\0");
        assert_ne!(sniff(&zip).ok(), Some("application/pdf"));
        // A PDF header after leading junk is still a PDF.
        let mut junk = b"\r\n\r\nsome mail header junk\n".to_vec();
        junk.extend_from_slice(b"%PDF-1.4\n1 0 obj<<>>endobj\n%%EOF\n");
        assert_eq!(sniff(&junk).unwrap(), "application/pdf");
        assert_eq!(sniff(b"%PDF-1.7\n%%EOF").unwrap(), "application/pdf");
    }

    #[test]
    fn sniffing_reads_bytes_not_names() {
        assert_eq!(sniff(b"%PDF-1.7\n").unwrap(), "application/pdf");
        assert_eq!(sniff(b"\x89PNG\r\n\x1a\n....").unwrap(), "image/png");
        assert_eq!(sniff(b"\xff\xd8\xff\xe0").unwrap(), "image/jpeg");
        assert_eq!(sniff(b"RIFF\0\0\0\0WEBPVP8 ").unwrap(), "image/webp");
        assert_eq!(
            sniff(b"\0\0\0\x18ftypheic\0\0").unwrap_err().code.as_str(),
            "unsupported_file_type",
            "intake does not read HEIC yet"
        );
        assert_eq!(sniff(b"name;amount\nA;1\nB;2\n").unwrap(), "text/csv");
        assert_eq!(
            sniff(b"From: a@example.com\r\nTo: b@example.com\r\nSubject: Hi\r\n\r\nBody").unwrap(),
            "message/rfc822"
        );
        assert_eq!(
            sniff(b"just some prose without any structure\n")
                .unwrap_err()
                .code
                .as_str(),
            "unsupported_file_type"
        );
        assert_eq!(sniff(b"PK\x03\x04rest").unwrap(), "application/zip");
        let utf16 = |s: &str| -> Vec<u8> { s.encode_utf16().flat_map(u16::to_le_bytes).collect() };
        let mut ole = b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1".to_vec();
        ole.extend([0u8; 64]);
        assert_eq!(
            sniff(&ole).unwrap_err().code.as_str(),
            "unsupported_file_type",
            "a compound file that is not a message"
        );
        let mut encrypted = ole.clone();
        encrypted.extend(utf16("EncryptedPackage"));
        assert_eq!(
            sniff(&encrypted).unwrap_err().code.as_str(),
            "file_encrypted"
        );
        ole.extend(utf16("__properties_version1.0"));
        ole.extend(utf16("__substg1.0_0037001F"));
        assert_eq!(sniff(&ole).unwrap(), "application/vnd.ms-outlook");
        assert_eq!(
            sniff(b"MZ\x90\0").unwrap_err().code.as_str(),
            "unsupported_file_type"
        );
        assert_eq!(sniff(b"").unwrap_err().code.as_str(), "file_corrupt");
    }

    #[test]
    fn names_are_reduced_to_a_safe_basename() {
        assert_eq!(clean_name("../../etc/passwd"), "passwd");
        assert_eq!(clean_name("C:\\scans\\Invoice 7.pdf"), "Invoice_7.pdf");
        assert_eq!(clean_name("..hidden"), "hidden");
        assert_eq!(clean_name(""), "upload");
        assert_eq!(clean_name("a\u{0}b.png"), "ab.png");
    }

    #[tokio::test]
    async fn multipart_carries_one_file_and_json_options() {
        let body = "--b\r\nContent-Disposition: form-data; name=\"options\"\r\n\r\n{\"outputs\":[\"txt\"]}\r\n\
                    --b\r\nContent-Disposition: form-data; name=\"file\"; filename=\"scan.pdf\"\r\nContent-Type: application/pdf\r\n\r\n%PDF-1.4 x\r\n--b--\r\n";
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            "multipart/form-data; boundary=b".parse().unwrap(),
        );
        let request = read_job_request(&headers, Body::from(body), 1024)
            .await
            .unwrap();
        assert_eq!(request.options["outputs"][0], "txt");
        let file = request.file.unwrap();
        assert_eq!(
            (file.name.as_str(), file.media_type),
            ("scan.pdf", "application/pdf")
        );
        let error = read_job_request(&headers, Body::from(body), 4)
            .await
            .unwrap_err();
        assert_eq!(error.code.as_str(), "file_too_large");
    }
}

#[cfg(test)]
mod budget_tests {
    use super::*;

    /// QF-4742: the budget refuses at once when spent and frees on drop.
    #[test]
    fn the_in_flight_budget_refuses_when_spent_and_frees_on_drop() {
        let budget = UploadBudget::new(3 * 1024 * 1024);
        let first = budget.reserve(2 * 1024 * 1024).unwrap();
        let refused = budget.reserve(2 * 1024 * 1024).unwrap_err();
        assert_eq!(refused.code, ApiCode::EngineBusy);
        drop(first);
        let again = budget.reserve(2 * 1024 * 1024).unwrap();
        // One request larger than the whole budget still runs alone.
        drop(again);
        let whole = budget.reserve(64 * 1024 * 1024).unwrap();
        assert!(budget.reserve(1).is_err());
        drop(whole);
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_LENGTH, "1048576".parse().unwrap());
        let _declared = budget.reserve_request(&headers, 50 * 1024 * 1024).unwrap();
        assert_eq!(budget.available_kib(), 2 * 1024);
    }
}
