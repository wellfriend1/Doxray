//! Wellfriend OCR intake (architecture §5, plan §6.1): every upload becomes
//! page units, with type detection from bytes and hard limits.
//!
//! | Input | Becomes |
//! |---|---|
//! | PDF | one unit per page: the page rendered at 300 dpi (lowered to stay under 60 MP) as PNG, plus text-layer words with page-relative boxes |
//! | JPEG, PNG, WebP, BMP, GIF (first frame), AVIF | one unit: 8-bit sRGB PNG, EXIF orientation applied |
//! | TIFF | one unit per frame |
//! | DOCX, PPTX | native text (estimated word boxes; slides place text in its shape) + each embedded image of 10 KB or more |
//! | XLSX | one unit of cells per sheet + embedded images |
//! | CSV | one unit of cells |
//! | EML | one unit for headers and body; attachments re-enter intake |
//! | MSG (Outlook) | the same as EML, read from the compound file's property streams; attached messages are read as messages |
//! | ZIP | each entry re-enters intake |
//!
//! Not yet supported (`unsupported_file_type`): legacy OLE documents (.doc,
//! .xls, .ppt), and HEIC/HEIF photos, which need a HEVC decoder. Encrypted
//! Office files are `file_encrypted` (no password support in v1).
//!
//! Limits (architecture §5.2) are checked before work: 50 MB per file by
//! default and, for an admitted job, the API's upload cap ([`Limits::for_job`],
//! QF-9551), 2,000
//! pages per job (`too_many_pages` fails the job; a single PDF over 2,000
//! pages is `file_too_large`), 200 files per ZIP (the rest are listed as
//! `zip_file_limit`), 500 MB uncompressed and 100:1 per entry
//! (`archive_rejected` before extraction), container nesting depth 2 (deeper
//! entries are listed as `nesting_too_deep`), and 60 megapixels per image
//! read from the header before decoding (`image_too_large`). Unsafe archive
//! paths and symlinks are listed as `unsafe_path`; identical files inside
//! one archive are listed once and then as `duplicate`.

pub mod csv;
pub mod eml;
pub mod msg;
pub mod office;
#[cfg(test)]
mod office_dom;
pub mod safezip;
pub mod sniff;
pub mod text;
mod xml;

use std::collections::HashSet;

use ocr_core::{
    NativeWord, OcrError, OcrErrorCode, OcrResult, PageImage, PageUnit, SourceRef, sha256_hex,
};
use ocr_raster::{PdfDocument, REFERENCE_DPI, decode_frames_each_with_cap, encode_png};

pub use sniff::{FileKind, sniff};

/// Hard limits (architecture §5.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_file_bytes: u64,
    pub max_pages: u32,
    pub max_archive_files: usize,
    pub max_archive_bytes: u64,
    pub max_compression_ratio: u64,
    /// Containers (ZIP, e-mail) inside containers.
    pub max_depth: u32,
    pub max_pixels: u64,
}

impl Limits {
    /// The limits for one admitted job (QF-9551): the per-file cap is at
    /// least the cap the OCR API admitted the upload under
    /// (`wf_ocr::config::Limits::max_upload_bytes`, 100 MiB since QF-5964),
    /// so a file the API accepted is never refused as `file_too_large` after
    /// admission; `max_pages` is the job's page allowance (at least 1).
    pub fn for_job(admitted_upload_bytes: usize, max_pages: i64) -> Self {
        let defaults = Limits::default();
        Limits {
            max_file_bytes: u64::try_from(admitted_upload_bytes)
                .unwrap_or(u64::MAX)
                .max(defaults.max_file_bytes),
            max_pages: u32::try_from(max_pages).unwrap_or(u32::MAX).max(1),
            ..defaults
        }
    }
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_file_bytes: 50 << 20,
            max_pages: 2_000,
            max_archive_files: 200,
            max_archive_bytes: 500 << 20,
            max_compression_ratio: 100,
            max_depth: 2,
            max_pixels: ocr_raster::MAX_PIXELS,
        }
    }
}

#[derive(Clone, Debug)]
pub struct IntakeOptions {
    /// PDF password (never stored).
    pub password: Option<String>,
    pub limits: Limits,
    /// Render PDF pages into each unit's reference image. Off, units carry
    /// only the text layer and the pipeline renders later.
    pub render_pdf_pages: bool,
    pub reference_dpi: f32,
}

