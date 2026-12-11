#!/usr/bin/env python3
"""Compare FP32 and calibrated INT8 layout on identical positioned OCR lines."""

import argparse
from collections import Counter, defaultdict
import hashlib
import json
from pathlib import Path
from statistics import median
import sys
import time
import zipfile

import cv2
import numpy as np
import onnxruntime as ort
from rapidfuzz.distance.Levenshtein import distance

from ppocr_worker import (
    V6_TINY_MODELS, detect_layout, load_layout, open_tiny_engine, use_openvino_recognizer,
)
from qualify_curated_receipts import resolve_under, sha256
from qualify_hybrid_accuracy import normalized, write_json
from qualify_rotating_accuracy import gold, read_inventory
from screen_doclayout_order import layout_order, line_units


def measure(session, raster, lines):
    started = time.monotonic_ns()
    regions = detect_layout(session, raster)
    path = layout_order(lines, regions, geometry=True)
    elapsed = time.monotonic_ns() - started
    transcript = normalized(" ".join(lines[index][0] for index in path))
    return regions, transcript, elapsed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("volume", type=Path)
    parser.add_argument("ocr_home", type=Path)
    parser.add_argument("quantized", type=Path)
    parser.add_argument("selection", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    args.output.mkdir(mode=0o700, exist_ok=True)
    base = args.volume / "doxray-qualification/rotating-200k-real-v2"
    inventory = base / "real-input-inventory.tsv"
    config = json.loads(args.selection.read_bytes())
    metadata = json.loads((args.quantized / "calibration.json").read_bytes())
    tiny_weights = args.ocr_home / "models" / V6_TINY_MODELS["Rec"][0]
    quantized = args.quantized / "PP-DocLayoutV3-int8.onnx"
    picked = {key for cohort, keys in config["selected_groups"].items()
              if cohort in ("doclaynet", "docvqa", "rvl_cdip", "funsd") for key in keys}
    if (sha256(inventory) != config["inventory_sha256"] or sha256(quantized) != metadata["model_sha256"]
            or not picked or picked.intersection(metadata["calibration_sha1"])):
        raise ValueError("inputs or model are inconsistent with the independent development screen")
    rows = [row for row in read_inventory(inventory) if row["sha1"] in picked]
    if len(rows) != 32:
        raise ValueError("expected 32 development documents disjoint from calibration")
    sys.path.insert(0, str(args.ocr_home / "openvino_python"))
    engine = open_tiny_engine(args.ocr_home / "models",
                              {"EngineConfig.onnxruntime.intra_op_num_threads": 8})
    use_openvino_recognizer(engine, args.ocr_home / "models", 8, model_path=tiny_weights)
    fp32 = load_layout(args.ocr_home / "models/PP-DocLayoutV3.onnx", threads=8)
    options = ort.SessionOptions()
    options.intra_op_num_threads = 8
    options.inter_op_num_threads = 1
    int8 = ort.InferenceSession(str(quantized), options, providers=["CPUExecutionProvider"])
    sessions = {"fp32": fp32, "int8": int8}
    for session in sessions.values():
        detect_layout(session, np.full((800, 800, 3), 255, dtype=np.uint8))
    timings = defaultdict(list)
    edits = defaultdict(Counter)
    parity = Counter()
    archive = args.volume / "doxray-corpora-ext/doclaynet/DocLayNet_extra.zip"
    with zipfile.ZipFile(archive) as references, (args.output / "pages.jsonl").open("x") as log:
        for number, row in enumerate(rows):
            path = resolve_under(args.volume / "curated", row["curated_path"])
            source = path.read_bytes()
            if hashlib.sha1(source).hexdigest() != row["sha1"]:
                raise ValueError("development source changed")
            image = cv2.imdecode(np.frombuffer(source, dtype=np.uint8), cv2.IMREAD_COLOR)
            if image is None:
                raise ValueError("development raster could not be decoded")
            edge = max(image.shape[:2])
            if edge > 2000:
                image = cv2.resize(image, None, fx=2000 / edge, fy=2000 / edge,
                                   interpolation=cv2.INTER_AREA)
            result = engine(image, return_word_box=True)
            lines = line_units(result)
            sequence = ("fp32", "int8") if number % 2 == 0 else ("int8", "fp32")
            observed = {lane: measure(sessions[lane], image, lines) for lane in sequence}
            _, target, ref_sha = gold(args.volume, row, references)
            target = normalized(target)
            evidence = {"sha1": row["sha1"], "cohort": row["source"], "reference_sha256": ref_sha,
                        "exact_transcript_parity": observed["fp32"][1] == observed["int8"][1],
                        "labeled_chars": len(target)}
            parity[row["source"]] += evidence["exact_transcript_parity"]
            for lane, (regions, output, elapsed) in observed.items():
                error = distance(target, output) if target else None
                evidence[lane] = {"regions": len(regions), "layout_and_order_ns": elapsed, "edits": error}
                timings[lane].append(elapsed / 1e9)
                if error is not None:
                    edits[row["source"]].update({lane: error, "reference_chars": len(target) if lane == "int8" else 0})
            log.write(json.dumps(evidence) + "\n")
            log.flush()
    report = {"documents": len(rows), "quantized_sha256": metadata["model_sha256"],
              "stage_seconds": {lane: {"median": median(values), "max": max(values)}
                                for lane, values in timings.items()},
              "transcript_parity_by_cohort": parity, "transcript_edits": edits, "provider_calls": 0}
    write_json(args.output / "summary.json", report)
    print(json.dumps(report, indent=2), flush=True)


if __name__ == "__main__":
    main()
