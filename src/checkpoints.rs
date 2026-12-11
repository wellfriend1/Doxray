//! Reusable native observations keyed to the immutable input and pinned reader.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::adapters::{self, Document};
use crate::contracts::{
    DocumentObservation, Finding, Locator, Receipt, RunManifest, SourceFormat,
    windowed_analysis_reader,
    Workflow, digest,
};
use crate::store::{Result, replace_json, sync_directory};

const VERSION: &str = "native-observation-v1";
const MAX_CHECKPOINT_BYTES: u64 = 12 << 20;
const PDF_WINDOW: usize = 16;
pub(crate) const MAX_PDF_PAGES: usize = 4096;
const MAX_PDF_FINDINGS: usize = 512;

#[derive(Serialize, Deserialize)]
struct Entry {
    key: String,
    payload_sha256: String,
    payload: Box<RawValue>,
}

pub(crate) struct Checkpoints(PathBuf);

impl Checkpoints {
    pub fn open(root: &Path) -> Result<Self> {
        let directory = root.join("native-checkpoints");
        fs::create_dir_all(&directory)?;
        sync_directory(root)?;
        Ok(Self(directory))
    }

    pub fn document(
        &self,
        path: &Path,
        receipt: &Receipt,
        manifest: &RunManifest,
    ) -> Result<Document> {
        self.document_with(path, receipt, manifest, || Ok(()))
    }

    pub fn document_with(
        &self,
        path: &Path,
        receipt: &Receipt,
        manifest: &RunManifest,
        mut progress: impl FnMut() -> Result<()>,
    ) -> Result<Document> {
        let key = source_key(receipt, manifest)?;
        let checkpoint = self.0.join(format!("{key}.json"));
        let protected_pdf = manifest.workflow == Workflow::DocumentAnalysis.id()
            && receipt
                .source
                .as_ref()
                .is_some_and(|source| source.format == crate::contracts::SourceFormat::Pdf)
            && std::env::var_os("DOXRAY_PDF_PASSWORD_DIR").is_some();
        let compound_office = manifest.workflow == Workflow::DocumentAnalysis.id()
            && receipt
                .source
                .as_ref()
                .is_some_and(|source| source.format == crate::contracts::SourceFormat::Other)
            && crate::native_office::applies(path, &crate::readers::extension(receipt));
        let reusable = !protected_pdf && !compound_office;
        if reusable && let Some(document) = read(&checkpoint, &key, receipt)? {
            return Ok(document);
        }
        let document = match Workflow::from_id(&manifest.workflow) {
            Some(Workflow::DocumentAnalysis)
                if windowed_analysis_reader(&manifest.reader)
                    && receipt
                        .source
                        .as_ref()
                        .is_some_and(|source| source.format == SourceFormat::Pdf) =>
            {
                self.pdf_document(path, receipt, &key, &manifest.reader, reusable, &mut progress)?
            }
            Some(Workflow::DocumentAnalysis) => {
                crate::document_analysis::observe_with_reader(path, receipt, &manifest.reader)
            }
            Some(Workflow::InvoicePo)
                if receipt.mail.as_ref().is_some_and(|mail| mail.pdf_attachments_only) =>
            {
                crate::document_analysis::observe_with_reader(path, receipt, &manifest.reader)
            }
            Some(Workflow::InvoicePo) => adapters::document(path, receipt, &manifest.reader),
            None => {
                return Err(crate::RunError::Invalid(
                    "unsupported workflow reader".into(),
                ));
            }
        };
        if !document.matches_source(receipt) {
            return Err(crate::RunError::Invalid(
                "native reader returned inconsistent evidence".into(),
            ));
        }
        // Large observations can be recomputed. I/O errors while committing a
        // regular checkpoint still surface as a failed, retryable run.
        if reusable {
            save(&checkpoint, key, &document)?;
        }
        Ok(document)
    }

