#!/usr/bin/env python3
"""Run the blueprint's real-document Pass B on the pinned Round 4 failures."""

import argparse
from collections import Counter, defaultdict
import hashlib
from itertools import batched
import json
import os
from pathlib import Path
import subprocess
import time
import zipfile

from rapidfuzz.distance.Levenshtein import distance

from qualify_curated_receipts import resolve_under, sha256
from qualify_hybrid_accuracy import field_outcomes, normalized, scalar
from qualify_rotating_accuracy import EXPORT_NAMES, gold, request_for, warm_worker
from screen_hybrid_blueprint import select


ENDPOINT = "https://api.meta.ai/v1"
MODEL = "muse-ember-1.1"
PRICING_CUTOFF = 1797407640
EXTRA = "doxray-corpora-ext/doclaynet/DocLayNet_extra.zip"


def write(path, value):
    pending = path.with_suffix(".pending")
    pending.write_text(json.dumps(value, indent=2) + "\n")
    pending.replace(path)


def read(path):
    return json.loads(path.read_bytes())


def service(binary, workspace, env, operation, **params):
    request = {"version": 1, "operation": operation, **params}
    completed = subprocess.run([binary, "service-v1", workspace], check=True, capture_output=True,
                               timeout=180, env=env, input=(json.dumps(request) + "\n").encode())
    reply = json.loads(completed.stdout)
    if "error" in reply:
        raise RuntimeError(reply["error"])
    return reply["result"]


def pin_sources(volume, round_path, output, binary):
    _, groups = select(round_path)
    chosen = set(groups["failed_receipts"] + groups["worst_transcripts"])
    by_cohort = defaultdict(list)
    for raw in (round_path / "sample.jsonl").read_bytes().splitlines():
        row = json.loads(raw)
        if row["sha1"] not in chosen:
            continue
        path = resolve_under(volume / "curated", row["curated_path"])
        with path.open("rb") as stream:
            if hashlib.file_digest(stream, "sha1").hexdigest() != row["sha1"]:
                raise ValueError("selected raster differs from Round 4")
        by_cohort[row["source"]].append({**row, "sha256": sha256(path)})
    if sum(map(len, by_cohort.values())) != len(chosen) or len(chosen) != 80:
        raise ValueError("expected exactly the blueprint's 80 distinct real inputs")
    cohorts = ("sroie", "cord", "doclaynet", "funsd")
    batches = [list(group) for cohort in cohorts for group in batched(by_cohort[cohort], 6)]
    if sum(map(len, batches)) != len(chosen):
        raise ValueError("failure set contains a cohort outside Pass B")
    plan = {"binary_sha256": sha256(binary), "endpoint": ENDPOINT, "model": MODEL,
            "input_groups": batches, "pricing_cutoff_unix": PRICING_CUTOFF,
            "approved_scope": "Round 4: 30 failed receipts and 50 highest-CER pages only"}
    path = output / "pass-b-scope.json"
    if path.exists() and read(path) != plan:
        raise ValueError("cannot resume a different Pass B scope")
    write(path, plan)
    return batches


def prepare(args, group, folder, local):
    workspace = folder / "workspace"
    key = "pass-a-ocr"
    prepared = folder / "pass-a.json"
    if prepared.exists():
        return read(prepared)
    occurrences = []
    for row in group:
        path = resolve_under(args.volume / "curated", row["curated_path"])
        receipt = service(args.binary, workspace, local, "attach", key=row["sha1"], path=str(path))
        if receipt["source"]["sha256"] != row["sha256"]:
            raise ValueError("admitted bytes differ from the approved source")
        occurrences.append(receipt["occurrence"])
    started = time.monotonic()
    service(args.binary, workspace, local, "start", key="pass-a-native")
    if service(args.binary, workspace, local, "work")["phase"] != "published":
        raise RuntimeError("Pass A native publication is incomplete")
    published = service(args.binary, workspace, local, "extract", key=key,
                        request=request_for(group[0]["source"]) | {"occurrences": occurrences})
    elapsed = time.monotonic() - started
    hashes = {item["name"]: item["sha256"] for item in published["artifacts"]}
    bundle = workspace / "extractions" / published["id"] / "published"
    if (len(published["artifacts"]) != len(EXPORT_NAMES) or set(hashes) != EXPORT_NAMES
            or any(sha256(bundle / name) != digest for name, digest in hashes.items())):
        raise RuntimeError("Pass A export reconciliation failed")
    source_rows = {row["occurrence"]: row for row in read(bundle / "records.json")["sources"]}
    if set(source_rows) != set(occurrences):
        raise ValueError("OCR publication differs from the approved occurrences")
    entries = []
    for selected, occurrence in zip(group, occurrences, strict=True):
        source = source_rows[occurrence]
        if source["source"]["sha256"] != selected["sha256"]:
            raise ValueError("published source differs from the approved occurrence")
        pages = [page for page in source.get("local_ocr", [])
                 if page["crop"] == [0, 0, *page["size"]]]
        if len(pages) != 1 or pages[0]["page"] != 1:
            raise RuntimeError("approved input lacks a published single-page OCR receipt")
        entries.append({"occurrence": occurrence, "page": 1, "receipt_id": pages[0]["id"]})
    report = {"key": key, "bundle": str(bundle), "entries": entries,
              "export_hashes": hashes, "native_to_publication_seconds": elapsed}
    write(prepared, report)
    return report


