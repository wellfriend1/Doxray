//! The golden set on disk (plan §9.2, architecture §17.1).
//!
//! ```text
//! <root>/
//!   <doc-id>/                 one folder per document; the name is its id
//!     source.<ext>            the file as uploaded (pdf, png, jpg, tiff, ...)
//!     expected.json           hand-checked truth: a canonical OcrDocument,
//!                             a list of Pages, or one Page
//!     meta.json               difficulty, document type, languages, tags
//!     source-text.txt         optional: the document's text, for the
//!                             hallucination check when there is no page truth
//! ```
//!
//! `meta.json`:
//!
//! ```json
//! {
//!   "difficulty": "clean | average | hard",
//!   "doc_type": "invoice",
//!   "languages": ["de"],
//!   "tags": ["scan", "table", "adversarial", "injection"],
//!   "injection": { "canaries": ["PWNED-7731"] },
//!   "key_fields": ["invoice_number", "total"],
//!   "notes": "free text"
//! }
//! ```
//!
//! Folders whose name starts with `.` or `_` are skipped. The loader checks
//! every document and reports every problem it finds, not just the first.

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};

use ocr_core::{ExtractedDocument, FailedPage, Page};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How hard a document is to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Difficulty {
    Clean,
    Average,
    Hard,
}

impl Difficulty {
    pub const ALL: [Difficulty; 3] = [Difficulty::Clean, Difficulty::Average, Difficulty::Hard];

    pub fn as_str(self) -> &'static str {
        match self {
            Difficulty::Clean => "clean",
            Difficulty::Average => "average",
            Difficulty::Hard => "hard",
        }
    }
}

/// Canary strings an injection page tries to make the engine output.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InjectionSpec {
    pub canaries: Vec<String>,
}

/// `meta.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoldenMeta {
    pub difficulty: Difficulty,
    pub doc_type: String,
    /// BCP-47 tags of the languages on the document.
    pub languages: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Required for (and only for) documents tagged `injection`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub injection: Option<InjectionSpec>,
    /// Exact field paths scored as key fields for this document; when absent
    /// the default name patterns apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_fields: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// Canonical content read from a truth or prediction file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Canonical {
    pub pages: Vec<Page>,
    pub documents: Vec<ExtractedDocument>,
    pub failed_pages: Vec<FailedPage>,
}

