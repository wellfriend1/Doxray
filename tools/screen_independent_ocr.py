#!/usr/bin/env python3
"""Compare an independent word-based reader with the current Tiny reader."""

import argparse
import hashlib
from itertools import islice
import json
from pathlib import Path
import time
import zipfile

import cv2
import numpy as np
from onnxruntime import SessionOptions
from onnxtr.models import fast_tiny, ocr_predictor, parseq
from onnxtr.models.engine import EngineConfig

from ppocr_worker import V6_TINY_MODELS, detect_layout, load_layout, open_tiny_engine, use_openvino_recognizer
from qualify_hybrid_accuracy import write_json
from screen_doclayout_order import PARSEQ_SHA256, development_pages, line_units, measure_geometry


FAST_TINY_SHA256 = "2886777913e837ea3a5ab79f7fb9fd5db5897fc6560f21d16a4f54c64fc0b357"


def load_word_reader(detector, recognizer, threads):
    options = SessionOptions()
    options.intra_op_num_threads = threads
    options.inter_op_num_threads = 1
    config = EngineConfig(providers=["CPUExecutionProvider"], session_options=options)
    detection = fast_tiny(model_path=str(detector), engine_cfg=config, assume_straight_pages=True)
    recognition = parseq(model_path=str(recognizer), engine_cfg=config)
    return ocr_predictor(detection, recognition, assume_straight_pages=True, export_as_straight_boxes=True,
                         reco_bs=16)


def read_lines(reader, image):
    height, width = image.shape[:2]
    document = reader([cv2.cvtColor(image, cv2.COLOR_BGR2RGB)])
    lines = []
    for block in document.pages[0].blocks:
        for line in block.lines:
            text = " ".join(word.value for word in line.words if word.value.strip())
            if text:
                (left, top), (right, bottom) = line.geometry
                lines.append((text, (left * width, top * height, right * width, bottom * height)))
    return lines


def score_reader(lines, regions, reference, reader_seconds, layout_seconds):
    result = measure_geometry(lines, regions, reference, baseline_edits=0)
    del result["baseline_edits"]
    result["seconds"] += reader_seconds + layout_seconds
    return result


def report_lane(rows, lane, reference_chars):
    observations = [row[lane] for row in rows]
    return {
        "character_error_rate": sum(item["edits"] for item in observations) / reference_chars,
        "character_error_lower_bound": sum(item["minimum_edits_at_fixed_character_counts"]
                                           for item in observations) / reference_chars,
        "pages_under_three_seconds": sum(item["seconds"] < 3 for item in observations),
        "mean_seconds": sum(item["seconds"] for item in observations) / len(observations),
        "max_seconds": max(item["seconds"] for item in observations),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("corpus", "exclusion_manifest", "excluded_sha1", "tiny_models", "layout_model",
                 "detector", "recognizer", "output"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--threads", type=int, choices=(1, 2, 4, 6, 8), default=8)
    args = parser.parse_args()
    excluded = set(args.excluded_sha1.read_text().splitlines())
    frozen = [json.loads(line) for line in args.exclusion_manifest.read_bytes().splitlines()]
    hashes = {}
    for name in ("detector", "recognizer"):
        with getattr(args, name).open("rb") as model:
            hashes[name] = hashlib.file_digest(model, "sha256").hexdigest()
    if hashes != {"detector": FAST_TINY_SHA256, "recognizer": PARSEQ_SHA256}:
        raise ValueError("Expected the pinned FAST Tiny and INT8 PARSeq exports")
    args.output.mkdir(mode=0o700)
    independent = load_word_reader(args.detector, args.recognizer, args.threads)
    tiny = open_tiny_engine(args.tiny_models, {"EngineConfig.onnxruntime.intra_op_num_threads": args.threads})
    use_openvino_recognizer(tiny, args.tiny_models, args.threads,
                            model_path=args.tiny_models / V6_TINY_MODELS["Rec"][0])
    layout = load_layout(args.layout_model, threads=args.threads)
    rows = []
    with (zipfile.ZipFile(args.corpus / "DocLayNet_core.zip") as images,
          zipfile.ZipFile(args.corpus / "DocLayNet_extra.zip") as labels,
          (args.output / "pages.jsonl").open("w") as evidence):
        selected = islice(development_pages(images, labels, frozen, excluded), 36)
        for name, data, digest, reference_digest, reference in selected:
            start = time.monotonic()
            image = cv2.imdecode(np.frombuffer(data, dtype=np.uint8), cv2.IMREAD_COLOR)
            if image is None:
                raise ValueError(f"Could not decode {name}")
            decode_seconds = time.monotonic() - start
            start = time.monotonic()
            regions = detect_layout(layout, image)
            layout_seconds = time.monotonic() - start
            start = time.monotonic()
            baseline_lines = line_units(tiny(image, return_word_box=True))
            baseline_seconds = time.monotonic() - start
            start = time.monotonic()
            alternative_lines = read_lines(independent, image)
            alternative_seconds = time.monotonic() - start
            common_seconds = decode_seconds + layout_seconds
            row = {
                "name": name, "source_sha256": digest, "reference_sha256": reference_digest,
                "reference_chars": len(reference),
                "tiny": score_reader(baseline_lines, regions, reference, baseline_seconds, common_seconds),
                "independent": score_reader(alternative_lines, regions, reference, alternative_seconds, common_seconds),
            }
            rows.append(row)
            evidence.write(json.dumps(row) + "\n")
            evidence.flush()
    if len(rows) != 36:
        raise ValueError("Expected 36 real development pages")
    chars = sum(row["reference_chars"] for row in rows)
    summary = {
        "development_pages": len(rows),
        "excluded_benchmark_digests": len(excluded),
        "model_hashes": hashes,
        "provider_calls": 0,
        "tiny": report_lane(rows, "tiny", chars),
        "independent": report_lane(rows, "independent", chars),
        "pages_improved": sum(row["independent"]["edits"] < row["tiny"]["edits"] for row in rows),
        "pages_regressed": sum(row["independent"]["edits"] > row["tiny"]["edits"] for row in rows),
    }
    write_json(args.output / "summary.json", summary)
    print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
