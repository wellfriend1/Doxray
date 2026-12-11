#!/usr/bin/env python3
"""Score Doxray OCR and receipt extraction on 1,000 existing labeled pages."""

import argparse
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
from decimal import Decimal
import hashlib
import json
import math
import os
from pathlib import Path
import random
import re
import subprocess
import time
import unicodedata
import zipfile

from langdetect import DetectorFactory, LangDetectException, detect_langs
from rapidfuzz.distance.Levenshtein import distance


FORMATS = [
    "json", "jsonl", "md", "txt", "csv", "tsv", "pdf", "docx", "xlsx",
    "html", "parquet", "document_zip", "zip",
]
ROUTES = {
    "en": "eng", "de": "deu", "fr": "fra", "it": "ita", "es": "spa",
    "pt": "por", "nl": "nld", "pl": "pol",
}
RECEIPT_FIELDS = {
    "total": ("Total", "money", ["Grand Total", "Amount Due", "Total Amount", "Jumlah", "Total Belanja", "Total Bayar"]),
    "company": ("Company", "text", ["Merchant", "Business Name", "Supplier"]),
    "date": ("Date", "date", ["Transaction Date", "Tarikh", "Tanggal"]),
    "address": ("Address", "text", ["Alamat", "Merchant Address"]),
}


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def write_json(path, value):
    path.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def normalized(value):
    return " ".join(unicodedata.normalize("NFKC", value).casefold().split())


def scalar(value, field, corpus):
    value = normalized(value)
    if field == "date":
        for pattern in ("%d/%m/%Y", "%d/%m/%y", "%d-%m-%Y", "%d-%m-%y",
                        "%d %b %y", "%d %b %Y", "%d %B %Y", "%Y-%m-%d"):
            try:
                return datetime.strptime(value, pattern).date().isoformat()
            except ValueError:
                continue
    if field != "total":
        return value
    match = re.fullmatch(r"(?:rm|myr|rp\.?|idr|\$)?\s*(-?[\d.,]+)\s*(?:rm|myr|rp\.?|idr|\$)?", value)
    if not match:
        return None
    amount = match[1]
    if corpus == "cord":
        separator = max(amount.rfind("."), amount.rfind(","))
        whole = re.sub(r"[.,]", "", amount)
        if separator >= 0 and 1 <= len(amount) - separator - 1 <= 2:
            whole = re.sub(r"[.,]", "", amount[:separator]) + "." + amount[separator+1:]
        amount = whole
    else:
        amount = amount.replace(",", "")
    try:
        return Decimal(amount)
    except ArithmeticError:
        return None


def receipt_pages(volume):
    root = volume / "doxray-qualification/curated-receipts-v1"
    archives = {
        "sroie": zipfile.ZipFile(root / "sroie-test.zip"),
        "cord": zipfile.ZipFile(root / "cord-test.zip"),
    }
    try:
        for line in (root / "gold-manifest.jsonl").read_text().splitlines():
            entry = json.loads(line)
            corpus = entry["source"]
            name = Path(entry["image"]).name
            content = archives[corpus].read(name)
            annotation_bytes = (volume / "pool" / entry["annotations"]).read_bytes()
            if sha256(content) != entry["sha256"] or sha256(annotation_bytes) != entry["annotation_sha256"]:
                raise ValueError(f"receipt or gold hash changed: {name}")
            data = json.loads(annotation_bytes)
            if corpus == "sroie":
                fields = {key: data["entities"][key] for key in entry["fields_present"]}
                text = " ".join(data["words"])
                languages = ["eng", "msa"]
            else:
                data = data["ground_truth"]
                data = json.loads(data) if isinstance(data, str) else data
                total = data["gt_parse"].get("total", {}).get("total_price")
                fields = {"total": total} if total else {}
                text = " ".join(word["text"] for line in data["valid_line"] for word in line["words"])
                languages = ["ind", "eng"]
            yield name, content, {
                "name": name, "corpus": corpus, "languages": languages, "fields": fields,
                "text": text, "sha256": entry["sha256"], "reference_sha256": entry["annotation_sha256"],
            }
    finally:
        for archive in archives.values():
            archive.close()


