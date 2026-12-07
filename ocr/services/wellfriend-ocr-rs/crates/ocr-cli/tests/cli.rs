//! `wellfriend-ocr run` on generated inputs: a synthetic scanned page (PNG,
//! from ocr-eval's synthetic set), a born-digital PDF and a mixed PDF (text
//! layer, scanned image, blank page; ocr-raster's fixtures). With `--mock`
//! (the placeholder model) and `--mock-truth` (the page's truth replayed
//! through the pipeline) every one of the 12 formats is written, the
//! canonical JSON parses, the searchable PDF's text layer reads back as the
//! canonical words, the metrics sidecar has what `ocr-eval run` reads, and
//! the trace carries no document text.

use std::path::{Path, PathBuf};
use std::process::Command;

use ocr_core::{OcrDocument, PageKind};
use ocr_eval::synth::{self, FontLibrary, Layout, SynthSpec};
use ocr_pipeline::mock::PLACEHOLDER;

const REPORT_PAGE_1: [&str; 2] = [
    "Quarterly report for the northern region",
    "Revenue 4,200 against a forecast of 3,900",
];
const COVER: [&str; 2] = [
    "Cover letter for the enclosed statement",
    "Dear customer, your statement is attached",
];
const ALL_FORMATS: &str =
    "json,textract_json,vision_json,hocr,alto,searchable_pdf,txt,markdown,docx,xlsx,csv,html";
const SUFFIXES: [&str; 12] = [
    ".json",
    ".textract.json",
    ".vision.json",
    ".hocr",
    ".alto.xml",
    ".pdf",
    ".txt",
    ".md",
    ".docx",
    ".xlsx",
    ".csv",
    ".html",
];

