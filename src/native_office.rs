//! Bounded reader for compound-file Word, Excel, PowerPoint and encrypted OOXML.

use std::fs::File;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::RunError;
use crate::adapters::{Document, MAX_BLOCK_BYTES};
use crate::contracts::{DocumentObservation, Finding, Locator, Receipt};
use crate::store::Result;

const CFB: &[u8] = b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1";
const MAX_BYTES: u64 = crate::office::MAX_PACKAGE + (1 << 20);
const PASSWORD_DIRECTORY: &str = "DOXRAY_OFFICE_PASSWORD_DIR";

pub(crate) fn applies(path: &Path, extension: &str) -> bool {
    if matches!(extension, "doc" | "xls" | "ppt") {
        return true;
    }
    let mut signature = [0; 8];
    File::open(path)
        .and_then(|mut file| file.read_exact(&mut signature))
        .is_ok()
        && signature.as_slice() == CFB
}

pub(crate) fn observe(path: &Path, receipt: &Receipt) -> Result<Document> {
    if receipt
        .source
        .as_ref()
        .is_some_and(|source| source.bytes > MAX_BYTES)
    {
        return Err(RunError::Invalid(
            "compound Office source exceeds its input limit".into(),
        ));
    }
    let executable = std::env::var_os("DOXRAY_LEGACY_READER")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .filter(|path| path.file_stem().and_then(|stem| stem.to_str()) == Some("doxray"))
        })
        .filter(|path| path.is_absolute());
    let Some(executable) = executable.filter(|_| cfg!(target_os = "linux")) else {
        return Err(RunError::Invalid(
            "compound Office reading requires a configured Linux reader".into(),
        ));
    };
    let mut command = Command::new("/usr/bin/prlimit");
    command
        .args(["--as=536870912", "--cpu=12", "--"])
        .arg(executable)
        .arg("compound-office-observe")
        .arg(path)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(directory) = std::env::var_os(PASSWORD_DIRECTORY) {
        command.env(PASSWORD_DIRECTORY, directory);
    }
    let mut child = command
        .spawn()
        .map_err(|_| RunError::Invalid("compound Office reader is unavailable".into()))?;
    let sent = serde_json::to_writer(child.stdin.take().expect("piped stdin"), receipt);
    let output = child.wait_with_output()?;
    sent?;
    if !output.status.success() || output.stdout.len() > 18 << 20 {
        return Err(RunError::Invalid(
            "compound Office data was unreadable or exceeded reader limits".into(),
        ));
    }
    let document: Document = serde_json::from_slice(&output.stdout)?;
    if !document.matches_source(receipt) {
        return Err(RunError::Invalid(
            "Office reader observations do not match the source receipt".into(),
        ));
    }
    Ok(document)
}

#[doc(hidden)]
pub fn child(path: &Path, input: impl Read, output: impl Write) -> Result<()> {
    let receipt: Receipt = serde_json::from_reader(input.take(64 << 10))?;
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(RunError::Invalid(
            "compound Office source exceeds its input limit".into(),
        ));
    }
    let document = decode(path, &receipt, bytes).unwrap_or_else(|error| {
        let mut document = Document::default();
        document.observations.pending = true;
        document.observations.findings.push(
            Finding::new("compound_office_unavailable", error.to_string()).at(Locator::Source),
        );
        document
    });
    serde_json::to_writer(output, &document)?;
    Ok(())
}

fn decode(path: &Path, receipt: &Receipt, mut bytes: Vec<u8>) -> Result<Document> {
    use msoffice_crypto::Document as Kind;
    let class = msoffice_crypto::classify(&bytes);
    let packaged = class.document == Kind::OoxmlPackage;
    let encrypted = packaged || class.is_encrypted();
    if encrypted {
        let workspace = path.parent().and_then(Path::parent).ok_or_else(|| {
            RunError::Invalid("Office password lookup requires a workspace object".into())
        })?;
        let source = receipt
            .source
            .as_ref()
            .ok_or_else(|| RunError::Invalid("missing Office source receipt".into()))?;
        let secret = crate::source_password::read(PASSWORD_DIRECTORY, workspace, &source.sha256)?
            .ok_or_else(|| {
            RunError::Invalid(
                "password-protected Office source requires a scoped password file".into(),
            )
        })?;
        let password = std::str::from_utf8(&secret)
            .map_err(|_| RunError::Invalid("Office passwords must be UTF-8".into()))?;
        bytes = if packaged {
            msoffice_crypto::decrypt_ooxml(&bytes, password)
        } else {
            msoffice_crypto::decrypt_binary_office(&bytes, password)
        }
        .map_err(|error| {
            RunError::Invalid(format!(
                "Office password, integrity, or encryption check failed: {error}"
            ))
        })?;
    }
    if bytes.len() as u64 > crate::office::MAX_PACKAGE {
        return Err(RunError::Invalid(
            "decoded Office source exceeds its package limit".into(),
        ));
    }

    let (mut document, format) = match class.document {
        Kind::OoxmlPackage => (crate::office::observe(&bytes, receipt), "encrypted_ooxml"),
        Kind::WordBinary | Kind::Word95Binary => (word(bytes, receipt)?, "doc"),
        Kind::PowerPointBinary => (slides(bytes, receipt)?, "ppt"),
        Kind::ExcelBinary | Kind::Excel95Binary => (workbook(bytes, receipt)?, "xls"),
        Kind::Unknown if !bytes.starts_with(CFB) && crate::readers::extension(receipt) == "xls" => {
            (workbook(bytes, receipt)?, "xls")
        }
        _ => {
            return Err(RunError::Invalid(
                "unsupported compound Office structure".into(),
            ));
        }
    };
    if encrypted {
        provisional(
            &mut document,
            "encrypted_office_observation",
            "Read with a workspace-scoped password; citations refer to the original encrypted source.",
        );
    }
    document.summary = Some(DocumentObservation {
        format: format.into(),
        ..DocumentObservation::default()
    });
    Ok(document)
}

