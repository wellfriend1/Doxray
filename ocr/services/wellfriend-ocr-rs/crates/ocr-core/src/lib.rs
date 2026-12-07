//! Wellfriend OCR core: the canonical document model, geometry, the page unit
//! that intake produces, error codes and content hashes
//! (docs/ocr/rust-engine-plan.md §4). Kept dependency-light so the `wf-ocr`
//! API crate in the core workspace can depend on it.

pub mod calibration;
pub mod edits;
pub mod file_types;
pub mod geometry;
pub mod languages;
pub mod model;
pub mod routing;
pub mod shaping;

pub use calibration::ConfidenceCalibration;
pub use geometry::{Affine, BoxN, Geometry, PixelBox, PointN, Polygon, Projective};
pub use languages::language_tier;
pub use model::*;
pub use routing::{RouteConfig, RouteError, RouteProblem, RouteTable};
pub use shaping::Shaping;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Lowercase hex SHA-256 of `bytes`; used to key dedupe, stage checkpoints
/// and the model response cache.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// The OCR error catalogue (architecture §13.4). The string form is the
/// public `error.code`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum OcrErrorCode {
    #[error("unsupported_file_type")]
    UnsupportedFileType,
    #[error("file_too_large")]
    FileTooLarge,
    #[error("too_many_pages")]
    TooManyPages,
    #[error("file_encrypted")]
    FileEncrypted,
    #[error("file_corrupt")]
    FileCorrupt,
    #[error("archive_rejected")]
    ArchiveRejected,
    #[error("image_too_large")]
    ImageTooLarge,
    #[error("content_refused")]
    ContentRefused,
    #[error("engine_unavailable")]
    EngineUnavailable,
    #[error("engine_timeout")]
    EngineTimeout,
    #[error("engine_output_invalid")]
    EngineOutputInvalid,
    #[error("cost_limit_reached")]
    CostLimitReached,
    #[error("internal_error")]
    InternalError,
}

impl OcrErrorCode {
    /// Whether retrying the same page later can succeed.
    pub fn retryable(self) -> bool {
        matches!(
            self,
            OcrErrorCode::EngineUnavailable
                | OcrErrorCode::EngineTimeout
                | OcrErrorCode::InternalError
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            OcrErrorCode::UnsupportedFileType => "unsupported_file_type",
            OcrErrorCode::FileTooLarge => "file_too_large",
            OcrErrorCode::TooManyPages => "too_many_pages",
            OcrErrorCode::FileEncrypted => "file_encrypted",
            OcrErrorCode::FileCorrupt => "file_corrupt",
            OcrErrorCode::ArchiveRejected => "archive_rejected",
            OcrErrorCode::ImageTooLarge => "image_too_large",
            OcrErrorCode::ContentRefused => "content_refused",
            OcrErrorCode::EngineUnavailable => "engine_unavailable",
            OcrErrorCode::EngineTimeout => "engine_timeout",
            OcrErrorCode::EngineOutputInvalid => "engine_output_invalid",
            OcrErrorCode::CostLimitReached => "cost_limit_reached",
            OcrErrorCode::InternalError => "internal_error",
        }
    }

    /// The public name of a page that failed with this code (architecture
    /// §13.4: `failed_pages[].code` is one of [`PAGE_FAILURE_CODES`]). The
    /// engine keeps its own code internally (retries, the ledger's release
    /// reason, the page row); only responses and outputs use this name.
    pub fn page_failure_code(self) -> &'static str {
        match self {
            OcrErrorCode::ContentRefused => "content_refused",
            OcrErrorCode::UnsupportedFileType
            | OcrErrorCode::FileTooLarge
            | OcrErrorCode::TooManyPages
            | OcrErrorCode::FileEncrypted
            | OcrErrorCode::FileCorrupt
            | OcrErrorCode::ArchiveRejected
            | OcrErrorCode::ImageTooLarge => "unreadable",
            OcrErrorCode::EngineUnavailable
            | OcrErrorCode::EngineOutputInvalid
            | OcrErrorCode::CostLimitReached
            | OcrErrorCode::InternalError => "engine_failed",
            OcrErrorCode::EngineTimeout => "timeout",
        }
    }
}

/// The per-page failure codes of a job's `failed_pages[]` (architecture
/// §13.4), in the order the architecture lists them.
pub const PAGE_FAILURE_CODES: [&str; 4] =
    ["content_refused", "unreadable", "engine_failed", "timeout"];