    fn pdf_document(
        &self,
        path: &Path,
        receipt: &Receipt,
        source_key: &str,
        reader: &str,
        reusable: bool,
        progress: &mut impl FnMut() -> Result<()>,
    ) -> Result<Document> {
        #[cfg(all(unix, feature = "quorum"))]
        let imported: Option<usize> = crate::store::read_optional_json(
            &self.0.join(format!("{source_key}.pdf-windows.json")),
        )?;
        #[cfg(not(all(unix, feature = "quorum")))]
        let imported: Option<usize> = None;
        if let Some(pages) = imported {
            if pages == 0 {
                return Err(crate::RunError::Invalid(
                    "imported PDF has no planned pages".into(),
                ));
            }
            return self.collect_pdf(receipt, source_key, pages, None, true, reader, progress);
        }
        let opened = adapters::open_analysis_pdf(path).and_then(|engine| {
            let pages = engine
                .page_count()
                .map_err(|error| crate::RunError::Invalid(error.to_string()))?;
            Ok((engine, pages))
        });
        let (engine, pages) = match opened {
            Ok((engine, pages)) if pages > 0 => (engine, pages),
            _ => {
                return Ok(crate::document_analysis::observe_with_reader(
                    path,
                    receipt,
                    reader,
                ));
            }
        };
        self.collect_pdf(
            receipt,
            source_key,
            pages,
            Some(&engine),
            reusable,
            reader,
            progress,
        )
    }

    fn collect_pdf(
        &self,
        receipt: &Receipt,
        source_key: &str,
        pages: usize,
        engine: Option<&wellfriendpdf_engine::ContentEngine>,
        reusable: bool,
        reader: &str,
        progress: &mut impl FnMut() -> Result<()>,
    ) -> Result<Document> {
        let mut document = Document {
            summary: Some(DocumentObservation {
                format: "pdf".into(),
                physical_units: u32::try_from(pages).ok(),
                ..DocumentObservation::default()
            }),
            ..Document::default()
        };
        let scan = pages.min(MAX_PDF_PAGES);
        for (first, last) in pdf_windows(pages) {
            progress()?;
            let key = pdf_window_key(source_key, pages, first, last)?;
            let checkpoint = self.0.join(format!("{key}.json"));
            let prior = if reusable {
                read(&checkpoint, &key, receipt)?
            } else {
                None
            };
            let window = match prior {
                Some(window) => window,
                None => {
                    let engine = engine.ok_or_else(|| {
                        crate::RunError::Conflict(
                            "imported PDF page checkpoint is missing or invalid".into(),
                        )
                    })?;
                    let window = adapters::pdf_range(engine, receipt, first..=last, reader);
                    if reusable {
                        save(&checkpoint, key, &window)?;
                    }
                    window
                }
            };
            if !window.matches_source(receipt)
                || !window.fields.is_empty()
                || window.observations.findings.iter().any(|finding| !finding.candidates.is_empty())
                || window.observations.blocks.iter().any(|block| !matches!(&block.locator, Locator::PdfLine { page, .. } if (first..=last).contains(&(*page as usize))))
            {
                return Err(crate::RunError::Invalid("PDF checkpoint differs from its pinned source window".into()));
            }
            let observed = window.observations;
            let omitted = observed.findings.iter().find_map(|finding| {
                match (&finding.region, finding.code.as_str()) {
                    (Some(Locator::PdfLine { page, .. }), "evidence_limit") => Some(*page as usize),
                    _ => None,
                }
            });
            if document
                .observations
                .findings
                .len()
                .saturating_add(observed.findings.len())
                > MAX_PDF_FINDINGS
            {
                pending_pages(
                    &mut document,
                    first,
                    pages,
                    "native diagnostic allowance reached",
                );
                return Ok(document);
            }
            let aggregate = &mut document.observations;
            aggregate.pending |= observed.pending;
            if aggregate.first_region.is_none() {
                aggregate.first_region = observed.first_region;
            }
            aggregate.findings.extend(observed.findings);
            let mut unretained = None;
            for block in observed.blocks {
                let page = match &block.locator {
                    Locator::PdfLine { page, .. } => *page,
                    _ => unreachable!("range locator was checked"),
                };
                if aggregate.push(receipt, block.text, block.locator).is_none() {
                    unretained = Some(page as usize);
                    break;
                }
            }
            if let Some(page) = unretained.or(omitted) {
                pending_pages(
                    &mut document,
                    page,
                    pages,
                    "source evidence allowance reached",
                );
                return Ok(document);
            }
        }
        if scan < pages {
            pending_pages(
                &mut document,
                scan + 1,
                pages,
                "native page allowance reached",
            );
        }
        Ok(document)
    }
}

fn source_key(receipt: &Receipt, manifest: &RunManifest) -> Result<String> {
    let inputs = (
        VERSION,
        &manifest.workflow,
        &manifest.reader,
        &manifest.pdf_pin,
        &manifest.ocr_pin,
        &manifest.monorepo_pin,
        &manifest.evidence_normalization,
        receipt.occurrence,
        &receipt.source,
        &receipt.name,
        receipt.role,
    );
    let encoded = if receipt.mail.as_ref().is_some_and(|mail| mail.pdf_attachments_only) {
        serde_json::to_vec(&("mail-pdf-only-v1", inputs))?
    } else {
        serde_json::to_vec(&inputs)?
    };
    Ok(digest(encoded))
}