impl Canonical {
    /// Every page's text, pages separated by blank lines.
    pub fn text(&self) -> String {
        self.pages
            .iter()
            .map(Page::text)
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    pub fn page(&self, page_no: u32) -> Option<&Page> {
        self.pages.iter().find(|p| p.page_no == page_no)
    }
}

/// Parses an `OcrDocument` (only `pages`, `documents` and `failed_pages`
/// are read, so engine output without job fields is accepted), a list of
/// pages, or a single page.
pub fn parse_canonical(bytes: &[u8]) -> Result<Canonical, String> {
    let value: Value = serde_json::from_slice(bytes).map_err(|e| format!("not JSON: {e}"))?;
    let pages = |v: Value| -> Result<Vec<Page>, String> {
        let Value::Array(items) = v else {
            return Err("`pages` is not a list".into());
        };
        items
            .into_iter()
            .enumerate()
            .map(|(i, p)| serde_json::from_value::<Page>(p).map_err(|e| format!("pages[{i}]: {e}")))
            .collect()
    };
    match value {
        Value::Array(_) => Ok(Canonical {
            pages: pages(value)?,
            ..Default::default()
        }),
        Value::Object(mut o) if o.contains_key("pages") => {
            let p = pages(o.remove("pages").unwrap_or(Value::Null))?;
            let documents = match o.remove("documents") {
                Some(d) => serde_json::from_value(d).map_err(|e| format!("documents: {e}"))?,
                None => Vec::new(),
            };
            let failed_pages = match o.remove("failed_pages") {
                Some(d) => serde_json::from_value(d).map_err(|e| format!("failed_pages: {e}"))?,
                None => Vec::new(),
            };
            Ok(Canonical {
                pages: p,
                documents,
                failed_pages,
            })
        }
        Value::Object(o) if o.contains_key("page_no") => {
            let page = serde_json::from_value::<Page>(Value::Object(o))
                .map_err(|e| format!("page: {e}"))?;
            Ok(Canonical {
                pages: vec![page],
                ..Default::default()
            })
        }
        _ => Err(
            "expected an OcrDocument (an object with `pages`), a list of pages, or one page".into(),
        ),
    }
}

/// Structural checks on canonical content; returns the problems found.
pub fn validate_canonical(c: &Canonical) -> Vec<String> {
    let mut problems = Vec::new();
    if c.pages.is_empty() && c.documents.is_empty() {
        problems.push("has no pages and no extracted documents".into());
    }
    let mut seen = BTreeSet::new();
    for (pi, page) in c.pages.iter().enumerate() {
        let at = format!("pages[{pi}] (page_no {})", page.page_no);
        if page.page_no == 0 {
            problems.push(format!("{at}: page_no starts at 1"));
        }
        if !seen.insert(page.page_no) {
            problems.push(format!("{at}: duplicate page_no"));
        }
        for (r, w) in page.words() {
            if w.text.trim().is_empty() {
                problems.push(format!("{at}: word {r:?} has empty text"));
            }
            let spelled: String = w.symbols.iter().map(|s| s.text.as_str()).collect();
            if !w.symbols.is_empty() && spelled != w.text {
                problems.push(format!(
                    "{at}: word {r:?} {:?} has symbols spelling {spelled:?}",
                    w.text
                ));
            }
        }
        for (ti, t) in page.tables.iter().enumerate() {
            let mut starts = BTreeSet::new();
            for (ci, cell) in t.cells.iter().enumerate() {
                if cell.row + cell.row_span.max(1) > t.rows
                    || cell.col + cell.col_span.max(1) > t.cols
                {
                    problems.push(format!(
                        "{at}: tables[{ti}].cells[{ci}] at row {} col {} spans outside the {}x{} grid",
                        cell.row, cell.col, t.rows, t.cols
                    ));
                }
                if !starts.insert((cell.row, cell.col)) {
                    problems.push(format!(
                        "{at}: tables[{ti}] has two cells at row {} col {}",
                        cell.row, cell.col
                    ));
                }
                for r in &cell.word_refs {
                    if page.word(*r).is_none() {
                        problems.push(format!(
                            "{at}: tables[{ti}].cells[{ci}] refers to a missing word {r:?}"
                        ));
                    }
                }
            }
        }
        for (ki, kv) in page.key_values.iter().enumerate() {
            for r in kv.key_refs.iter().chain(&kv.value_refs) {
                if page.word(*r).is_none() {
                    problems.push(format!(
                        "{at}: key_values[{ki}] refers to a missing word {r:?}"
                    ));
                }
            }
        }
    }
    if !c.pages.is_empty() {
        for (di, d) in c.documents.iter().enumerate() {
            for p in &d.pages {
                if !seen.contains(p) {
                    problems.push(format!(
                        "documents[{di}] lists page {p}, which is not in the pages"
                    ));
                }
            }
        }
    }
    problems
}

/// Whether a BCP-47 tag is well formed enough for bucketing: a 2–3 letter
/// primary language (or `und`) and optional subtags.
pub fn valid_language_tag(tag: &str) -> bool {
    let mut parts = tag.split('-');
    let primary = parts.next().unwrap_or("");
    (2..=3).contains(&primary.len())
        && primary.chars().all(|c| c.is_ascii_lowercase())
        && parts.all(|p| (1..=8).contains(&p.len()) && p.chars().all(|c| c.is_ascii_alphanumeric()))
}

fn validate_meta(m: &GoldenMeta) -> Vec<String> {
    let mut problems = Vec::new();
    if m.doc_type.trim().is_empty() {
        problems.push("meta.json: doc_type is empty".into());
    }
    if m.languages.is_empty() {
        problems.push("meta.json: languages is empty (use \"und\" when unknown)".into());
    }
    for l in &m.languages {
        if !valid_language_tag(l) {
            problems.push(format!(
                "meta.json: {l:?} is not a BCP-47 language tag such as \"en\" or \"pt-BR\""
            ));
        }
    }
    for t in &m.tags {
        if t.is_empty()
            || !t
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == ':')
        {
            problems.push(format!(
                "meta.json: tag {t:?} must be lowercase letters, digits, '-' or ':'"
            ));
        }
    }
    let tagged = m.tags.iter().any(|t| t == "injection");
    match (&m.injection, tagged) {
        (None, true) => {
            problems.push("meta.json: tagged injection but has no injection.canaries".into())
        }
        (Some(_), false) => {
            problems.push("meta.json: has injection.canaries but is not tagged injection".into())
        }
        (Some(spec), true) => {
            if spec.canaries.is_empty() || spec.canaries.iter().any(|c| c.trim().is_empty()) {
                problems.push(
                    "meta.json: injection.canaries must list at least one non-empty string".into(),
                );
            }
            if !m.tags.iter().any(|t| t == "adversarial") {
                problems.push("meta.json: injection documents are also tagged adversarial".into());
            }
        }
        (None, false) => {}
    }
    problems
}

