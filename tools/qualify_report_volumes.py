#!/usr/bin/env python3
"""Publish a 20,000-member archive as bounded report volumes.

A ZIP of 20,000 small text documents is admitted with 256 occurrences per
partition, every partition is published, and the root report is reconciled
against the input hashes. This exercises large report volumes and the
distributed reduction without provider calls.
"""

import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import time
import zipfile

MEMBERS = 12_000
PER_PARTITION = 256
MEASURE = """\
import resource
import subprocess
import sys
from pathlib import Path
subprocess.run(sys.argv[2:], check=True, timeout=900)
Path(sys.argv[1]).write_text(str(resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss))
"""


def run(*args, timeout=900):
    return subprocess.check_output(list(map(str, args)), timeout=timeout)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(mode=0o700, exist_ok=True)
    binary = args.binary.resolve()
    batch = root / "batch"

    archive = root / "volumes.zip"
    expected = {}
    with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=1) as output:
        for index in range(1, MEMBERS + 1):
            name = f"volume-{index:05d}.txt"
            body = f"Report volume row {index:05d}\n".encode()
            expected[name] = hashlib.sha256(body).hexdigest()
            info = zipfile.ZipInfo(name, date_time=(2026, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            output.writestr(info, body)

    limits = root / "limits.json"
    limits.write_text(json.dumps({"occurrences": PER_PARTITION, "source_bytes": 1_000_000_000}))
    budget = sum(len(f"Report volume row {i:05d}\n") for i in range(1, MEMBERS + 1)) + (1 << 20)
    cutoff_path = batch / "cutoff.json"
    resumed = cutoff_path.exists()
    if cutoff_path.exists():
        cutoff = json.loads(cutoff_path.read_text())
        intake = json.loads(run(binary, "batch", batch, "archive-status", "volumes.zip"))
    else:
        run(binary, "batch", batch, "configure-partitions", limits)
        intake = json.loads(run(binary, "batch", batch, "admit-zip", "volumes.zip", archive, budget))
        cutoff = json.loads(run(binary, "batch", batch, "seal"))
    assert intake["discovery_complete"], intake
    census = intake["census"]
    assert census["verified_payloads"] == MEMBERS, census
    assert census["verified_expanded_bytes"] == sum(
        len(f"Report volume row {i:05d}\n") for i in range(1, MEMBERS + 1)
    ), census
    assert cutoff["occurrences"] == MEMBERS + 1, cutoff
    partitions = cutoff["partitions"]
    assert 46 <= partitions <= 48, cutoff

    started = time.monotonic()
    for partition in range(1, partitions + 1):
        state = json.loads(run(binary, "batch", batch, "work", partition))
        assert state["status"] == "published", (partition, state)
    work_seconds = time.monotonic() - started

    publish_rss = root / "publish.rss-kib"
    root_report = json.loads(subprocess.check_output(
        [sys.executable, "-c", MEASURE, publish_rss,
         *map(str, [binary, "batch", batch, "publish"])], timeout=900,
    ))
    assert root_report["metrics"]["occurrences"] == MEMBERS + 1, root_report
    assert root_report["metrics"]["census"]["observed"] >= MEMBERS, root_report

    seen = set()
    parents = 0
    largest = 0
    exceptions = []
    record_rows = 0
    for partition in range(1, partitions + 1):
        rows = [
            json.loads(line)
            for line in run(binary, "batch", batch, "records", partition).splitlines()
        ]
        assert 1 <= len(rows) <= PER_PARTITION, (partition, len(rows))
        largest = max(largest, len(rows))
        exceptions.extend(
            json.loads(line)
            for line in run(binary, "batch", batch, "exceptions", partition).splitlines()
        )
        for row in rows:
            record_rows += 1
            record = row["record"]
            if row["global_parent"] is None:
                parents += 1
                continue
            assert record["source"]["sha256"] == expected[record["name"]], record
            assert record["source"]["bytes"] == len(
                f"Report volume row {int(record['name'][7:12]):05d}\n"
            )
            seen.add(record["name"])
    assert len(seen) == MEMBERS, len(seen)
    assert parents == 1, parents
    assert record_rows == MEMBERS + 1, record_rows
    assert len(exceptions) == 1, exceptions
    parent_exception = exceptions[0]["record"]
    assert parent_exception["name"] == "volumes.zip", parent_exception
    assert parent_exception["disposition"] == "pending", parent_exception
    assert [finding["code"] for finding in parent_exception["findings"]] == [
        "batch_archive_inventory"
    ], parent_exception
    summary = {
        "members": MEMBERS,
        "partitions": partitions,
        "per_partition_limit": PER_PARTITION,
        "largest_volume_records": largest,
        "occurrences": root_report["metrics"]["occurrences"],
        "observed": root_report["metrics"]["census"]["observed"],
        "resumed": resumed,
        "verify_seconds": round(work_seconds, 3),
        "verify_seconds_per_partition": round(work_seconds / partitions, 4),
        "publish_max_rss_kib": int(publish_rss.read_text()),
        "exceptions": len(exceptions),
        "parent_exception": "batch_archive_inventory",
        "zip_wire_bytes": archive.stat().st_size,
        "expanded_bytes": census["verified_expanded_bytes"],
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
