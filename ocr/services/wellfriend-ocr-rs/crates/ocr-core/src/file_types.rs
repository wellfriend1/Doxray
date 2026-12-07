//! The file types Wellfriend OCR takes as an upload (architecture §5.1), and
//! the byte checks the API and intake share for the text-based ones.
//!
//! [`UPLOAD_TYPES`] is the one list of what an upload may be: intake
//! (`ocr_intake::sniff::FileKind::upload_kind`) maps every file kind it reads
//! to one of its entries and every kind it does not read to none, the API
//! (`wf_ocr::upload::sniff`) admits exactly those, and the upload page offers
//! their extensions (`OCR_ACCEPT`). Tests on each side pin them to this list
//! (`ocr-intake` `sniff::tests::intake_reads_exactly_the_upload_types`,
//! `ocr-worker` `tests/upload_types.rs`, `pnpm test:ocr-pages`).

/// One type an upload may be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UploadType {
    /// The intake kind (`FileKind::upload_kind`).
    pub kind: &'static str,
    /// The media type the API records for it. Office packages are ZIP files
    /// to the API; intake tells them apart.
    pub media_type: &'static str,
    /// The file name extensions the upload page offers for it.
    pub extensions: &'static [&'static str],
}

const fn upload(
    kind: &'static str,
    media_type: &'static str,
    extensions: &'static [&'static str],
) -> UploadType {
    UploadType {
        kind,
        media_type,
        extensions,
    }
}

/// Every type intake reads as an upload of its own.
pub const UPLOAD_TYPES: &[UploadType] = &[
    upload("pdf", "application/pdf", &[".pdf"]),
    upload("png", "image/png", &[".png"]),
    upload("jpeg", "image/jpeg", &[".jpg", ".jpeg"]),
    upload("tiff", "image/tiff", &[".tif", ".tiff"]),
    upload("webp", "image/webp", &[".webp"]),
    upload("gif", "image/gif", &[".gif"]),
    upload("bmp", "image/bmp", &[".bmp"]),
    upload("avif", "image/avif", &[".avif"]),
    upload("docx", "application/zip", &[".docx"]),
    upload("pptx", "application/zip", &[".pptx"]),
    upload("xlsx", "application/zip", &[".xlsx"]),
    upload("zip", "application/zip", &[".zip"]),
    upload("csv", "text/csv", &[".csv", ".tsv"]),
    upload("eml", "message/rfc822", &[".eml"]),
    upload("msg", "application/vnd.ms-outlook", &[".msg"]),
];

/// The upload type of an intake kind.
pub fn upload_type(kind: &str) -> Option<&'static UploadType> {
    UPLOAD_TYPES.iter().find(|t| t.kind == kind)
}

/// Headers that mark an RFC 822 message.
pub const MAIL_HEADERS: &[&str] = &[
    "from",
    "to",
    "subject",
    "date",
    "message-id",
    "mime-version",
    "received",
    "return-path",
    "content-type",
    "cc",
    "reply-to",
];

pub fn looks_like_email(bytes: &[u8]) -> bool {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(16 * 1024)]);
    let mut known = 0;
    let mut first = true;
    for line in head.lines() {
        if line.trim().is_empty() {
            break;
        }
        if line.starts_with([' ', '\t']) && !first {
            continue;
        }
        let Some((name, _)) = line.split_once(':') else {
            return false;
        };
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return false;
        }
        if MAIL_HEADERS.contains(&name.to_ascii_lowercase().as_str()) {
            known += 1;
        }
        first = false;
    }
    known >= 2
}

/// Counts `delim` outside double quotes in one line.
pub fn count_delims(line: &str, delim: u8) -> usize {
    let mut quoted = false;
    line.bytes()
        .filter(|&b| {
            if b == b'"' {
                quoted = !quoted;
            }
            !quoted && b == delim
        })
        .count()
}

/// The delimiter of a CSV text: the candidate (`,` `;` tab `|`) that appears
/// the same number of times (at least once) on at least 80 % of the first 20
/// lines, preferring the highest count.
pub fn sniff_delimiter(text: &str) -> Option<u8> {
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .take(20)
        .collect();
    if lines.is_empty() {
        return None;
    }
    let mut best: Option<(usize, u8)> = None;
    for d in *b",;\t|" {
        let counts: Vec<usize> = lines.iter().map(|l| count_delims(l, d)).collect();
        let first = counts[0];
        if first == 0 {
            continue;
        }
        let same = counts.iter().filter(|&&c| c == first).count();
        if same * 10 >= lines.len() * 8 && best.is_none_or(|(c, _)| first > c) {
            best = Some((first, d));
        }
    }
    best.map(|(_, d)| d)
}

/// Decodes text that may carry a UTF-8 or UTF-16 byte-order mark, or be
/// UTF-16 without one (every other byte zero). `None` when it is not text.
pub fn decode_text_file(bytes: &[u8]) -> Option<String> {
    let utf16 = |data: &[u8], le: bool| -> Option<String> {
        let units: Vec<u16> = data
            .chunks_exact(2)
            .map(|c| {
                if le {
                    u16::from_le_bytes([c[0], c[1]])
                } else {
                    u16::from_be_bytes([c[0], c[1]])
                }
            })
            .collect();
        char::decode_utf16(units)
            .collect::<Result<String, _>>()
            .ok()
    };
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return std::str::from_utf8(rest).ok().map(str::to_owned);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return utf16(rest, true);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return utf16(rest, false);
    }
    let sample = &bytes[..bytes.len().min(4096)];
    let zeros_odd = sample
        .iter()
        .skip(1)
        .step_by(2)
        .filter(|&&b| b == 0)
        .count();
    let zeros_even = sample.iter().step_by(2).filter(|&&b| b == 0).count();
    let half = sample.len() / 2;
    if half > 4 && zeros_odd * 10 >= half * 9 && zeros_even == 0 {
        return utf16(bytes, true);
    }
    if half > 4 && zeros_even * 10 >= half * 9 && zeros_odd == 0 {
        return utf16(bytes, false);
    }
    let s = std::str::from_utf8(bytes).ok()?;
    // Control characters other than whitespace mean binary data.
    (!s.chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t' | '\u{c}')))
    .then(|| s.to_owned())
}

/// The delimiter of a CSV file from its bytes: decoded as text (a cut in the
/// middle of a UTF-8 sequence retried on the whole file), then
/// [`sniff_delimiter`]. `None` when it is not delimited text.
pub fn csv_delimiter(bytes: &[u8]) -> Option<u8> {
    let text = decode_text_file(&bytes[..bytes.len().min(64 * 1024)])
        .or_else(|| decode_text_file(bytes))?;
    sniff_delimiter(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_upload_type_is_listed_once_with_dotted_extensions() {
        let mut kinds: Vec<&str> = UPLOAD_TYPES.iter().map(|t| t.kind).collect();
        kinds.sort_unstable();
        kinds.dedup();
        assert_eq!(kinds.len(), UPLOAD_TYPES.len());
        assert!(UPLOAD_TYPES.iter().all(|t| {
            !t.extensions.is_empty()
                && t.extensions
                    .iter()
                    .all(|e| e.starts_with('.') && e.len() > 1)
        }));
        assert_eq!(upload_type("eml").unwrap().media_type, "message/rfc822");
        assert!(upload_type("heic").is_none());
        assert_eq!(csv_delimiter(b"a;b\n1;2\n"), Some(b';'));
        assert!(looks_like_email(
            b"From: a@example.com\r\nSubject: x\r\n\r\nbody"
        ));
    }
}