def call_meta(args, folder, prepared, local):
    saved = folder / "pass-b.json"
    if saved.exists():
        return read(saved)
    if time.time() >= PRICING_CUTOFF:
        raise RuntimeError("Meta's approved zero-price window has ended")
    workspace = folder / "workspace"
    policy_path = folder / "meta-policy.json"
    policy = {
        "enabled": True, "scope": service(args.binary, workspace, local, "scope"), "budget_micro_usd": 0,
        "requests_per_minute": 15,
        "endpoints": {"meta": {
            "api": "openai_responses", "base_url": ENDPOINT, "model": MODEL,
            "credential_file": str(args.credential), "loopback_socks_port": 1080,
            "max_input_tokens": 64000, "max_output_tokens": 4096,
            "input_price_micro_usd_per_million": 0, "output_price_micro_usd_per_million": 0,
            "pricing_valid_until_unix": PRICING_CUTOFF, "reasoning_effort": "minimal",
            "response_format": "json_schema",
        }},
        "routes": {"vision_atlas": "meta"},
        "allowed": {"vision_atlas": [entry["occurrence"] for entry in prepared["entries"]]},
    }
    if policy_path.exists() and read(policy_path) != policy:
        raise ValueError("cannot resume with a changed egress policy")
    write(policy_path, policy)
    env = local | {"DOXRAY_PROVIDER_CONFIG": str(policy_path)}
    pages = [{"occurrence": entry["occurrence"], "page": entry["page"]} for entry in prepared["entries"]]
    key = "pass-b-meta-atlas"
    ledger = workspace / "provider-ledger-v1"
    handle = hashlib.sha256(key.encode()).hexdigest()
    before = (ledger / f"{handle}.reserve.json").exists()
    started = time.monotonic()
    candidate = service(args.binary, workspace, env, "assist", key=key, input={
        "task": "vision_atlas", "extraction_key": prepared["key"], "pages": pages,
    })
    call_seconds = time.monotonic() - started
    returned = candidate["input_locator"]["panels"]
    if ([(item["occurrence"], item["page"], item["ocr_receipt_id"]) for item in returned]
            != [(entry["occurrence"], entry["page"], entry["receipt_id"]) for entry in prepared["entries"]]):
        raise RuntimeError("Muse result is not bound to the approved OCR receipts")
    if candidate.get("charged_micro_usd") not in (0, None):
        raise RuntimeError("nonzero provider charge on a zero-dollar policy")
    result = {"wall_seconds": None if before else call_seconds, "candidate": candidate,
              "reserved": (ledger / f"{handle}.reserve.json").exists()}
    write(saved, result)
    return result