/// The public page failure code of a stored code: an engine code becomes its
/// [`OcrErrorCode::page_failure_code`], a public code stays as it is, and
/// anything else is `engine_failed`.
pub fn public_page_failure_code(code: &str) -> &'static str {
    if let Some(public) = PAGE_FAILURE_CODES.iter().find(|public| **public == code) {
        return public;
    }
    serde_json::from_value::<OcrErrorCode>(serde_json::Value::String(code.to_owned()))
        .map_or("engine_failed", OcrErrorCode::page_failure_code)
}

impl OcrDocument {
    /// The document as responses and outputs show it: every failed page
    /// carries its public code ([`public_page_failure_code`]).
    pub fn with_public_failure_codes(mut self) -> Self {
        for failed in &mut self.failed_pages {
            failed.code = public_page_failure_code(&failed.code).to_owned();
        }
        self
    }
}

/// An error with its public code and an internal detail that never reaches users.
#[derive(Debug, thiserror::Error)]
#[error("{code}: {detail}")]
pub struct OcrError {
    pub code: OcrErrorCode,
    pub detail: String,
}

impl OcrError {
    pub fn new(code: OcrErrorCode, detail: impl Into<String>) -> Self {
        OcrError {
            code,
            detail: detail.into(),
        }
    }
}

pub type OcrResult<T> = Result<T, OcrError>;

/// Native text with positions, from a born-digital PDF page or an Office file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NativeWord {
    pub text: String,
    pub bbox: BoxN,
}

/// What intake hands to the pipeline for one page (architecture §5.3).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PageUnit {
    pub page_no: u32,
    pub source: SourceRef,
    /// The page as an encoded image (PNG or JPEG) at reference resolution,
    /// when the page has pixels to read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<PageImage>,
    /// Text-layer words for PDF pages and Office files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_words: Option<Vec<NativeWord>>,
    /// Spreadsheet cells, row-major, for XLSX and CSV.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cells: Option<Vec<Vec<String>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PageImage {
    pub media_type: String,
    #[serde(with = "bytes_b64")]
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dpi: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf_points: Option<[f32; 2]>,
}