def doclaynet_pages(volume, limit):
    root = volume / "doxray-corpora-ext/doclaynet"
    DetectorFactory.seed = 0
    # Balanced stipends when a language occurs in the frozen test split.
    # Fill any shortfall with English so the denominator stays fixed.
    quotas = dict.fromkeys(ROUTES.values(), 35)
    quotas["eng"] = limit - 35 * (len(ROUTES) - 1)
    counts = Counter()
    extra_english = []
    emitted = 0
    with zipfile.ZipFile(root / "DocLayNet_core.zip") as images, \
         zipfile.ZipFile(root / "DocLayNet_extra.zip") as references:
        catalog = json.loads(images.read("COCO/test.json"))["images"]
        names = sorted({Path(row["file_name"]).name for row in catalog})
        seed = random.Random(2317)
        seed.shuffle(names)
        for name in names[:4500]:
            raw = references.read(f"JSON/{Path(name).stem}.json")
            data = json.loads(raw)
            text = " ".join(cell["text"] for cell in data["cells"] if cell.get("text"))
            if len(normalized(text)) < 180:
                continue
            try:
                lang = detect_langs(text[:2400])[0]
            except LangDetectException:
                continue
            route = ROUTES.get(lang.lang)
            if not route or lang.prob < .95:
                continue
            gold = {
                "name": name, "corpus": "doclaynet", "languages": [route], "fields": {},
                "text": text, "reference_sha256": sha256(raw),
                "reference_language_confidence": round(lang.prob, 4),
            }
            if counts[route] >= quotas[route]:
                if route == "eng" and len(extra_english) < limit:
                    extra_english.append(gold)
                continue
            content = images.read(f"PNG/{name}")
            gold["sha256"] = sha256(content)
            yield name, content, gold
            counts[route] += 1
            emitted += 1
            if emitted == limit:
                return
        for gold in extra_english[:limit - emitted]:
            name = gold["name"]
            content = images.read(f"PNG/{name}")
            gold["sha256"] = sha256(content)
            yield name, content, gold
            emitted += 1
        if emitted != limit:
            raise ValueError(f"only {emitted} eligible DocLayNet pages in the frozen search range")


def prepare(volume, root, baseline):
    gold = []
    staged = defaultdict(list)
    input_root = (baseline or root) / "inputs"
    if baseline:
        with (baseline / "gold.jsonl").open(encoding="utf-8") as reference:
            gold = [json.loads(line) for line in reference]
    else:
        input_root.mkdir()
        def freeze(pages):
            for name, content, reference in pages:
                (input_root / name).write_bytes(content)
                gold.append(reference)
        freeze(receipt_pages(volume))
        freeze(doclaynet_pages(volume, 1000 - len(gold)))
    if len(gold) != 1000 or len({entry["sha256"] for entry in gold}) != 1000:
        raise ValueError("expected exactly 1,000 distinct labeled pages")
    for reference in gold:
        name = reference["name"]
        if Path(name).name != name:
            raise ValueError(f"invalid page name in frozen manifest: {name}")
        path = input_root / name
        if baseline and sha256(path.read_bytes()) != reference["sha256"]:
            raise ValueError(f"frozen source changed: {name}")
        staged[(reference["corpus"], tuple(reference["languages"]))].append((path, reference))
    with (root / "gold.jsonl").open("w", encoding="utf-8") as output:
        for entry in gold:
            output.write(json.dumps(entry, ensure_ascii=False) + "\n")
    groups = []
    for (corpus, languages), entries in sorted(staged.items()):
        for start in range(0, len(entries), 32):
            label = f"{corpus}-{'-'.join(languages)}-{start // 32 + 1:02}"
            groups.append((label, corpus, languages, entries[start:start + 32]))
    return groups, input_root


