#!/usr/bin/env python3
"""Verify immutable source copies when the input path changes.

Admits one file, overwrites the same path with different bytes, and admits it
again under a new key. Publication must keep the original occurrence bound to
its own hash and evidence while the second occurrence carries the new bytes.
"""

import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys


def run(*args, timeout=300):
    return subprocess.check_output(list(map(str, args)), timeout=timeout)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(mode=0o700)
    binary = args.binary.resolve()
    workspace = root / "workspace"
    source = root / "note.txt"
    first_bytes = b"Original immutable source 105.00 USD\n"
    second_bytes = b"Replaced source on disk 205.00 USD\n"
    source.write_bytes(first_bytes)
    command = binary, "workspace", workspace
    first = json.loads(run(*command, "admit", "first", source))
    source.write_bytes(second_bytes)
    second = json.loads(run(*command, "admit", "second", source))
    assert first["occurrence"] == 1 and second["occurrence"] == 2, (first, second)
    assert first["name"] == second["name"] == "note.txt", (first, second)

    run(*command, "seal", "document-analysis")
    run(*command, "start", "immutability")
    run(*command, "work")
    report = json.loads(run(*command, "report", 1))
    records = {record["occurrence"]: record for record in report["records"]}
    assert records[1]["source"]["sha256"] == hashlib.sha256(first_bytes).hexdigest(), records[1]
    assert records[2]["source"]["sha256"] == hashlib.sha256(second_bytes).hexdigest(), records[2]
    assert records[1]["source"]["sha256"] != records[2]["source"]["sha256"]

    first_blocks = json.loads(run(*command, "evidence-blocks", 1, 1))
    second_blocks = json.loads(run(*command, "evidence-blocks", 1, 2))
    first_text = " ".join(item["block"]["text"] for item in first_blocks["blocks"])
    second_text = " ".join(item["block"]["text"] for item in second_blocks["blocks"])
    assert "Original immutable source" in first_text, first_text
    assert "Replaced source" in second_text, second_text
    assert "Replaced source" not in first_text

    summary = {
        "occurrences": len(report["records"]),
        "first_sha256": records[1]["source"]["sha256"],
        "second_sha256": records[2]["source"]["sha256"],
        "same_name": True,
        "original_evidence_preserved": True,
        "replaced_evidence_separate": True,
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
