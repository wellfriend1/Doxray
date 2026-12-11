#!/usr/bin/env python3
"""Qualify successive, disjoint 2,000-document samples of the curated 200K."""

import argparse
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager, nullcontext
import csv
import fcntl
import hashlib
import json
import os
from pathlib import Path
import random
import signal
import subprocess
import tempfile
import time
import zipfile

from PIL import Image
from rapidfuzz.distance.Levenshtein import distance

from qualify_curated_receipts import resolve_under, sha256
from qualify_hybrid_accuracy import FORMATS, RECEIPT_FIELDS, field_outcomes, normalized, scalar, write_json


ROUND_SIZE = 2000
ROUNDS_PER_CYCLE = 100
PAGE_LIMIT_NS = 3_000_000_000
EXPORT_NAMES = frozenset("documents.zip" if fmt == "document_zip" else f"records.{fmt}" for fmt in FORMATS)
REAL_SOURCES = {"cord", "doclaynet", "docvqa", "funsd", "rvl_cdip", "sroie"}
# Both invoice sets contain derivatives of the generated Mendeley invoices.
# The mixed collection is excluded until its remaining provenance is established.
EXCLUDED_SOURCES = {"invoices_donut", "invoices_receipts_ocr"}
RECEIPT_SCHEMAS = {
    "sroie": (["eng", "msa"], tuple(RECEIPT_FIELDS)),
    "cord": (["ind", "eng"], ("total",)),
}


def read_inventory(path):
    with path.open(encoding="utf-8", newline="") as stream:
        rows = list(csv.DictReader(stream, delimiter="\t"))
    rows.sort(key=lambda row: row["sha1"])
    if len(rows) != ROUND_SIZE * ROUNDS_PER_CYCLE or len({row["sha1"] for row in rows}) != len(rows):
        raise ValueError("expected exactly 200,000 distinct curated source digests")
    if len({row["curated_path"] for row in rows}) != len(rows):
        raise ValueError("curated inventory repeats a path")
    if {row["source"] for row in rows} - REAL_SOURCES:
        raise ValueError("qualification manifest includes a source without confirmed real inputs")
    return rows


def prepare_inventory(volume, output):
    curated = volume / "curated"
    primary = curated / "high_quality_200k_manifest.tsv"
    reserve = curated / "lowest_size_200k_manifest.tsv"
    manifest = output / "real-input-inventory.tsv"
    identity = output / "inventory-provenance.json"
    primary_hash, reserve_hash = sha256(primary), sha256(reserve)
    if identity.exists():
        provenance = json.loads(identity.read_bytes())
        if (provenance["primary_sha256"], provenance["reserve_sha256"], provenance["inventory_sha256"]) != (
            primary_hash, reserve_hash, sha256(manifest),
        ):
            raise ValueError("a source or derived qualification manifest changed")
        return manifest
    with primary.open(encoding="utf-8", newline="") as stream:
        reader = csv.DictReader(stream, delimiter="\t")
        columns = reader.fieldnames
        rows = list(reader)
    unexpected = {row["source"] for row in rows} - REAL_SOURCES - EXCLUDED_SOURCES
    if unexpected:
        raise ValueError(f"unclassified primary sources: {sorted(unexpected)}")
    excluded = Counter(row["source"] for row in rows if row["source"] in EXCLUDED_SOURCES)
    eligible = [row for row in rows if row["source"] in REAL_SOURCES]
    seen = {row["sha1"] for row in rows}
    needed = ROUND_SIZE * ROUNDS_PER_CYCLE - len(eligible)
    # Prefer the reserve's actual invoice scans for the excluded invoice slots.
    # These pages have class labels, so they do not replace any field gold.
    replacements = []
    with reserve.open(encoding="utf-8", newline="") as stream:
        for row in csv.DictReader(stream, delimiter="\t"):
            if row["source"] != "rvl_cdip" or row["type"] != "invoice" or row["sha1"] in seen:
                continue
            replacements.append(row)
            seen.add(row["sha1"])
            if len(replacements) == needed:
                break
    if len(replacements) != needed:
        raise ValueError(f"found {len(replacements)} eligible reserve invoices for {needed} excluded documents")
    pending = output / ".real-input-inventory.pending"
    with pending.open("w", encoding="utf-8", newline="") as stream:
        writer = csv.DictWriter(stream, fieldnames=columns, delimiter="\t")
        writer.writeheader()
        writer.writerows(eligible)
        writer.writerows(replacements)
    read_inventory(pending)
    pending.replace(manifest)
    pending = output / ".inventory-provenance.pending"
    write_json(pending, {"primary_sha256": primary_hash, "reserve_sha256": reserve_hash,
                         "inventory_sha256": sha256(manifest), "excluded_by_source": excluded,
                         "replacement_source": "rvl_cdip:invoice", "replacements": len(replacements)})
    pending.replace(identity)
    return manifest


