#!/usr/bin/env python3
"""Qualify the deployed binary on 100,000 distinct real DocLayNet documents.

The sources are the real public DocLayNet archives already on the volume: every
PDF plus enough page images to reach 100,000 distinct, human-annotated
documents. No synthetic member is created.
"""

import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time
import zipfile

MEMBERS = 100_000
PER_PARTITION = 256
VOLUME_BYTES = 900_000_000
PDF_SOURCE = Path("/mnt/datavol/doxray-corpora-ext/doclaynet/DocLayNet_extra.zip")
PNG_SOURCE = Path("/mnt/datavol/doxray-corpora-ext/doclaynet/DocLayNet_core.zip")


def sha256_file(path):
    hasher = hashlib.sha256()
    with open(path, "rb") as file:
        while chunk := file.read(1 << 20):
            hasher.update(chunk)
    return hasher.hexdigest()


def run(binary, *args, timeout=7200):
    return subprocess.check_output([str(binary), *map(str, args)], timeout=timeout)


def sources():
    with zipfile.ZipFile(PDF_SOURCE) as pdfs:
        names = sorted(
            name
            for name in pdfs.namelist()
            if name.startswith("PDF/") and name.lower().endswith(".pdf")
        )
    if len(names) >= MEMBERS:
        raise SystemExit("the PDF archive alone exceeds the pinned member count")
    return len(names)


