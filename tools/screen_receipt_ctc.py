#!/usr/bin/env python3
"""Screen amount alternatives from the OCR model's existing CTC tensor."""

import argparse
from collections import Counter
from decimal import Decimal
import hashlib
import json
from pathlib import Path
import re
import sys
import time
import zipfile

import cv2
import numpy as np

from ppocr_worker import bounds, open_engine, use_openvino_recognizer
from qualify_curated_receipts import resolve_under
from qualify_hybrid_accuracy import scalar, write_json
from qualify_rotating_accuracy import gold
from screen_hybrid_blueprint import select


AMOUNT = re.compile(r"(?i)^(?P<currency>RM|MYR|IDR|RP\.?)?\s*(?P<number>-?\d+(?:[,.]\d+)*)$")
LABELS = (
    ("subtotal", re.compile(r"(?i)^sub[- ]?total\b")),
    ("tax", re.compile(r"(?i)^(?:gst|sst|vat|sales tax|tax)\b")),
    ("discount", re.compile(r"(?i)^(?:discount|potongan)\b")),
    ("total", re.compile(r"(?i)^(?:grand\s+total|total\s+(?:due|bayar|belanja|amount)|amount\s+due|net\s+payable|total)\b")),
)


def amount(text):
    matched = AMOUNT.fullmatch(text.strip())
    if matched is None:
        return None
    number = matched["number"]
    unit = (matched["currency"] or "").upper().rstrip(".")
    unit = {"RM": "MYR", "RP": "IDR"}.get(unit, unit)
    if "," in number and "." in number:
        return None
    mark = "," if "," in number else "."
    if mark in number:
        whole, *groups = number.split(mark)
        if unit == "IDR" and all(len(group) == 3 for group in groups):
            number = whole + "".join(groups)
        elif len(groups) == 1 and len(groups[0]) == 2:
            number = whole + "." + groups[0]
        else:
            return None
    return Decimal(number), unit


def label(text):
    for name, pattern in LABELS:
        if found := pattern.match(text):
            return name, text[found.end():].lstrip(" :：=")
    return None, text


def greedy_text(path, alphabet):
    keep = np.r_[True, path[1:] != path[:-1]] & (path != 0)
    return "".join(alphabet[index] for index in path[keep])


def digit_variants(probability, alphabet, baseline):
    """Rank one-digit CTC path alternatives without another model call."""
    if probability.ndim != 2 or probability.shape[1] != len(alphabet) or len(probability) > 384:
        return []
    if not np.isfinite(probability).all() or probability.min() < 0 or probability.max() > 1.0001:
        return []
    path = probability.argmax(axis=1)
    if greedy_text(path, alphabet) != baseline:
        return []
    digit_ids = np.array([index for index, token in enumerate(alphabet)
                          if len(token) == 1 and token in "0123456789"])
    if len(digit_ids) == 0:
        return []
    boundaries = np.r_[0, np.flatnonzero(path[1:] != path[:-1]) + 1, len(path)]
    variants = {}
    for start, end in zip(boundaries[:-1], boundaries[1:], strict=True):
        token = int(path[start])
        if token not in digit_ids or end - start > 24:
            continue
        scores = np.log(np.clip(probability[start:end, digit_ids], 1e-9, 1.0)).sum(axis=0)
        original = scores[np.flatnonzero(digit_ids == token)[0]]
        for index in np.argsort(-scores)[:3]:
            alternate = digit_ids[index]
            gap = float(original - scores[index])
            if alternate == token or gap > 6.0:
                continue
            hypothesis = path.copy()
            hypothesis[start:end] = alternate
            text = greedy_text(hypothesis, alphabet)
            if len(text) != len(baseline):
                continue
            edits = [(old, new) for old, new in zip(baseline, text, strict=True) if old != new]
            if len(edits) == 1 and all(char in "0123456789" for char in edits[0]):
                variants[text] = min(variants.get(text, float("inf")), gap)
    return sorted(variants, key=lambda text: (variants[text], text))[:3]


class Alternatives:
    def __init__(self, decoder):
        self.decoder = decoder
        self.by_text = {}

    def __call__(self, predictions, *args, **kwargs):
        result = self.decoder(predictions, *args, **kwargs)
        strings, _ = result
        for index, (raw, _) in enumerate(strings):
            name, tail = label(raw.strip())
            if name not in (None, "total") or amount(tail) is None:
                continue
            if raw in self.by_text:
                self.by_text[raw] = []
            else:
                self.by_text[raw] = digit_variants(predictions[index], self.decoder.character, raw)
        return result