def cord_reference_regions(volume):
    manifest = volume / "doxray-qualification/curated-receipts-v1/gold-manifest.jsonl"
    regions = {}
    with manifest.open(encoding="utf-8") as stream:
        for line in stream:
            entry = json.loads(line)
            if entry["source"] != "cord":
                continue
            data = (volume / "pool" / entry["annotations"]).read_bytes()
            if sha256(data) != entry["annotation_sha256"]:
                raise ValueError(f"frozen CORD reference changed: {entry['annotations']}")
            ground = json.loads(data)["ground_truth"]
            ground = json.loads(ground) if isinstance(ground, str) else ground
            dimensions = ground["meta"]["image_size"]
            words = []
            for group in ground["valid_line"]:
                for word in group["words"]:
                    text = normalized(word["text"])
                    if not text:
                        continue
                    points = word["quad"]
                    xs = [points[f"x{corner}"] for corner in range(1, 5)]
                    ys = [points[f"y{corner}"] for corner in range(1, 5)]
                    words.append((text, (min(xs), min(ys), max(xs), max(ys))))
            regions[entry["sha256"]] = {
                "reference_sha256": entry["annotation_sha256"],
                "size": [dimensions["width"], dimensions["height"]],
                "words": words,
            }
    return regions


def score_annotated_cord(page, annotation):
    """Score positioned words inside annotated regions; report uncovered output separately."""
    gold = annotation["words"]
    observed = [[] for _ in gold]
    unassigned = 0
    if page:
        if page["size"] != annotation["size"]:
            raise ValueError("CORD annotation dimensions do not match the retained OCR frame")
        for line in page["lines"]:
            encoded = line["text"].encode()
            for word in line["words"]:
                left, top, right, bottom = word["bounds"]
                area = (right - left) * (bottom - top)
                if area <= 0:
                    raise ValueError("empty retained OCR word box")
                best_area, best_index = 0, None
                for index, (_, box) in enumerate(gold):
                    x0, y0, x1, y1 = box
                    overlap = max(0, min(right, x1) - max(left, x0)) * max(0, min(bottom, y1) - max(top, y0))
                    if overlap > best_area:
                        best_area, best_index = overlap, index
                if best_index is None or 2 * best_area < area:
                    unassigned += 1
                    continue
                text = normalized(encoded[word["start"]:word["end"]].decode())
                observed[best_index].append((top, left, text))
    errors = 0
    missing = 0
    for (text, _), words in zip(gold, observed):
        read = " ".join(value for _, _, value in sorted(words, key=lambda word: (word[1], word[0])))
        errors += distance(text, read)
        missing += not read
    return {
        "char_errors": errors, "reference_chars": sum(len(text) for text, _ in gold),
        "annotated_words": len(gold), "empty_regions": missing, "unassigned_ocr_words": unassigned,
    }


def field_outcomes(reference, source):
    ambiguous = {finding.removeprefix("ambiguous_positioned_field:")
                 for finding in source["findings"] if finding.startswith("ambiguous_positioned_field:")}
    outcomes = {}
    for field, expected in reference["fields"].items():
        candidates = [scalar(record["fields"][field]["value"], field, reference["corpus"])
                      for record in source["records"] if field in record["fields"]]
        expected = scalar(str(expected), field, reference["corpus"])
        if expected is None:
            raise ValueError(f"unsupported reference format for {reference['name']} / {field}")
        alternatives = set(candidates)
        if field in ambiguous or len(alternatives) > 1:
            outcomes[field] = "ambiguous"
        elif not candidates:
            outcomes[field] = "missing"
        elif expected in alternatives:
            outcomes[field] = "correct"
        else:
            outcomes[field] = "wrong"
    return outcomes