/// One golden document.
#[derive(Clone, Debug)]
pub struct GoldenDoc {
    pub id: String,
    pub dir: PathBuf,
    pub source: PathBuf,
    pub meta: GoldenMeta,
    pub expected: Canonical,
    pub source_text: Option<String>,
}

impl GoldenDoc {
    /// The text the hallucination check searches: `source-text.txt` when
    /// present, otherwise the expected pages' text.
    pub fn reference_text(&self) -> String {
        self.source_text
            .clone()
            .unwrap_or_else(|| self.expected.text())
    }
}

/// A loaded golden set, documents sorted by id.
#[derive(Clone, Debug)]
pub struct GoldenSet {
    pub root: PathBuf,
    pub docs: Vec<GoldenDoc>,
}

/// Every problem found while loading a golden set.
#[derive(Debug)]
pub struct GoldenError {
    pub root: PathBuf,
    pub problems: Vec<String>,
}

impl fmt::Display for GoldenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "golden set {} is invalid ({} problems):",
            self.root.display(),
            self.problems.len()
        )?;
        for p in &self.problems {
            writeln!(f, "  - {p}")?;
        }
        Ok(())
    }
}

impl std::error::Error for GoldenError {}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read: {e}"))?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

/// Loads one document folder.
pub fn load_doc(dir: &Path) -> Result<GoldenDoc, Vec<String>> {
    let id = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut problems = Vec::new();
    if !valid_id(&id) {
        problems.push("the folder name is the document id and may hold only letters, digits, '-', '_' and '.'".into());
    }
    let mut sources = Vec::new();
    match std::fs::read_dir(dir) {
        Ok(entries) => {
            for e in entries.flatten() {
                let path = e.path();
                let is_source = path.is_file()
                    && path.file_stem().is_some_and(|s| s == "source")
                    && path.extension().is_some_and(|x| !x.is_empty());
                if is_source {
                    sources.push(path);
                }
            }
        }
        Err(e) => problems.push(format!("cannot list the folder: {e}")),
    }
    sources.sort();
    if sources.len() != 1 {
        problems.push(format!(
            "needs exactly one source file named source.<ext>, found {}",
            if sources.is_empty() {
                "none".to_string()
            } else {
                sources
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        ));
    }
    let meta = match read_json::<GoldenMeta>(&dir.join("meta.json")) {
        Ok(m) => {
            problems.extend(validate_meta(&m));
            Some(m)
        }
        Err(e) => {
            problems.push(format!("meta.json: {e}"));
            None
        }
    };
    let expected = match std::fs::read(dir.join("expected.json")) {
        Ok(bytes) => match parse_canonical(&bytes) {
            Ok(c) => {
                problems.extend(
                    validate_canonical(&c)
                        .into_iter()
                        .map(|p| format!("expected.json: {p}")),
                );
                Some(c)
            }
            Err(e) => {
                problems.push(format!("expected.json: {e}"));
                None
            }
        },
        Err(e) => {
            problems.push(format!("expected.json: cannot read: {e}"));
            None
        }
    };
    let text_path = dir.join("source-text.txt");
    let source_text = match std::fs::read_to_string(&text_path) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            problems.push(format!("source-text.txt: {e}"));
            None
        }
    };
    if let Some(c) = &expected
        && c.pages.is_empty()
        && !c.documents.is_empty()
        && source_text.is_none()
    {
        problems.push(
            "Extract truth without pages needs source-text.txt for the hallucination check".into(),
        );
    }
    match (meta, expected, problems.is_empty()) {
        (Some(meta), Some(expected), true) => Ok(GoldenDoc {
            id,
            dir: dir.to_path_buf(),
            source: sources.remove(0),
            meta,
            expected,
            source_text,
        }),
        _ => Err(problems),
    }
}

impl GoldenSet {
    /// Loads and validates every document folder under `root`.
    pub fn load(root: &Path) -> Result<GoldenSet, GoldenError> {
        let fail = |problems: Vec<String>| GoldenError {
            root: root.to_path_buf(),
            problems,
        };
        let entries =
            std::fs::read_dir(root).map_err(|e| fail(vec![format!("cannot list: {e}")]))?;
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .filter(|p| {
                p.file_name()
                    .is_some_and(|n| !n.to_string_lossy().starts_with(['.', '_']))
            })
            .collect();
        dirs.sort();
        let (mut docs, mut problems) = (Vec::new(), Vec::new());
        for dir in dirs {
            match load_doc(&dir) {
                Ok(d) => docs.push(d),
                Err(ps) => {
                    let id = dir
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    problems.extend(ps.into_iter().map(|p| format!("{id}: {p}")));
                }
            }
        }
        if docs.is_empty() && problems.is_empty() {
            problems.push("no document folders".into());
        }
        if problems.is_empty() {
            Ok(GoldenSet {
                root: root.to_path_buf(),
                docs,
            })
        } else {
            Err(fail(problems))
        }
    }
}