impl Default for IntakeOptions {
    fn default() -> Self {
        IntakeOptions {
            password: None,
            limits: Limits::default(),
            render_pdf_pages: true,
            reference_dpi: REFERENCE_DPI,
        }
    }
}

/// An uploaded file.
#[derive(Clone, Debug)]
pub struct InputFile {
    pub name: String,
    pub bytes: Vec<u8>,
}

/// A file, archive entry or page that did not become a unit, with why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rejection {
    pub file_index: u32,
    pub file_name: String,
    pub path_in_archive: Option<String>,
    pub page_in_file: Option<u32>,
    /// An OCR error code, or `nesting_too_deep`, `zip_file_limit`,
    /// `unsafe_path`, `duplicate`.
    pub code: String,
    pub detail: String,
}

/// The units of a job, in order, and everything left out.
#[derive(Clone, Debug, Default)]
pub struct IntakeResult {
    pub units: Vec<PageUnit>,
    pub rejected: Vec<Rejection>,
}

/// Where a file came from.
#[derive(Clone, Debug)]
struct Origin {
    file_index: u32,
    file_name: String,
    path: Option<String>,
}

impl Origin {
    fn child(&self, name: &str) -> Origin {
        let path = match &self.path {
            Some(p) => format!("{p}/{name}"),
            None => name.to_string(),
        };
        Origin {
            file_index: self.file_index,
            file_name: self.file_name.clone(),
            path: Some(path),
        }
    }

    fn source(&self, page_in_file: u32) -> SourceRef {
        SourceRef {
            file_name: self.file_name.clone(),
            path_in_archive: self.path.clone(),
            file_index: self.file_index,
            page_in_file,
        }
    }
}

struct Intake<'o> {
    opts: &'o IntakeOptions,
    out: IntakeResult,
}