def bound_fields(result):
    if not len(result):
        return {}
    h, w = result.img.shape[:2]
    lines = [(raw, bounds(quad, w, h)) for raw, quad in zip(result.txts, result.boxes, strict=True)]
    fields = {}
    for raw, position in lines:
        name, tail = label(raw.strip())
        if name is None:
            continue
        fields.setdefault(name, set())
        if parsed := amount(tail):
            fields[name].add((raw, parsed))
        elif not tail:
            [_, top, right, bottom] = position
            for peer, [left, other_top, _, other_bottom] in lines:
                overlap = min(bottom, other_bottom) - max(top, other_top)
                if (0 <= left - right <= (bottom - top) * 24
                        and overlap * 2 >= min(bottom - top, other_bottom - other_top)
                        and (parsed := amount(peer))):
                    fields[name].add((peer, parsed))
    return {name: next(iter(values)) if len(values) == 1 else None for name, values in fields.items()}


def read_candidate(engine, alternatives, image):
    alternatives.by_text.clear()
    result = engine(image, return_word_box=False)
    fields = bound_fields(result)
    total = fields.get("total")
    if total is None:
        return None, None, [], False
    raw, baseline = total
    options = [value for text in alternatives.by_text.get(raw, ())
               if (value := amount(label(text.strip())[1])) is not None]
    subtotal, tax, discount = (fields.get(field) for field in ("subtotal", "tax", "discount"))
    if (subtotal is None or tax is None and discount is None
            or any(name in fields and fields[name] is None for name in ("tax", "discount"))):
        return baseline[0], baseline[0], [value for value, _ in options], False
    operands = [pair[1] for pair in (subtotal, tax, discount) if pair is not None]
    if any(unit != baseline[1] for _, unit in operands):
        return baseline[0], baseline[0], [value for value, _ in options], False
    expected = subtotal[1][0] + (tax[1][0] if tax else 0) - (discount[1][0] if discount else 0)
    selected = expected if (expected, baseline[1]) in options else baseline[0]
    return baseline[0], selected, [value for value, _ in options], True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("volume", type=Path)
    parser.add_argument("engine", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    models = args.engine / "models"
    sys.path.insert(0, str(args.engine / "openvino_python"))
    engine = open_engine(models, options_override={"EngineConfig.onnxruntime.intra_op_num_threads": 8})
    use_openvino_recognizer(engine, models, 8)
    alternatives = Alternatives(engine.text_rec.postprocess_op)
    engine.text_rec.postprocess_op = alternatives
    root = args.volume / "doxray-qualification/rotating-200k-real-v2"
    rows, groups = select(root / "round-000004")
    receipts = set(groups["failed_receipts"])
    args.output.mkdir(mode=0o700, exist_ok=True)
    by_cohort = {}
    with (zipfile.ZipFile(args.volume / "doxray-corpora-ext/doclaynet/DocLayNet_extra.zip") as labels,
          (args.output / "pages.jsonl").open("x") as stream):
        for row in rows:
            if row["sha1"] not in receipts:
                continue
            source = resolve_under(args.volume / "curated", row["curated_path"])
            content = source.read_bytes()
            if hashlib.sha1(content).hexdigest() != row["sha1"]:
                raise ValueError("curated bytes changed")
            image = cv2.imdecode(np.frombuffer(content, np.uint8), cv2.IMREAD_COLOR)
            if image is None:
                raise ValueError("receipt could not be decoded")
            start = time.monotonic()
            before, after, candidates, equation = read_candidate(engine, alternatives, image)
            elapsed = time.monotonic() - start
            # Labels enter only here, after both candidate outputs are fixed.
            fields, _, digest = gold(args.volume, row, labels)
            target = scalar(str(fields["total"]), "total", row["source"])
            flags = {
                "documents": 1, "bound_total": before is not None,
                "correct_baseline": target is not None and target == before,
                "correct_selected": target is not None and target == after,
                "correct_alternative": target is not None and target in candidates,
                "equation_available": equation, "changed": before != after,
            }
            by_cohort.setdefault(row["source"], Counter()).update(flags)
            stream.write(json.dumps({"id": row["id"], "reference_sha256": digest,
                                     "reader_seconds": elapsed, **flags}) + "\n")
            stream.flush()
    report = {"cohorts": by_cohort, "provider_calls": 0, "stage": "component screen; no publication or verification"}
    write_json(args.output / "summary.json", report)
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
