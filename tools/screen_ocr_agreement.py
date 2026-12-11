#!/usr/bin/env python3
"""Measure independent crop OCR agreement on development receipt candidates."""

import argparse
from collections import Counter, defaultdict
import json
import os
from pathlib import Path
import subprocess
import tempfile

from PIL import Image, ImageOps
from rapidfuzz.distance.Levenshtein import distance

from qualify_hybrid_accuracy import normalized, sha256, write_json


def crop_for_citation(field, receipts):
    citation = field["evidence"]
    kind = citation["kind"]
    if kind not in {"local_ocr", "local_ocr_span"}:
        return None
    receipt = receipts[citation["receipt_id"]]
    spans = citation["parts"] if kind == "local_ocr_span" else [citation]
    boxes = []
    for span in spans:
        line = receipt["lines"][span["line"]]
        assert sha256(line["text"].encode()) == span["text_sha256"]
        words = [word["bounds"] for word in line["words"]
                 if word["start"] < span["end"] and span["start"] < word["end"]]
        if not words:
            return None
        boxes.extend(words)
    left = min(box[0] for box in boxes)
    top = min(box[1] for box in boxes)
    right = max(box[2] for box in boxes)
    bottom = max(box[3] for box in boxes)
    pad = max(2, min(box[3] - box[1] for box in boxes) // 6)
    width, height = receipt["size"]
    return [
        max(0, left - pad), max(0, top - pad), min(width, right + pad), min(height, bottom + pad),
    ], len(spans), (width, height)


def read_crop(image, box, spans, data_directory):
    with tempfile.NamedTemporaryFile(suffix=".png") as crop:
        region = image.crop(box).convert("L")
        scale = max(1, min(3, 90 * spans // max(1, region.height)))
        if scale > 1:
            region = region.resize((region.width * scale, region.height * scale), Image.Resampling.LANCZOS)
        region.save(crop)
        crop.flush()
        result = subprocess.run(
            ["/usr/bin/tesseract", crop.name, "stdout", "--tessdata-dir", data_directory,
             "-l", "eng+msa", "--psm", "7" if spans == 1 else "6", "--dpi", "300",
             "-c", "tessedit_load_sublangs="],
            text=True, capture_output=True, timeout=20, check=True, env=os.environ | {"OMP_THREAD_LIMIT": "1"},
        )
    return normalized(result.stdout)


def compare_page(source, pool, excluded, data_directory):
    source_hash = source["source"]["sha256"]
    if source_hash in excluded:
        raise ValueError("development input overlaps the frozen test set")
    image_path = pool / Path(source["name"]).name
    original = image_path.read_bytes()
    assert sha256(original) == source_hash
    label = json.loads(image_path.with_suffix(".json").read_bytes())["entities"]
    receipts = {receipt["id"]: receipt for receipt in source["local_ocr"]}
    with Image.open(image_path) as raw:
        page = ImageOps.exif_transpose(raw)
        for name in ("company", "address"):
            values = [record["fields"][name] for record in source["records"] if name in record["fields"]]
            if len(values) != 1:
                yield {"sha256": source_hash, "field": name, "candidate": "unresolved"}
                continue
            field = values[0]
            candidate = normalized(field["value"])
            correct = candidate == normalized(label[name])
            region = crop_for_citation(field, receipts)
            if region is None:
                yield {"sha256": source_hash, "field": name, "candidate": "unsupported_citation"}
                continue
            box, spans, size = region
            assert page.size == size
            read = read_crop(page, box, spans, data_directory)
            edits = distance(candidate, read)
            digits_equal = "".join(filter(str.isdigit, candidate)) == "".join(filter(str.isdigit, read))
            yield {
                "sha256": source_hash, "field": name, "candidate": "correct" if correct else "wrong",
                "crop_ocr_nonempty": bool(read), "exact_agreement": candidate == read,
                "one_edit_with_same_digits": bool(read) and digits_equal and edits <= 1,
                "edits_between_reads": edits,
            }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("records", type=Path)
    parser.add_argument("pool", type=Path)
    parser.add_argument("frozen_references", type=Path)
    parser.add_argument("tessdata", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    args.output.mkdir(mode=0o700)
    excluded = {json.loads(line)["sha256"] for line in args.frozen_references.read_bytes().splitlines()}
    report = json.loads(args.records.read_bytes())
    rows = [row for source in report["sources"] for row in compare_page(source, args.pool, excluded, args.tessdata)]
    counts = defaultdict(Counter)
    for row in rows:
        field_counts = counts[row["field"]]
        candidate = row["candidate"]
        field_counts[candidate] += 1
        if candidate in {"correct", "wrong"}:
            field_counts[f"{candidate}_exact_agreement"] += int(row["exact_agreement"])
            field_counts[f"{candidate}_within_one_edit_same_digits"] += int(row["one_edit_with_same_digits"])
    assert len(rows) == 2 * len(report["sources"]) == 36
    (args.output / "fields.jsonl").write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
    summary = {
        "source_pages": len(report["sources"]), "provider_calls": 0, "field_counts": counts,
        "tesseract_packs": {path.name: sha256(path.read_bytes()) for path in sorted(args.tessdata.glob("*.traineddata"))},
    }
    write_json(args.output / "summary.json", summary)
    print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
