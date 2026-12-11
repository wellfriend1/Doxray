use std::fs;
use std::path::Path;

use doxray::Workspace;
use doxray::contracts::{Disposition, Locator, SourceRole, Workflow};
use doxray::runtime::{Phase, Runtime};
use doxray::service::Service;
use wellfriendpdf_engine::authoring::{PageSize, PdfBuilder, StandardFont, TextStyle};

#[test]
fn default_workflow_publishes_mixed_document_evidence_without_financial_fields() {
    let root = tempfile::tempdir().unwrap();
    let workspace = Workspace::open(root.path().join("run")).unwrap();
    let mut pdf = PdfBuilder::new();
    pdf.add_page(PageSize::LETTER)
        .draw_text_from_top(
            "Project handover notes",
            42.0,
            48.0,
            &TextStyle::standard(StandardFont::Courier, 12.0),
        )
        .unwrap();
    let path = root.path().join("handover.pdf");
    fs::write(&path, pdf.to_bytes().unwrap()).unwrap();
    workspace.admit("pdf", SourceRole::Document, &path).unwrap();
    for (name, contents) in [
        ("schedule.csv", &b"Phase,ETA\nHandover,Friday\n"[..]),
        (
            "summary.xml",
            &b"<summary>Ready &amp; reviewed</summary>"[..],
        ),
        ("unknown.bin", &b"\xff\0\x8f"[..]),
    ] {
        let path = root.path().join(name);
        fs::write(&path, contents).unwrap();
        workspace.admit(name, SourceRole::Document, &path).unwrap();
    }

    let runtime = Runtime::open(&workspace).unwrap();
    runtime.start("initial").unwrap();
    let status = runtime.work().unwrap();
    assert_eq!(status.phase, Phase::Published, "{status:?}");
    let report = workspace.report(1).unwrap();
    assert_eq!(report.manifest.workflow, Workflow::DocumentAnalysis.id());
    assert!(
        serde_json::to_value(&report)
            .unwrap()
            .get("totals")
            .is_none()
    );
    assert_eq!(report.census.observed, 3);
    assert_eq!(report.records[3].disposition, Disposition::Pending);
    assert_eq!(report.records[3].findings[0].code, "unsupported_format");

    let service = Service::open(&workspace).unwrap();
    let evidence = service.evidence_blocks(1, 1, 0, 1).unwrap();
    let resolved = service
        .resolve_evidence(1, &evidence.blocks[0].reference)
        .unwrap();
    assert_eq!(resolved.quote, "Project handover notes");
    assert!(matches!(
        resolved.block.locator,
        Locator::PdfLine { page: 1, .. }
    ));
    let evidence = service.evidence_blocks(1, 2, 0, 1).unwrap();
    assert_eq!(evidence.blocks[0].block.text, "Phase");
    assert!(matches!(
        evidence.blocks[0].block.locator,
        Locator::CsvCell { row: 1, column: 1 }
    ));
    let next = evidence.next.unwrap();
    assert_eq!(
        service.evidence_blocks(1, 2, next, 1).unwrap().blocks[0]
            .block
            .text,
        "ETA"
    );
    let evidence = service.evidence_blocks(1, 3, 0, 8).unwrap();
    assert!(evidence.blocks.iter().any(|block| block.block.text == "&"));
    workspace.snapshot(&root.path().join("snapshot")).unwrap();
}

#[test]
fn invoice_preset_stays_pinned_and_preserves_signed_report_contract() {
    let root = tempfile::tempdir().unwrap();
    let workspace = Workspace::open(root.path().join("run")).unwrap();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/invoice-po");
    for (name, role) in [
        ("po.csv", SourceRole::PurchaseOrders),
        ("inv-1.csv", SourceRole::Document),
        ("cr-1.csv", SourceRole::Document),
        ("inv-2.csv", SourceRole::Document),
    ] {
        workspace.admit(name, role, &fixtures.join(name)).unwrap();
    }
    workspace.seal_with(Some(Workflow::InvoicePo)).unwrap();
    let runtime = Runtime::open(&workspace).unwrap();
    runtime.start("initial").unwrap();
    let status = runtime.work().unwrap();
    assert_eq!(status.phase, Phase::Published, "{status:?}");
    assert!(
        workspace
            .seal_with(Some(Workflow::DocumentAnalysis))
            .is_err()
    );
    let report = serde_json::to_value(workspace.report(1).unwrap()).unwrap();
    assert_eq!(report["manifest"]["workflow"], Workflow::InvoicePo.id());
    assert_eq!(report["totals"][0]["decimal"], "95.00");
    assert_eq!(report["records"][2]["amount"]["decimal"], "-10.00");
    assert!(report["records"][2].get("analysis").is_none());
    workspace.snapshot(&root.path().join("snapshot")).unwrap();
}