def compare(reference, source, cord_regions):
    receipts = source.get("local_ocr", [])
    pages = [receipt for receipt in receipts if receipt["crop"] == [0, 0, *receipt["size"]]]
    if len(pages) > 1 or (pages and pages[0]["page"] != 1):
        raise ValueError(f"unexpected physical page structure for {reference['name']}")
    target = normalized(reference["text"])
    if not target:
        raise ValueError(f"empty transcript ground reference for {reference['name']}")
    read = normalized(" ".join(line["text"] for page in pages for line in page["lines"]))
    gold_words = target.split()
    words = read.split()
    matches = sum((Counter(gold_words) & Counter(words)).values())
    outcomes = field_outcomes(reference, source)
    complete = bool(outcomes) and all(value == "correct" for value in outcomes.values()) and any(
        reference["fields"].keys() <= record["fields"].keys()
        for record in source["records"]
    )
    row = {
        "name": reference["name"], "sha256": reference["sha256"], "corpus": reference["corpus"],
        "languages": reference["languages"], "occurrence": source["occurrence"],
        "page_exact": read == target, "ocr_read": bool(read), "ocr_seconds": (
            pages[0]["elapsed_micros"] / 1_000_000 if pages else None
        ), "crop_reads": len(receipts) - len(pages),
        "whole_page_engine": pages[0].get("pass", {}).get("engine", "tesseract") if pages else "no_receipt",
        "learned_layout_order": pages[0].get("pass", {}).get("layout_order") if pages else None,
        "char_errors": distance(target, read), "reference_chars": len(target),
        "word_errors": distance(gold_words, words), "reference_words": len(gold_words),
        "read_words": len(words), "word_matches_ignoring_order": matches,
        "fields": outcomes, "complete_receipt_candidate": complete if outcomes else None,
        "verified_correct_receipt": complete and source.get("required_data") == "verified" if outcomes else None,
        "required_data": source.get("required_data") if outcomes else None, "findings": source["findings"],
    }
    if reference["corpus"] == "cord":
        annotation = cord_regions[reference["sha256"]]
        if annotation["reference_sha256"] != reference["reference_sha256"]:
            raise ValueError("CORD geometry differs from the frozen reference manifest")
        row["cord_annotated_regions"] = score_annotated_cord(pages[0] if pages else None, annotation)
    return row


def run_group(binary, root, group, direct, cord_regions):
    label, corpus, languages, entries = group
    folder = root / label
    folder.mkdir()
    batch = folder / "batch"
    env = os.environ.copy()
    env.pop("DOXRAY_PROVIDER_CONFIG", None)
    with (folder / "commands.stderr").open("w") as stderr:
        def run(*args):
            return json.loads(subprocess.check_output(
                [binary, "batch", batch, *map(str, args)], timeout=900, stderr=stderr, env=env,
            ))

        started = time.monotonic()
        if direct:
            for index, (path, _) in enumerate(entries, 1):
                run("admit", f"page-{index}", path)
        else:
            archive = folder / "batch-input.zip"
            with zipfile.ZipFile(archive, "w", zipfile.ZIP_STORED) as output:
                for path, _ in entries:
                    output.write(path, path.name)
            intake = run("admit-zip", "archive", archive, sum(path.stat().st_size for path, _ in entries))
            assert intake["discovery_complete"] and intake["census"]["verified_payloads"] == len(entries), label
        seal = run("seal")
        assert seal["partitions"] == 1 and seal["occurrences"] == len(entries) + int(not direct), seal
        admitted = time.monotonic()
        assert run("work", 1)["status"] == "published", label
        worked = time.monotonic()
        fields = sorted({field for _, ref in entries for field in ref["fields"]})
        plan = {
            "fields": [{"id": field, "label": RECEIPT_FIELDS[field][0], "kind": RECEIPT_FIELDS[field][1],
                        "description": "Read only the printed value.", "aliases": RECEIPT_FIELDS[field][2]}
                       for field in fields] or [{"id": "page_title", "label": "Title", "kind": "text", "description": "Printed title"}],
            "recognize": True, "ocr_languages": languages, "formats": FORMATS,
            "receipt_layout": corpus in {"sroie", "cord"},
        }
        request = folder / "request.json"
        write_json(request, {"revision": 1, "max_calls": 0, "selection": {"kind": "custom", "plan": plan}})
        status = run("extract", 1, "accuracy", request)
        if status["stage"] != "ready":
            raise ValueError(f"{label}: {status}")
        published = time.monotonic()
    publication = status["publication"]
    workspace = batch / "shards/00000001"
    bundle = workspace / "extractions" / publication["id"] / "published"
    assert not (workspace / "provider-ledger-v1").exists(), label
    assert len(publication["artifacts"]) == len(FORMATS), label
    for artifact in publication["artifacts"]:
        path = bundle / artifact["name"]
        with path.open("rb") as stream:
            assert hashlib.file_digest(stream, "sha256").hexdigest() == artifact["sha256"], path
    result = json.loads((bundle / "records.json").read_bytes())
    assert result["plan"]["ocr_languages"] == list(languages), label
    references = {ref["sha256"]: ref for _, ref in entries}
    observations = []
    for source in result["sources"]:
        if source["source"]["format"] == "zip":
            continue
        reference = references.pop(source["source"]["sha256"])
        assert source["name"] == reference["name"], label
        assert bool(source.get("archive_origin")) == (not direct), label
        observations.append(compare(reference, source, cord_regions))
    assert not references and len(observations) == len(entries), label
    return observations, {
        "label": label, "corpus": corpus, "direct": direct, "pages": len(entries), "artifacts": len(FORMATS),
        "intake_seconds": admitted - started, "native_seconds": worked - admitted,
        "extraction_publication_seconds": published - worked, "verification_seconds": time.monotonic() - published,
    }