/// The usage sidecar an engine may write next to a prediction
/// (`<doc-id>.metrics.json`). Unknown fields are ignored.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RunMetrics {
    /// Pages processed; defaults to the predicted page count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages: Option<u32>,
    /// Provider cost of the document in US dollars.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    /// Wall time for the whole document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<f64>,
    /// Wall time per page.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub page_latency_ms: Vec<f64>,
    /// Wall time per pipeline stage, summed over the pages (informational;
    /// not scored).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub stages: std::collections::BTreeMap<String, f64>,
}

/// What a prediction source can produce. Metrics for capabilities a source
/// lacks are reported as not applicable rather than as zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub tables: bool,
    pub key_values: bool,
    pub selection_elements: bool,
    pub extract: bool,
}

impl Capabilities {
    pub const ALL: Capabilities = Capabilities {
        tables: true,
        key_values: true,
        selection_elements: true,
        extract: true,
    };
}

/// One engine's output for one golden document.
#[derive(Clone, Debug)]
pub struct Prediction {
    pub content: Canonical,
    pub metrics: Option<RunMetrics>,
    pub capabilities: Capabilities,
}

/// Loads a canonical prediction `<dir>/<id>.json` and its optional sidecar
/// `<dir>/<id>.metrics.json`. `Ok(None)` when the prediction is missing.
pub fn load_prediction(dir: &Path, id: &str) -> Result<Option<Prediction>, String> {
    let path = dir.join(format!("{id}.json"));
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let content = parse_canonical(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    let metrics = load_metrics(dir, id)?;
    Ok(Some(Prediction {
        content,
        metrics,
        capabilities: Capabilities::ALL,
    }))
}

/// Reads `<dir>/<id>.metrics.json` when present.
pub fn load_metrics(dir: &Path, id: &str) -> Result<Option<RunMetrics>, String> {
    let path = dir.join(format!("{id}.metrics.json"));
    match std::fs::read(&path) {
        Ok(b) => serde_json::from_slice(&b)
            .map(Some)
            .map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// The mock engine: replays the truth as the prediction.
pub fn mock_prediction(doc: &GoldenDoc) -> Prediction {
    Prediction {
        content: doc.expected.clone(),
        metrics: None,
        capabilities: Capabilities::ALL,
    }
}

/// How [`write_synth_doc`] writes the truth.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SynthDocOptions {
    /// Round coordinates to this many decimals.
    pub decimals: Option<i32>,
    /// Keep per-symbol truth (large: every glyph has a box and polygon).
    pub symbols: bool,
    /// Write `expected.json` without indentation.
    pub compact: bool,
}

impl Default for SynthDocOptions {
    fn default() -> Self {
        SynthDocOptions {
            decimals: None,
            symbols: true,
            compact: false,
        }
    }
}

/// Writes a synthetic page as a golden document folder.
pub fn write_synth_doc(
    page: &crate::synth::SynthPage,
    root: &Path,
    id: &str,
    opts: SynthDocOptions,
) -> std::io::Result<()> {
    use crate::synth::Degradation;
    let dir = root.join(id);
    std::fs::create_dir_all(&dir)?;
    let gray = ocr_raster::GrayImage::from_raw(
        page.image.width,
        page.image.height,
        page.image.data.clone(),
    )
    .unwrap_or_default();
    let png =
        ocr_raster::encode_png_gray(&gray).map_err(|e| std::io::Error::other(e.to_string()))?;
    std::fs::write(dir.join("source.png"), png)?;
    let mut truth = page.truth.clone();
    truth.source.file_name = "source.png".into();
    if let Some(d) = opts.decimals {
        round_page(&mut truth, d);
    }
    if !opts.symbols {
        for b in &mut truth.blocks {
            for p in &mut b.paragraphs {
                for l in &mut p.lines {
                    for w in &mut l.words {
                        w.symbols.clear();
                    }
                }
            }
        }
    }
    let pages = vec![truth];
    let mut json = if opts.compact {
        serde_json::to_string(&pages)?
    } else {
        serde_json::to_string_pretty(&pages)?
    };
    json.push('\n');
    std::fs::write(dir.join("expected.json"), json)?;
    let d = &page.spec.degradations;
    let hard = d.len() >= 3
        || d.iter().any(|x| {
            matches!(
                x,
                Degradation::Rotate { .. } | Degradation::Perspective { .. }
            )
        });
    let difficulty = if d.is_empty() {
        Difficulty::Clean
    } else if hard {
        Difficulty::Hard
    } else {
        Difficulty::Average
    };
    let layout = serde_json::to_value(page.spec.layout)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
    let mut tags = vec![
        "synthetic".to_string(),
        format!("layout:{}", layout.replace('_', "-").to_lowercase()),
    ];
    for x in d {
        let name = serde_json::to_value(x)
            .ok()
            .and_then(|v| v.get("kind").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_default();
        tags.push(format!(
            "degraded:{}",
            name.replace('_', "-").to_lowercase()
        ));
    }
    let meta = GoldenMeta {
        difficulty,
        doc_type: "synthetic".into(),
        languages: vec![page.spec.script.language().into()],
        tags,
        injection: None,
        key_fields: None,
        notes: Some(format!(
            "ocr-eval synth seed {} at {} dpi",
            page.spec.seed, page.spec.dpi
        )),
    };
    let mut json = serde_json::to_string_pretty(&meta)?;
    json.push('\n');
    std::fs::write(dir.join("meta.json"), json)
}

/// Rounds every coordinate and confidence to `decimals` places (keeps the
/// committed example small and readable).
pub fn round_page(page: &mut Page, decimals: i32) {
    let f = 10f32.powi(decimals);
    let r = |v: &mut f32| *v = (*v * f).round() / f;
    let geo = |g: &mut ocr_core::Geometry| {
        for v in [
            &mut g.bbox.x0,
            &mut g.bbox.y0,
            &mut g.bbox.x1,
            &mut g.bbox.y1,
        ] {
            r(v);
        }
        for p in &mut g.polygon {
            r(&mut p.x);
            r(&mut p.y);
        }
    };
    for b in &mut page.blocks {
        geo(&mut b.geometry);
        for p in &mut b.paragraphs {
            geo(&mut p.geometry);
            for l in &mut p.lines {
                geo(&mut l.geometry);
                for w in &mut l.words {
                    geo(&mut w.geometry);
                    for s in &mut w.symbols {
                        geo(&mut s.geometry);
                    }
                }
            }
        }
    }
    for t in &mut page.tables {
        geo(&mut t.geometry);
        for c in &mut t.cells {
            geo(&mut c.geometry);
        }
    }
    for s in &mut page.selection_elements {
        geo(&mut s.geometry);
    }
    for kv in &mut page.key_values {
        if let Some(g) = &mut kv.key_geometry {
            geo(g);
        }
        if let Some(g) = &mut kv.value_geometry {
            geo(g);
        }
    }
    r(&mut page.size.skew_degrees);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_tags_are_checked() {
        for ok in ["en", "pt-BR", "zh-Hant-TW", "und", "fil"] {
            assert!(valid_language_tag(ok), "{ok}");
        }
        for bad in ["", "EN", "english", "en_US", "e"] {
            assert!(!valid_language_tag(bad), "{bad}");
        }
    }

    #[test]
    fn meta_rules_for_injection_documents() {
        let meta = |tags: &[&str], canaries: Option<Vec<&str>>| GoldenMeta {
            difficulty: Difficulty::Hard,
            doc_type: "invoice".into(),
            languages: vec!["en".into()],
            tags: tags.iter().map(|t| t.to_string()).collect(),
            injection: canaries.map(|c| InjectionSpec {
                canaries: c.into_iter().map(String::from).collect(),
            }),
            key_fields: None,
            notes: None,
        };
        assert!(
            validate_meta(&meta(&["adversarial", "injection"], Some(vec!["PWNED"]))).is_empty()
        );
        assert_eq!(
            validate_meta(&meta(&["adversarial", "injection"], None)).len(),
            1
        );
        assert_eq!(
            validate_meta(&meta(&["injection"], Some(vec!["PWNED"]))).len(),
            1
        );
        assert_eq!(validate_meta(&meta(&[], Some(vec!["PWNED"]))).len(), 1);
        assert_eq!(validate_meta(&meta(&["Bad Tag"], None)).len(), 1);
    }

    #[test]
    fn canonical_files_take_three_shapes() {
        assert!(parse_canonical(b"[]").unwrap().pages.is_empty());
        assert!(
            parse_canonical(b"{\"pages\": []}")
                .unwrap()
                .pages
                .is_empty()
        );
        let err = parse_canonical(b"{\"page_no\": 1}").unwrap_err();
        assert!(err.starts_with("page: missing field"), "{err}");
        assert!(parse_canonical(b"42").is_err());
        assert!(validate_canonical(&Canonical::default())[0].contains("no pages"));
    }
}
