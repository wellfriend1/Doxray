//! Engine comparison (plan §9.3): Textract and Vision exports for the same
//! golden documents, converted to canonical pages and scored with the same
//! metrics as the engine.
//!
//! A baseline directory holds one export per golden document:
//! `<dir>/<doc-id>.json`, or `<dir>/<doc-id>/*.json` for a result split over
//! several files (Textract async result pages, Vision async output shards),
//! read in file-name order. An optional `<dir>/<doc-id>.metrics.json` sidecar
//! carries cost and latency as for the engine.

pub mod textract;
pub mod vision;

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::golden::{Canonical, GoldenDoc, Prediction, load_metrics, load_prediction};

/// Where a prediction comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    /// Canonical `OcrDocument` / page JSON (this engine).
    Canonical,
    Textract,
    Vision,
}

impl SourceKind {
    pub fn parse(s: &str) -> Option<SourceKind> {
        match s {
            "canonical" | "wellfriend" => Some(SourceKind::Canonical),
            "textract" => Some(SourceKind::Textract),
            "vision" | "google-vision" => Some(SourceKind::Vision),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            SourceKind::Canonical => "canonical",
            SourceKind::Textract => "textract",
            SourceKind::Vision => "vision",
        }
    }
}

/// One engine to score: its label, kind and prediction directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineSource {
    pub label: String,
    pub kind: SourceKind,
    pub dir: PathBuf,
}

impl EngineSource {
    /// Parses `kind:DIR` or `label=kind:DIR`.
    pub fn parse(spec: &str) -> Result<EngineSource, String> {
        let (label, rest) = match spec.split_once('=') {
            Some((l, r)) if !l.contains(':') && !l.contains('/') => (Some(l.to_string()), r),
            _ => (None, spec),
        };
        let (kind, dir) = rest
            .split_once(':')
            .ok_or_else(|| format!("{spec:?}: expected KIND:DIR (textract:DIR or vision:DIR)"))?;
        let kind = SourceKind::parse(kind).ok_or_else(|| {
            format!("{spec:?}: unknown kind {kind:?} (textract, vision, canonical)")
        })?;
        if dir.is_empty() {
            return Err(format!("{spec:?}: no directory"));
        }
        Ok(EngineSource {
            label: label.unwrap_or_else(|| kind.name().to_string()),
            kind,
            dir: PathBuf::from(dir),
        })
    }
}

fn read_json(path: &Path) -> Result<Value, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("{}: not JSON: {e}", path.display()))
}

/// The export files for a document: `<id>.json`, or the `*.json` files in
/// `<id>/`. Empty when there is neither.
fn export_files(dir: &Path, id: &str) -> Result<Vec<PathBuf>, String> {
    let single = dir.join(format!("{id}.json"));
    if single.is_file() {
        return Ok(vec![single]);
    }
    let sub = dir.join(id);
    if !sub.is_dir() {
        return Ok(vec![]);
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(&sub)
        .map_err(|e| format!("{}: {e}", sub.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    Ok(files)
}

/// Loads one document's prediction from a source. `Ok(None)` when missing.
pub fn load(source: &EngineSource, doc: &GoldenDoc) -> Result<Option<Prediction>, String> {
    if source.kind == SourceKind::Canonical {
        return load_prediction(&source.dir, &doc.id);
    }
    let files = export_files(&source.dir, &doc.id)?;
    if files.is_empty() {
        return Ok(None);
    }
    let values = files
        .iter()
        .map(|f| read_json(f))
        .collect::<Result<Vec<_>, _>>()?;
    let file_name = doc
        .source
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let at = |e: String| format!("{} ({}): {e}", doc.id, source.label);
    let (mut pages, capabilities) = match source.kind {
        SourceKind::Textract => (
            textract::to_pages(&values, &file_name).map_err(at)?,
            textract::capabilities(&values),
        ),
        SourceKind::Vision => {
            let mut pages = Vec::new();
            for v in &values {
                pages.extend(vision::to_pages(v, &file_name).map_err(at)?);
            }
            pages.sort_by_key(|p| p.page_no);
            (pages, vision::CAPABILITIES)
        }
        SourceKind::Canonical => unreachable!("handled above"),
    };
    // Textract geometry is page-relative with no pixel size; borrow the
    // truth's so the page is complete.
    for p in &mut pages {
        if p.size.width_px == 0
            && let Some(t) = doc.expected.page(p.page_no)
        {
            p.size.width_px = t.size.width_px;
            p.size.height_px = t.size.height_px;
        }
    }
    let metrics = load_metrics(&source.dir, &doc.id)?;
    Ok(Some(Prediction {
        content: Canonical {
            pages,
            ..Default::default()
        },
        metrics,
        capabilities,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_sources_parse_kind_dir_and_optional_label() {
        let s = EngineSource::parse("textract:/data/tx").unwrap();
        assert_eq!(
            (s.label.as_str(), s.kind, s.dir.as_path()),
            ("textract", SourceKind::Textract, Path::new("/data/tx"))
        );
        let s = EngineSource::parse("vision-2026=vision:out/v").unwrap();
        assert_eq!(
            (s.label.as_str(), s.kind),
            ("vision-2026", SourceKind::Vision)
        );
        assert!(EngineSource::parse("azure:/x").is_err());
        assert!(EngineSource::parse("/just/a/dir").is_err());
        assert!(EngineSource::parse("vision:").is_err());
    }
}
