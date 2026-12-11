#!/usr/bin/env python3
"""Verify a workspace snapshot restores metadata and blob versions.

Publishes three mixed documents, snapshots the workspace, then reads the
restored copy. Receipts, report, records, evidence blocks and exported artifact
bytes must match the source workspace exactly.
"""

import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys


def run(*args, timeout=300):
    return subprocess.check_output(list(map(str, args)), timeout=timeout)


def pdf_bytes():
    objects = [b"<< /Type /Catalog /Pages 2 0 R >>",
               b"<< /Type /Pages /Kids [4 0 R] /Count 1 >>",
               b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
               b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] "
               b"/Resources << /Font << /F1 3 0 R >> >> /Contents 5 0 R >>"]
    stream = b"BT /F1 12 Tf 42 740 Td (Snapshot restore PDF 105.00 USD) Tj ET\n"
    objects.append(b"<< /Length " + str(len(stream)).encode() + b">>\nstream\n" + stream + b"endstream")
    data = bytearray(b"%PDF-1.7\n")
    offsets = []
    for marker, body in enumerate(objects, 1):
        offsets.append(len(data))
        data.extend(f"{marker} 0 obj\n".encode() + body + b"\nendobj\n")
    start = len(data)
    data.extend(f"xref\n0 {len(objects) + 1}\n0000000000 65535 f \n".encode())
    for offset in offsets:
        data.extend(f"{offset:010} 00000 n \n".encode())
    data.extend(f"trailer\n<< /Root 1 0 R /Size {len(objects) + 1} >>\nstartxref\n{start}\n%%EOF\n".encode())
    return bytes(data)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(mode=0o700)
    binary = args.binary.resolve()
    inputs = root / "inputs"
    inputs.mkdir()
    (inputs / "report.pdf").write_bytes(pdf_bytes())
    (inputs / "table.csv").write_bytes(b"name,amount\nAda,105.00\n")
    (inputs / "note.txt").write_bytes(b"Snapshot restore note 105.00 USD\n")

    workspace = root / "workspace"
    command = binary, "workspace", workspace
    for path in sorted(inputs.iterdir()):
        run(*command, "admit", path.name, path)
    run(*command, "seal", "document-analysis")
    run(*command, "start", "restore")
    run(*command, "work")
    source_report = run(*command, "report", 1)
    source_receipts = run(*command, "receipts")
    source_exports = {name: run(*command, "export", 1, name)
                      for name in ("report.json", "records.jsonl", "evidence.json")}

    target = root / "snapshot"
    run(*command, "snapshot", target)
    restored = target / "workspace"
    restored_command = binary, "workspace", restored

    assert run(*restored_command, "report", 1) == source_report
    assert run(*restored_command, "receipts") == source_receipts
    status = json.loads(run(*restored_command, "status"))
    assert status["phase"] == "published", status
    assert json.loads(run(*restored_command, "work"))["phase"] == "published"
    for name, body in source_exports.items():
        assert run(*restored_command, "export", 1, name) == body, name

    report = json.loads(source_report)
    for record in report["records"]:
        blocks = run(*restored_command, "evidence-blocks", 1, record["occurrence"])
        assert blocks == run(*command, "evidence-blocks", 1, record["occurrence"])

    summary = {
        "documents": len(report["records"]),
        "restored_report_matches": True,
        "restored_receipts_match": True,
        "restored_artifacts_match": sorted(source_exports),
        "restored_evidence_matches": True,
        "restored_phase": status["phase"],
        "artifact_sha256": {name: hashlib.sha256(body).hexdigest()
                            for name, body in source_exports.items()},
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
