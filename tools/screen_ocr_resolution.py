#!/usr/bin/env python3
"""Measure OCR accuracy and latency against the recognizer's input resolution."""

import argparse
from collections import Counter, defaultdict
import json
from pathlib import Path
import time

import cv2
import numpy as np
from rapidfuzz.distance.Levenshtein import distance

from ppocr_worker import open_engine, positioned_words
from qualify_hybrid_accuracy import normalized, sha256, write_json


def resize_long_edge(frame, edge):
    long = max(frame.shape[:2])
    if long <= edge:
        return frame
    ratio = edge / long
    return cv2.resize(frame, None, fx=ratio, fy=ratio, interpolation=cv2.INTER_AREA)


def line_text(result):
    return normalized(" ".join(word["text"] for word in positioned_words(result)))


def appears(expected, transcript):
    return bool(expected) and expected in transcript


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("references", type=Path)
    parser.add_argument("pool", type=Path)
    parser.add_argument("models", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--edges", type=int, nargs="+", default=[2000, 2800, 3600])
    args = parser.parse_args()
    args.output.mkdir(mode=0o700)
    references = [json.loads(line) for line in args.references.read_bytes().splitlines()]
    engines = {
        edge: open_engine(args.models, options_override={"Global.max_side_len": edge,
                                                         "EngineConfig.onnxruntime.intra_op_num_threads": 2})
        for edge in args.edges
    }
    totals = {edge: Counter() for edge in args.edges}
    fields = {edge: defaultdict(Counter) for edge in args.edges}
    with (args.output / "pages.jsonl").open("w") as evidence:
        processed = 0
        for reference in references:
            path = args.pool / "sroie/receipt" / reference["name"]
            raw = path.read_bytes()
            if sha256(raw) != reference["sha256"]:
                raise ValueError(f"development receipt changed: {path.name}")
            frame = cv2.imdecode(np.frombuffer(raw, dtype=np.uint8), cv2.IMREAD_COLOR)
            if frame is None:
                raise ValueError(f"development receipt could not be decoded: {path.name}")
            target = normalized(reference["text"])
            expected_fields = {name: normalized(str(reference["fields"][name]))
                               for name in ("company", "address", "date", "total")}
            row = {"name": reference["name"], "sha256": reference["sha256"], "reference_chars": len(target),
                   "source_pixels": [int(frame.shape[1]), int(frame.shape[0])], "edges": {}}
            for edge in args.edges:
                start = time.monotonic()
                result = engines[edge](resize_long_edge(frame, edge), return_word_box=True)
                elapsed = time.monotonic() - start
                observed = line_text(result)
                totals[edge]["references"] += 1
                totals[edge]["reference_chars"] += len(target)
                totals[edge]["errors"] += distance(target, observed)
                totals[edge]["seconds"] += elapsed
                for name, expected in expected_fields.items():
                    fields[edge][name]["labels"] += 1
                    fields[edge][name]["exact_text"] += appears(expected, observed)
                row["edges"][str(edge)] = {"seconds": elapsed, "errors": distance(target, observed),
                                           "chars": len(observed)}
                evidence.write(json.dumps(row) + "\n")
                evidence.flush()
            processed += 1
            print(f"{processed} {path.name}", flush=True)
    summary = {
        "receipts": len(references),
        "edges": {str(edge): {
            "character_error_rate": counts["errors"] / counts["reference_chars"],
            "mean_seconds": counts["seconds"] / counts["references"],
            "fields": {name: dict(values) for name, values in fields[edge].items()},
        } for edge, counts in totals.items()},
    }
    write_json(args.output / "summary.json", summary)
    print(json.dumps(summary, indent=2), flush=True)


if __name__ == "__main__":
    main()
