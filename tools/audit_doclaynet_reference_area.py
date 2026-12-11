#!/usr/bin/env python3
"""Measure what fraction of raster OCR falls inside DocLayNet's reference text cells."""

import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile
import xml.etree.ElementTree as ET
import zipfile

from rapidfuzz.distance.Levenshtein import distance

from qualify_curated_receipts import resolve_under, sha256
from qualify_hybrid_accuracy import normalized, write_json
from qualify_rotating_accuracy import process, request_for, warm_worker


def pdf_image_boxes(pdf, meta, output):
    with tempfile.TemporaryDirectory(dir=output) as stage:
        path = Path(stage)
        (path / "source.pdf").write_bytes(pdf)
        xml = subprocess.check_output(
            ["/usr/bin/pdftohtml", "-xml", "-zoom", "1", "-q", "-stdout", "source.pdf"],
            cwd=path, timeout=20,
        )
    [page] = ET.fromstring(xml).findall("page")
    width, height = float(page.attrib["width"]), float(page.attrib["height"])
    aspect = (width / height) / (meta["original_width"] / meta["original_height"])
    if not .98 <= aspect <= 1.02:
        raise ValueError("paired PDF page has a different aspect ratio than the reference metadata")
    sx, sy = meta["coco_width"] / width, meta["coco_height"] / height
    boxes = []
    for image in page.findall("image"):
        left, top, image_width, image_height = (float(image.attrib[key])
                                               for key in ("left", "top", "width", "height"))
        boxes.append((left * sx, top * sy, (left + image_width) * sx, (top + image_height) * sy))
    return boxes


def overlap_area(word, box):
    left, top, right, bottom = word
    x0, y0, x1, y1 = box
    return max(0, min(right, x1) - max(left, x0)) * max(0, min(bottom, y1) - max(top, y0))


def word_measure(receipt, cells, meta, image_boxes=None):
    width, height = receipt["size"]
    columns = meta["coco_width"]
    rows = meta["coco_height"]
    boxes = [(x, y, x + w, y + h) for x, y, w, h in (cell["bbox"] for cell in cells)]
    assigned = [[] for _ in boxes]
    outside = 0
    outside_in_image = 0
    for line in receipt["lines"]:
        encoded = line["text"].encode()
        for word in line["words"]:
            left, top, right, bottom = [value * scale for value, scale in
                                       zip(word["bounds"], (columns / width, rows / height,
                                                            columns / width, rows / height), strict=True)]
            word_area = (right - left) * (bottom - top)
            value = normalized(encoded[word["start"]:word["end"]].decode())
            bounds = (left, top, right, bottom)
            overlaps = [overlap_area(bounds, box) for box in boxes]
            if word_area > 0 and overlaps and max(overlaps) >= word_area * .5:
                assigned[max(range(len(boxes)), key=overlaps.__getitem__)].append(value)
            else:
                outside += len(value)
                if image_boxes and word_area > 0 and any(
                    overlap_area(bounds, box) >= word_area * .5 for box in image_boxes
                ):
                    outside_in_image += len(value)
    reference = normalized(" ".join(cell["text"] for cell in cells))
    in_cells = normalized(" ".join(word for cell in assigned for word in cell))
    result = {
        "reference_chars": len(reference),
        "recognized_chars_outside_cells_without_spaces": outside,
        "recognized_chars_inside_cells_without_spaces": sum(len(word) for cell in assigned for word in cell),
        "cells_with_ocr": sum(bool(cell) for cell in assigned),
        "reference_cells": len(cells),
        "cell_area_diagnostic_edits": distance(reference, in_cells),
    }
    if image_boxes is not None:
        result["embedded_image_objects"] = len(image_boxes)
        result["outside_cell_chars_overlapping_an_image"] = outside_in_image
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("volume", type=Path)
    parser.add_argument("selection", type=Path, help="completed residual-screen configuration with frozen IDs")
    parser.add_argument("output", type=Path)
    parser.add_argument("--embedded-images", action="store_true",
                        help="use original PDF image positions only for the post-publication coverage audit")
    args = parser.parse_args()
    args.output.mkdir(mode=0o700, exist_ok=True)
    selected = set(json.loads(args.selection.read_bytes())["selected_groups"]["worst_transcripts"])
    round_path = args.volume / "doxray-qualification/rotating-200k-real-v2/round-000004"
    sample = [row for raw in (round_path / "sample.jsonl").read_bytes().splitlines()
              if (row := json.loads(raw))["sha1"] in selected]
    if len(sample) != 12 or any(row["source"] != "doclaynet" for row in sample):
        raise ValueError("expected the 12 frozen hardest DocLayNet development pages")
    totals = Counter()
    assets = args.volume / "doxray-corpora-ext/doclaynet/DocLayNet_extra.zip"
    with (zipfile.ZipFile(assets) as labels, warm_worker(args.output),
          (args.output / "pages.jsonl").open("x") as out):
        for row in sample:
            source = resolve_under(args.volume / "curated", row["curated_path"])
            with source.open("rb") as stream:
                if hashlib.file_digest(stream, "sha1").hexdigest() != row["sha1"]:
                    raise ValueError("curated source changed")
            result = {"id": row["id"], "sha1": row["sha1"]}
            extracted = process(args.binary, args.output, source, sha256(source), request_for("doclaynet"), result)
            pages = [receipt for receipt in extracted.get("local_ocr", [])
                     if receipt["crop"] == [0, 0, *receipt["size"]]]
            if len(pages) != 1:
                raise ValueError("expected one whole-page raster receipt")
            member = row["id"].removeprefix("doclaynet__")
            ref = labels.read(f"JSON/{member}.json")
            linked = json.loads(ref)
            cells = [cell for cell in linked["cells"] if normalized(cell.get("text", ""))]
            image_boxes = None
            if args.embedded_images:
                pdf = labels.read(f"PDF/{member}.pdf")
                image_boxes = pdf_image_boxes(pdf, linked["metadata"], args.output)
                result["paired_pdf_sha256"] = hashlib.sha256(pdf).hexdigest()
            # The reference cells participate only in this audit after the
            # complete normal run; they never filter runtime OCR or gate scores.
            diagnostic = word_measure(pages[0], cells, linked["metadata"], image_boxes)
            totals.update(diagnostic)
            result.update(diagnostic, reference_sha256=hashlib.sha256(ref).hexdigest())
            out.write(json.dumps(result) + "\n")
    report = {"pages": len(sample), "totals": totals, "provider_calls": 0}
    write_json(args.output / "summary.json", report)
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
