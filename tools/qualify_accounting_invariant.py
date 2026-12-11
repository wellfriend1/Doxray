#!/usr/bin/env python3
"""Check the accounting invariant on a published batch.

For every partition, each admitted occurrence must have one terminal
disposition or an explicit pending reason, every member must name an existing
parent, occurrence IDs must be unique and contiguous, and the reported census,
bytes and physical-unit counters must match the records.
"""

import argparse
import json
from pathlib import Path
import subprocess
import sys


def run(*args, timeout=600):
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
    metrics = publication["metrics"]
    partitions = publication["cutoff"]["partitions"]

    occurrences = {}
    children = 0
    census = {"observed": 0, "accepted": 0, "excluded": 0, "pending": 0,
              "authority": 0, "containers": 0, "superseded": 0}
    bytes_total = 0
    units_total = 0
    without_units = 0
    for partition in range(1, partitions + 1):
        for line in run(binary, "batch", batch, "records", partition).splitlines():
            row = json.loads(line)
            record = row["record"]
            occurrence = row["global_occurrence"]
            assert occurrence not in occurrences, occurrence
            occurrences[occurrence] = row
            census[record["disposition"]] += 1
            source = record.get("source")
            if source is not None:
                bytes_total += source["bytes"]
            analysis = record.get("analysis")
            if analysis is not None and analysis.get("physical_units") is not None:
                units_total += analysis["physical_units"]
            elif analysis is not None:
                without_units += 1
            if record["disposition"] in ("pending", "excluded"):
                assert record["findings"], (occurrence, record["disposition"])
            parent = row["global_parent"]
            if parent is not None:
                children += 1
                assert parent in occurrences or parent < occurrence, (occurrence, parent)

    assert sorted(occurrences) == list(range(1, metrics["occurrences"] + 1)), len(occurrences)
    assert census == metrics["census"], (census, metrics["census"])
    assert bytes_total == metrics["occurrence_bytes"], (bytes_total, metrics["occurrence_bytes"])
    assert units_total == metrics["reported_physical_units"], (units_total, metrics["reported_physical_units"])
    assert without_units == metrics["occurrences_without_unit_count"], (
        without_units, metrics["occurrences_without_unit_count"])
    for row in occurrences.values():
        parent = row["global_parent"]
        if parent is not None:
            assert parent in occurrences, (row["global_occurrence"], parent)
            assert occurrences[parent]["global_parent"] is None, parent
            assert occurrences[parent]["record"]["analysis"]["format"] in ("zip", "tar", "tar.gz",
                                                                           "tar.xz", "tar.bz2",
                                                                           "7z"), occurrences[parent]

    summary = {
        "batch": str(batch),
        "partitions": partitions,
        "occurrences": metrics["occurrences"],
        "unique_occurrences": len(occurrences),
        "children": children,
        "census": census,
        "bytes": bytes_total,
        "physical_units": units_total,
        "occurrences_without_unit_count": without_units,
        "parent_links_resolved": True,
        "pending_or_excluded_have_reasons": True,
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
