#!/usr/bin/env python3
"""Score Doxray's provisional pagination cues against the public WooIR gold labels."""

import argparse
from collections import defaultdict
import csv
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile


MAX_PACKET = 1024
ENGLISH = re.compile(r"page:?\s+([0-9]+)(?:\s+of\s+([0-9]+))?", re.I | re.ASCII)
DUTCH = re.compile(r"pagina:?\s+([0-9]+)(?:\s+van\s+([0-9]+))?", re.I | re.ASCII)
MAIL_LABELS = {
    "from": "sender", "van": "sender",
    "sent": "time", "verzonden": "time", "datum": "time",
    "to": "recipient", "aan": "recipient",
    "subject": "subject", "onderwerp": "subject",
}


def cue(lines, patterns):
    numbers = set()
    for line in lines:
        for pattern in patterns:
            match = pattern.fullmatch(line)
            if match:
                number = int(match[1])
                total = int(match[2] or match[1])
                if 0 < number <= total <= 2**32 - 1:
                    numbers.add(number)
    return {
        "document_key": None,
        "page_number": numbers.pop() if len(numbers) == 1 else None,
        "static_labels": [],
        "readable": bool(lines),
    }


def score(expected, predicted):
    tp = fp = fn = exact = 0
    for gold, cuts in zip(expected, predicted, strict=True):
        tp += len(gold & cuts)
        fp += len(cuts - gold)
        fn += len(gold - cuts)
        exact += gold == cuts
    return {
        "true_positive": tp,
        "false_splits": fp,
        "false_merges": fn,
        "exact_streams": exact,
        "precision": tp / (tp + fp) if tp + fp else None,
        "recall": tp / (tp + fn) if tp + fn else None,
        "f1": 2 * tp / (2 * tp + fp + fn) if tp + fp + fn else None,
    }


