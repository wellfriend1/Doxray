#!/usr/bin/env python3
"""Process one synthetic archive with 100,000 one-KiB entries.

This is the architecture's synthetic 100K-entry archive test, not the deferred
real-100K document corpus. Each member is exactly 1,024 bytes. The batch uses
256 occurrences per partition, every partition is published, and the root
report is reconciled against all member hashes.
"""

import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import time
import zipfile

DEFAULT_MEMBERS = 100_000
MEMBER_BYTES = 1024
PER_PARTITION = 256


def entry(index):
    header = f"entry,{index:06d}\n".encode()
    line = b"field,value\n"
    body = bytearray(header)
    while len(body) < MEMBER_BYTES:
        body.extend(line)
    return bytes(body[:MEMBER_BYTES])


def run(*args, timeout=3600):
    return subprocess.check_output(list(map(str, args)), timeout=timeout)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--members", type=int, default=DEFAULT_MEMBERS)
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(mode=0o700)
    binary = args.binary.resolve()
    members = args.members
    batch = root / "batch"
    archive = root / "hundred-thousand.zip"

    expected = {}
    with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=1) as output:
        for index in range(1, members + 1):
            name = f"entry-{index:06d}.csv"
            body = entry(index)
            expected[name] = hashlib.sha256(body).hexdigest()
            info = zipfile.ZipInfo(name, date_time=(2026, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            output.writestr(info, body)

    limits = root / "limits.json"
    limits.write_text(json.dumps({"occurrences": PER_PARTITION, "source_bytes": 1_000_000_000}))
    run(binary, "batch", batch, "configure-partitions", limits)
    started = time.monotonic()
    budget = members * MEMBER_BYTES + (20 << 20)
    intake = json.loads(run(binary, "batch", batch, "admit-zip", "hundred-thousand.zip",
                            archive, budget, timeout=7200))
    admitted = time.monotonic()
    assert intake["discovery_complete"], intake
    assert intake["census"]["verified_payloads"] == members, intake
    assert intake["census"]["verified_expanded_bytes"] == members * MEMBER_BYTES, intake
    cutoff = json.loads(run(binary, "batch", batch, "seal"))
    assert cutoff["occurrences"] == members + 1, cutoff
    partitions = cutoff["partitions"]
    expected_partitions = (members + 1 + PER_PARTITION - 1) // PER_PARTITION
    assert partitions == expected_partitions, cutoff

    for partition in range(1, partitions + 1):
        state = json.loads(run(binary, "batch", batch, "work", partition, timeout=1800))
        assert state["status"] == "published", (partition, state)
    worked = time.monotonic()
    report = json.loads(run(binary, "batch", batch, "publish", timeout=1800))
    published = time.monotonic()
    assert report["metrics"]["occurrences"] == members + 1, report
    assert report["metrics"]["census"]["observed"] >= members, report

    seen = 0
    parents = 0
    exceptions = 0
    for partition in range(1, partitions + 1):
        for line in run(binary, "batch", batch, "records", partition, timeout=600).splitlines():
            row = json.loads(line)
            if row["global_parent"] is None:
                parents += 1
                continue
            record = row["record"]
            assert record["source"]["sha256"] == expected[record["name"]], record
            seen += 1
        exceptions += len(run(binary, "batch", batch, "exceptions", partition,
                              timeout=600).splitlines())
    assert seen == members, seen
    assert parents == 1, parents
    assert exceptions == 1, exceptions

    summary = {
        "members": members,
        "member_bytes": MEMBER_BYTES,
        "expanded_bytes": members * MEMBER_BYTES,
        "zip_wire_bytes": archive.stat().st_size,
        "partitions": partitions,
        "admission_seconds": round(admitted - started, 1),
        "work_seconds": round(worked - admitted, 1),
        "publish_seconds": round(published - worked, 1),
        "end_to_end_seconds": round(published - started, 1),
        "occurrences": report["metrics"]["occurrences"],
        "exceptions": exceptions,
        "all_hashes_reconciled": True,
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
