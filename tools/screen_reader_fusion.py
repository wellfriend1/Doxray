#!/usr/bin/env python3
"""Upper-bound the gain from fusing two independent receipt readers."""

import argparse
import json
from pathlib import Path
import subprocess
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


def tesseract(path, binary, tessdata):
    reply = subprocess.run(
        [binary, str(path), "stdout", "-l", "eng", "--psm", "6", "--tessdata-dir", str(tessdata)],
        capture_output=True, timeout=60, check=True,
    )
    return normalized(reply.stdout.decode(errors="replace"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("references", type=Path)
    parser.add_argument("pool", type=Path)
    parser.add_argument("models", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--tesseract", type=Path, default=Path("/usr/bin/tesseract"))
    parser.add_argument("--tessdata", type=Path, default=Path("/usr/share/tesseract-ocr/5/tessdata"))
    parser.add_argument("--edge", type=int, default=2000)
    args = parser.parse_args()
    args.output.mkdir(mode=0o700)
    references = [json.loads(line) for line in args.references.read_bytes().splitlines()]
    engine = open_engine(args.models, options_override={
        "Global.max_side_len": args.edge, "EngineConfig.onnxruntime.intra_op_num_threads": 2,
    })
    totals = {"ppocr": 0, "tesseract": 0, "oracle": 0, "identical": 0}
    chars = 0
    seconds = {"ppocr": 0., "tesseract": 0.}
    with (args.output / "pages.jsonl").open("w") as evidence:
        for reference in references:
            path = args.pool / "sroie/receipt" / reference["name"]
            raw = path.read_bytes()
            if sha256(raw) != reference["sha256"]:
                raise ValueError(f"development receipt changed: {path.name}")
            frame = cv2.imdecode(np.frombuffer(raw, dtype=np.uint8), cv2.IMREAD_COLOR)
            target = normalized(reference["text"])
            start = time.monotonic()
            result = engine(resize_long_edge(frame, args.edge), return_word_box=True)
            ppocr = normalized(" ".join(word["text"] for word in positioned_words(result)))
            seconds["ppocr"] += time.monotonic() - start
            start = time.monotonic()
            other = tesseract(path, args.tesseract, args.tessdata)
            seconds["tesseract"] += time.monotonic() - start
            row = {
                "name": reference["name"], "sha256": reference["sha256"], "reference_chars": len(target),
                "ppocr_edits": distance(target, ppocr), "tesseract_edits": distance(target, other),
            }
            row["oracle_edits"] = min(row["ppocr_edits"], row["tesseract_edits"])
            chars += len(target)
            for name in ("ppocr", "tesseract", "oracle"):
                totals[name] += row[f"{name}_edits"]
            totals["identical"] += ppocr == other
            evidence.write(json.dumps(row) + "\n")
            evidence.flush()
    summary = {
        "receipts": len(references), "reference_chars": chars,
        "character_error_rate": {name: totals[name] / chars for name in ("ppocr", "tesseract", "oracle")},
        "identical_transcripts": totals["identical"],
        "mean_seconds": {name: value / len(references) for name, value in seconds.items()},
        "provider_calls": 0,
    }
    write_json(args.output / "summary.json", summary)
    print(json.dumps(summary, indent=2), flush=True)


if __name__ == "__main__":
    main()
