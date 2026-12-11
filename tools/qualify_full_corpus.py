#!/usr/bin/env python3
"""Measure the full available real corpus on 8 vCPU, both intake paths.

Corpus: every DocLayNet PDF and page image, every PubTables-1M test page image,
and the SROIE/CORD test receipts. DocLayNet/PubTables arrive through ZIP volume
admission; receipts arrive as individual files. The run measures time, speed,
CPU, memory and disk, then extracts a prefilled plan per partition without any
provider call and reports how many documents yielded required data.
"""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import time
import zipfile

VOLUME_BYTES = 900_000_000
PER_PARTITION = 256
WORKERS = 6
EXTRACT_WORKERS = 6
PLAN = {
    "fields": [
        {"id": "date", "label": "date", "kind": "text",
         "description": "printed transaction or issue date"},
        {"id": "total", "label": "total", "kind": "text",
         "description": "printed total or amount"},
        {"id": "company", "label": "company", "kind": "text",
         "description": "printed company or merchant name"},
        {"id": "address", "label": "address", "kind": "text",
         "description": "printed postal address"},
    ],
    "formats": ["json"],
    "record_instructions": "",
    "recognize": False,
}
DOCLAYNET = Path("/mnt/datavol/doxray-corpora-ext/doclaynet")
PUBTABLES = Path(
    "/mnt/datavol/doxray-corpora-ext/pubtables-1m-detection/"
    "PubTables-1M-Detection_Images_Test.tar.gz")
RECEIPTS = Path("/mnt/datavol/doxray-qualification/curated-receipts-v1")


def sha256_file(path):
    hasher = hashlib.sha256()
    with open(path, "rb") as file:
        while chunk := file.read(1 << 20):
            hasher.update(chunk)
    return hasher.hexdigest()


def run(binary, *args, timeout=3600):
    return subprocess.check_output([str(binary), *map(str, args)], timeout=timeout)


class Volumes:
    def __init__(self, root, manifest):
        self.root = root
        self.manifest = manifest
        self.volumes = []
        self.current = None

    def add(self, name, payload):
        if self.current is None:
            path = self.root / f"full-{len(self.volumes) + 1:03}.zip"
            self.current = {
                "path": path,
                "zip": zipfile.ZipFile(path, "w", zipfile.ZIP_STORED),
                "first": len(self.manifest),
                "members": 0,
                "bytes": 0,
            }
        volume = self.current
        volume["zip"].writestr(name, payload)
        self.manifest[name + ":" + hashlib.sha256(payload).hexdigest()] = len(payload)
        volume["members"] += 1
        volume["bytes"] += len(payload)
        if volume["bytes"] >= VOLUME_BYTES:
            self.close()

    def close(self):
        volume = self.current
        if volume is None:
            return
        volume["zip"].close()
        volume["path"] = str(volume["path"])
        volume["sha256"] = sha256_file(Path(volume["path"]))
        volume["wire_bytes"] = os.path.getsize(volume["path"])
        del volume["zip"]
        self.volumes.append(volume)
        self.current = None


def build_corpus(root, manifest):
    volumes = Volumes(root, manifest)
    receipts = []
    with zipfile.ZipFile(DOCLAYNET / "DocLayNet_extra.zip") as pdfs:
        for name in sorted(n for n in pdfs.namelist()
                           if n.startswith("PDF/") and n.lower().endswith(".pdf")):
            volumes.add("dl-pdf/" + Path(name).name, pdfs.read(name))
    with zipfile.ZipFile(DOCLAYNET / "DocLayNet_core.zip") as pngs:
        for name in sorted(n for n in pngs.namelist()
                           if n.startswith("PNG/") and n.lower().endswith(".png")):
            volumes.add("dl-png/" + Path(name).name, pngs.read(name))
    with tarfile.open(PUBTABLES, "r|gz") as images:
        for member in images:
            if member.isfile() and member.name.lower().endswith((".jpg", ".png")):
                volumes.add("pt/" + Path(member.name).name,
                            images.extractfile(member).read())
    volumes.close()
    for source in ("sroie-test.zip", "cord-test.zip"):
        with zipfile.ZipFile(RECEIPTS / source) as archive:
            for name in sorted(archive.namelist()):
                if name.lower().endswith((".jpg", ".jpeg", ".png")):
                    data = archive.read(name)
                    label = Path(name).name
                    key = "".join(
                        character if character.isalnum() or character in "._-" else "_"
                        for character in f"{source.removesuffix('.zip')}--{label}")
                    receipts.append((key, label, data))
                    manifest["direct/" + key + ":" + hashlib.sha256(data).hexdigest()] = len(data)
    return volumes.volumes, receipts