def summarize(rows):
    boxes = [row["ocr_seconds"] for row in rows if row["ocr_seconds"] is not None]
    boxes.sort()
    def quantile(fraction):
        return round(boxes[math.ceil(len(boxes) * fraction) - 1], 4) if boxes else None
    def rate(errors, total):
        return round(sum(row[errors] for row in rows) / sum(row[total] for row in rows), 6)
    outcomes = defaultdict(Counter)
    for row in rows:
        for field, status in row["fields"].items():
            outcomes[field][status] += 1
    receipt_rows = [row for row in rows if row["complete_receipt_candidate"] is not None]
    token_matches = sum(row["word_matches_ignoring_order"] for row in rows)
    all_tokens = sum(row["reference_words"] + row["read_words"] for row in rows)
    summary = {
        "pages": len(rows), "exact_normalized_transcripts": sum(row["page_exact"] for row in rows),
        "nonempty_ocr_reads": sum(row["ocr_read"] for row in rows),
        "whole_page_engines": Counter(row["whole_page_engine"] for row in rows),
        "learned_layout_order_pages": sum(row["learned_layout_order"] is True for row in rows),
        "character_error_rate": rate("char_errors", "reference_chars"),
        "word_error_rate": rate("word_errors", "reference_words"),
        "word_f1_ignoring_order": round(2 * token_matches / all_tokens, 6),
        "receipt_pages": len(receipt_rows),
        "complete_receipt_candidates": sum(row["complete_receipt_candidate"] for row in receipt_rows),
        "verified_correct_receipts": sum(row["verified_correct_receipt"] for row in receipt_rows),
        "receipt_pipeline_status": Counter(row["required_data"] for row in receipt_rows),
        "field_outcomes": outcomes,
        "page_ocr_seconds": {"min": quantile(0.001), "p50": quantile(.5), "p95": quantile(.95), "max": quantile(1)},
        "crop_rereads": sum(row["crop_reads"] for row in rows),
    }
    annotated = Counter()
    for row in rows:
        annotated.update(row.get("cord_annotated_regions", {}))
    if annotated:
        summary["cord_annotated_regions"] = dict(annotated)
        summary["cord_annotated_regions"]["character_error_rate"] = round(
            annotated["char_errors"] / annotated["reference_chars"], 6,
        )
    return summary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("volume", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--workers", type=int, default=6)
    parser.add_argument("--baseline", type=Path, help="reuse and verify a previous run's frozen inputs and labels")
    parser.add_argument("--require-pass", action="store_true", help="exit nonzero if the 1% gate fails")
    args = parser.parse_args()
    args.output.mkdir(mode=0o700)
    clock = time.monotonic()
    started = datetime.now(timezone.utc)
    print(f"Preparing corpus at {args.output}", flush=True)
    groups, input_root = prepare(args.volume, args.output, args.baseline)
    cord_regions = cord_reference_regions(args.volume)
    prepared = time.monotonic()
    print(f"Frozen 1,000 pages across {len(groups)} groups", flush=True)
    rows = []
    batches = []
    with ThreadPoolExecutor(max_workers=args.workers) as pool:
        tasks = [pool.submit(run_group, args.binary, args.output, group, index % 2 == 0, cord_regions)
                 for index, group in enumerate(groups)]
        with (args.output / "pages.jsonl").open("w", encoding="utf-8") as output:
            for task in tasks:
                observations, batch = task.result()
                rows.extend(observations)
                batches.append(batch)
                for row in observations:
                    output.write(json.dumps(row, ensure_ascii=False) + "\n")
                output.flush()
                print(f"{len(rows)}/1000 — {batch['label']}", flush=True)
    elapsed = time.monotonic() - clock
    assert len(rows) == 1000
    by_group = defaultdict(list)
    for row in rows:
        by_group[(row["corpus"], "+".join(row["languages"]))].append(row)
    perfect = all(row["page_exact"] and row["verified_correct_receipt"] is not False for row in rows)
    combined = summarize(rows)
    strata = {f"{corpus}:{languages}": summarize(selected)
              for (corpus, languages), selected in sorted(by_group.items())}
    cer_failures = [
        f"{corpus}:{languages}"
        for (corpus, languages), selected in sorted(by_group.items())
        if 100 * sum(row["char_errors"] for row in selected) > sum(row["reference_chars"] for row in selected)
    ]
    required_receipts = combined["receipt_pages"]
    receipt_failures = required_receipts - combined["verified_correct_receipts"]
    cgroup = next(line[3:] for line in Path("/proc/self/cgroup").read_text().splitlines() if line.startswith("0::"))
    controls = Path("/sys/fs/cgroup") / cgroup.lstrip("/")
    cpu = {key: int(value) for key, value in [line.split() for line in (controls/"cpu.stat").read_text().splitlines()]}
    summary = {
        "binary_sha256": sha256(args.binary.read_bytes()), "reference_manifest_sha256": sha256((args.output/"gold.jsonl").read_bytes()),
        "started_utc": started.isoformat(), "finished_utc": datetime.now(timezone.utc).isoformat(),
        "elapsed_seconds": round(elapsed, 3), "corpus_preparation_seconds": round(prepared-clock, 3),
        "source_pages_per_wall_second": round(len(rows)/elapsed, 3), "wall_seconds_per_page_including_setup": round(elapsed/len(rows), 4),
        "processing_wall_seconds_after_preparation": round(time.monotonic() - prepared, 3),
        "workers": args.workers, "provider_calls": 0, "perfect_accuracy_gate": "PASS" if perfect else "FAIL",
        "enterprise_sample_gate": {
            "max_error_rate": .01,
            "result": "PASS" if not cer_failures and receipt_failures * 100 <= required_receipts else "FAIL",
            "cohorts_above_character_error_limit": cer_failures,
            "receipts_without_verified_correct_required_fields": receipt_failures,
            "receipt_error_rate": round(receipt_failures / required_receipts, 6),
        },
        "cpu_seconds": round(cpu["usage_usec"]/1e6, 3), "cpu_cores_average": round(cpu["usage_usec"]/1e6/elapsed, 3),
        "cpu_max": (controls/"cpu.max").read_text().strip(), "cpu_stat": cpu,
        "memory_peak_bytes": int((controls/"memory.peak").read_text()),
        "memory_max_bytes": int((controls/"memory.max").read_text()), "memory_events": (controls/"memory.events").read_text().splitlines(),
        "disk_io_stat": (controls/"io.stat").read_text().splitlines() if (controls/"io.stat").exists() else None,
        "allocated_disk_bytes": int(subprocess.check_output(["du", "-s", "-B1", args.output], text=True).split()[0]),
        "source_payload_bytes": sum(path.stat().st_size for path in input_root.iterdir()),
        "direct_pages": sum(batch["pages"] for batch in batches if batch["direct"]),
        "zip_pages": sum(batch["pages"] for batch in batches if not batch["direct"]),
        "artifacts_hashed": sum(batch["artifacts"] for batch in batches),
        "combined": combined, "strata": strata,
        "batches": batches,
    }
    write_json(args.output / "summary.json", summary)
    print(json.dumps({key: value for key, value in summary.items() if key != "batches"}), flush=True)
    if args.require_pass and summary["enterprise_sample_gate"]["result"] != "PASS":
        raise SystemExit(1)


if __name__ == "__main__":
    main()
