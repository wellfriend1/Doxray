#!/usr/bin/env python3
"""Screen local PP-OCR on receipt development pages, outside the frozen test set."""

import argparse
from collections import Counter
import csv
from functools import partial
import hashlib
import io
import json
import os
from pathlib import Path
import random
import subprocess
import tempfile
import time

from PIL import Image
from rapidfuzz.distance.Levenshtein import distance
from rapidocr import LangRec, ModelType

from ppocr_worker import open_engine
from qualify_hybrid_accuracy import normalized


def examples(pool, excluded_hashes):
    used = set(excluded_hashes)
    for corpus, suffix in (("cord", ".png"), ("sroie", ".jpg")):
        annotations = sorted((pool / corpus / "receipt").glob("*__train_*.json"))
        first = random.Random(239).sample(annotations, 18)
        wanted = set(first)
        accepted = 0
        for annotation in first + [path for path in annotations if path not in wanted]:
            image = annotation.with_suffix(suffix)
            content = image.read_bytes()
            source_hash = hashlib.sha256(content).hexdigest()
            if source_hash in used:
                print(f"Excluded overlapping image: {image.name}", flush=True)
                continue
            used.add(source_hash)
            reference = json.loads(annotation.read_bytes())
            if corpus == "cord":
                reference = json.loads(reference["ground_truth"])
                text = " ".join(word["text"] for line in reference["valid_line"] for word in line["words"])
            else:
                text = " ".join(reference["words"])
            yield corpus, image, content, source_hash, normalized(text)
            accepted += 1
            if accepted == 18:
                break
        if accepted != 18:
            raise ValueError(f"too few distinct development images for {corpus}")


def tesseract_lines(raster, corpus, psm):
    languages = "ind+eng" if corpus == "cord" else "eng+msa"
    with tempfile.NamedTemporaryFile(suffix=".pgm") as image:
        raster.convert("L").save(image, format="PPM")
        image.flush()
        result = subprocess.run(
            ["/usr/bin/tesseract", image.name, "stdout", "-l", languages, "--dpi", "300",
             "--psm", str(psm), "-c", "tessedit_load_sublangs=", "tsv"],
            text=True, capture_output=True, check=True, timeout=30,
            env=os.environ | {"OMP_THREAD_LIMIT": "1"},
        )
    return " ".join(word["text"] for word in csv.DictReader(result.stdout.splitlines(), delimiter="\t")
                    if word["level"] == "5" and word["text"])


def measure(recognize, method, corpus, image, content, source_hash, target):
    with Image.open(io.BytesIO(content)) as raster:
        width, height = raster.size
        if max(width, height) > 3600:
            raster.thumbnail((3600, 3600), Image.Resampling.LANCZOS)
        started = time.monotonic()
        read = normalized(recognize(content, raster, corpus))
        elapsed = time.monotonic() - started
    reference_words = target.split()
    read_words = read.split()
    word_matches = sum((Counter(reference_words) & Counter(read_words)).values())
    return {
        "corpus": corpus, "method": method, "name": image.name, "sha256": source_hash, "size": [width, height],
        "char_errors": distance(target, read), "chars": len(target),
        "reference_words": len(reference_words), "read_words": len(read_words),
        "matching_words": word_matches, "word_errors": distance(reference_words, read_words),
        "elapsed_seconds": elapsed,
    }


def summarize(rows):
    reference_words = sum(row["reference_words"] for row in rows)
    read_words = sum(row["read_words"] for row in rows)
    return {
        "pages": len(rows),
        "blank": sum(row["read_words"] == 0 for row in rows),
        "character_error_rate": sum(row["char_errors"] for row in rows) / sum(row["chars"] for row in rows),
        "word_error_rate": sum(row["word_errors"] for row in rows) / reference_words,
        "word_f1_ignoring_order": 2 * sum(row["matching_words"] for row in rows) / (reference_words + read_words),
        "mean_elapsed_seconds": sum(row["elapsed_seconds"] for row in rows) / len(rows),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("pool", type=Path)
    parser.add_argument("gold_manifest", type=Path)
    parser.add_argument("models", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--development-models", type=Path, help="compare higher-resolution and server variants")
    parser.add_argument("--method", help="run only this method on the same frozen development sample")
    args = parser.parse_args()
    args.output.mkdir(mode=0o700)
    with args.gold_manifest.open(encoding="utf-8") as manifest:
        excluded_hashes = {json.loads(line)["sha256"] for line in manifest}
    factories = {"ppocr_v5_latin": partial(open_engine, args.models)}
    tesseract_modes = {}
    if args.development_models:
        det = (args.development_models / "ch_PP-OCRv5_det_server.onnx",
               "0f8846b1d4bba223a2a2f9d9b44022fbc22cc019051a602b41a7fda9667e4cad")
        rec = (args.development_models / "en_PP-OCRv5_rec_mobile.onnx",
               "c3461add59bb4323ecba96a492ab75e06dda42467c9e3d0c18db5d1d21924be8")
        large = {"Global.max_side_len": 2800, "Det.limit_side_len": 960}
        server = large | {"Det.model_type": ModelType.SERVER}
        for label, options, models in (
            ("ppocr_v5_latin_large", large, {}),
            ("ppocr_v5_latin_server", server, {"Det": det}),
            ("ppocr_v5_english_server", server | {"Rec.lang_type": LangRec.EN}, {"Det": det, "Rec": rec}),
        ):
            factories[label] = partial(open_engine, args.models, options_override=options, model_override=models)
    else:
        tesseract_modes = {"tesseract_auto": 3, "tesseract_block": 6, "tesseract_sparse": 11}
    methods = list(factories) + list(tesseract_modes)
    if args.method:
        if args.method not in methods:
            parser.error(f"--method must be one of {', '.join(methods)}")
        methods = [args.method]
    samples = list(examples(args.pool, excluded_hashes))
    rows = []
    with (args.output / "pages.jsonl").open("w", encoding="utf-8") as output:
        for method in methods:
            if method in factories:
                engine = factories[method]()

                def recognize(content, _raster, _corpus):
                    return " ".join(engine(content).txts or ())
            else:
                def recognize(_content, raster, corpus):
                    return tesseract_lines(raster, corpus, tesseract_modes[method])

            for sample in samples:
                row = measure(recognize, method, *sample)
                rows.append(row)
                output.write(json.dumps(row) + "\n")
                output.flush()
            if method in factories:
                del engine
    summary = {
        f"{corpus}:{method}": summarize([row for row in rows if row["corpus"] == corpus and row["method"] == method])
        for corpus in ("cord", "sroie")
        for method in methods
    }
    (args.output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
