#!/usr/bin/env python3
"""Measure whether bounded issuer-header rereads recover exact OCR evidence."""

import argparse
from collections import Counter, defaultdict
import hashlib
import json
from pathlib import Path
import re
import time

import cv2
import numpy as np

from ppocr_worker import open_engine, use_openvino_recognizer
from qualify_rotating_accuracy import read_inventory, sample, sha256
from qualify_hybrid_accuracy import normalized, sha256 as digest, write_json
from screen_doclayout_order import line_units


TRANSACTION = re.compile(
    r"^(?:(?:cash|tax)\s+)?(?:invoice|receipt|order)\s*(?:no\.?|number|[#:]|\d)"
    r"|^(?:date|tarikh|tanggal|cashier|juruwang)\s*(?:[:=]|\d)",
)


def header_bottom(page):
    _, height = page["size"]
    for line in page["lines"]:
        top = line["bounds"][1]
        if height * .10 < top < height * .45 and TRANSACTION.search(normalized(line["text"])):
            return min(height, top + max(4, height // 100))
    return max(1, height // 3)


def appears(expected, transcript):
    return bool(re.search(r"(?<!\w)" + re.escape(expected) + r"(?!\w)", transcript))


def run(args):
    cases = {ref["sha256"]: ref for ref in map(json.loads, (args.prior / "references.jsonl").read_bytes().splitlines())}
    inventory = read_inventory(args.inventory)
    inventory_hash = sha256(args.inventory)
    excluded = {
        row["sha1"] for number in (1, 2) for row in sample(inventory, inventory_hash, number)
    }
    engine = open_engine(args.models, options_override={"EngineConfig.onnxruntime.intra_op_num_threads": 2})
    use_openvino_recognizer(engine, args.models, 2)
    contrast = cv2.createCLAHE(clipLimit=2., tileGridSize=(8, 8)) if args.enhance else None
    args.output.mkdir(mode=0o700)
    summary = defaultdict(Counter)
    seen = set()
    rows = []
    with (args.output / "pages.jsonl").open("w") as evidence:
        for report in sorted(args.prior.glob("before-*/batch/shards/00000001/extractions/*/published/records.json")):
            for source in json.loads(report.read_bytes())["sources"]:
                key = source["source"]["sha256"]
                if key not in cases:
                    continue
                if key in seen:
                    raise ValueError("duplicate retained development source")
                seen.add(key)
                ref = cases[key]
                image_path = args.pool / "sroie/receipt" / Path(ref["name"]).name
                raw = image_path.read_bytes()
                if digest(raw) != key:
                    raise ValueError("development image changed")
                if hashlib.sha1(raw).hexdigest() in excluded:
                    continue
                [page] = [item for item in source["local_ocr"] if item["crop"] == [0, 0, *item["size"]]]
                frame = cv2.imdecode(np.frombuffer(raw, dtype=np.uint8), cv2.IMREAD_COLOR)
                if frame is None or list(reversed(frame.shape[:2])) != page["size"]:
                    raise ValueError("issuer crop must use the same receipt frame")
                crop_height = header_bottom(page)
                region = frame[:crop_height]
                # Concentrate the existing detector's input budget on the
                # issuer block instead of rescaling the full receipt.
                started = time.monotonic()
                if contrast is not None:
                    gray = cv2.cvtColor(region, cv2.COLOR_BGR2GRAY)
                    gray = contrast.apply(gray)
                    if gray.shape[1] < 900:
                        scale = min(2., 900 / gray.shape[1])
                        gray = cv2.resize(gray, None, fx=scale, fy=scale, interpolation=cv2.INTER_CUBIC)
                    region = cv2.cvtColor(gray, cv2.COLOR_GRAY2BGR)
                read = engine(region, return_word_box=True)
                crop_text = normalized(" ".join(text for text, _ in line_units(read)))
                elapsed = time.monotonic() - started
                baseline = normalized(" ".join(line["text"] for line in page["lines"]))
                row = {"sha256": key, "crop": [0, 0, page["size"][0], crop_height],
                       "elapsed_seconds": elapsed, "fields": {}}
                for name in ("company", "address"):
                    expected = normalized(ref["fields"][name])
                    old, new = appears(expected, baseline), appears(expected, crop_text)
                    row["fields"][name] = {"whole_page": old, "header": new}
                    summary[name].update({"labels": 1, "whole_page": old, "crop": new,
                                          "recovered": new and not old, "lost": old and not new})
                rows.append(row)
                evidence.write(json.dumps(row) + "\n")
                evidence.flush()
    if len(seen) != len(cases) or not rows:
        raise ValueError("development receipts did not reconcile with retained reports")
    seconds = [row["elapsed_seconds"] for row in rows]
    result = {
        "receipts": len(rows), "excluded_for_round_overlap": len(seen) - len(rows), "fields": summary,
        "enhanced": args.enhance,
        "mean_reread_seconds": sum(seconds) / len(seconds), "max_reread_seconds": max(seconds),
        "verified_fields": 0, "provider_calls": 0,
    }
    write_json(args.output / "summary.json", result)
    print(json.dumps(result, indent=2), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("prior", "inventory", "pool", "models", "output"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--enhance", action="store_true", help="reread with local contrast and bounded enlargement")
    run(parser.parse_args())