pub(crate) fn pdf_windows(pages: usize) -> impl Iterator<Item = (usize, usize)> {
    let scan = pages.min(MAX_PDF_PAGES);
    (1..=scan)
        .step_by(PDF_WINDOW)
        .map(move |first| (first, (first + PDF_WINDOW - 1).min(scan)))
}

fn pdf_window_key(source: &str, pages: usize, first: usize, last: usize) -> Result<String> {
    Ok(digest(serde_json::to_vec(&(
        "pdf-page-window-v1",
        source,
        pages,
        first,
        last,
    ))?))
}

#[cfg(all(unix, feature = "quorum"))]
pub(crate) fn write_pdf_window(
    path: &Path,
    manifest: &RunManifest,
    receipt: &Receipt,
    engine: &wellfriendpdf_engine::ContentEngine,
    pages: usize,
    (first, last): (usize, usize),
) -> Result<()> {
    let key = pdf_window_key(&source_key(receipt, manifest)?, pages, first, last)?;
    let window = adapters::pdf_range(engine, receipt, first..=last, &manifest.reader);
    save(path, key.clone(), &window)?;
    if read(path, &key, receipt)?.is_none() {
        return Err(crate::RunError::Invalid(
            "PDF page observations exceed the durable checkpoint profile".into(),
        ));
    }
    Ok(())
}

#[cfg(all(unix, feature = "quorum"))]
pub(crate) fn restore_pdf_window(
    root: &Path,
    manifest: &RunManifest,
    receipt: &Receipt,
    pages: usize,
    (first, last): (usize, usize),
    mut input: File,
) -> Result<()> {
    let key = pdf_window_key(&source_key(receipt, manifest)?, pages, first, last)?;
    let checkpoints = Checkpoints::open(root)?;
    let mut staged = tempfile::NamedTempFile::new_in(&checkpoints.0)?;
    let copied = io::copy(
        &mut (&mut input).take(MAX_CHECKPOINT_BYTES + 1),
        &mut staged,
    )?;
    if copied > MAX_CHECKPOINT_BYTES || read(staged.path(), &key, receipt)?.is_none() {
        return Err(crate::RunError::Invalid(
            "replicated PDF page checkpoint does not match the sealed source".into(),
        ));
    }
    staged.as_file().sync_all()?;
    staged
        .persist(checkpoints.0.join(format!("{key}.json")))
        .map_err(|error| error.error)?;
    sync_directory(&checkpoints.0)?;
    Ok(())
}

#[cfg(all(unix, feature = "quorum"))]
pub(crate) fn finish_pdf_import(
    root: &Path,
    manifest: &RunManifest,
    receipt: &Receipt,
    pages: usize,
) -> Result<()> {
    let key = source_key(receipt, manifest)?;
    let checkpoints = Checkpoints::open(root)?;
    replace_json(
        &checkpoints.0.join(format!("{key}.pdf-windows.json")),
        &pages,
    )
}

fn pending_pages(document: &mut Document, first: usize, last: usize, reason: &str) {
    document.observations.pending = true;
    document.observations.findings.push(
        Finding::new(
            "pdf_page_limit",
            format!("Pages {first}–{last} have incomplete native coverage: {reason}"),
        )
        .at(Locator::Source),
    );
}

fn save(path: &Path, key: String, document: &Document) -> Result<()> {
    let payload = serde_json::value::to_raw_value(document)?;
    if (payload.get().len() as u64) < MAX_CHECKPOINT_BYTES - 512 {
        let payload_sha256 = digest(payload.get());
        replace_json(
            path,
            &Entry {
                key,
                payload_sha256,
                payload,
            },
        )?;
    }
    Ok(())
}

fn read(path: &Path, key: &str, receipt: &Receipt) -> Result<Option<Document>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_CHECKPOINT_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_CHECKPOINT_BYTES {
        return Ok(None);
    }
    let Ok(entry) = serde_json::from_slice::<Entry>(&bytes) else {
        return Ok(None);
    };
    if entry.key != key || entry.payload_sha256 != digest(entry.payload.get()) {
        return Ok(None);
    }
    let Ok(document) = serde_json::from_str::<Document>(entry.payload.get()) else {
        return Ok(None);
    };
    Ok(document.matches_source(receipt).then_some(document))
}
