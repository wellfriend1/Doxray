use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

#[test]
fn inspect_reads_native_pdf_and_csv_and_accounts_for_failed_and_repeat_inputs() {
    let fixtures = tempfile::tempdir().unwrap();
    let csv = fixtures.path().join("credits.csv");
    let missing = fixtures.path().join("missing.pdf");
    fs::write(&csv, "invoice,amount\nA01,-10.00\nA02,15.00\n").unwrap();
    let pdf = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/architecture-plan.pdf");

    let output = Command::new(env!("CARGO_BIN_EXE_doxray"))
        .arg("inspect")
        .args([&pdf, &csv, &missing, &csv])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let records: Vec<Value> = std::str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), 4);
    assert_eq!(records[0]["status"], "inspected");
    assert_eq!(records[0]["units"].as_array().unwrap().len(), 13);
    assert_eq!(records[0]["units"][0]["kind"], "pdf_words");
    assert!(records[0]["units"][0]["value"][0]["x0"].is_number());
    assert_eq!(records[1]["status"], "inspected");
    assert_eq!(records[1]["units"][0]["kind"], "cells");
    assert_eq!(records[1]["units"][0]["value"][1][1], "-10.00");
    assert_eq!(records[2]["status"], "failed");
    assert_eq!(records[2]["issues"][0]["code"], "input_unavailable");
    assert_eq!(records[3]["occurrence"], 4);
    assert_eq!(records[1]["sha256"], records[3]["sha256"]);
    assert_eq!(records[1]["sha256"].as_str().unwrap().len(), 64);
}

#[test]
fn local_inspection_leaves_image_recognition_for_review() {
    let image = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("ocr/services/wellfriend-ocr-rs/crates/ocr-eval/golden-example/inv-0001/source.png");
    let inspection = doxray::inspect_source(1, &image);
    assert_eq!(inspection.status, doxray::Status::NeedsReview);
    assert!(matches!(
        &inspection.units[0].content,
        doxray::Content::NeedsOcr
    ));
}