def sample(rows, inventory_digest, number):
    cycle, offset = divmod(number - 1, ROUNDS_PER_CYCLE)
    # A fixed half supplies each cycle's first batch; the other half
    # supplies its last batch. Shuffle all remaining positions together.
    first_half = rows[:len(rows) // 2]
    last_half = rows[len(rows) // 2:]
    rng = random.Random(f"doxray-rotating-v1:{inventory_digest}:{cycle}")
    rng.shuffle(first_half)
    rng.shuffle(last_half)
    middle = first_half[ROUND_SIZE:] + last_half[:-ROUND_SIZE]
    rng.shuffle(middle)
    ordered = first_half[:ROUND_SIZE] + middle + last_half[-ROUND_SIZE:]
    return ordered[offset * ROUND_SIZE:(offset + 1) * ROUND_SIZE]


def gold(volume, row, doclaynet):
    corpus = row["source"]
    if corpus not in {"sroie", "cord", "doclaynet", "funsd"}:
        return {}, "", None
    sidecar = resolve_under(volume / "pool", row["sidecar"]).read_bytes()
    data = json.loads(sidecar)
    if corpus == "sroie":
        return data["entities"], " ".join(data["words"]), hashlib.sha256(sidecar).hexdigest()
    if corpus == "cord":
        truth = data["ground_truth"]
        if isinstance(truth, str):
            truth = json.loads(truth)
        total = truth["gt_parse"].get("total", {}).get("total_price")
        return {"total": total} if total else {}, "", hashlib.sha256(sidecar).hexdigest()
    if corpus == "funsd":
        return {}, " ".join(data["words"]), hashlib.sha256(sidecar).hexdigest()
    member = f"JSON/{row['id'].removeprefix('doclaynet__')}.json"
    try:
        raw = doclaynet.read(member)
    except KeyError:
        return {}, "", None
    return {}, " ".join(cell["text"] for cell in json.loads(raw)["cells"] if cell.get("text")), hashlib.sha256(raw).hexdigest()


def request_for(corpus):
    languages, ids = RECEIPT_SCHEMAS.get(corpus, (["eng"], ()))
    fields = [
        {"id": name, "label": RECEIPT_FIELDS[name][0], "kind": RECEIPT_FIELDS[name][1],
         "aliases": RECEIPT_FIELDS[name][2], "description": "Read the printed value."}
        for name in ids
    ] or [{"id": "page_title", "label": "Title", "kind": "text", "description": "Read the printed title."}]
    plan = {"fields": fields, "formats": FORMATS, "recognize": True,
            "ocr_languages": languages, "receipt_layout": bool(ids)}
    return {"revision": 1, "max_calls": 0, "selection": {"kind": "custom", "plan": plan}}


def command(binary, batch, *arguments):
    with subprocess.Popen(
        [binary, "batch", batch, *map(str, arguments)],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True,
    ) as job:
        try:
            stdout, stderr = job.communicate(timeout=120)
        except subprocess.TimeoutExpired:
            os.killpg(job.pid, signal.SIGKILL)
            job.communicate()
            raise RuntimeError(f"{arguments[0]} exceeded the 120-second collection timeout") from None
    if job.returncode:
        raise RuntimeError(f"{arguments[0]}: {stderr[-1500:].decode(errors='replace').strip()}")
    return json.loads(stdout)


@contextmanager
def warm_worker(output):
    home = Path(os.environ["DOXRAY_PPOCR_HOME"]).resolve(strict=True)
    threads = os.environ.get("DOXRAY_PPOCR_THREADS", "1")
    layout = home / "models/PP-DocLayoutV3.onnx"
    with (tempfile.TemporaryDirectory(prefix="doxray-ocr-") as directory,
          (output / "ocr-worker.stderr").open("a") as log):
        endpoint = Path(directory) / "worker.sock"
        command_line = [home / "venv/bin/python", "-I", home / "ppocr_worker.py",
                        "--threads", threads, "--socket", endpoint]
        if layout.exists():
            command_line.append(layout)
        started = time.monotonic()
        with subprocess.Popen(command_line, stdin=subprocess.DEVNULL, stdout=log, stderr=log) as worker:
            try:
                while not endpoint.exists():
                    if worker.poll() is not None or time.monotonic() - started >= 30:
                        raise RuntimeError("warm OCR failed to start; see ocr-worker.stderr")
                    time.sleep(.05)
                startup_seconds = time.monotonic() - started
                os.environ["DOXRAY_PPOCR_SOCKET"] = str(endpoint)
                yield startup_seconds
            finally:
                os.environ.pop("DOXRAY_PPOCR_SOCKET", None)
                if worker.poll() is None:
                    worker.terminate()
                    try:
                        worker.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        worker.kill()


def resource_snapshot(controls):
    cpu = dict(line.split() for line in (controls / "cpu.stat").read_text().splitlines())
    return int(cpu["usage_usec"]), int((controls / "memory.current").read_text())


def process(binary, scratch, image, digest, request, observation, *, controls=None):
    with tempfile.TemporaryDirectory(dir=scratch) as temporary:
        folder = Path(temporary)
        batch = folder / "batch"
        request_path = folder / "request.json"
        write_json(request_path, request)
        admitted = command(binary, batch, "admit", "qualification", image)
        if admitted["receipt"]["source"]["sha256"] != digest:
            raise RuntimeError("admitted source differs from curated bytes")
        seal = command(binary, batch, "seal")
        if seal["partitions"] != 1 or seal["occurrences"] != 1:
            raise RuntimeError("single-document qualification batch was not sealed")
        if controls is not None:
            cpu_before, memory_before = resource_snapshot(controls)
        start = time.monotonic_ns()
        try:
            if os.environ.get("DOXRAY_QUALIFY_COMBINED") == "1":
                combined = command(binary, batch, "work-extract", 1, "qualification", request_path)
                observation["native_ns"] = combined["native_ns"]
                status = combined["extraction"]
            else:
                if command(binary, batch, "work", 1)["status"] != "published":
                    raise RuntimeError("native processing did not publish")
                observation["native_ns"] = time.monotonic_ns() - start
                status = command(binary, batch, "extract", 1, "qualification", request_path)
            if status["stage"] != "ready":
                raise RuntimeError("extraction did not publish")
        finally:
            observation["native_to_publication_ns"] = time.monotonic_ns() - start
            if controls is not None:
                cpu_after, memory_after = resource_snapshot(controls)
                observation["benchmark_cgroup_cpu_micros"] = cpu_after - cpu_before
                observation["benchmark_cgroup_memory_before_bytes"] = memory_before
                observation["benchmark_cgroup_memory_after_bytes"] = memory_after
        publication = status["publication"]
        workspace = batch / "shards/00000001"
        if (workspace / "provider-ledger-v1").exists():
            raise RuntimeError("zero-call qualification created a provider ledger")
        bundle = workspace / "extractions" / publication["id"] / "published"
        artifacts = publication["artifacts"]
        if (len(artifacts) != len(EXPORT_NAMES)
                or {item["name"] for item in artifacts} != EXPORT_NAMES
                or any(sha256(bundle / item["name"]) != item["sha256"] for item in artifacts)):
            raise RuntimeError("publication failed format or hash reconciliation")
        observation["export_hashes"] = {item["name"]: item["sha256"] for item in artifacts}
        observation["workspace_allocated_bytes"] = int(subprocess.check_output(
            ["du", "-s", "-B1", folder], text=True,
        ).split()[0])
        [source] = json.loads((bundle / "records.json").read_bytes())["sources"]
        if source["source"]["sha256"] != digest:
            raise RuntimeError("published source differs from curated bytes")
        return source


def assess(args, scratch, row, reference):
    corpus = row["source"]
    fields, transcript, reference_sha256 = reference
    valid = {key: val for key, val in fields.items() if str(val or "").strip()}
    unsupported = [key for key, val in valid.items() if scalar(str(val), key, corpus) is None]
    expected = {key: val for key, val in valid.items() if key not in unsupported}
    target = normalized(transcript)
    observation = {
        "id": row["id"], "sha1": row["sha1"], "cohort": corpus, "document_type": row["type"],
        "annotation_kind": row["ann_kind"], "reference_sha256": reference_sha256,
        "unsupported_reference_fields": unsupported,
    }
    source = {"records": [], "findings": []}
    try:
        image = resolve_under(args.volume / "curated", row["curated_path"])
        with image.open("rb") as stream:
            if hashlib.file_digest(stream, "sha1").hexdigest() != row["sha1"]:
                raise ValueError("curated source hash changed")
        digest = sha256(image)
        observation["sha256"] = digest
        with Image.open(image) as opened:
            observation["physical_pages"] = getattr(opened, "n_frames", 1)
        controls = args.controls if getattr(args, "document_resources", False) else None
        source = process(args.binary, scratch, image, digest, request_for(corpus), observation, controls=controls)
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError, KeyError) as error:
        observation["processing_error"] = str(error)
    elapsed = observation.get("native_to_publication_ns")
    # For multipage input a sub-limit document time also bounds every page.
    # A slower multipage document cannot establish individual page timings.
    if elapsed is None or "processing_error" in observation:
        observation["timing"] = "unmeasured_or_failed"
    elif elapsed < PAGE_LIMIT_NS:
        observation["timing"] = "pass"
    elif observation["physical_pages"] == 1:
        observation["timing"] = "at_or_over_limit"
    else:
        observation["timing"] = "multipage_needs_page_timing"
    pages = [page for page in source.get("local_ocr", []) if page["crop"] == [0, 0, *page["size"]]]
    read = normalized(" ".join(line["text"] for page in pages for line in page["lines"]))
    page_readers = []
    for page in pages:
        profile = page["profile"]
        read_pass = page.get("pass")
        engine = "unrecorded" if read_pass is None else read_pass.get("engine", "tesseract")
        reader = {"page": page["page"], "receipt_id": page["id"], "engine": engine}
        if engine == "tesseract":
            reader["packs"] = {profile["language"]: profile["traineddata_sha256"],
                               **{pack["language"]: pack["traineddata_sha256"]
                                  for pack in profile.get("additional_languages", [])}}
        elif engine.startswith("ppocr_"):
            reader["fingerprint"] = profile.get("ppocr_sha256")
        page_readers.append(reader)
    observation.update(
        ocr_seconds=sum(page["elapsed_micros"] for page in source.get("local_ocr", [])) / 1e6,
        whole_page_readers=page_readers,
        reference_chars=len(target), char_errors=distance(target, read) if target else None,
        exact_transcript=(target == read) if target else None, ocr_read=bool(read),
        recognized_text_sha256=hashlib.sha256(read.encode()).hexdigest() if read else None,
        required_data=source.get("required_data"), findings=source["findings"],
    )
    outcomes = field_outcomes({"name": row["id"], "fields": expected, "corpus": corpus}, source)
    candidates = {**outcomes, **dict.fromkeys(unsupported, "unsupported_reference")}
    observation["candidate_fields"] = candidates
    observation["verified_fields"] = {
        key: ("review_required" if outcome == "correct" and source.get("required_data") != "verified" else outcome)
        for key, outcome in candidates.items()
    }
    return observation


def score(rows):
    candidate_counts = defaultdict(Counter)
    verified_counts = defaultdict(Counter)
    chars = defaultdict(Counter)
    coverage = defaultdict(Counter)
    readers = defaultdict(Counter)
    tesseract_packs = defaultdict(Counter)
    for row in rows:
        cohort = row["cohort"]
        chars[cohort]["chars"] += row["reference_chars"]
        chars[cohort]["errors"] += row["char_errors"] or 0
        chars[cohort]["exact_transcripts"] += row["exact_transcript"] is True
        chars[cohort]["empty_reads"] += bool(row["reference_chars"]) and not row["ocr_read"]
        for name, status in row["candidate_fields"].items():
            candidate_counts[f"{cohort}:{name}"][status] += 1
        for name, status in row["verified_fields"].items():
            verified_counts[f"{cohort}:{name}"][status] += 1
        coverage[cohort].update({
            "documents": 1, "field_labeled": bool(row["verified_fields"]),
            "transcript_labeled": bool(row["reference_chars"]),
        })
        for page in row.get("whole_page_readers", ()):
            readers[cohort][page["engine"]] += 1
            tesseract_packs[cohort].update(page.get("packs", {}).keys())
    field_results = {}
    for key, counts in sorted(verified_counts.items()):
        total = sum(counts.values())
        errors = total - counts["correct"]
        field_results[key] = {"verified_outcomes": counts, "candidate_outcomes": candidate_counts[key],
                              "error_rate": errors / total, "pass": 100 * errors < total}
    cer = {cohort: {"reference_chars": counts["chars"], "errors": counts["errors"],
                    "rate": counts["errors"] / counts["chars"], "pass": 100 * counts["errors"] < counts["chars"],
                    "exact_transcripts": counts["exact_transcripts"], "labeled_empty_reads": counts["empty_reads"]}
           for cohort, counts in sorted(chars.items()) if counts["chars"]}
    timing = Counter(row["timing"] for row in rows)
    coverage_complete = all(counts["field_labeled"] == counts["documents"] for counts in coverage.values())
    receipts = [row for row in rows if row["cohort"] in RECEIPT_SCHEMAS and row["verified_fields"]]
    receipt_failures = sum(not all(value == "correct" for value in row["verified_fields"].values()) for row in receipts)
    return {
        "result": "PASS" if (
            not any(row.get("processing_error") for row in rows) and timing["pass"] == len(rows)
            and coverage_complete and set(cer) == set(coverage) and all(item["pass"] for item in cer.values())
            and field_results and all(item["pass"] for item in field_results.values())
            and receipts and 100 * receipt_failures < len(receipts)
        ) else "FAIL",
        "strict_field_limit": .01, "strict_character_limit": .01, "strict_page_limit_seconds": 3,
        "timing": timing, "field_coverage_complete": coverage_complete,
        "fields": field_results, "character_error_by_cohort": cer, "coverage": coverage,
        "whole_page_ocr_by_cohort": readers, "tesseract_pack_page_counts_by_cohort": tesseract_packs,
        "labeled_receipts": len(receipts), "receipts_without_verified_correct_required_fields": receipt_failures,
    }


def run(args, start):
    manifest = prepare_inventory(args.volume, args.output)
    fingerprint = sha256(manifest)
    inventory = read_inventory(manifest)
    completed = sorted(args.output.glob("round-*/summary.json"))
    number = len(completed) + 1
    if completed and json.loads(completed[-1].read_bytes())["inventory_sha256"] != fingerprint:
        raise ValueError("curated manifest changed between rounds")
    selected = sample(inventory, fingerprint, number)
    if completed:
        previous = {json.loads(line)["sha1"] for line in completed[-1].with_name("pages.jsonl").read_bytes().splitlines()}
        if previous.intersection(row["sha1"] for row in selected):
            raise ValueError("consecutive samples overlap")
    output = args.output / f"round-{number:06d}"
    output.mkdir(mode=0o700, exist_ok=True)
    binary_hash = sha256(args.binary)
    configuration = {"inventory_sha256": fingerprint, "binary_sha256": binary_hash, "workers": args.workers,
                     "cpu": args.cpu_max, "memory": args.memory_max}
    if "DOXRAY_PPOCR_THREADS" in os.environ:
        configuration["ppocr_threads"] = os.environ["DOXRAY_PPOCR_THREADS"]
    if args.warm_ocr or "DOXRAY_PPOCR_SOCKET" in os.environ:
        configuration["ppocr_runtime"] = "warm_openvino_2026.5.1"
    if args.warm_ocr_recycle:
        configuration["ppocr_recycle_documents"] = args.warm_ocr_recycle
    if os.environ.get("DOXRAY_PPOCR_REGION_GEOMETRY") == "1":
        configuration["ppocr_region_geometry"] = "visual_rows_v1"
    if os.environ.get("DOXRAY_PPOCR_TINY_LAYOUT") == "1":
        configuration["ppocr_english_layout_model"] = "ppocr_v6_tiny"
    hybrid = os.environ.get("DOXRAY_PPOCR_HYBRID", "0")
    if hybrid != "0":
        configuration["ppocr_hybrid"] = "precondition_and_xycut_v1" if hybrid == "1" else hybrid
    if os.environ.get("DOXRAY_EXPORT_PARALLEL") == "1":
        configuration["export_parallel"] = True
    if os.environ.get("DOXRAY_QUALIFY_COMBINED") == "1":
        configuration["combined_native_extraction_command"] = True
    if args.document_resources:
        configuration["document_resources"] = "cgroup_cpu_delta_and_memory_boundary_samples"
    configuration_path = output / "configuration.json"
    if configuration_path.exists():
        if json.loads(configuration_path.read_bytes()) != configuration:
            raise ValueError("incomplete round must be resumed with its original candidate and resource limits")
    else:
        write_json(output / ".configuration.pending", configuration)
        (output / ".configuration.pending").replace(configuration_path)
    sample_path = output / "sample.jsonl"
    if not sample_path.exists():
        with (output / ".sample.pending").open("w") as stream:
            for row in selected:
                stream.write(json.dumps(row) + "\n")
        (output / ".sample.pending").replace(sample_path)
    if [json.loads(line) for line in sample_path.read_bytes().splitlines()] != selected:
        raise ValueError("retained sample differs from the scheduled round")
    print(f"Round {number}, cycle {(number - 1) // ROUNDS_PER_CYCLE + 1}: {len(selected)} documents", flush=True)
    with zipfile.ZipFile(args.volume / "doxray-corpora-ext/doclaynet/DocLayNet_extra.zip") as labels:
        references = [gold(args.volume, row, labels) for row in selected]
    rows = []
    worker_startups = []
    with ((output / "pages.jsonl").open("a+b") as stream,
          ThreadPoolExecutor(max_workers=args.workers) as pool):
        stream.seek(0)
        for line in stream:
            if not line.endswith(b"\n"):
                stream.truncate(stream.tell() - len(line))
                break
            row = json.loads(line)
            index = len(rows)
            if row["sha1"] != selected[index]["sha1"] or row["reference_sha256"] != references[index][2]:
                raise ValueError("retained observation disagrees with the scheduled source or reference")
            rows.append(row)
        resumed = len(rows)
        chunk_size = args.warm_ocr_recycle or ROUND_SIZE
        for offset in range(resumed, len(selected), chunk_size):
            limit = offset + chunk_size
            ocr_context = warm_worker(output) if args.warm_ocr else nullcontext()
            with ocr_context as startup:
                if startup is not None:
                    worker_startups.append(startup)
                futures = [pool.submit(assess, args, output, row, reference)
                           for row, reference in zip(selected[offset:limit], references[offset:limit])]
                for task in futures:
                    row = task.result()
                    rows.append(row)
                    stream.write((json.dumps(row) + "\n").encode())
                    stream.flush()
                    if len(rows) % 100 == 0:
                        print(f"{len(rows)}/{ROUND_SIZE} measured", flush=True)
    eligible_elapsed = [row["native_to_publication_ns"] / 1e9 for row in rows
                        if "native_to_publication_ns" in row and row.get("physical_pages") == 1]
    elapsed = time.monotonic() - start
    controls = args.controls
    cpu = dict(line.split() for line in (controls / "cpu.stat").read_text().splitlines())
    result = {
        "round": number, "round_size": len(rows), "rounds_per_cycle": ROUNDS_PER_CYCLE,
        "inventory_sha256": fingerprint, "binary_sha256": binary_hash, "provider_calls": 0,
        "ppocr_threads": configuration.get("ppocr_threads", "1"),
        "ppocr_runtime": configuration.get("ppocr_runtime", "subprocess_onnxruntime"),
        "ocr_worker_startup_seconds": sum(worker_startups) if worker_startups else None,
        "ocr_worker_starts": len(worker_startups),
        "per_page_timer": "monotonic wall time from native processing start through export publication for one admitted document",
        "workers": args.workers, "resumed_documents": resumed, "session_elapsed_seconds": elapsed,
        "max_single_page_seconds": max(eligible_elapsed, default=None),
        "session_cpu_seconds": int(cpu["usage_usec"]) / 1e6,
        "session_memory_peak_bytes": int((controls / "memory.peak").read_text()),
        "io_stat": (controls / "io.stat").read_text().splitlines()
        if (controls / "io.stat").exists() else None,
        "max_document_workspace_bytes": max((row.get("workspace_allocated_bytes", 0) for row in rows), default=0),
        "retained_evidence_bytes": sum(path.stat().st_size for path in output.iterdir() if path.is_file()),
        "artifact_hashes_verified": sum(len(row.get("export_hashes", {})) for row in rows),
        "processing_errors": sum("processing_error" in row for row in rows), "gate": score(rows),
    }
    write_json(output / ".summary.pending", result)
    (output / ".summary.pending").replace(output / "summary.json")
    print(json.dumps(result, indent=2), flush=True)
    return result["gate"]["result"]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("volume", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--workers", type=int, default=2, choices=range(1, 9))
    parser.add_argument("--warm-ocr", action="store_true", help="start a private single-client OCR worker for this round")
    parser.add_argument("--warm-ocr-recycle", type=int, default=0, metavar="DOCUMENTS",
                        help="restart the private OCR worker after this many documents (0 keeps one worker)")
    parser.add_argument("--document-resources", action="store_true",
                        help="retain cgroup CPU deltas and memory samples for serial native-to-publication runs")
    args = parser.parse_args()
    if args.warm_ocr and (args.workers != 1 or not os.environ.get("DOXRAY_PPOCR_HOME")
                         or "DOXRAY_PPOCR_SOCKET" in os.environ):
        parser.error("--warm-ocr requires --workers 1, DOXRAY_PPOCR_HOME, and no external OCR socket")
    if not 0 <= args.warm_ocr_recycle <= ROUND_SIZE or (args.warm_ocr_recycle and not args.warm_ocr):
        parser.error("--warm-ocr-recycle requires --warm-ocr and a value between 0 and the round size")
    if args.document_resources and args.workers != 1:
        parser.error("--document-resources requires --workers 1 to avoid overlapping attribution")
    args.binary = args.binary.resolve(strict=True)
    args.volume = args.volume.resolve(strict=True)
    cgroup = next(line[3:] for line in Path("/proc/self/cgroup").read_text().splitlines() if line.startswith("0::"))
    args.controls = Path("/sys/fs/cgroup") / cgroup.lstrip("/")
    args.cpu_max = (args.controls / "cpu.max").read_text().strip()
    args.memory_max = (args.controls / "memory.max").read_text().strip()
    args.output.mkdir(mode=0o700, exist_ok=True)
    with (args.output / "qualification.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        raise SystemExit(0 if run(args, time.monotonic()) == "PASS" else 1)


if __name__ == "__main__":
    main()