def sha256(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def email_header(lines):
    fields = set()
    for line in lines[:6]:
        label, separator, value = line.partition(":")
        key = MAIL_LABELS.get(label.rstrip().casefold())
        if key and separator and value.strip():
            fields.add(key)
    return len(fields) == 4


def experimental_packet(pages, email_starts):
    transitions = []
    for left, right, email_start in zip(pages[:-1], pages[1:], email_starts[1:], strict=True):
        cut, follow = -4, 0
        if left["readable"] and right["readable"]:
            previous, current = left["page_number"], right["page_number"]
            continued = previous is not None and current == previous + 1
            if continued:
                follow += 5
            elif previous is not None and current == 1:
                cut += 6
            if email_start and not continued:
                cut += 10
        transitions.append([cut, follow, cut, follow])
    return {
        "initial": [0, None], "terminal": [0, 0], "start_states": [True, False],
        "transitions": transitions,
    }


def solve(service, pages, email_starts=None, max_packet=MAX_PACKET):
    starts = set()
    comparisons = 0
    # Reuse the end page as the next start page so every edge reaches the
    # scorer, including edges across the service's physical-page limit.
    for first in range(0, len(pages) - 1, max_packet - 1):
        window = pages[first:first + max_packet]
        if email_starts is None:
            base = {"version": 1, "operation": "segment_cues", "pages": window}
        else:
            packet = experimental_packet(window, email_starts[first:first + max_packet])
            base = {"version": 1, "operation": "segment_packet", "packet": packet}
        results = []
        for chunk in sorted({1, min(17, len(window)), len(window)}):
            request = {**base, "chunk": chunk}
            service.stdin.write(json.dumps(request) + "\n")
            service.stdin.flush()
            response = json.loads(service.stdout.readline())
            result = response.get("result")
            if not result or not result["provisional"] or not result["suggestion"]:
                raise ValueError(f"packet scorer did not return a provisional partition: {response}")
            results.append(result["suggestion"])
            comparisons += 1
        if any(result != results[0] for result in results):
            raise ValueError("packet scorer changed its decision across chunk sizes")
        starts.update(first + page for page in results[0]["start_pages"] if page > 1)
    return starts, comparisons


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("transcripts", type=Path, help="the published test.csv")
    parser.add_argument("gold", type=Path, help="the corresponding gold_standard.json")
    parser.add_argument("output", type=Path)
    parser.add_argument("--whole-graphs", action="store_true", help="test up to 8,192 pages in a single two-state graph")
    args = parser.parse_args()
    gold = json.loads(args.gold.read_bytes())
    groups = defaultdict(list)
    csv.field_size_limit(16 << 20)
    with args.transcripts.open(encoding="utf-8", newline="") as source:
        for row in csv.DictReader(source):
            lines = [part.strip() for part in row["text"].splitlines() if part.strip()]
            groups[row["name"]].append((int(row["page"]), int(row["label"]), lines))
    if groups.keys() != gold.keys():
        raise ValueError("the published transcript and gold stream inventories differ")
    cohorts = {"english": (ENGLISH,), "english_and_dutch": (ENGLISH, DUTCH)}
    predicted = defaultdict(list)
    identified = defaultdict(int)
    expected = []
    total_pages = truncated_prefixes = windowed_streams = comparisons = 0
    email_header_pages = whole_long_graphs = 0
    env = os.environ.copy()
    env.pop("DOXRAY_PROVIDER_CONFIG", None)
    with tempfile.TemporaryDirectory(prefix="doxray-wooir-", dir=args.output.parent) as root:
        with subprocess.Popen(
            [args.binary.resolve(), "service-v1", Path(root)],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, env=env,
        ) as service:
            for name, rows in sorted(groups.items()):
                physical, labels, lines = zip(*sorted(rows))
                contiguous = tuple(range(physical[0], physical[0] + len(rows)))
                if list(labels) != gold[name] or physical != contiguous:
                    raise ValueError(f"the published page order or labels differ for stream {name}")
                if any(label not in (0, 1) for label in labels):
                    raise ValueError(f"unknown boundary label in stream {name}")
                total_pages += len(rows)
                truncated_prefixes += physical[0] != 1
                windowed_streams += len(rows) > MAX_PACKET
                expected.append({position for position, label in enumerate(labels, 1) if position > 1 and label})
                predicted["split_every_page"].append(set(range(2, len(rows) + 1)))
                predicted["never_split"].append(set())
                cues_by_cohort = {
                    cohort: [cue(page, patterns) for page in lines]
                    for cohort, patterns in cohorts.items()
                }
                for cohort, cues in cues_by_cohort.items():
                    identified[cohort] += sum(page["page_number"] is not None for page in cues)
                    decisions, checks = solve(service, cues)
                    predicted[cohort].append(decisions)
                    comparisons += checks
                headers = [email_header(page) for page in lines]
                email_header_pages += sum(headers)
                max_packet = 8192 if args.whole_graphs else MAX_PACKET
                whole_long_graphs += MAX_PACKET < len(rows) <= max_packet
                decisions, checks = solve(
                    service, cues_by_cohort["english_and_dutch"], headers, max_packet
                )
                predicted["english_dutch_and_email_header"].append(decisions)
                comparisons += checks
            service.stdin.close()
            if service.wait() != 0:
                raise RuntimeError("Doxray exited unsuccessfully")
    result = {
        "streams": len(groups),
        "pages": total_pages,
        "streams_with_non_one_first_page": truncated_prefixes,
        "streams_composed_from_overlapping_windows": windowed_streams,
        "streams_tested_as_whole_long_graphs": whole_long_graphs,
        "serial_chunk_comparisons": comparisons,
        "email_header_pages": email_header_pages,
        "numbered_pages": dict(identified),
        "scores": {name: score(expected, cuts) for name, cuts in predicted.items()},
        "sha256": {
            role: sha256(path)
            for role, path in (("transcripts", args.transcripts), ("gold", args.gold), ("binary", args.binary))
        },
    }
    args.output.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(result))


if __name__ == "__main__":
    main()