#[test]
fn nested_zip_intake_shares_the_budget_and_keeps_global_parents_on_replay() {
    use std::io::{Cursor, Write};

    fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for &(name, bytes) in entries {
            writer.start_file(name, options).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    let root = tempfile::tempdir().unwrap();
    let batch = doxray::partitioned::Batch::open(&root.path().join("batch")).unwrap();
    let child = b"source";
    let nested = zip(&[("child.txt", child)]);
    let parent = zip(&[("nested.zip", &nested), ("outside.txt", b"x")]);
    let path = root.path().join("parent.zip");
    fs::write(&path, parent).unwrap();
    let budget = (nested.len() + child.len()) as u64;
    let first = batch.admit_archive("archive", &path, budget).unwrap();
    let replay = batch.admit_archive("archive", &path, budget).unwrap();
    let first = serde_json::to_value(first).unwrap();
    assert_eq!(first, serde_json::to_value(replay).unwrap());
    assert_eq!(first["census"]["nested_entries"], 1);
    assert_eq!(first["census"]["nested_charged_bytes"], child.len());
    assert_eq!(first["census"]["rejected"], 1);
    assert_eq!(batch.seal().unwrap().occurrences, 4);
    let receipts = batch.workspace(1).unwrap().receipts().unwrap();
    assert_eq!(receipts[1].archive_origin.as_ref().unwrap().batch_parent, 1);
    assert_eq!(receipts[2].archive_origin.as_ref().unwrap().batch_parent, 2);
    assert!(receipts[3].source.is_none() && receipts[3].rejected.is_some());
}

#[test]
fn mixed_archive_intake_accounts_for_tar_scan_bytes_and_nested_zip_lineage() {
    use std::io::{Cursor, Write};

    fn zip(name: &str, bytes: &[u8]) -> Vec<u8> {
        let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
        archive
            .start_file(
                name,
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored),
            )
            .unwrap();
        archive.write_all(bytes).unwrap();
        archive.finish().unwrap().into_inner()
    }

    let root = tempfile::tempdir().unwrap();
    let leaf = b"verified nested text";
    let inner = zip("leaf.txt", leaf);
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_ustar();
    header.set_mode(0o644);
    header.set_size(inner.len() as u64);
    header.set_cksum();
    tar.append_data(&mut header, "inner.zip", inner.as_slice())
        .unwrap();
    let tar = tar.into_inner().unwrap();
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&tar).unwrap();
    let compressed = encoder.finish().unwrap();
    let path = root.path().join("mixed.zip");
    fs::write(&path, zip("nested.tar.gz", &compressed)).unwrap();
    let charge = compressed.len() as u64 + tar.len() as u64 + leaf.len() as u64;

    let sufficient = doxray::partitioned::Batch::open(&root.path().join("sufficient")).unwrap();
    let completed = sufficient.admit_archive("mixed", &path, charge).unwrap();
    let completed = serde_json::to_value(completed).unwrap();
    assert_eq!(completed["discovery_complete"], true);
    assert_eq!(completed["census"]["nested_verified_payloads"], 2);
    assert_eq!(
        completed["census"]["nested_charged_bytes"],
        tar.len() + leaf.len()
    );
    assert_eq!(
        completed,
        serde_json::to_value(sufficient.admit_archive("mixed", &path, charge).unwrap()).unwrap()
    );
    assert_eq!(sufficient.seal().unwrap().occurrences, 4);
    let receipts = sufficient.workspace(1).unwrap().receipts().unwrap();
    let zip_origin = receipts[2].archive_origin.as_ref().unwrap();
    assert_eq!(zip_origin.batch_parent, 2);
    assert!(matches!(
        zip_origin.member,
        doxray::contracts::SourceEdge::TarMember { ordinal: 1, .. }
    ));
    assert_eq!(receipts[3].archive_origin.as_ref().unwrap().batch_parent, 3);

    let limited = doxray::partitioned::Batch::open(&root.path().join("limited")).unwrap();
    let allowance = compressed.len() as u64 + tar.len() as u64 - 1;
    let incomplete =
        serde_json::to_value(limited.admit_archive("mixed", &path, allowance).unwrap()).unwrap();
    assert_eq!(incomplete["discovery_complete"], false);
    assert_eq!(incomplete["census"]["nested_charged_bytes"], tar.len() - 1);
    assert_eq!(limited.seal().unwrap().occurrences, 2);

    let direct_path = root.path().join("archive.tar.gz");
    fs::write(&direct_path, compressed).unwrap();
    let direct = doxray::partitioned::Batch::open(&root.path().join("direct")).unwrap();
    let allowance = tar.len() as u64 + leaf.len() as u64;
    let outcome = serde_json::to_value(
        direct
            .admit_container("tar", &direct_path, allowance)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(outcome["discovery_complete"], true);
    assert_eq!(outcome["census"]["verified_payloads"], 1);
    assert_eq!(outcome["census"]["charged_expanded_bytes"], tar.len());
    assert_eq!(outcome["census"]["nested_verified_payloads"], 1);
    assert_eq!(outcome["census"]["nested_charged_bytes"], leaf.len());
    assert!(
        direct
            .admit_archive("tar", &direct_path, allowance)
            .is_err()
    );
    assert_eq!(direct.seal().unwrap().occurrences, 3);
    assert_eq!(
        serde_json::to_value(
            direct
                .admit_container("tar", &direct_path, allowance)
                .unwrap()
        )
        .unwrap(),
        outcome
    );
    let receipts = direct.workspace(1).unwrap().receipts().unwrap();
    assert_eq!(receipts[1].archive_origin.as_ref().unwrap().batch_parent, 1);
    assert_eq!(receipts[2].archive_origin.as_ref().unwrap().batch_parent, 2);

    let limited = doxray::partitioned::Batch::open(&root.path().join("limited-direct")).unwrap();
    let outcome = serde_json::to_value(
        limited
            .admit_container("tar", &direct_path, tar.len() as u64 - 1)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(outcome["discovery_complete"], false);
    assert!(
        outcome["failure"]
            .as_str()
            .unwrap()
            .starts_with("tar_expansion_limit:")
    );
    assert_eq!(outcome["census"]["charged_expanded_bytes"], tar.len() - 1);
    assert_eq!(limited.seal().unwrap().occurrences, 1);
}

#[cfg(any(feature = "http", feature = "providers"))]
#[test]
fn erasure_accounts_for_external_snapshots_without_deleting_them() {
    let root = tempfile::tempdir().unwrap();
    let workspace = Workspace::open(root.path().join("run")).unwrap();
    let source = root.path().join("note.txt");
    fs::write(&source, b"Snapshot retention note\n").unwrap();
    workspace
        .admit("note", SourceRole::Document, &source)
        .unwrap();
    workspace
        .seal_with(Some(Workflow::DocumentAnalysis))
        .unwrap();
    let runtime = Runtime::open(&workspace).unwrap();
    runtime.start("run").unwrap();
    runtime.work().unwrap();
    let snapshot = workspace.snapshot(&root.path().join("snap")).unwrap();
    let report = workspace.erase_standalone("erase-1").unwrap();
    assert_eq!(report.external_snapshots.len(), 1);
    let copy = &report.external_snapshots[0];
    assert!(copy.present);
    assert_eq!(copy.receipt_count, 1);
    assert_eq!(copy.revision_count, snapshot.revision_count);
    assert_eq!(copy.manifest_sha256, snapshot.manifest_sha256);
    assert!(root.path().join("snap/workspace").is_dir());
    let again = workspace.erase_standalone("erase-1").unwrap();
    assert_eq!(again.external_snapshots.len(), 1);
}