fn bin() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_wellfriend-ocr"));
    cmd.env_remove("WELLFRIEND_OCR_ANTHROPIC_API_KEY_FILE");
    cmd
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("wf-ocr-cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// `scan.png` (and its truth, `scan.truth.json`), `report.pdf` (two text
/// pages) and `mixed.pdf` (a text page, a scanned page, a blank page).
fn inputs(dir: &Path) -> (PathBuf, PathBuf) {
    let lib = FontLibrary::load_default();
    let page = synth::generate(&SynthSpec::clean(7, Layout::SingleColumn, 100.0), &lib)
        .expect("the repository fonts load");
    synth::write_page(&page, dir, "scan").unwrap();
    // Text-layer pages need 50 characters to be trusted without a read
    // (ocr-vision triage); shorter ones go to the model.
    let pdf = ocr_raster::fixtures::pdf(&[
        ocr_raster::fixtures::text_page(&REPORT_PAGE_1),
        ocr_raster::fixtures::text_page(&[
            "Second page of the quarterly report with the regional notes",
        ]),
    ]);
    std::fs::write(dir.join("report.pdf"), pdf).unwrap();
    let scanned = ocr_raster::fixtures::FixturePage {
        image: Some((page.image.width, page.image.height, page.image.data.clone())),
        ..Default::default()
    };
    let mixed = ocr_raster::fixtures::pdf(&[
        ocr_raster::fixtures::text_page(&COVER),
        scanned,
        ocr_raster::fixtures::FixturePage::default(),
    ]);
    std::fs::write(dir.join("mixed.pdf"), mixed).unwrap();
    (dir.join("scan.png"), dir.join("report.pdf"))
}

fn lines(page: &ocr_core::Page) -> Vec<String> {
    page.text()
        .lines()
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect()
}

/// The words of each page's text layer, read back by intake.
fn pdf_words(path: &Path) -> Vec<Vec<String>> {
    let bytes = std::fs::read(path).unwrap();
    let intake = ocr_intake::intake_file("out.pdf", &bytes, &ocr_intake::IntakeOptions::default())
        .unwrap_or_else(|e| panic!("{}: {}", path.display(), e.code.as_str()));
    intake
        .units
        .iter()
        .map(|u| {
            u.native_words
                .iter()
                .flatten()
                .map(|w| w.text.clone())
                .collect()
        })
        .collect()
}

fn document(path: &Path) -> OcrDocument {
    serde_json::from_slice(&std::fs::read(path).unwrap())
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[test]
fn run_writes_every_format_the_canonical_result_and_metrics() {
    let dir = scratch("formats");
    let (png, pdf) = inputs(&dir);
    let mixed = dir.join("mixed.pdf");
    let out = dir.join("out");
    let result = bin()
        .args([
            "run",
            png.to_str().unwrap(),
            pdf.to_str().unwrap(),
            mixed.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
        .args(["--format", ALL_FORMATS, "--mock", "--trace"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(
        result.status.success(),
        "{}\n{stdout}",
        String::from_utf8_lossy(&result.stderr)
    );
    for name in ["scan", "report", "mixed"] {
        for suffix in SUFFIXES.iter().chain([&".metrics.json"]) {
            let path = out.join(format!("{name}{suffix}"));
            assert!(
                std::fs::metadata(&path).is_ok_and(|m| m.len() > 0),
                "{} written",
                path.display()
            );
        }
    }
    // The placeholder model reads every measured line of the scan.
    let scan = document(&out.join("scan.json"));
    assert_eq!(
        (scan.pages.len(), scan.pages[0].kind),
        (1, PageKind::Scanned)
    );
    let read = lines(&scan.pages[0]);
    assert!(
        read.len() > 3 && read.iter().all(|l| l == PLACEHOLDER),
        "{read:?}"
    );
    let report = document(&out.join("report.json"));
    assert_eq!(report.pages.len(), 2);
    assert_eq!(report.pages[0].kind, PageKind::BornDigital);
    assert_eq!(report.pages[0].text(), REPORT_PAGE_1.join("\n"));
    assert!(report.engine == ocr_core::EngineVersion::ReadV1);
    // Mixed: text layer, scanned image, blank page, in order.
    let mixed_doc = document(&out.join("mixed.json"));
    assert_eq!(
        mixed_doc.pages.iter().map(|p| p.kind).collect::<Vec<_>>(),
        [PageKind::BornDigital, PageKind::Scanned, PageKind::Blank]
    );
    assert_eq!(mixed_doc.pages[0].text(), COVER.join("\n"));
    assert!(lines(&mixed_doc.pages[1]).iter().all(|l| l == PLACEHOLDER));
    assert!(mixed_doc.pages[2].blocks.is_empty() && mixed_doc.failed_pages.is_empty());
    // The searchable PDF of the mixed file keeps its pages and its text layer.
    let layer = pdf_words(&out.join("mixed.pdf"));
    assert_eq!(layer.len(), 3);
    let cover: Vec<&str> = COVER.iter().flat_map(|l| l.split_whitespace()).collect();
    assert_eq!(layer[0], cover);

    let metrics: serde_json::Value =
        serde_json::from_slice(&std::fs::read(out.join("scan.metrics.json")).unwrap()).unwrap();
    assert_eq!(metrics["pages"], 1);
    assert!(
        metrics["cost_usd"].as_f64().unwrap() > 0.0,
        "the mock calls are priced like the real model"
    );
    assert!(metrics["latency_ms"].as_f64().is_some());
    assert_eq!(metrics["page_latency_ms"].as_array().unwrap().len(), 1);
    let metrics: serde_json::Value =
        serde_json::from_slice(&std::fs::read(out.join("report.metrics.json")).unwrap()).unwrap();
    assert_eq!(
        (metrics["pages"].as_u64(), metrics["cost_usd"].as_f64()),
        (Some(2), Some(0.0)),
        "text layers cost nothing"
    );

    // The trace names stages and codes, never the document's text.
    assert!(
        stdout.contains("trace scan.png page 1 kind=scanned"),
        "{stdout}"
    );
    assert!(
        stdout.contains("trace report.pdf page 2 kind=born_digital"),
        "{stdout}"
    );
    assert!(
        stdout.contains("trace mixed.pdf page 3 kind=blank"),
        "{stdout}"
    );
    assert!(
        !stdout.contains("Quarterly") && !stdout.contains(PLACEHOLDER),
        "{stdout}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_scan_replayed_from_its_truth_reads_its_words_and_the_searchable_pdf_round_trips() {
    let dir = scratch("truth");
    let (png, _) = inputs(&dir);
    let out = dir.join("out");
    let result = bin()
        .args([
            "run",
            png.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--format",
            ALL_FORMATS,
            "--mock-truth",
            dir.join("scan.truth.json").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    for suffix in SUFFIXES {
        let path = out.join(format!("scan{suffix}"));
        assert!(
            std::fs::metadata(&path).is_ok_and(|m| m.len() > 0),
            "{} written",
            path.display()
        );
    }
    let truth: ocr_core::Page =
        serde_json::from_slice(&std::fs::read(dir.join("scan.truth.json")).unwrap()).unwrap();
    let scan = document(&out.join("scan.json"));
    let words: Vec<String> = scan.pages[0].words().map(|(_, w)| w.text.clone()).collect();
    let expected: Vec<String> = truth.words().map(|(_, w)| w.text.clone()).collect();
    assert_eq!(
        words, expected,
        "the pipeline reads the page's words in order"
    );
    assert_eq!(scan.pages[0].kind, PageKind::Scanned);
    assert_eq!(
        pdf_words(&out.join("scan.pdf")),
        [words],
        "the searchable PDF's text layer is the canonical words"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_eval_style_out_file_is_a_prediction_ocr_eval_can_load() {
    let dir = scratch("eval");
    let (_, pdf) = inputs(&dir);
    let preds = dir.join("preds");
    let template = format!(
        "{} run {{source}} --out {{out}} --mock",
        env!("CARGO_BIN_EXE_wellfriend-ocr")
    );
    let args = ocr_eval::run::engine_args(
        &template,
        &pdf,
        &preds.join("doc-1.json"),
        &preds.join("doc-1.metrics.json"),
        "doc-1",
        &dir,
    );
    let status = Command::new(&args[0])
        .args(&args[1..])
        .env_remove("WELLFRIEND_OCR_ANTHROPIC_API_KEY_FILE")
        .status()
        .unwrap();
    assert!(status.success());
    let prediction = ocr_eval::golden::load_prediction(&preds, "doc-1")
        .unwrap()
        .expect("a prediction");
    assert_eq!(prediction.content.pages.len(), 2);
    assert_eq!(prediction.metrics.unwrap().pages, Some(2));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn without_mock_or_a_key_it_refuses_to_start_and_bad_files_fail() {
    let dir = scratch("refuse");
    let (png, _) = inputs(&dir);
    let result = bin()
        .args([
            "run",
            png.to_str().unwrap(),
            "--out",
            dir.join("o").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&result.stderr).to_lowercase();
    assert!(stderr.contains("--mock"), "{stderr}");
    for name in ["anthropic", "claude", "haiku"] {
        assert!(!stderr.contains(name), "the message names {name}: {stderr}");
    }
    std::fs::write(dir.join("junk.bin"), b"not a document").unwrap();
    let result = bin()
        .args([
            "run",
            dir.join("junk.bin").to_str().unwrap(),
            "--out",
            dir.join("o").to_str().unwrap(),
            "--mock",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stderr).contains("unsupported_file_type"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mock_extract_returns_a_schema_valid_placeholder_document() {
    let dir = scratch("mock-extract");
    let (png, _) = inputs(&dir);
    let out = dir.join("extract.json");
    let status = bin()
        .args(["run", png.to_str().unwrap(), "--out", out.to_str().unwrap()])
        .args(["--mode", "extract", "--mock", "--format", "json"])
        .status()
        .unwrap();
    assert!(status.success());
    let doc = document(&out);
    assert_eq!(doc.documents.len(), 1, "one placeholder document");
    let d = &doc.documents[0];
    // The catch-all type with no confidence: the type is unknown.
    assert_eq!(d.doc_type, "generic");
    assert_eq!(d.type_confidence, 0.0);
    assert_eq!(d.pages, [1]);
    assert!(d.line_items.is_empty());
    // Every field of the generic schema is present; the title carries the
    // placeholder line the placeholder read put on the page, the rest are empty.
    let schema = ocr_pipeline::extract::schemas::builtin("generic");
    let names: Vec<&str> = d.fields.keys().map(String::as_str).collect();
    for f in &schema.fields {
        assert!(names.contains(&f.name.as_str()), "{}: {names:?}", f.name);
    }
    let value = |n: &str| d.fields[n].get("value").cloned().unwrap_or_default();
    assert_eq!(value("title"), serde_json::json!(PLACEHOLDER));
    for f in schema.fields.iter().filter(|f| f.name != "title") {
        assert!(
            value(&f.name).is_null(),
            "{}: {:?}",
            f.name,
            d.fields[&f.name]
        );
    }
    // Deterministic: a second run writes the same documents.
    let again = dir.join("again.json");
    assert!(
        bin()
            .args([
                "run",
                png.to_str().unwrap(),
                "--out",
                again.to_str().unwrap()
            ])
            .args(["--mode", "extract", "--mock", "--format", "json"])
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(document(&again).documents, doc.documents);
}

/// `name`'s text inside a zip archive.
fn zip_member(bytes: &[u8], name: &str) -> String {
    use std::io::Read;
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).expect("a zip archive");
    let mut file = archive
        .by_name(name)
        .unwrap_or_else(|e| panic!("{name}: {e}"));
    let mut text = String::new();
    file.read_to_string(&mut text).unwrap();
    // CSV files open with a byte-order mark (spreadsheets then read UTF-8).
    text.trim_start_matches('\u{feff}').to_owned()
}

#[test]
fn a_shaping_file_lays_out_an_extract_runs_csv_and_xlsx_as_the_worker_does() {
    let dir = scratch("shaping");
    let invoice = Path::new(env!("CARGO_MANIFEST_DIR")).join("../ocr-eval/golden-example/inv-0001");
    let shaping = dir.join("shaping.json");
    std::fs::write(
        &shaping,
        serde_json::json!({
            "columns": [{ "key": "$document", "name": "No." }, { "key": "invoice_number", "name": "Invoice" },
                        { "key": "invoice_date", "name": "Date" }, { "key": "total", "name": "Total" },
                        { "key": "line_items.description", "name": "Item" }, { "key": "line_items.amount", "name": "Amount" }],
            "grain": "line_item", "date_style": "dd/mm/yyyy", "decimal": ",", "currency": "none"
        })
        .to_string(),
    )
    .unwrap();
    let out = dir.join("inv.json");
    let run = |extra: &[&str]| {
        bin()
            .args(["run", invoice.join("source.png").to_str().unwrap()])
            .args(["--out", out.to_str().unwrap(), "--format", "json,csv,xlsx"])
            .args(["--mock-truth", invoice.to_str().unwrap()])
            .args(extra)
            .output()
            .unwrap()
    };
    let result = run(&["--shaping", shaping.to_str().unwrap()]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    // The canonical JSON keeps its shape and names the shaping it was drawn with.
    let doc = document(&out);
    assert_eq!(doc.documents.len(), 1);
    let named = doc.shaping.expect("the result names its shaping");
    assert_eq!(named.columns[1].header(), "Invoice");
    // CSV: the Summary sheet one row per document, the Line items one row per
    // item with the document columns repeated, dates in the shaping's style
    // (the invoice schema types `invoice_date`), the decimal comma.
    let csv = std::fs::read(dir.join("inv-csv.zip")).unwrap();
    let summary = zip_member(&csv, "summary.csv");
    let mut summary_lines = summary.lines();
    assert_eq!(summary_lines.next(), Some("No.,Invoice,Date,Total"));
    assert_eq!(
        summary_lines.next(),
        Some("1,INV-2026-0042,14/03/2026,\"111,00\"")
    );
    let items = zip_member(&csv, "line-items.csv");
    let item_lines: Vec<&str> = items.lines().collect();
    assert_eq!(item_lines[0], "No.,Invoice,Date,Total,Item,Amount");
    assert_eq!(item_lines.len(), 4, "{items}");
    assert!(item_lines[1].contains("Flour sack"), "{items}");
    // XLSX opens with the Summary sheet under the shaping's column names.
    let xlsx = std::fs::read(dir.join("inv.xlsx")).unwrap();
    assert!(zip_member(&xlsx, "xl/workbook.xml").contains("name=\"Summary\""));
    let summary_sheet = zip_member(&xlsx, "xl/worksheets/sheet1.xml");
    assert!(summary_sheet.contains(">Invoice<"), "{summary_sheet}");

    // Without --shaping the same run is unshaped: every field is a column.
    let plain = run(&[]);
    assert!(plain.status.success());
    assert!(document(&out).shaping.is_none());
    let unshaped = zip_member(
        &std::fs::read(dir.join("inv-csv.zip")).unwrap(),
        "summary.csv",
    );
    assert!(!unshaped.starts_with("No.,"), "{unshaped}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_shaping_is_refused_for_a_read_run_or_when_it_is_not_valid() {
    let dir = scratch("shaping-refused");
    let (png, _) = inputs(&dir);
    let good = dir.join("good.json");
    std::fs::write(&good, r#"{ "grain": "document" }"#).unwrap();
    let bad = dir.join("bad.json");
    std::fs::write(&bad, r#"{ "grain": "row" }"#).unwrap();
    let run = |extra: &[&str]| {
        let result = bin()
            .args(["run", png.to_str().unwrap()])
            .args(["--out", dir.join("o").to_str().unwrap(), "--mock"])
            .args(extra)
            .output()
            .unwrap();
        (
            result.status.code(),
            String::from_utf8_lossy(&result.stderr).into_owned(),
        )
    };
    for extra in [
        vec!["--shaping", good.to_str().unwrap()],
        vec!["--shaping", good.to_str().unwrap(), "--mode", "read"],
    ] {
        let (code, stderr) = run(&extra);
        assert_eq!(code, Some(2), "{stderr}");
        assert!(
            stderr.contains("--shaping lays out Extract results"),
            "{stderr}"
        );
    }
    let (code, stderr) = run(&["--shaping", bad.to_str().unwrap(), "--mode", "extract"]);
    assert_eq!(code, Some(2));
    assert!(stderr.contains("grain must be one of"), "{stderr}");
    let (code, stderr) = run(&[
        "--shaping",
        dir.join("missing.json").to_str().unwrap(),
        "--mode",
        "extract",
    ]);
    assert_eq!(code, Some(2));
    assert!(stderr.contains("missing.json"), "{stderr}");
    // --mock-truth decides the mode from its truth: a page truth without
    // Extract documents is a Read run.
    let result = bin()
        .args(["run", png.to_str().unwrap()])
        .args(["--out", dir.join("o").to_str().unwrap()])
        .args([
            "--mock-truth",
            dir.join("scan.truth.json").to_str().unwrap(),
        ])
        .args(["--shaping", good.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&result.stderr).contains("--shaping lays out Extract results"));
    let _ = std::fs::remove_dir_all(&dir);
}