impl Intake<'_> {
    fn reject(&mut self, o: &Origin, page: Option<u32>, code: &str, detail: impl Into<String>) {
        self.out.rejected.push(Rejection {
            file_index: o.file_index,
            file_name: o.file_name.clone(),
            path_in_archive: o.path.clone(),
            page_in_file: page,
            code: code.to_string(),
            detail: detail.into(),
        });
    }

    fn reject_err(&mut self, o: &Origin, page: Option<u32>, e: OcrError) {
        self.reject(o, page, e.code.as_str(), e.detail);
    }

    /// Reserves the next page number, failing the job past the page cap.
    fn next_page(&self) -> OcrResult<u32> {
        let n = self.out.units.len() as u32 + 1;
        if n > self.opts.limits.max_pages {
            return Err(OcrError::new(
                OcrErrorCode::TooManyPages,
                format!("more than {} pages", self.opts.limits.max_pages),
            ));
        }
        Ok(n)
    }

    fn push(
        &mut self,
        o: &Origin,
        page_in_file: u32,
        image: Option<PageImage>,
        words: Option<Vec<NativeWord>>,
        cells: Option<Vec<Vec<String>>>,
        text: Option<String>,
    ) -> OcrResult<()> {
        let page_no = self.next_page()?;
        let image_sha256 = image.as_ref().map(|i| sha256_hex(&i.bytes));
        let text_sha256 = text
            .filter(|t| !t.is_empty())
            .map(|t| sha256_hex(t.as_bytes()));
        self.out.units.push(PageUnit {
            page_no,
            source: o.source(page_in_file),
            image,
            native_words: words.filter(|w| !w.is_empty()),
            cells,
            image_sha256,
            text_sha256,
        });
        Ok(())
    }

    /// Handles one file; `Err` only for job-level failures.
    fn file(&mut self, o: &Origin, bytes: &[u8], depth: u32) -> OcrResult<()> {
        if bytes.is_empty() {
            self.reject(o, None, OcrErrorCode::FileCorrupt.as_str(), "empty file");
            return Ok(());
        }
        if bytes.len() as u64 > self.opts.limits.max_file_bytes {
            self.reject(
                o,
                None,
                OcrErrorCode::FileTooLarge.as_str(),
                format!("{} bytes", bytes.len()),
            );
            return Ok(());
        }
        match sniff(bytes) {
            None => self.reject(
                o,
                None,
                OcrErrorCode::UnsupportedFileType.as_str(),
                "unrecognised content",
            ),
            Some(FileKind::LegacyOffice) => self.reject(
                o,
                None,
                OcrErrorCode::UnsupportedFileType.as_str(),
                "legacy Office file (not supported yet)",
            ),
            Some(FileKind::Heic) => self.reject(
                o,
                None,
                OcrErrorCode::UnsupportedFileType.as_str(),
                "HEIC/HEIF (not supported yet)",
            ),
            Some(FileKind::EncryptedOffice) => self.reject(
                o,
                None,
                OcrErrorCode::FileEncrypted.as_str(),
                "encrypted Office file",
            ),
            Some(FileKind::Pdf) => self.pdf(o, bytes)?,
            Some(FileKind::Image(_)) => self.image(o, bytes, 1)?,
            Some(FileKind::Csv { delimiter }) => {
                let text = crate::text::decode_text_file(bytes).unwrap_or_default();
                match csv::parse_csv_capped(&text, delimiter, office::MAX_SHEET_CELLS) {
                    Some(cells) => self.push(o, 1, None, None, Some(cells), Some(text))?,
                    None => self.reject(
                        o,
                        None,
                        OcrErrorCode::FileTooLarge.as_str(),
                        format!("more than {} cells", office::MAX_SHEET_CELLS),
                    ),
                }
            }
            Some(kind @ (FileKind::Docx | FileKind::Pptx | FileKind::Xlsx)) => {
                self.office(o, bytes, kind)?
            }
            Some(FileKind::Eml) => {
                // Depth is checked where nested containers are found (`nested`).
                let m = eml::read_message(bytes);
                let words = crate::text::flow_words(&m.text, office::TEXT_AREA);
                self.push(o, 1, None, Some(words), None, Some(m.text.clone()))?;
                for a in m.attachments {
                    self.nested(o, &a.name, &a.bytes, depth + 1)?;
                }
            }
            Some(FileKind::Msg) => match msg::read_message(bytes) {
                Ok(m) => self.message(o, m, depth)?,
                Err(e) => self.reject_err(o, None, e),
            },
            Some(FileKind::Zip) => self.zip(o, bytes, depth)?,
        }
        Ok(())
    }

    /// An Outlook message at `depth`: its text page, then its attachments
    /// and attached messages one level deeper (like an `.eml`).
    fn message(&mut self, o: &Origin, m: msg::MsgMessage, depth: u32) -> OcrResult<()> {
        let words = crate::text::flow_words(&m.text, office::TEXT_AREA);
        self.push(o, 1, None, Some(words), None, Some(m.text.clone()))?;
        for a in m.attachments {
            self.nested(o, &a.name, &a.bytes, depth + 1)?;
        }
        for (name, inner) in m.embedded {
            let child = o.child(&safezip::display_name(&name));
            if depth + 1 >= self.opts.limits.max_depth {
                self.reject(
                    &child,
                    None,
                    "nesting_too_deep",
                    format!("container at depth {}", depth + 2),
                );
                continue;
            }
            self.message(&child, inner, depth + 1)?;
        }
        Ok(())
    }

    /// A file found inside a container at `depth`.
    fn nested(&mut self, parent: &Origin, name: &str, bytes: &[u8], depth: u32) -> OcrResult<()> {
        let o = parent.child(&safezip::display_name(name));
        let is_container = matches!(
            sniff(bytes),
            Some(FileKind::Zip | FileKind::Eml | FileKind::Msg)
        );
        if is_container && depth >= self.opts.limits.max_depth {
            self.reject(
                &o,
                None,
                "nesting_too_deep",
                format!("container at depth {}", depth + 1),
            );
            return Ok(());
        }
        self.file(&o, bytes, depth)
    }

    fn zip(&mut self, o: &Origin, bytes: &[u8], depth: u32) -> OcrResult<()> {
        let mut z = match safezip::SafeZip::open(bytes, &self.opts.limits) {
            Ok(z) => z,
            Err(e) => {
                self.reject_err(o, None, e);
                return Ok(());
            }
        };
        let entries: Vec<_> = z
            .entries
            .iter()
            .filter(|e| !e.name.starts_with("__MACOSX/") && !e.name.ends_with(".DS_Store"))
            .cloned()
            .collect();
        let mut seen: HashSet<String> = HashSet::new();
        for (n, e) in entries.iter().enumerate() {
            let child = o.child(&e.name);
            if n >= self.opts.limits.max_archive_files {
                self.reject(
                    &child,
                    None,
                    "zip_file_limit",
                    format!(
                        "only the first {} files are read",
                        self.opts.limits.max_archive_files
                    ),
                );
                continue;
            }
            if !e.safe {
                self.reject(
                    &child,
                    None,
                    "unsafe_path",
                    "absolute path, parent reference or link",
                );
                continue;
            }
            if e.encrypted {
                self.reject(
                    &child,
                    None,
                    OcrErrorCode::FileEncrypted.as_str(),
                    "encrypted zip entry",
                );
                continue;
            }
            if e.size > self.opts.limits.max_file_bytes {
                self.reject(
                    &child,
                    None,
                    OcrErrorCode::FileTooLarge.as_str(),
                    format!("{} bytes", e.size),
                );
                continue;
            }
            match z.read(e) {
                Ok(data) => {
                    if !seen.insert(sha256_hex(&data)) {
                        self.reject(&child, None, "duplicate", "same bytes as an earlier entry");
                        continue;
                    }
                    self.nested(o, &e.name, &data, depth + 1)?;
                }
                Err(err) if err.code == OcrErrorCode::ArchiveRejected => {
                    self.reject_err(o, None, err);
                    return Ok(());
                }
                Err(err) => self.reject_err(&child, None, err),
            }
        }
        Ok(())
    }

    fn pdf(&mut self, o: &Origin, bytes: &[u8]) -> OcrResult<()> {
        let doc = match PdfDocument::open(bytes, self.opts.password.as_deref()) {
            Ok(d) => d,
            Err(e) => {
                self.reject_err(o, None, e);
                return Ok(());
            }
        };
        let pages = doc.page_count() as u32;
        if pages > self.opts.limits.max_pages {
            self.reject(
                o,
                None,
                OcrErrorCode::FileTooLarge.as_str(),
                format!("{pages} pages"),
            );
            return Ok(());
        }
        if self.out.units.len() as u32 + pages > self.opts.limits.max_pages {
            return Err(OcrError::new(
                OcrErrorCode::TooManyPages,
                format!("more than {} pages", self.opts.limits.max_pages),
            ));
        }
        for i in 0..pages as usize {
            let page_in_file = i as u32 + 1;
            let text = match doc.page_text(i) {
                Ok(t) => t,
                Err(e) => {
                    self.reject_err(o, Some(page_in_file), e);
                    continue;
                }
            };
            let pdf_points = doc.page_size_points(i).ok().map(|(w, h)| [w, h]);
            let image = if self.opts.render_pdf_pages {
                let rendered = doc
                    .render_dpi(i, self.opts.reference_dpi, self.opts.limits.max_pixels)
                    .and_then(|dpi| {
                        let img = doc.render(i, dpi)?;
                        Ok(PageImage {
                            media_type: "image/png".into(),
                            bytes: encode_png(&img)?,
                            width: img.width(),
                            height: img.height(),
                            dpi: Some(dpi),
                            pdf_points,
                        })
                    });
                match rendered {
                    Ok(img) => Some(img),
                    Err(e) => {
                        self.reject_err(o, Some(page_in_file), e);
                        continue;
                    }
                }
            } else {
                None
            };
            let joined = (!text.text.is_empty()).then(|| text.text.clone());
            self.push(o, page_in_file, image, Some(text.words), None, joined)?;
        }
        Ok(())
    }

    /// An image's frames, each encoded and dropped before the next is
    /// decoded (a multi-page TIFF never holds more than one decoded frame).
    fn image(&mut self, o: &Origin, bytes: &[u8], first_page: u32) -> OcrResult<()> {
        let mut page_in_file = first_page;
        let mut job_failed = false;
        let decoded = decode_frames_each_with_cap(bytes, self.opts.limits.max_pixels, |frame| {
            let page = page_in_file;
            page_in_file += 1;
            let frame = match frame {
                Ok(f) => f,
                Err(e) => {
                    self.reject_err(o, Some(page), e);
                    return Ok(());
                }
            };
            match encode_png(&frame) {
                Ok(png) => {
                    let img = PageImage {
                        media_type: "image/png".into(),
                        bytes: png,
                        width: frame.width(),
                        height: frame.height(),
                        dpi: None,
                        pdf_points: None,
                    };
                    drop(frame);
                    self.push(o, page, Some(img), None, None, None)
                        .inspect_err(|_| job_failed = true)
                }
                Err(e) => {
                    self.reject_err(o, Some(page), e);
                    Ok(())
                }
            }
        });
        match decoded {
            Err(e) if job_failed => Err(e),
            // Nothing handed over: the file is rejected; else the frame
            // after the last one handed over could not be reached.
            Err(e) if page_in_file == first_page => {
                self.reject_err(o, None, e);
                Ok(())
            }
            Err(e) => {
                self.reject_err(o, Some(page_in_file), e);
                Ok(())
            }
            Ok(()) => Ok(()),
        }
    }

    fn office(&mut self, o: &Origin, bytes: &[u8], kind: FileKind) -> OcrResult<()> {
        let mut z = match safezip::SafeZip::open(bytes, &self.opts.limits) {
            Ok(z) => z,
            Err(e) => {
                self.reject_err(o, None, e);
                return Ok(());
            }
        };
        let mut page_in_file = 1u32;
        // The pages the job can still take, and one more: the one whose
        // push fails the job. Readers keep no more than that.
        let keep = (self.opts.limits.max_pages as usize)
            .saturating_sub(self.out.units.len())
            .saturating_add(1);
        match kind {
            FileKind::Docx | FileKind::Pptx => {
                let pages = if kind == FileKind::Docx {
                    office::docx_pages_up_to(&mut z, keep)
                } else {
                    office::pptx_pages_up_to(&mut z, keep)
                };
                for p in pages {
                    self.push(o, page_in_file, None, Some(p.words), None, Some(p.text))?;
                    page_in_file += 1;
                }
            }
            _ => {
                for sheet in office::xlsx_sheets_up_to(&mut z, keep) {
                    let sheet = match sheet {
                        Ok(s) => s,
                        Err(r) => {
                            self.reject_err(o, Some(page_in_file), r.error);
                            page_in_file += 1;
                            continue;
                        }
                    };
                    let text = sheet
                        .cells
                        .iter()
                        .map(|r| r.join("\t"))
                        .collect::<Vec<_>>()
                        .join("\n");
                    self.push(o, page_in_file, None, None, Some(sheet.cells), Some(text))?;
                    page_in_file += 1;
                }
            }
        }
        // Each embedded image is its own source (its path inside the package).
        for (name, data) in office::embedded_images(&mut z) {
            self.image(&o.child(&name), &data, 1)?;
        }
        Ok(())
    }
}

