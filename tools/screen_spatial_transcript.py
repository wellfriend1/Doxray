#!/usr/bin/env python3
"""Separate ordering and character coverage on held-out forms and receipts."""

import argparse
from collections import Counter, defaultdict
import hashlib
import json
from pathlib import Path
from statistics import median
import time

from rapidfuzz.distance.Levenshtein import distance

from qualify_curated_receipts import resolve_under, sha256
from qualify_hybrid_accuracy import normalized, write_json
from qualify_rotating_accuracy import process, read_inventory, request_for, warm_worker


def spatial_text(parts):
    if not parts:
        return ""
    tolerance = median(box[3] - box[1] for _, box in parts) * 0.42

    def center(part):
        return (part[1][1] + part[1][3]) / 2

    pending = sorted(parts, key=center)
    ordered = []
    first = 0
    while first < len(pending):
        limit = center(pending[first]) + tolerance
        end = first + 1
        while end < len(pending) and center(pending[end]) <= limit:
            end += 1
        ordered.extend(text for text, _ in sorted(pending[first:end], key=lambda part: part[1][0]))
        first = end
    return normalized(" ".join(ordered))


def reference_parts(data, cohort, size):
    reference_size = ((data["image_size"]["width"], data["image_size"]["height"])
                      if cohort == "sroie" else (1000, 1000))
    sx, sy = (current / original for current, original in zip(size, reference_size, strict=True))
    return [(word, [x0 * sx, y0 * sy, x1 * sx, y1 * sy])
            for word, (x0, y0, x1, y1) in zip(data["words"], data["bboxes"], strict=True)
            if word.strip() and x0 <= x1 and y0 <= y1]


def ocr_parts(receipt):
    parts = []
    for line in receipt["lines"]:
        encoded = line["text"].encode()
        parts.extend((encoded[word["start"]:word["end"]].decode(), word["bounds"])
                     for word in line["words"])
    return parts


def form_linked_text(lines):
    """Read a separately detected answer immediately after its printed label."""
    labels = {index for index, line in enumerate(lines)
              if line["text"].rstrip().endswith((":", "?")) and 1 <= len(line["text"].split()) <= 10}
    if not labels or len(lines) > 512:
        return normalized(" ".join(line["text"] for line in lines)), 0
    heights = [line["bounds"][3] - line["bounds"][1] for line in lines]
    unit = max(1, median(heights))
    edges = []
    for label in labels:
        left, top, right, bottom = lines[label]["bounds"]
        middle = (top + bottom) / 2
        for value, line in enumerate(lines):
            if value in labels or not line["text"].strip():
                continue
            x0, y0, x1, y1 = line["bounds"]
            row_offset = abs((y0 + y1) / 2 - middle)
            gap = x0 - right
            if 0 <= gap <= 5 * unit and row_offset <= 0.55 * unit:
                edges.append(((gap + 2 * row_offset) / unit, label, value))
            lower_gap = y0 - bottom
            left_offset = abs(x0 - left)
            if 0 <= lower_gap <= 1.35 * unit and left_offset <= 0.8 * unit:
                edges.append((2 + (lower_gap + left_offset) / unit, label, value))
    links = {}
    taken = set()
    for _, label, value in sorted(edges):
        if label not in links and value not in taken:
            links[label] = value
            taken.add(value)
    ordered = []
    for index, line in enumerate(lines):
        if index not in taken:
            ordered.append(line["text"])
            if index in links:
                ordered.append(lines[links[index]]["text"])
    return normalized(" ".join(ordered)), len(links)


def score(observed, ordered, target, target_ordered):
    expected = Counter(target.replace(" ", ""))
    actual = Counter(observed.replace(" ", ""))
    lost = sum((expected - actual).values())
    extra = sum((actual - expected).values())
    return {
        "reference_chars": len(target),
        "frozen_order_edits": distance(target, observed),
        "geometric_candidate_edits": distance(target, ordered),
        "both_visually_ordered_edits": distance(target_ordered, ordered),
        "reference_order_change_edits": distance(target, target_ordered),
        "character_count_lower_bound_no_spaces": max(lost, extra),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("volume", type=Path)
    parser.add_argument("selection", type=Path, help="completed compact-head paired screen configuration")
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    args.output.mkdir(mode=0o700, exist_ok=True)
    config = json.loads(args.selection.read_bytes())
    if sha256(args.binary) != config["binary_sha256"]:
        raise ValueError("the transcript screen must use the paired development baseline")
    selection = config["selected_groups"]
    wanted = set(selection["funsd"] + selection["sroie"])
    inventory = args.volume / "doxray-qualification/rotating-200k-real-v2/real-input-inventory.tsv"
    if sha256(inventory) != config["inventory_sha256"]:
        raise ValueError("development inventory changed")
    rows = [row for row in read_inventory(inventory) if row["sha1"] in wanted]
    if len(rows) != 16 or {row["source"] for row in rows} != {"funsd", "sroie"}:
        raise ValueError("expected the eight development forms and eight receipts")
    groups = defaultdict(Counter)
    cgroup = next(line[3:] for line in Path("/proc/self/cgroup").read_text().splitlines() if line.startswith("0::"))
    controls = Path("/sys/fs/cgroup") / cgroup.lstrip("/")
    with (args.output / "pages.jsonl").open("a+b") as log, warm_worker(args.output):
        log.seek(0)
        prior = []
        while line := log.readline():
            if not line.endswith(b"\n"):
                log.truncate(log.tell() - len(line))
                break
            prior.append(json.loads(line))
        if [entry["sha1"] for entry in prior] != [row["sha1"] for row in rows[:len(prior)]]:
            raise ValueError("retained evidence differs from the selected development documents")
        for previous in prior:
            groups[previous["cohort"]].update(previous["scores"], documents=1)
        for row in rows[len(prior):]:
            path = resolve_under(args.volume / "curated", row["curated_path"])
            with path.open("rb") as file:
                if hashlib.file_digest(file, "sha1").hexdigest() != row["sha1"]:
                    raise ValueError("curated source changed")
            cohort = row["source"]
            evidence = {"id": row["id"], "sha1": row["sha1"], "cohort": cohort}
            source = process(args.binary, args.output, path, sha256(path), request_for(cohort), evidence,
                             controls=controls)
            pages = [page for page in source.get("local_ocr", []) if page["crop"] == [0, 0, *page["size"]]]
            if len(pages) != 1:
                raise ValueError("expected one whole-page OCR receipt")
            page = pages[0]
            observed = normalized(" ".join(line["text"] for line in page["lines"]))
            started = time.monotonic_ns()
            ordered = spatial_text(ocr_parts(page))
            evidence["candidate_order_ns"] = time.monotonic_ns() - started
            started = time.monotonic_ns()
            linked, links = form_linked_text(page["lines"])
            evidence["form_links_ns"] = time.monotonic_ns() - started
            # The candidate transcript above reads only OCR geometry.
            reference = resolve_under(args.volume / "pool", row["sidecar"]).read_bytes()
            data = json.loads(reference)
            target = normalized(" ".join(data["words"]))
            target_ordered = spatial_text(reference_parts(data, cohort, page["size"]))
            counts = score(observed, ordered, target, target_ordered)
            counts.update(form_links_edits=distance(target, linked), linked_labels=links)
            groups[cohort].update(counts, documents=1)
            evidence.update(scores=counts, reference_sha256=hashlib.sha256(reference).hexdigest())
            log.write((json.dumps(evidence) + "\n").encode())
            log.flush()
    report = {"documents": len(rows), "cohorts": groups, "provider_calls": 0}
    write_json(args.output / "summary.json", report)
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
