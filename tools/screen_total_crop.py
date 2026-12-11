#!/usr/bin/env python3
"""Test a local positioned reread on receipt total crops selected from OCR."""

import argparse
from io import BytesIO
import json
from pathlib import Path
import re
import subprocess
import time
from urllib.request import ProxyHandler, build_opener

from PIL import Image

from ppocr_worker import open_engine
from qualify_hybrid_accuracy import normalized, scalar, write_json
from screen_doclayout_order import line_units
from screen_document_vision import infer, model_input, ready, spotted_lines, verify_file
from screen_neural_ocr import examples


TOTAL = re.compile(
    r"^(?:\d{1,2}\s+)?(?P<label>grand\s*total|total\s+(?:payable|bayar|harga)|"
    r"jumlah\s+bayar|amount\s+due|net\s+total|total)\b\s*[:=.]?\s*(?P<value>.*)$",
)


def labels(lines):
    found = []
    for text, box in lines:
        match = TOTAL.fullmatch(normalized(text))
        if not match:
            continue
        tail = match["value"]
        # Reject qualifiers such as total items, total tax and subtotal.
        if tail and scalar(tail, "total", "cord") is None:
            continue
        rank = 1 if match["label"] == "total" else 2
        found.append((rank, box, tail))
    best = max((rank for rank, _, _ in found), default=0)
    return [(box, tail) for rank, box, tail in found if rank == best]


def bind(lines):
    values = set()
    for (_, y0, x1, y1), inline in labels(lines):
        if inline:
            values.add(scalar(inline, "total", "cord"))
            continue
        height = y1 - y0
        for text, (left, top, _, bottom) in lines:
            overlap = min(bottom, y1) - max(top, y0)
            if left < x1 - height / 4 or overlap * 2 < min(height, bottom - top):
                continue
            value = scalar(text, "total", "cord")
            if value is not None:
                values.add(value)
    return values


def select_crop(lines, image):
    anchors = labels(lines)
    if not anchors:
        return None
    width, height = image.size
    top = min(box[1] for box, _ in anchors)
    bottom = max(box[3] for box, _ in anchors)
    pad = max(12, int(max(box[3] - box[1] for box, _ in anchors) * 1.5))
    left = min(box[0] for box, _ in anchors)
    box = (max(0, int(left) - pad), max(0, int(top) - pad), width, min(height, int(bottom) + pad + 1))
    if box[3] - box[1] > height / 3:
        return None
    with BytesIO() as output:
        image.crop(box).save(output, "PNG")
        return model_input(output.getvalue()), box


def result(values, expected):
    if not values:
        return "missing"
    if len(values) != 1:
        return "ambiguous"
    return "correct" if expected in values else "wrong"


def assess(engine, opener, endpoint, sample):
    _, path, pixels, digest, _ = sample
    truth = json.loads(json.loads(path.with_suffix(".json").read_bytes())["ground_truth"])
    expected = scalar(truth["gt_parse"].get("total", {}).get("total_price", ""), "total", "cord")
    observed = engine(pixels, return_word_box=True)
    lines = line_units(observed)
    baseline = result(bind(lines), expected) if expected is not None else None
    row = {"sha256": digest, "baseline": baseline, "reread": baseline, "local_calls": 0}
    # Select the crop from visible labels regardless of the baseline score.
    crop = select_crop(lines, Image.fromarray(observed.img[:, :, ::-1])) if observed.img is not None else None
    if crop is None:
        return row
    image, box = crop
    transcript, finish, tokens, elapsed = infer(opener, endpoint, image, "Spotting:", 768)
    position, malformed = spotted_lines(transcript)
    reread = []
    for line in position:
        xs, ys = zip(*line["quadrilateral_1000"])
        reread.append((line["text"], (min(xs), min(ys), max(xs), max(ys))))
    row.update({
        "reread": result(bind(reread), expected) if expected is not None and not malformed and finish == "stop" else None,
        "crop": box, "local_calls": 1, "seconds": elapsed, "tokens": tokens,
        "finish": finish, "malformed": malformed,
    })
    if expected is not None and row["reread"] is None:
        row["reread"] = "unresolved"
    return row


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("binary", "model", "projector", "ocr_models", "pool", "frozen", "output"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--model-sha256", required=True)
    parser.add_argument("--projector-sha256", required=True)
    args = parser.parse_args()
    args.output.mkdir(mode=0o700)
    model = verify_file(args.model, args.model_sha256)
    projector = verify_file(args.projector, args.projector_sha256)
    excluded = {json.loads(line)["sha256"] for line in args.frozen.read_bytes().splitlines()}
    engine = open_engine(args.ocr_models)
    opener = build_opener(ProxyHandler({}))
    endpoint = "http://127.0.0.1:18115"
    rows = []
    started = time.monotonic()
    with (args.output / "server.stderr").open("w") as log:
        with subprocess.Popen([
            args.binary, "--model", args.model, "--mmproj", args.projector, "--alias", "qualification",
            "--host", "127.0.0.1", "--port", "18115", "--threads", "3", "--threads-batch", "3",
            "--ctx-size", "4096", "--parallel", "1", "--special", "--no-warmup",
        ], stdin=subprocess.DEVNULL, stdout=log, stderr=log) as worker:
            try:
                ready(worker, opener, endpoint)
                with (args.output / "pages.jsonl").open("w") as output:
                    for sample in examples(args.pool, excluded):
                        if sample[0] != "cord":
                            continue
                        row = assess(engine, opener, endpoint, sample)
                        rows.append(row)
                        output.write(json.dumps(row) + "\n")
                        output.flush()
                        print(f"{len(rows)}/18 {'reread' if row['local_calls'] else 'no region'}", flush=True)
            finally:
                if worker.poll() is None:
                    worker.terminate()
                    try:
                        worker.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        worker.kill()
    assert len(rows) == 18
    calls = sum(row["local_calls"] for row in rows)
    summary = {
        "pages": len(rows), "labeled_totals": sum(row["baseline"] is not None for row in rows),
        "baseline_correct": sum(row["baseline"] == "correct" for row in rows),
        "reread_correct": sum(row["reread"] == "correct" for row in rows),
        "improved": sum(row["baseline"] != "correct" and row["reread"] == "correct" for row in rows),
        "regressed": sum(row["baseline"] == "correct" and row["reread"] != "correct" for row in rows),
        "local_calls": calls, "outside_provider_calls": 0,
        "mean_model_seconds": sum(row.get("seconds", 0) for row in rows) / calls if calls else None,
        "elapsed_seconds": time.monotonic() - started, "model_sha256": model, "projector_sha256": projector,
    }
    write_json(args.output / "summary.json", summary)
    print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
