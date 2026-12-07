//! Doxray's local inspection entry point. Results are observations, not verified records.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;

use ocr_core::NativeWord;
use ocr_intake::{IntakeOptions, Limits, intake_file};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use wellfriendpdf_engine::{ContentEngine, engine::RegionWord};

const MAX_PAGES: u32 = 64;

#[derive(Debug, Serialize)]
pub struct Inspection {
    pub schema_version: u32,
    pub occurrence: u64,
    pub name: String,
    pub sha256: Option<String>,
    pub bytes: Option<u64>,
    pub status: Status,
    pub units: Vec<Unit>,
    pub issues: Vec<Issue>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Inspected,
    NeedsReview,
    Failed,
}

#[derive(Debug, Serialize)]
pub struct Unit {
    pub member: Option<String>,
    pub source_page: u32,
    #[serde(flatten)]
    pub content: Content,
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Content {
    PdfWords(Vec<RegionWord>),
    NativeWords(Vec<NativeWord>),
    Cells(Vec<Vec<String>>),
    NeedsOcr,
}

#[derive(Debug, Serialize)]
pub struct Issue {
    pub member: Option<String>,
    pub source_page: Option<u32>,
    pub code: String,
    pub detail: String,
}

impl Inspection {
    fn issue(&mut self, source_page: Option<u32>, code: &str, detail: impl ToString) {
        self.issues.push(Issue {
            member: None,
            source_page,
            code: code.into(),
            detail: detail.to_string(),
        });
    }
}

/// Inspect a single file without a network, credentials, or an inference provider.
/// The ordinal is supplied by the caller so repeat submissions retain distinct occurrences.
pub fn inspect_source(occurrence: u64, path: &Path) -> Inspection {
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned();
    let mut result = Inspection {
        schema_version: 1,
        occurrence,
        name,
        sha256: None,
        bytes: None,
        status: Status::Failed,
        units: Vec::new(),
        issues: Vec::new(),
    };
    let limits = Limits {
        max_pages: MAX_PAGES,
        ..Limits::default()
    };
    let (snapshot, size, digest, is_pdf) = match snapshot(path, limits.max_file_bytes) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            let code = match error.kind() {
                io::ErrorKind::FileTooLarge => "file_too_large",
                _ => "input_unavailable",
            };
            result.issue(None, code, error);
            return result;
        }
    };
    result.bytes = Some(size);
    result.sha256 = Some(digest);
    if is_pdf {
        inspect_pdf(snapshot.path(), &mut result);
    } else {
        inspect_other(snapshot.path(), limits, &mut result);
    }
    if !result.units.is_empty() {
        let needs_ocr = result
            .units
            .iter()
            .any(|unit| matches!(unit.content, Content::NeedsOcr));
        result.status = if needs_ocr || !result.issues.is_empty() {
            Status::NeedsReview
        } else {
            Status::Inspected
        };
    }
    result
}

// Read, hash, and copy the same stream. Readers operate on the copied bytes, so
// they cannot observe a later replacement of the input path.
fn snapshot(path: &Path, limit: u64) -> io::Result<(NamedTempFile, u64, String, bool)> {
    if !fs::metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a regular file",
        ));
    }
    let mut source = File::open(path)?.take(limit + 1);
    let mut copy = NamedTempFile::new()?;
    let mut hasher = Sha256::new();
    let mut size = 0;
    let mut header = Vec::with_capacity(1024);
    let mut buf = [0; 64 * 1024];
    loop {
        let count = source.read(&mut buf)?;
        if count == 0 {
            break;
        }
        size += count as u64;
        if size > limit {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                format!("inspection limit is {limit} bytes"),
            ));
        }
        let chunk = &buf[..count];
        header.extend_from_slice(&chunk[..chunk.len().min(1024 - header.len())]);
        hasher.update(chunk);
        copy.write_all(chunk)?;
    }
    copy.flush()?;
    let is_pdf = header.windows(5).any(|window| window == b"%PDF-");
    Ok((copy, size, format!("{:x}", hasher.finalize()), is_pdf))
}

fn inspect_pdf(path: &Path, result: &mut Inspection) {
    let engine = match ContentEngine::open_path(path) {
        Ok(engine) => engine,
        Err(error) => {
            result.issue(None, "pdf_open_failed", error);
            return;
        }
    };
    let pages = match engine.page_count() {
        Ok(pages) if (1..=MAX_PAGES as usize).contains(&pages) => pages,
        Ok(pages) => {
            result.issue(
                None,
                "pdf_page_limit",
                format!("{pages} pages; expected 1–{MAX_PAGES}"),
            );
            return;
        }
        Err(error) => {
            result.issue(None, "pdf_page_tree_failed", error);
            return;
        }
    };
    for page in 1..=pages {
        let content = match engine.extract_page_words(page) {
            Ok(words) if words.is_empty() => Content::NeedsOcr,
            Ok(words) => Content::PdfWords(words),
            Err(error) => {
                result.issue(Some(page as u32), "pdf_page_failed", error);
                continue;
            }
        };
        result.units.push(Unit {
            member: None,
            source_page: page as u32,
            content,
        });
    }
}

fn inspect_other(path: &Path, limits: Limits, result: &mut Inspection) {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => {
            result.issue(None, "snapshot_unavailable", error);
            return;
        }
    };
    let options = IntakeOptions {
        limits,
        render_pdf_pages: false,
        ..IntakeOptions::default()
    };
    let intake = match intake_file(&result.name, &bytes, &options) {
        Ok(intake) => intake,
        Err(error) => {
            result.issue(None, error.code.as_str(), error);
            return;
        }
    };
    result.units = intake
        .units
        .into_iter()
        .map(|unit| {
            let content = if let Some(cells) = unit.cells {
                Content::Cells(cells)
            } else if let Some(words) = unit.native_words.filter(|words| !words.is_empty()) {
                Content::NativeWords(words)
            } else {
                Content::NeedsOcr
            };
            Unit {
                member: unit.source.path_in_archive,
                source_page: unit.source.page_in_file,
                content,
            }
        })
        .collect();
    result.issues = intake
        .rejected
        .into_iter()
        .map(|rejection| Issue {
            member: rejection.path_in_archive,
            source_page: rejection.page_in_file,
            code: rejection.code,
            detail: rejection.detail,
        })
        .collect();
    if result.units.is_empty() && result.issues.is_empty() {
        result.issue(None, "no_readable_units", "intake found no pages or cells");
    }
}
