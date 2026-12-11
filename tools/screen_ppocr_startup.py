#!/usr/bin/env python3
"""Measure reusable OCR model sessions on existing DocLayNet development images."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from itertools import islice
import json
from pathlib import Path
import subprocess
import sys
import time
import zipfile

import cv2
import numpy as np

from ppocr_worker import detect_layout, load_layout, open_engine, positioned_words
from qualify_hybrid_accuracy import write_json
from screen_doclayout_order import development_pages


def raster(payload):
    image = cv2.imdecode(np.frombuffer(payload, np.uint8), cv2.IMREAD_COLOR)
    if image is None:
        raise ValueError("development image could not be decoded")
    edge = max(image.shape[:2])
    if edge > 3600:
        ratio = 3600 / edge
        image = cv2.resize(image, None, fx=ratio, fy=ratio, interpolation=cv2.INTER_AREA)
    return cv2.imencode(".ppm", image)[1].tobytes()


def warm_read(engine, layout, content, executor):
    pending_layout = None
    if executor:
        image = cv2.imdecode(np.frombuffer(content, np.uint8), cv2.IMREAD_COLOR)
        pending_layout = executor.submit(detect_layout, layout, image)
    result = engine(content, return_word_box=True)
    words = positioned_words(result)
    if pending_layout is not None:
        detections = pending_layout.result()
        if words and not np.array_equal(image, result.img):
            raise ValueError("parallel layout did not use the same image as recognition")
    else:
        detections = detect_layout(layout, result.img) if words else []
    return {"words": words, "regions": [
        {"bbox": list(row[2:6]), "score": row[1]} for row in detections if words
    ]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("installed_worker", "corpus", "frozen", "output"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--warm-threads", type=int, default=1, choices=(1, 2))
    parser.add_argument("--parallel-layout", action="store_true", help="run layout and OCR on separate single-threaded lanes")
    args = parser.parse_args()
    if args.parallel_layout and args.warm_threads != 1:
        parser.error("--parallel-layout uses one inference thread for each reader")
    args.output.mkdir(mode=0o700)
    layout_path = args.installed_worker.parent / "models/PP-DocLayoutV3.onnx"
    model_path = layout_path.parent
    started = time.monotonic()
    engine = open_engine(model_path, options_override={
        "EngineConfig.onnxruntime.intra_op_num_threads": args.warm_threads,
    })
    layout = load_layout(layout_path, threads=args.warm_threads)
    startup = time.monotonic() - started
    frozen = [json.loads(line) for line in args.frozen.read_bytes().splitlines()]
    rows = []
    with (ThreadPoolExecutor(max_workers=1) as executor,
          zipfile.ZipFile(args.corpus / "DocLayNet_core.zip") as images,
          zipfile.ZipFile(args.corpus / "DocLayNet_extra.zip") as references,
          (args.output / "pages.jsonl").open("w") as evidence):
        start = 12 if args.parallel_layout else 0
        selected = islice(development_pages(images, references, frozen), start, start + 12)
        for index, (name, image, digest, _, _) in enumerate(selected):
            content = raster(image)
            clock = time.monotonic()
            cold = json.loads(subprocess.check_output(
                [sys.executable, "-I", args.installed_worker, layout_path], input=content, timeout=45,
            ))
            cold_seconds = time.monotonic() - clock
            clock = time.monotonic()
            warm = warm_read(engine, layout, content, executor if args.parallel_layout else None)
            warm_seconds = time.monotonic() - clock
            row = {"name": name, "sha256": digest, "cold_seconds": cold_seconds, "warm_seconds": warm_seconds,
                   "first_warm_read": index == 0, "identical_positioned_reply": cold == warm,
                   "identical_recognized_words": [
                       (word["line_id"], word["text"]) for word in cold["words"]
                   ] == [(word["line_id"], word["text"]) for word in warm["words"]]}
            evidence.write(json.dumps(row) + "\n")
            evidence.flush()
            rows.append(row)
    if len(rows) != 12:
        raise ValueError("development screen did not contain 12 pages")
    summary = {
        "pages": len(rows), "model_setup_seconds": startup, "warm_threads": args.warm_threads,
        "parallel_layout": args.parallel_layout,
        "cold_mean_seconds": sum(row["cold_seconds"] for row in rows) / len(rows),
        "warm_mean_seconds": sum(row["warm_seconds"] for row in rows) / len(rows),
        "cold_max_seconds": max(row["cold_seconds"] for row in rows),
        "warm_max_seconds": max(row["warm_seconds"] for row in rows),
        "identical_positioned_replies": sum(row["identical_positioned_reply"] for row in rows),
        "identical_recognized_words": sum(row["identical_recognized_words"] for row in rows),
        "warm_pages_under_three_seconds": sum(row["warm_seconds"] < 3 for row in rows),
    }
    write_json(args.output / "summary.json", summary)
    print(json.dumps(summary, indent=2), flush=True)


if __name__ == "__main__":
    main()
