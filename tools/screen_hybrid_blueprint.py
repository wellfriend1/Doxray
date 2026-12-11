#!/usr/bin/env python3
"""Compare the CPU hybrid candidate with its control on the frozen Round 4 failure set."""

import argparse
from collections import Counter
from contextlib import contextmanager, nullcontext
from hashlib import sha256 as sha256_bytes
from itertools import batched
import json
import os
from pathlib import Path
import time
import zipfile

from qualify_rotating_accuracy import (
    assess, gold, read_inventory, sample, score, sha256, warm_worker, write_json,
)


def observations(path):
    return [json.loads(line) for line in path.read_bytes().splitlines()]


def select(round_path, *, ablate=False):
    manifest = observations(round_path / "sample.jsonl")
    observed = observations(round_path / "pages.jsonl")
    if len(manifest) != 2000 or [row["sha1"] for row in manifest] != [row["sha1"] for row in observed]:
        raise ValueError("Round 4 manifest and observations do not reconcile")
    receipts = [row for row in observed if row["verified_fields"]
                and any(value != "correct" for value in row["verified_fields"].values())]
    if len(receipts) != 30:
        raise ValueError("expected the 30 labeled Round 4 receipt failures")
    transcripts = sorted(
        (row for row in observed if row["reference_chars"] and (not ablate or row["cohort"] == "doclaynet")),
        key=lambda row: (-row["char_errors"] / row["reference_chars"], row["sha1"]),
    )[:12 if ablate else 50]
    slow = [row for row in observed if row["timing"] == "at_or_over_limit"]
    groups = {
        "failed_receipts": [row["sha1"] for row in receipts],
        "worst_transcripts": [row["sha1"] for row in transcripts],
        "funsd_coverage": [row["sha1"] for row in observed
                           if row["cohort"] == "funsd" and row["reference_chars"]],
        "slow_documents": [row["sha1"] for row in slow],
    }
    selected = {key for digests in groups.values() for key in digests}
    return [row for row in manifest if row["sha1"] in selected], groups


def select_stratified(rows, excluded):
    sources = ("doclaynet", "funsd", "sroie", "cord", "docvqa", "rvl_cdip")
    eligible = {source: [] for source in sources}
    for row in rows:
        if row["source"] in eligible and row["sha1"] not in excluded:
            eligible[row["source"]].append(row)
    chosen = []
    groups = {}
    for source, group in eligible.items():
        picks = sorted(group, key=lambda row: sha256_bytes(f"compact-head-v1:{row['sha1']}".encode()).digest())[:8]
        if len(picks) != 8:
            raise ValueError(f"need eight disjoint development documents for {source}")
        chosen.extend(picks)
        groups[source] = [row["sha1"] for row in picks]
    return chosen, groups