mod bytes_b64 {
    use serde::{Deserialize, Deserializer, Serializer};

    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(d)?;
        decode(&text).ok_or_else(|| serde::de::Error::custom("invalid base64"))
    }

    pub fn encode(bytes: &[u8]) -> String {
        let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
        for chunk in bytes.chunks(3) {
            let n = (chunk[0] as u32) << 16
                | (*chunk.get(1).unwrap_or(&0) as u32) << 8
                | *chunk.get(2).unwrap_or(&0) as u32;
            for i in 0..4 {
                if i <= chunk.len() {
                    out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    pub fn decode(text: &str) -> Option<Vec<u8>> {
        let mut out = Vec::with_capacity(text.len() / 4 * 3);
        let (mut acc, mut bits) = (0u32, 0u32);
        for c in text.bytes().filter(|c| !c.is_ascii_whitespace()) {
            if c == b'=' {
                break;
            }
            let v = ALPHABET.iter().position(|&a| a == c)? as u32;
            acc = acc << 6 | v;
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((acc >> bits & 0xff) as u8);
            }
        }
        Some(out)
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn round_trips() {
            for len in 0..20u8 {
                let data: Vec<u8> = (0..len).map(|i| i.wrapping_mul(37)).collect();
                assert_eq!(super::decode(&super::encode(&data)).unwrap(), data);
            }
            assert_eq!(super::encode(b"Man"), "TWFu");
            assert_eq!(super::encode(b"Ma"), "TWE=");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_codes_serialize_as_their_public_strings() {
        for code in [
            OcrErrorCode::UnsupportedFileType,
            OcrErrorCode::ContentRefused,
            OcrErrorCode::CostLimitReached,
        ] {
            assert_eq!(
                serde_json::to_value(code).unwrap(),
                serde_json::Value::String(code.as_str().into())
            );
            assert_eq!(code.to_string(), code.as_str());
        }
        assert!(OcrErrorCode::EngineTimeout.retryable());
        assert!(!OcrErrorCode::FileEncrypted.retryable());
    }

    #[test]
    fn failed_pages_show_only_the_four_public_page_codes() {
        use OcrErrorCode::*;
        let all = [
            UnsupportedFileType,
            FileTooLarge,
            TooManyPages,
            FileEncrypted,
            FileCorrupt,
            ArchiveRejected,
            ImageTooLarge,
            ContentRefused,
            EngineUnavailable,
            EngineTimeout,
            EngineOutputInvalid,
            CostLimitReached,
            InternalError,
        ];
        for code in all {
            assert!(
                PAGE_FAILURE_CODES.contains(&code.page_failure_code()),
                "{code}"
            );
            assert_eq!(
                public_page_failure_code(code.as_str()),
                code.page_failure_code()
            );
        }
        // The aliases the architecture names (§13.4).
        for (engine, public) in [
            ("file_corrupt", "unreadable"),
            ("engine_unavailable", "engine_failed"),
            ("engine_output_invalid", "engine_failed"),
            ("engine_timeout", "timeout"),
            ("content_refused", "content_refused"),
        ] {
            assert_eq!(public_page_failure_code(engine), public, "{engine}");
        }
        for public in PAGE_FAILURE_CODES {
            assert_eq!(
                public_page_failure_code(public),
                public,
                "public codes stay"
            );
        }
        assert_eq!(public_page_failure_code("something_new"), "engine_failed");
        let document = OcrDocument {
            job_id: "ocrjob_x".into(),
            engine: EngineVersion::ReadV1,
            pages: vec![],
            documents: vec![],
            failed_pages: vec![
                FailedPage {
                    page_no: 2,
                    code: "file_corrupt".into(),
                    retryable: false,
                },
                FailedPage {
                    page_no: 3,
                    code: "engine_timeout".into(),
                    retryable: true,
                },
            ],
            usage: Usage::default(),
            shaping: None,
        }
        .with_public_failure_codes();
        let shown: Vec<(&str, bool)> = document
            .failed_pages
            .iter()
            .map(|f| (f.code.as_str(), f.retryable))
            .collect();
        assert_eq!(shown, [("unreadable", false), ("timeout", true)]);
    }

    #[test]
    fn page_text_and_word_refs_follow_reading_order() {
        let g = Geometry::from_box(BoxN::new(0.0, 0.0, 0.1, 0.1));
        let word = |t: &str| Word {
            text: t.into(),
            geometry: g.clone(),
            confidence: 1.0,
            text_type: TextType::Printed,
            symbols: vec![],
            provenance: Provenance {
                source: TextSource::ModelRead,
                reads: 1,
                agreement: 1.0,
            },
        };
        let line = |ws: &[&str]| Line {
            geometry: g.clone(),
            words: ws.iter().map(|w| word(w)).collect(),
            direction: Direction::Ltr,
        };
        let page = Page {
            page_no: 1,
            source: SourceRef {
                file_name: "a.pdf".into(),
                path_in_archive: None,
                file_index: 0,
                page_in_file: 1,
            },
            kind: PageKind::Scanned,
            size: PageSize {
                width_px: 100,
                height_px: 100,
                dpi: None,
                rotation: 0,
                skew_degrees: 0.0,
                pdf_points: None,
            },
            languages: vec!["en".into()],
            language_tier: Some(1),
            scripts: vec!["Latn".into()],
            direction: Direction::Ltr,
            blocks: vec![Block {
                id: "p1-b0".into(),
                kind: BlockKind::Text,
                geometry: g.clone(),
                paragraphs: vec![
                    Paragraph {
                        geometry: g.clone(),
                        lines: vec![line(&["Hello", "world"]), line(&["again"])],
                    },
                    Paragraph {
                        geometry: g.clone(),
                        lines: vec![line(&["Bye"])],
                    },
                ],
                confidence: 1.0,
                label: None,
            }],
            tables: vec![],
            key_values: vec![],
            selection_elements: vec![],
            alignment: AlignmentQuality::Exact,
            confidence: 1.0,
            flags: vec![],
            charged: true,
        };
        assert_eq!(page.text(), "Hello world\nagain\n\nBye");
        let refs: Vec<WordRef> = page.words().map(|(r, _)| r).collect();
        assert_eq!(refs.len(), 4);
        assert_eq!(page.word(refs[2]).unwrap().text, "again");
        let json = serde_json::to_string(&page).unwrap();
        assert_eq!(serde_json::from_str::<Page>(&json).unwrap(), page);
    }

    #[test]
    fn page_unit_image_bytes_round_trip_as_base64() {
        let unit = PageUnit {
            page_no: 1,
            source: SourceRef {
                file_name: "x.png".into(),
                path_in_archive: None,
                file_index: 0,
                page_in_file: 1,
            },
            image: Some(PageImage {
                media_type: "image/png".into(),
                bytes: vec![0, 1, 2, 250, 251, 252, 253],
                width: 1,
                height: 1,
                dpi: None,
                pdf_points: None,
            }),
            native_words: None,
            cells: None,
            image_sha256: Some(sha256_hex(b"x")),
            text_sha256: None,
        };
        let json = serde_json::to_string(&unit).unwrap();
        assert_eq!(serde_json::from_str::<PageUnit>(&json).unwrap(), unit);
    }
}
