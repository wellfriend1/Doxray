#!/usr/bin/env python3
"""Replay a published batch in cached mode.

Every partition is re-invoked, the root is re-published, and every record and
exception stream is read twice. Replay must return published partitions, the
same publication index and metrics, and byte-identical streams without
duplicating records.
"""

import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import time


def run(*args, timeout=900):
    return subprocess.check_output(list(map(str, args)), timeout=timeout)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("batch", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(mode=0o700)
    binary = args.binary.resolve()
    batch = args.batch.resolve()

    publication = json.loads((batch / "published" / "publication.json").read_text())
    index_sha = publication["index"]["sha256"]
    metrics = publication["metrics"]
    partitions = publication["cutoff"]["partitions"]

    started = time.monotonic()
    for partition in range(1, partitions + 1):
        state = json.loads(run(binary, "batch", batch, "work", partition))
        assert state["status"] == "published", (partition, state)
    warm_seconds = time.monotonic() - started

    republished = json.loads(run(binary, "batch", batch, "publish"))
    assert republished["index"]["sha256"] == index_sha, republished
    assert republished["metrics"] == metrics, republished

    rows = 0
    exceptions = 0
    for partition in range(1, partitions + 1):
        first = run(binary, "batch", batch, "records", partition)
        second = run(binary, "batch", batch, "records", partition)
        assert first == second, partition
        rows += len(first.splitlines())
        first_ex = run(binary, "batch", batch, "exceptions", partition)
        second_ex = run(binary, "batch", batch, "exceptions", partition)
        assert first_ex == second_ex, partition
        exceptions += len(first_ex.splitlines())

    assert rows == metrics["occurrences"], (rows, metrics["occurrences"])

    summary = {
        "binary": hashlib.sha256(binary.read_bytes()).hexdigest(),
        "batch": str(batch),
        "partitions": partitions,
        "rows": rows,
        "exceptions": exceptions,
        "warm_work_seconds": round(warm_seconds, 3),
        "warm_millis_per_partition": round(warm_seconds * 1000 / partitions, 2),
        "publication_index_sha256": index_sha,
        "publication_stable": True,
        "streams_stable": True,
        "occurrences": metrics["occurrences"],
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
