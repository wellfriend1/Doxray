#!/usr/bin/env python3
"""Calibrate an experimental INT8 layout model on disjoint, unlabeled pixels."""

import argparse
import hashlib
import json
from pathlib import Path

import cv2
import numpy as np
from onnxruntime.quantization import CalibrationDataReader, QuantFormat, QuantType, quantize_static

from ppocr_worker import LAYOUT_SHA256, layout_inputs
from qualify_rotating_accuracy import read_inventory, sample


FILE_LIMIT = 40 * 1024 * 1024


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


class CalibrationPages(CalibrationDataReader):
    def __init__(self, volume, rows):
        self.root = (volume / "curated").resolve(strict=True)
        self.rows = iter(rows)

    def get_next(self):
        row = next(self.rows, None)
        if row is None:
            return None
        path = (self.root / row["curated_path"]).resolve(strict=True)
        if not path.is_relative_to(self.root) or path.stat().st_size > FILE_LIMIT:
            raise ValueError("calibration raster is out of scope")
        raw = path.read_bytes()
        if hashlib.sha1(raw).hexdigest() != row["sha1"]:
            raise ValueError("calibration source no longer matches the rotating inventory")
        image = cv2.imdecode(np.frombuffer(raw, dtype=np.uint8), cv2.IMREAD_COLOR)
        if image is None:
            raise ValueError("calibration raster could not be decoded")
        return layout_inputs(image)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("model", type=Path)
    parser.add_argument("volume", type=Path)
    parser.add_argument("selection", type=Path, help="selection of paired development inputs to exclude")
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    if sha256(args.model) != LAYOUT_SHA256:
        raise ValueError("expected the pinned PP-DocLayoutV3 model")
    rotating = args.volume / "doxray-qualification/rotating-200k-real-v2"
    inventory = rotating / "real-input-inventory.tsv"
    config = json.loads(args.selection.read_bytes())
    fingerprint = sha256(inventory)
    if fingerprint != config["inventory_sha256"]:
        raise ValueError("calibration inventory differs from development inventory")
    excluded = {digest for group in config["selected_groups"].values() for digest in group}
    for manifest in rotating.glob("round-??????/sample.jsonl"):
        with manifest.open() as stream:
            excluded.update(json.loads(line)["sha1"] for line in stream)
    rows = read_inventory(inventory)
    reserved = len(list(rotating.glob("round-??????/summary.json"))) + 1
    excluded.update(row["sha1"] for row in sample(rows, fingerprint, reserved))
    eligible = (row for row in rows if row["source"] == "doclaynet" and row["sha1"] not in excluded)
    chosen = sorted(eligible, key=lambda row: hashlib.sha256(
        f"int8-layout-calibration-v1:{row['sha1']}".encode(),
    ).digest())[:24]
    if len(chosen) != 24:
        raise ValueError("not enough disjoint local calibration pages")
    args.output.mkdir(mode=0o700)
    cv2.setNumThreads(1)
    model = args.output / "PP-DocLayoutV3-int8.onnx"
    quantize_static(args.model, model, CalibrationPages(args.volume, chosen),
                    quant_format=QuantFormat.QDQ, activation_type=QuantType.QUInt8,
                    weight_type=QuantType.QInt8, per_channel=True, op_types_to_quantize=["Conv"])
    report = {"source_model_sha256": LAYOUT_SHA256, "model_sha256": sha256(model),
              "calibration_sha1": [row["sha1"] for row in chosen], "provider_calls": 0}
    (args.output / "calibration.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps({**report, "calibration_sha1": len(chosen)}, indent=2), flush=True)


if __name__ == "__main__":
    main()
