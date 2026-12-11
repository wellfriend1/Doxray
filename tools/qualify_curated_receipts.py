#!/usr/bin/env python3
"""Freeze SROIE and CORD receipt labels and measure the native-only baseline."""

import argparse
from collections import Counter, defaultdict
import csv
import hashlib
import json
from pathlib import Path
import subprocess
import time
import unicodedata
import zipfile


DATASETS = {
    "sroie": ("company", "date", "address", "total"),
    "cord": ("total.total_price",),
}


def sha256(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def resolve_under(root, relative):
    path = (root / relative).resolve(strict=True)
    if not path.is_relative_to(root) or not path.is_file():
        raise ValueError(f"manifest path is outside {root}: {relative}")
    return path


def annotations(source, sidecar):
    data = json.loads(sidecar.read_bytes())
    if source == "sroie":
        return data["entities"], 0
    truth = data["ground_truth"]
    if isinstance(truth, str):
        truth = json.loads(truth)
    parsed = truth["gt_parse"]
    rows = parsed.get("menu", [])
    return {"total.total_price": parsed.get("total", {}).get("total_price")}, (
        len(rows) if isinstance(rows, list) else int(bool(rows))
    )


def normalize_company(value):
    return "".join(
        char for char in unicodedata.normalize("NFKC", value).casefold() if char.isalnum()
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("data_volume", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    binary = args.binary.resolve()
    curated = (args.data_volume / "curated").resolve()
    pool = (args.data_volume / "pool").resolve()
    manifest = curated / "high_quality_200k_manifest.tsv"
    root = args.output.resolve()
    root.mkdir(mode=0o700)
    gold = []
    development_companies = set()
    selected_companies = {}
    totals = defaultdict(Counter)
    bundles = {}
    started = time.monotonic()
    with manifest.open(encoding="utf-8", newline="") as handle:
        for row in csv.DictReader(handle, delimiter="\t"):
            source, split = row["source"], row["split"]
            if source not in DATASETS or row["ann_kind"] != "human_fields":
                continue
            if row["license"] != "cc-by-4.0" or row["type"] != "receipt":
                raise ValueError(f"unexpected scope for {source}")
            sidecar = resolve_under(pool, row["sidecar"])
            labels, line_items = annotations(source, sidecar)
            if source == "sroie" and split != "test":
                development_companies.add(normalize_company(labels.get("company") or ""))
            if split != "test":
                continue
            if source == "sroie":
                selected_companies[row["id"]] = normalize_company(labels["company"])
            present = sorted(field for field in DATASETS[source] if labels.get(field))
            image = resolve_under(curated, row["curated_path"])
            with image.open("rb") as image_file:
                if hashlib.file_digest(image_file, "sha1").hexdigest() != row["sha1"]:
                    raise ValueError(f"image digest changed: {row['id']}")
            gold.append({
                "id": row["id"], "source": source, "split": split, "license": row["license"],
                "sha256": sha256(image), "annotation_sha256": sha256(sidecar),
                "fields_present": present, "line_items": line_items,
                "image": row["curated_path"], "annotations": row["sidecar"],
            })
            totals[source].update({"pages": 1, "critical_fields": len(present), "line_items": line_items})

    if not gold or set(totals) != DATASETS.keys():
        raise ValueError("receipt test split is missing")
    members = {}
    for item in gold:
        if item["source"] == "sroie":
            company = selected_companies[item["id"]]
            item["company_seen_in_development"] = company in development_companies
            totals["sroie"]["pages_with_company_unseen_by_name"] += bool(
                company and company not in development_companies
            )
        name = Path(item["image"]).name
        if name in members:
            raise ValueError(f"duplicate receipt name: {name}")
        members[name] = item
    gold_path = root / "gold-manifest.jsonl"
    with gold_path.open("w", encoding="utf-8") as out:
        for item in gold:
            out.write(json.dumps(item, sort_keys=True) + "\n")

    batch = root / "batch"

    def run(*command):
        return subprocess.check_output([binary, "batch", batch, *map(str, command)], timeout=300)

    # Each dataset has its own archive parent. Sidecars stay out of the
    # runtime input so no reference answer can become source evidence.
    for source in DATASETS:
        bundle = root / f"{source}-test.zip"
        with zipfile.ZipFile(bundle, "w", zipfile.ZIP_STORED) as output:
            for name, item in members.items():
                if item["source"] == source:
                    output.write(curated / item["image"], name)
        intake = json.loads(run("admit-zip", source, bundle, bundle.stat().st_size))
        assert intake["discovery_complete"], intake
        assert intake["census"]["verified_payloads"] == totals[source]["pages"], intake
        bundles[intake["parent"]] = (source, intake["archive_sha256"])
    seal = json.loads(run("seal"))
    assert seal["occurrences"] == len(gold) + len(bundles), seal
    verified = set()
    verified_roots = set()
    for partition in range(1, seal["partitions"] + 1):
        assert json.loads(run("work", partition))["status"] == "published"
        for row in map(json.loads, run("records", partition).splitlines()):
            record = row["record"]
            parent = row["global_parent"]
            if parent is None:
                occurrence = row["global_occurrence"]
                assert occurrence not in verified_roots
                assert record["source"]["sha256"] == bundles[occurrence][1]
                verified_roots.add(occurrence)
                continue
            name = record["name"]
            expected = members[name]
            assert name not in verified and expected["source"] == bundles[parent][0]
            assert record["source"]["sha256"] == expected["sha256"]
            assert record["disposition"] == "pending", record
            assert record["analysis"]["native_blocks"] == 0, record
            totals[expected["source"]]["native_pending"] += 1
            verified.add(name)
    assert verified == members.keys() and verified_roots == bundles.keys()
    published = json.loads(run("publish"))
    assert published["metrics"]["occurrences"] == seal["occurrences"]
    summary = {
        "datasets": dict(totals),
        "distinct_test_images": len(verified),
        "partitions": seal["partitions"],
        "native_grounded_critical_fields": 0,
        "provider_calls": 0,
        "seconds": round(time.monotonic() - started, 3),
        "input_manifest_sha256": sha256(manifest),
        "gold_manifest_sha256": sha256(gold_path),
        "binary_sha256": sha256(binary),
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