def build_volumes(root):
    """Stream real members into stored ZIP volumes and return their manifest."""
    volumes = []
    manifest = {}
    pdf_count = sources()
    png_needed = MEMBERS - pdf_count
    planned = [("pdf", PDF_SOURCE, "PDF/", pdf_count, ".pdf"),
               ("png", PNG_SOURCE, "PNG/", png_needed, ".png")]
    total = 0
    current = None
    current_first = 0

    def close(volume):
        nonlocal current
        if current is None:
            return
        path, handle, first, count, size = current
        handle.close()
        sha = sha256_file(path)
        volumes.append({
            "path": str(path),
            "first": first,
            "members": count,
            "expanded_bytes": size,
            "sha256": sha,
            "wire_bytes": path.stat().st_size,
        })
        current = None

    planned_total = sum(count for _, _, _, count, _ in planned)
    if planned_total != MEMBERS:
        raise SystemExit(f"source inventory produced {planned_total} members")
    index = 0
    for _, source, prefix, count, suffix in planned:
        with zipfile.ZipFile(source) as archive:
            names = sorted(
                name for name in archive.namelist()
                if name.startswith(prefix) and name.lower().endswith(suffix)
            )[:count]
            if len(names) != count:
                raise SystemExit(f"{source.name} lost members during selection")
            for name in names:
                if current is None:
                    path = root / f"real-100k-{len(volumes) + 1:03}.zip"
                    current = (path, zipfile.ZipFile(path, "w", zipfile.ZIP_STORED),
                               index, 0, 0)
                path, handle, first, members, size = current
                payload = archive.read(name)
                member = Path(name).name
                digest = hashlib.sha256(payload).hexdigest()
                handle.writestr(member, payload)
                manifest[member + ":" + digest] = len(payload)
                index += 1
                current = (path, handle, first, members + 1, size + len(payload))
                total += len(payload)
                if current[4] >= VOLUME_BYTES:
                    close(current[0])
    close(None)
    if index != MEMBERS:
        raise SystemExit(f"built {index} members, expected {MEMBERS}")
    (root / "source-manifest.json").write_text(
        json.dumps({"members": MEMBERS, "expanded_bytes": total,
                    "volumes": [v["members"] for v in volumes]}) + "\n")
    return volumes, manifest, total


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    binary = args.binary.resolve()
    root = args.output.resolve()
    if root.exists():
        shutil.rmtree(root)
    root.mkdir(mode=0o700)
    batch = root / "batch"

    assemble = time.monotonic()
    volumes, manifest, expanded = build_volumes(root)
    built = time.monotonic()

    limits = root / "partition-limits.json"
    limits.write_text(json.dumps({"occurrences": PER_PARTITION,
                                  "source_bytes": 1_000_000_000}) + "\n")
    run(binary, "batch", batch, "configure-partitions", limits)
    parents = {}
    for volume in volumes:
        intake = json.loads(run(
            binary, "batch", batch, "admit-zip",
            Path(volume["path"]).stem, volume["path"], volume["expanded_bytes"]))
        assert intake["discovery_complete"], intake
        assert intake["census"]["verified_payloads"] == volume["members"], intake
        parents[intake["parent"]] = volume
    seal = json.loads(run(binary, "batch", batch, "seal"))
    assert seal["occurrences"] == MEMBERS + len(volumes), seal
    admitted = time.monotonic()

    dispositions = Counter()
    findings = Counter()
    seen = set()
    roots = set()
    work_times = []
    for partition in range(1, seal["partitions"] + 1):
        started = time.monotonic()
        publication = json.loads(run(binary, "batch", batch, "work", partition))
        assert publication["status"] == "published", publication
        work_times.append(time.monotonic() - started)
        for line in run(binary, "batch", batch, "records", partition).splitlines():
            row = json.loads(line)
            record = row["record"]
            if row["global_parent"] is None:
                parent = row["global_occurrence"]
                assert parent in parents and parent not in roots, row
                roots.add(parent)
                continue
            volume = parents[row["global_parent"]]
            name = record["name"]
            source = record["source"]
            key = name + ":" + source["sha256"]
            assert key in manifest, (partition, name)
            assert manifest[key] == source["bytes"], (partition, name)
            assert key not in seen, (partition, name)
            seen.add(key)
            dispositions[record["disposition"]] += 1
            findings.update(item["code"] for item in record["findings"])
    assert roots == parents.keys(), (len(roots), len(parents))
    assert len(seen) == MEMBERS, len(seen)
    publication = json.loads(run(binary, "batch", batch, "publish"))
    assert publication["metrics"]["occurrences"] == MEMBERS + len(volumes), publication
    finished = time.monotonic()

    control = next(
        line[3:] for line in Path("/proc/self/cgroup").read_text().splitlines()
        if line.startswith("0::"))
    controls = Path("/sys/fs/cgroup") / control.lstrip("/")
    work_times.sort()
    percentile = lambda p: round(work_times[(len(work_times) * p + 99) // 100 - 1], 2)
    summary = {
        "members": MEMBERS,
        "expanded_bytes": expanded,
        "volumes": len(volumes),
        "partitions": seal["partitions"],
        "occurrences": publication["metrics"]["occurrences"],
        "dispositions": dict(dispositions),
        "findings_top": dict(findings.most_common(12)),
        "archive_roots": len(roots),
        "all_hashes_reconciled": True,
        "build_seconds": round(built - assemble, 1),
        "admission_seconds": round(admitted - built, 1),
        "work_seconds": round(finished - admitted, 1),
        "end_to_end_seconds": round(finished - assemble, 1),
        "partition_work_seconds": {
            "p50": percentile(50), "p95": percentile(95), "p99": percentile(99),
        },
        "work_ms_per_document": round((finished - admitted) * 1000 / MEMBERS, 1),
        "cpu_stat": (controls / "cpu.stat").read_text().strip(),
        "memory_peak_bytes": int((controls / "memory.peak").read_text()),
        "memory_events": (controls / "memory.events").read_text(),
        "cpu_max": (controls / "cpu.max").read_text().strip(),
        "memory_max": (controls / "memory.max").read_text().strip(),
        "binary_sha256": sha256_file(binary),
        "sources": {
            "pdf": str(PDF_SOURCE),
            "png": str(PNG_SOURCE),
            "pdf_sha256": sha256_file(PDF_SOURCE),
            "png_sha256": sha256_file(PNG_SOURCE),
        },
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=1) + "\n")
    print(json.dumps(summary))


if __name__ == "__main__":
    sys.exit(main())