def parallel(workers, items, action, progress=None):
    results = []
    def task(item):
        return action(item)
    with ThreadPoolExecutor(max_workers=workers) as pool:
        for index, result in enumerate(pool.map(task, items), 1):
            results.append(result)
            if progress and index % 50 == 0:
                progress(index, len(items))
    return results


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
    manifest = {}

    started = time.monotonic()
    volumes, receipts = build_corpus(root, manifest)
    built = time.monotonic()
    expanded = sum(manifest.values())

    limits = root / "partition-limits.json"
    limits.write_text(json.dumps({"occurrences": PER_PARTITION,
                                  "source_bytes": 1_000_000_000}) + "\n")
    run(binary, "batch", batch, "configure-partitions", limits)
    parents = {}
    for volume in volumes:
        intake = json.loads(run(binary, "batch", batch, "admit-zip",
                                Path(volume["path"]).stem, volume["path"],
                                volume["bytes"]))
        assert intake["discovery_complete"], intake
        assert intake["census"]["verified_payloads"] == volume["members"], intake
        parents[intake["parent"]] = volume
    staged = root / "direct"
    staged.mkdir()
    for key, name, payload in receipts:
        path = staged / name
        path.write_bytes(payload)
        intake = json.loads(run(binary, "batch", batch, "admit", key, path))
        parents[intake["occurrence"]] = {"direct": True}
        path.unlink()
    seal = json.loads(run(binary, "batch", batch, "seal"))
    expected_roots = len(volumes) + len(receipts)
    assert seal["occurrences"] == len(manifest) + expected_roots, seal
    admitted = time.monotonic()

    def work(partition):
        return json.loads(run(binary, "batch", batch, "work", partition, timeout=7200))

    def report_work(done, total):
        print(f"work {done}/{total}", flush=True)

    partitions = list(range(1, seal["partitions"] + 1))
    parallel(WORKERS, partitions, work, report_work)
    publication = json.loads(run(binary, "batch", batch, "publish"))
    assert publication["metrics"]["occurrences"] == len(manifest) + expected_roots
    worked = time.monotonic()

    dispositions = Counter()
    findings = Counter()
    seen = set()
    roots = set()
    for partition in partitions:
        out = run(binary, "batch", batch, "records", partition, timeout=7200)
        for line in out.splitlines():
            row = json.loads(line)
            record = row["record"]
            if row["global_parent"] is None:
                assert row["global_occurrence"] in parents, row
                roots.add(row["global_occurrence"])
                continue
            key = record["name"] + ":" + record["source"]["sha256"]
            assert key in manifest and manifest[key] == record["source"]["bytes"], key
            assert key not in seen, key
            seen.add(key)
            dispositions[record["disposition"]] += 1
            findings.update(item["code"] for item in record["findings"])
    assert roots == parents.keys() and len(seen) == len(manifest), (len(roots), len(seen))

    request = root / "extract-request.json"
    request.write_text(json.dumps({
        "revision": 1,
        "selection": {"kind": "custom", "plan": PLAN},
        "occurrences": None,
        "max_calls": 0,
    }) + "\n")

    def extract(partition):
        try:
            publication = json.loads(run(binary, "batch", batch, "extract",
                                         partition, "full-scan", request, timeout=7200))
        except subprocess.CalledProcessError as error:
            return {"partition": partition, "error": str(error)}
        records = list((batch / "shards" / f"{partition:08}").glob(
            "extractions/*/published/records.json"))
        if not records:
            return {"partition": partition, "error": "no_publication"}
        report = json.loads(records[0].read_text())
        with_fields = 0
        failures = 0
        for source in report["sources"]:
            if source["records"]:
                with_fields += 1
            else:
                failures += 1
        return {"partition": partition, "with_fields": with_fields,
                "failures": failures, "revision": publication["extraction_revision"]}

    extraction = parallel(EXTRACT_WORKERS, partitions, extract,
                          lambda done, total: print(f"extract {done}/{total}", flush=True))
    extracted = time.monotonic()

    with_fields = sum(item.get("with_fields", 0) for item in extraction)
    failures = sum(item.get("failures", 0) for item in extraction)
    errors = [item for item in extraction if "error" in item]

    control = next(line[3:] for line in Path("/proc/self/cgroup").read_text().splitlines()
                   if line.startswith("0::"))
    controls = Path("/sys/fs/cgroup") / control.lstrip("/")
    cpu = {}
    for line in (controls / "cpu.stat").read_text().splitlines():
        key, value = line.split()
        cpu[key] = int(value)
    disk = shutil.disk_usage(root)
    summary = {
        "documents": len(manifest),
        "documents_by_source": {
            "doclaynet_pdf": sum(1 for k in manifest if k.startswith("dl-pdf/")),
            "doclaynet_png": sum(1 for k in manifest if k.startswith("dl-png/")),
            "pubtables_test": sum(1 for k in manifest if k.startswith("pt/")),
            "receipts_direct": len(receipts),
        },
        "expanded_bytes": expanded,
        "wire_bytes": sum(v["wire_bytes"] for v in volumes),
        "volumes": len(volumes),
        "direct_files": len(receipts),
        "partitions": seal["partitions"],
        "occurrences": publication["metrics"]["occurrences"],
        "dispositions": dict(dispositions),
        "findings_top": dict(findings.most_common(15)),
        "archive_roots": len(roots),
        "all_hashes_reconciled": True,
        "build_seconds": round(built - started, 1),
        "admission_seconds": round(admitted - built, 1),
        "work_seconds": round(worked - admitted, 1),
        "extraction_seconds": round(extracted - worked, 1),
        "end_to_end_seconds": round(extracted - started, 1),
        "documents_per_second": round(len(manifest) / (extracted - started), 2),
        "work_ms_per_document": round((worked - admitted) * 1000 / len(manifest), 1),
        "cpu_stat": cpu,
        "memory_peak_bytes": int((controls / "memory.peak").read_text()),
        "memory_events": (controls / "memory.events").read_text().strip(),
        "cpu_max": (controls / "cpu.max").read_text().strip(),
        "memory_max": (controls / "memory.max").read_text().strip(),
        "disk_used_bytes": disk.used,
        "disk_free_bytes": disk.free,
        "disk_run_bytes": int(subprocess.check_output(
            ["du", "-s", "-B1", str(root)], text=True).split()[0]),
        "extraction": {
            "plan_fields": [f["id"] for f in PLAN["fields"]],
            "formats": PLAN["formats"],
            "documents_with_required_data": with_fields,
            "documents_without_required_data": failures,
            "partition_errors": errors,
            "failure_threshold": 1000,
            "verdict": "PASS" if len(errors) == 0 and failures < 1000 else "FAIL",
        },
        "binary_sha256": sha256_file(binary),
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=1) + "\n")
    print(json.dumps(summary))


if __name__ == "__main__":
    sys.exit(main())