fn workbook(bytes: Vec<u8>, receipt: &Receipt) -> Result<Document> {
    if bytes.len() as u64 > crate::legacy_spreadsheet::MAX_BYTES {
        return Err(RunError::Invalid(
            "legacy Excel source exceeds the BIFF reader limit".into(),
        ));
    }
    let cells = crate::legacy_spreadsheet::read_workbook(Cursor::new(bytes))?;
    Ok(crate::legacy_spreadsheet::observe_cells(cells, receipt))
}

fn word(bytes: Vec<u8>, receipt: &Receipt) -> Result<Document> {
    let word = office_oxide::doc::DocDocument::from_reader(Cursor::new(bytes))
        .map_err(|error| RunError::Invalid(error.to_string()))?;
    let mut document = Document::default();
    for (line, text) in word.plain_text_ref().lines().enumerate() {
        if !push(&mut document, receipt, "word-text", line, false, [text]) {
            break;
        }
    }
    if !word.text_complete() || !word.warnings().is_empty() {
        provisional(
            &mut document,
            "word_binary_coverage",
            "The Word reader reported recovered or incomplete text.",
        );
    }
    provisional(
        &mut document,
        "legacy_word_review",
        "Legacy Word observations are text segments; table structure and rendered order require review.",
    );
    Ok(document)
}

fn slides(bytes: Vec<u8>, receipt: &Receipt) -> Result<Document> {
    let deck = office_oxide::ppt::PptDocument::from_reader(Cursor::new(bytes))
        .map_err(|error| RunError::Invalid(error.to_string()))?;
    let mut document = Document::default();
    for (index, slide) in deck.slides.iter().enumerate() {
        if !push(
            &mut document,
            receipt,
            "slide",
            index,
            slide.hidden,
            slide.text_runs.iter().map(|run| run.text.as_str()),
        ) || !push(
            &mut document,
            receipt,
            "slide-table",
            index,
            slide.hidden,
            slide
                .tables
                .iter()
                .flat_map(|table| &table.rows)
                .flatten()
                .flatten()
                .map(|run| run.text.as_str()),
        ) {
            break;
        }
    }
    if !deck.text_complete() || !deck.warnings().is_empty() {
        provisional(
            &mut document,
            "powerpoint_binary_coverage",
            "The PowerPoint reader reported recovered or incomplete text.",
        );
    }
    provisional(
        &mut document,
        "legacy_powerpoint_review",
        "Legacy PowerPoint observations retain slide ordinals and hidden status; layouts and master text require review.",
    );
    Ok(document)
}

fn push<'a>(
    document: &mut Document,
    receipt: &Receipt,
    part: &str,
    ordinal: usize,
    hidden: bool,
    segments: impl IntoIterator<Item = &'a str>,
) -> bool {
    let mut segment = 0;
    for mut text in segments {
        while !text.is_empty() {
            let end = text.floor_char_boundary(text.len().min(MAX_BLOCK_BYTES));
            let (piece, rest) = text.split_at(end);
            segment += 1;
            if !piece.trim().is_empty()
                && document
                    .observations
                    .push(
                        receipt,
                        piece.into(),
                        Locator::LegacyOfficeText {
                            part: part.into(),
                            ordinal: ordinal as u32 + 1,
                            segment,
                            hidden,
                        },
                    )
                    .is_none()
            {
                return false;
            }
            text = rest;
        }
    }
    true
}

fn provisional(document: &mut Document, code: &str, detail: &str) {
    document.observations.pending = true;
    document
        .observations
        .findings
        .push(Finding::new(code, detail).at(Locator::Source));
}
