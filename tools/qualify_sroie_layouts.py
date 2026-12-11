#!/usr/bin/env python3
"""Compare exact-hash and structural retrieval on SROIE annotation landmarks."""

import argparse
from collections import Counter, defaultdict
import csv
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile

from qualify_curated_receipts import normalize_company, resolve_under, sha256


# Fixed business labels only. Never enroll dates, amounts, merchant names, or
# other line values. Gold company names are used only as evaluation group IDs.
LABELS = frozenset("""
amount balance card cash cashier change credit customer date discount gst
invoice item items method nett number payment price qty quantity receipt
rounding sales subtotal tax tender terminal time total transaction vat
""".split())
THRESHOLDS = {"max_residual": 220, "max_mean_cost": 160, "min_margin": 60}


def landmarks(annotation):
    width = annotation["image_size"]["width"]
    height = annotation["image_size"]["height"]
    positions = defaultdict(list)
    for word, box in zip(annotation["words"], annotation["bboxes"], strict=True):
        label = word.casefold().strip(" \t:;.-#")
        if label not in LABELS:
            continue
        left, top, right, bottom = box
        if not (0 <= left < right <= width and 0 <= top < bottom <= height):
            continue
        x = (left + right) * 5000 // width
        y = (top + bottom) * 5000 // height
        positions[label].append({
            "label": label, "role": "label", "zone": min(3, y // 2500),
            "x": x, "y": y, "required": False,
        })
    return {label: anchors[0] for label, anchors in positions.items() if len(anchors) == 1}


def enroll(training):
    recipes = []
    by_hash = {}
    for merchant, images in sorted(training.items(), key=lambda item: (-len(item[1]), item[0])):
        if len(images) < 2:
            continue
        counts = Counter(label for _, anchors in images for label in anchors)
        stable = {label for label, count in counts.items() if count * 2 >= len(images)}
        candidates = [
            (-len(required), image, anchors, required)
            for image, anchors in images if len(required := anchors.keys() & stable) >= 3
        ]
        if not candidates:
            continue
        _, image, anchors, required = min(candidates, key=lambda row: row[:2])
        recipes.append({
            "id": merchant,
            "anchors": [
                {**anchor, "required": label in required} for label, anchor in anchors.items()
            ],
        })
        by_hash[image] = merchant
        if len(recipes) == 32:
            break
    return recipes, by_hash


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
    train = defaultdict(list)
    test = []
    proofs = []
    with manifest.open(encoding="utf-8", newline="") as file:
        for row in csv.DictReader(file, delimiter="\t"):
            if row["source"] != "sroie" or row["split"] not in ("train", "test"):
                continue
            assert row["ann_kind"] == "human_fields" and row["license"] == "cc-by-4.0"
            sidecar = resolve_under(pool, row["sidecar"])
            data = json.loads(sidecar.read_bytes())
            assert data["split"] == row["split"], row["id"]
            normalized = normalize_company(data["entities"].get("company") or "")
            identity = hashlib.sha256(normalized.encode()).hexdigest() if normalized else None
            anchors = landmarks(data)
            if row["split"] == "train":
                if identity:
                    train[identity].append((row["sha1"], anchors))
            else:
                test.append((row["sha1"], identity, anchors))
            proofs.append({
                "image_sha1": row["sha1"], "sidecar_sha256": sha256(sidecar), "split": row["split"],
            })
    recipes, enrolled = enroll(train)
    if not recipes:
        raise ValueError("no repeated training merchant had three stable label landmarks")
    recipe_ids = {recipe["id"] for recipe in recipes}
    records = []
    cohorts = defaultdict(Counter)
    anchors_by_hash = {digest: anchors for rows in train.values() for digest, anchors in rows}
    controls = [(digest, merchant, anchors_by_hash[digest]) for digest, merchant in enrolled.items()]
    with tempfile.TemporaryDirectory(prefix="layout-study-", dir=root) as workspace:
        with subprocess.Popen(
            [binary, "service-v1", workspace],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
        ) as service:
            for digest, merchant, anchors in controls + test:
                request = {
                    "version": 1, "operation": "match_template",
                    "observed": list(anchors.values()), "recipes": recipes, "thresholds": THRESHOLDS,
                }
                service.stdin.write(json.dumps(request, separators=(",", ":")) + "\n")
                service.stdin.flush()
                response = json.loads(service.stdout.readline())
                if "error" in response:
                    raise RuntimeError(response["error"])
                result = response["result"]
                assert result["fresh_values_required"], result
                name = (
                    "exact_training_control" if digest in enrolled
                    else "enrolled_merchant" if merchant in recipe_ids
                    else "merchant_not_enrolled"
                )
                count = cohorts[name]
                count["images"] += 1
                count["exact_hash_hits"] += digest in enrolled
                suggestion = result["suggested"]
                count["same_merchant"] += suggestion is not None and suggestion == merchant
                count["different_merchant"] += suggestion is not None and suggestion != merchant
                count["abstained"] += suggestion is None
                records.append({
                    "image_sha1": digest, "cohort": name, "anchors": len(anchors), **result,
                })
            service.stdin.close()
            if service.wait() != 0:
                raise RuntimeError("Doxray service exited unsuccessfully")
    (root / "inputs.json").write_text(json.dumps(proofs, indent=2) + "\n", encoding="utf-8")
    (root / "results.json").write_text(json.dumps(records, indent=2) + "\n", encoding="utf-8")
    summary = {
        "recipes": len(recipes), "test_images": len(test), "thresholds": THRESHOLDS,
        "cohorts": dict(cohorts), "reasons": dict(Counter(row["reason"] for row in records)),
        "manifest_sha256": sha256(manifest), "binary_sha256": sha256(binary),
        "input_inventory_sha256": sha256(root / "inputs.json"),
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