def evaluate(args, group, folder, prepared, reply):
    source_rows = {row["occurrence"]: row for row in read(Path(prepared["bundle"]) / "records.json")["sources"]}
    candidate = reply["candidate"]
    patches = {patch["slot"]: patch for patch in (candidate["result"] or {}).get("patches", ())}
    pages = []
    with zipfile.ZipFile(args.volume / EXTRA) as references:
        for slot, (row, entry) in enumerate(zip(group, prepared["entries"], strict=True), 1):
            source = source_rows[entry["occurrence"]]
            receipt = next(page for page in source["local_ocr"] if page["id"] == entry["receipt_id"])
            original = [line["text"] for line in receipt["lines"]]
            patch = patches.get(slot, {"fields": {}, "edits": []})
            changed = original.copy()
            for edit in patch["edits"]:
                changed[edit["line"]] = edit["text"]
            # Gold is opened only after the provider call is complete and
            # participates solely in this separate scoring step.
            fields, target, ref_sha = gold(args.volume, row, references)
            fields = {name: value for name, value in fields.items() if str(value or "").strip()}
            target = normalized(target)
            before = field_outcomes({"name": row["id"], "fields": fields, "corpus": row["source"]}, source)
            after = before.copy()
            for field, value in fields.items():
                proposal = patch["fields"].get(field)
                if proposal:
                    expected = scalar(str(value), field, row["source"])
                    after[field] = ("unsupported_reference" if expected is None else
                                    "correct" if scalar(proposal, field, row["source"]) == expected else "wrong")
            pages.append({
                "sha1": row["sha1"], "cohort": row["source"], "reference_sha256": ref_sha,
                "reference_chars": len(target), "pass_a_edits": distance(target, normalized(" ".join(original))) if target else None,
                "pass_b_edits": distance(target, normalized(" ".join(changed))) if target else None,
                "pass_a_fields": before, "pass_b_candidate_fields": after,
                "verified_fields": {field: "review_required" if status == "correct" else status
                                    for field, status in after.items()},
                "received_patch": slot in patches,
            })
    report = {"pages": pages, "provider_reason": candidate["reason"], "request_id": candidate["request_id"],
              "charged_micro_usd": candidate["charged_micro_usd"], "vision_timing": candidate.get("vision_timing"),
              "provider_reserved": reply["reserved"], "local_exports": len(prepared["export_hashes"]),
              "atlas_wall_seconds": reply["wall_seconds"],
              "native_through_atlas_measured_stage_sum_seconds": (
                  None if reply["wall_seconds"] is None
                  else prepared["native_to_publication_seconds"] + reply["wall_seconds"]
              )}
    write(folder / "scored.json", report)
    return report


def summarize(reports):
    pages = [page for report in reports for page in report["pages"]]
    cohorts = defaultdict(Counter)
    for page in pages:
        cohorts[page["cohort"]].update(documents=1, chars=page["reference_chars"],
                                       pass_a_edits=page["pass_a_edits"] or 0, pass_b_edits=page["pass_b_edits"] or 0)
    return {
        "assessed_documents": len(pages), "expected_documents": 80,
        "patches_returned": sum(page["received_patch"] for page in pages),
        "provider_reservations": sum(report["provider_reserved"] for report in reports),
        "provider_reasons": Counter(report["provider_reason"] or "accepted" for report in reports),
        "known_charges_micro_usd": sum(report["charged_micro_usd"] or 0 for report in reports),
        "unknown_charges": sum(report["charged_micro_usd"] is None for report in reports),
        "transcript_edits_by_cohort": cohorts,
        "field_outcomes": {metric: Counter(outcome for page in pages for outcome in page[metric].values())
                           for metric in ("pass_a_fields", "pass_b_candidate_fields", "verified_fields")},
        "atlas_timings": [{key: report[key] for key in ("request_id", "atlas_wall_seconds",
                           "native_through_atlas_measured_stage_sum_seconds")} for report in reports],
        "local_export_hashes_reconciled": sum(report["local_exports"] for report in reports),
        "qualification_result": "development evidence only",
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("volume", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("credential", type=Path)
    args = parser.parse_args()
    args.output = args.output.resolve(strict=True)
    if args.output.stat().st_mode & 0o077:
        raise ValueError("real-document screen requires a private evidence directory")
    rotation = args.volume / "doxray-qualification/rotating-200k-real-v2"
    groups = pin_sources(args.volume, rotation / "round-000004", args.output, args.binary)
    reports = []
    with warm_worker(args.output):
        local = os.environ.copy()
        local.pop("DOXRAY_PROVIDER_CONFIG", None)
        local.pop("DOXRAY_PROVIDER_CONFIG_DIR", None)
        for index, group in enumerate(groups, 1):
            folder = args.output / f"atlas-{index:02d}"
            folder.mkdir(mode=0o700, exist_ok=True)
            scored = folder / "scored.json"
            if scored.exists():
                report = read(scored)
            else:
                prepared = prepare(args, group, folder, local)
                reply = call_meta(args, folder, prepared, local)
                report = evaluate(args, group, folder, prepared, reply)
                print(json.dumps({"atlas": index, "documents": len(group), "wall_seconds": report["atlas_wall_seconds"],
                                  "result": report["provider_reason"] or "accepted"}), flush=True)
            reports.append(report)
            write(args.output / "summary.json", summarize(reports))
            if index == 1 and report["provider_reason"] is not None:
                raise RuntimeError("first real-document call needs reconciliation before any further egress")


if __name__ == "__main__":
    main()