def summary(rows):
    timing = sorted(row["native_to_publication_ns"] / 1e9 for row in rows if "native_to_publication_ns" in row)
    result = score(rows)
    comparisons = [row["candidate_fields"] for row in rows if row["candidate_fields"]]
    return {
        "documents": len(rows),
        "processing_errors": sum("processing_error" in row for row in rows),
        "timing": result["timing"],
        "p95_seconds": timing[(95 * len(timing) + 99) // 100 - 1] if timing else None,
        "max_seconds": timing[-1] if timing else None,
        "character_error_by_cohort": result["character_error_by_cohort"],
        "exact_transcripts": sum(row["exact_transcript"] is True for row in rows),
        "candidate_fields": Counter(status for record in comparisons for status in record.values()),
        "complete_correct_candidates": sum(all(status == "correct" for status in record.values())
                                           for record in comparisons),
        "receipts_without_verified_correct_required_fields": result["receipts_without_verified_correct_required_fields"],
        "hashes_reconciled": sum(len(row.get("export_hashes", {})) for row in rows),
        "provider_calls": 0,
    }


@contextmanager
def reader_environment(mode, tessdata, compact_head_home):
    keys = ("DOXRAY_PPOCR_HYBRID", "DOXRAY_PPOCR_HOME", "DOXRAY_TESSDATA",
             "DOXRAY_TESSERACT_COMPACT", "DOXRAY_EXPORT_PARALLEL", "DOXRAY_QUALIFY_COMBINED",
             "DOXRAY_PPOCR_COMPACT_HEAD")
    previous = {key: os.environ.get(key) for key in keys}
    try:
        if mode in ("tesseract", "tesseract-compact"):
            os.environ.pop("DOXRAY_PPOCR_HOME", None)
            os.environ["DOXRAY_TESSDATA"] = str(tessdata)
            os.environ["DOXRAY_TESSERACT_COMPACT"] = "1" if mode == "tesseract-compact" else "0"
        else:
            os.environ["DOXRAY_PPOCR_HYBRID"] = {"control": "0", "hybrid": "1",
                                                "exports": "0", "combined": "0",
                                                "compact-head": "0"}.get(mode, mode)
        if mode == "compact-head":
            os.environ["DOXRAY_PPOCR_HOME"] = str(compact_head_home)
            os.environ["DOXRAY_PPOCR_COMPACT_HEAD"] = "1"
        os.environ["DOXRAY_EXPORT_PARALLEL"] = "1" if mode == "exports" else "0"
        os.environ["DOXRAY_QUALIFY_COMBINED"] = "1" if mode == "combined" else "0"
        yield
    finally:
        for key, value in previous.items():
            if value is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = value


def run_pass(args, mode, selected, references):
    folder = args.output / mode
    folder.mkdir(exist_ok=True)
    log = folder / "pages.jsonl"
    prior = observations(log) if log.exists() else []
    if [row["sha1"] for row in prior] != [row["sha1"] for row in selected[:len(prior)]]:
        raise ValueError("cannot resume a different failure set")
    with reader_environment(mode, args.best_tesseract, args.compact_head_home), log.open("a") as stream:
        for group in batched(zip(selected[len(prior):], references[len(prior):], strict=True), 32):
            with (nullcontext() if mode.startswith("tesseract") else warm_worker(folder)):
                for row, reference in group:
                    observation = assess(args, folder, row, reference)
                    # Preserve successful evidence and stop on infrastructure errors so
                    # a healthy worker can resume the remaining sample.
                    if observation.get("processing_error"):
                        write_json(folder / "last-error.json", observation)
                        raise RuntimeError(f"{mode}: {observation['processing_error']}")
                    stream.write(json.dumps(observation) + "\n")
                    stream.flush()
                    prior.append(observation)
    return summary(prior)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("volume", type=Path)
    parser.add_argument("rotating", type=Path)
    parser.add_argument("output", type=Path)
    screen = parser.add_mutually_exclusive_group()
    screen.add_argument("--ablate", action="store_true",
                        help="compare independent image, layout and receipt lanes on a smaller fixed subset")
    screen.add_argument("--residual", action="store_true",
                        help="screen detector-independent missing-line recovery on the smaller fixed subset")
    screen.add_argument("--issuer", action="store_true",
                        help="screen the issuer-header geometry fallback on labeled SROIE receipts")
    screen.add_argument("--best-tesseract", type=Path, metavar="TESSDATA",
                        help="compare best-pack adaptive Tesseract as primary OCR against PP-OCR")
    screen.add_argument("--compact-tesseract", type=Path, metavar="TESSDATA",
                        help="compare one native-scale best-pack Tesseract read against PP-OCR")
    screen.add_argument("--parallel-exports", action="store_true",
                        help="compare two bounded export lanes with serial publication")
    screen.add_argument("--combined-command", action="store_true",
                        help="compare a single native/extraction process with separate CLI processes")
    screen.add_argument("--compact-head-home", type=Path, metavar="OCR_HOME",
                        help="compare the compact Tiny CTC head on disjoint development inputs")
    screen.add_argument("--line-contrast", action="store_true",
                        help="screen crop-local contrast before recognition, with unchanged detection")
    screen.add_argument("--ctc-beam", action="store_true",
                        help="compare an opt-in CTC prefix beam on a bounded number of weak lines")
    screen.add_argument("--parallel-layout", action="store_true",
                        help="split the Tiny OCR and layout CPU budget and overlap both reads")
    args = parser.parse_args()
    args.output.mkdir(mode=0o700, exist_ok=True)
    started = time.monotonic()
    cgroup = next(line[3:] for line in Path("/proc/self/cgroup").read_text().splitlines() if line.startswith("0::"))
    controls = Path("/sys/fs/cgroup") / cgroup.lstrip("/")
    if ((controls / "cpu.max").read_text().strip() != "800000 100000"
            or (controls / "memory.max").read_text().strip() != str(26 * 1024**3)):
        raise ValueError("the screen requires the 8-vCPU / 26-GiB qualification cgroup")
    args.controls = controls
    args.document_resources = args.line_contrast or args.ctc_beam or args.parallel_layout
    inventory = args.rotating / "real-input-inventory.tsv"
    inventory_hash = sha256(inventory)
    inventory_rows = read_inventory(inventory)
    reserved = {row["sha1"] for row in sample(inventory_rows, inventory_hash, 5)}
    compact = bool(args.compact_tesseract)
    args.best_tesseract = args.best_tesseract or args.compact_tesseract
    stratified = bool(args.compact_head_home or args.line_contrast or args.ctc_beam or args.parallel_layout)
    if stratified:
        excluded = reserved | {row["sha1"] for path in args.rotating.glob("round-??????/sample.jsonl")
                               for row in observations(path)}
        selected, groups = select_stratified(inventory_rows, excluded)
    else:
        selected, groups = select(args.rotating / "round-000004",
                                  ablate=(args.ablate or args.residual or args.issuer
                                          or args.best_tesseract is not None or args.parallel_exports
                                          or args.combined_command))
    if args.issuer:
        selected = [row for row in selected if row["source"] == "sroie"]
        groups = {"issuer_receipts": [row["sha1"] for row in selected]}
    if reserved.intersection(row["sha1"] for row in selected):
        raise ValueError("development screen overlaps reserved Round 5")
    home = Path(os.environ["DOXRAY_PPOCR_HOME"])
    if args.ablate:
        phases = ("control", "layout", "receipt", "image")
    elif args.residual:
        phases = ("control", "residual")
    elif args.issuer:
        phases = ("control", "issuer")
    elif args.parallel_exports:
        phases = ("control", "exports")
    elif args.combined_command:
        phases = ("control", "combined")
    elif args.compact_head_home:
        args.compact_head_home = args.compact_head_home.resolve(strict=True)
        phases = ("control", "compact-head")
    elif args.line_contrast:
        phases = ("control", "line-contrast")
    elif args.ctc_beam:
        phases = ("control", "ctc-beam")
    elif args.parallel_layout:
        phases = ("control", "parallel-layout")
    elif args.best_tesseract:
        args.best_tesseract = args.best_tesseract.resolve(strict=True)
        phases = ("control", "tesseract-compact" if compact else "tesseract")
    else:
        phases = ("control", "hybrid")
    identity = {
        "binary_sha256": sha256(args.binary),
        "worker_sha256": sha256(home / "ppocr_worker.py"),
        "inventory_sha256": inventory_hash,
        "ocr_environment": {key: value for key, value in os.environ.items() if key.startswith("DOXRAY_PPOCR_")},
        "selected_groups": groups,
        "phases": list(phases),
    }
    if args.best_tesseract:
        identity["tesseract_binary_sha256"] = sha256(Path("/usr/bin/tesseract"))
        identity["tesseract_language_sha256"] = {
            code: sha256(args.best_tesseract / f"{code}.traineddata") for code in ("eng", "ind", "msa")
        }
    if args.compact_head_home:
        identity["compact_head_sha256"] = sha256(args.compact_head_home / "models/PP-OCRv6_rec_tiny.onnx")
        identity["compact_head_worker_sha256"] = sha256(args.compact_head_home / "ppocr_worker.py")
        identity["control_head_sha256"] = sha256(home / "models/PP-OCRv6_rec_tiny.onnx")
    configuration = args.output / "configuration.json"
    if configuration.exists() and json.loads(configuration.read_bytes()) != identity:
        raise ValueError("screen configuration changed")
    write_json(configuration, identity)
    with zipfile.ZipFile(args.volume / "doxray-corpora-ext/doclaynet/DocLayNet_extra.zip") as labels:
        references = [gold(args.volume, row, labels) for row in selected]
    results = {phase: run_pass(args, phase, selected, references) for phase in phases}
    write_json(args.output / "summary.json", {
        **identity,
        **results,
        "section": ("paired stratified screen outside rotating rounds" if stratified
                    else "paired Round 4 failure-set screen"),
        "session_seconds": time.monotonic() - started,
        "memory_peak_bytes": int((controls / "memory.peak").read_text()),
        "cpu_stat": (controls / "cpu.stat").read_text().splitlines(),
    })
    print(json.dumps(results, indent=2), flush=True)


if __name__ == "__main__":
    main()