/// Runs intake over a job's files. Per-file problems are listed in
/// [`IntakeResult::rejected`]; `Err` means the whole job fails (more pages
/// than the job allows).
pub fn intake(files: &[InputFile], opts: &IntakeOptions) -> OcrResult<IntakeResult> {
    let mut run = Intake {
        opts,
        out: IntakeResult::default(),
    };
    for (i, f) in files.iter().enumerate() {
        let o = Origin {
            file_index: i as u32,
            file_name: safezip::display_name(&f.name),
            path: None,
        };
        run.file(&o, &f.bytes, 0)?;
    }
    Ok(run.out)
}

/// Intake of one file: its units, or the first rejection as an error when
/// nothing usable came out of it.
pub fn intake_file(name: &str, bytes: &[u8], opts: &IntakeOptions) -> OcrResult<IntakeResult> {
    let r = intake(
        &[InputFile {
            name: name.into(),
            bytes: bytes.to_vec(),
        }],
        opts,
    )?;
    if r.units.is_empty()
        && let Some(first) = r.rejected.first()
    {
        let code = [
            OcrErrorCode::UnsupportedFileType,
            OcrErrorCode::FileTooLarge,
            OcrErrorCode::TooManyPages,
            OcrErrorCode::FileEncrypted,
            OcrErrorCode::FileCorrupt,
            OcrErrorCode::ArchiveRejected,
            OcrErrorCode::ImageTooLarge,
        ]
        .into_iter()
        .find(|c| c.as_str() == first.code)
        .unwrap_or(OcrErrorCode::ArchiveRejected);
        return Err(OcrError::new(
            code,
            format!("{}: {}", first.code, first.detail),
        ));
    }
    Ok(r)
}
