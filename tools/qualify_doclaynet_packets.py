#!/usr/bin/env python3
"""Compare native packet decisions on a frozen, provider-free DocLayNet test sample."""

import argparse
import collections
import hashlib
import itertools
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
import zipfile


CHUNKS = (1, 2, 3, 4, 5, 6)
PAIRS_PER_CATEGORY = 5
SAMPLE_ID = "doxray-doclaynet-packets-v1"


def sample_documents(images, split):
    groups = collections.defaultdict(lambda: collections.defaultdict(dict))
    for row in images:
        if row["precedence"] == 0:
            pages = groups[row["doc_category"]][row["doc_name"]]
            pages[row["page_no"]] = row["file_name"]

    for category, documents in sorted(groups.items()):
        passages = []
        for document, pages in documents.items():
            minimum = 3 if split == "test" else 4
            for first in sorted(pages):
                if all(first + offset in pages for offset in range(minimum)):
                    passages.append((document, [pages[first + offset] for offset in range(minimum)]))
                    break
        passages.sort(
            key=lambda passage: hashlib.sha256(
                f"{SAMPLE_ID}\0{category}\0{passage[0]}".encode()
            ).digest()
        )
        for index, (left, right) in enumerate(
            itertools.islice(zip(passages[::2], passages[1::2]), PAIRS_PER_CATEGORY)
        ):
            if split == "test":
                yield category, [left, right], [4]
            else:
                # Throw away no short document after pairing: each side is
                # already four pages long and every chosen cut has support.
                cut = 2 + index % 3
                yield category, [(left[0], left[1][:cut]), (right[0], right[1][:6 - cut])], [cut + 1]
        if split != "test":
            for control in passages[PAIRS_PER_CATEGORY * 2:PAIRS_PER_CATEGORY * 2 + 2]:
                yield category, [control], []


def metrics(predictions, gold):
    true_positive = false_positive = false_negative = exact = 0
    for predicted, expected in zip(predictions, gold, strict=True):
        true_positive += len(predicted & expected)
        false_positive += len(predicted - expected)
        false_negative += len(expected - predicted)
        exact += predicted == expected
    precision_base = true_positive + false_positive
    recall_base = true_positive + false_negative
    f1_base = 2 * true_positive + false_positive + false_negative
    return {
        "packets": len(gold),
        "true_positive": true_positive,
        "false_splits": false_positive,
        "false_merges": false_negative,
        "exact_packets": exact,
        "precision": true_positive / precision_base if precision_base else None,
        "recall": true_positive / recall_base if recall_base else None,
        "f1": 2 * true_positive / f1_base if f1_base else None,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("corpus", type=Path, help="directory with both DocLayNet ZIP archives")
    parser.add_argument("output", type=Path, help="new fixture and evidence directory")
    parser.add_argument("--split", choices=("test", "val"), default="test")
    args = parser.parse_args()
    binary, output = args.binary.resolve(), args.output.resolve()
    output.mkdir(mode=0o700)
    workspace = output / "workspace"
    env = os.environ.copy()
    env.pop("DOXRAY_PROVIDER_CONFIG", None)

    def run(*command, **kwargs):
        return subprocess.check_output(
            [binary, *map(str, command)], timeout=90, env=env, **kwargs
        )

    def preview(occurrence, chunk):
        request = {"version": 1, "operation": "pdf_packet", "occurrence": occurrence, "chunk": chunk}
        response = json.loads(run("service-v1", workspace, input=json.dumps(request).encode() + b"\n"))
        if "error" in response:
            raise RuntimeError(response["error"])
        return response["result"]

    started = time.monotonic()
    manifest = []
    with (
        zipfile.ZipFile(args.corpus / "DocLayNet_core.zip") as core,
        zipfile.ZipFile(args.corpus / "DocLayNet_extra.zip") as extra,
    ):
        images = json.loads(core.read(f"COCO/{args.split}.json"))["images"]
        if args.split == "val":
            used = {row["doc_name"] for row in json.loads(core.read("COCO/test.json"))["images"]}
            images = [row for row in images if row["doc_name"] not in used]
        for category, passages, gold in sample_documents(images, args.split):
            occurrence = len(manifest) + 1
            source_names = [name for _, pages in passages for name in pages]
            packet = output / f"packet-{occurrence:02}.pdf"
            with tempfile.TemporaryDirectory(dir=output) as tmp:
                pages = []
                for page, name in enumerate(source_names, 1):
                    path = Path(tmp) / f"{page}.pdf"
                    path.write_bytes(extra.read(f"PDF/{Path(name).stem}.pdf"))
                    pages.append(path)
                subprocess.run(
                    ["qpdf", "--deterministic-id", "--empty", "--pages", *pages, "--", packet],
                    check=True,
                )
            receipt = json.loads(run("workspace", workspace, "admit", f"packet-{occurrence}", packet))
            assert receipt["occurrence"] == occurrence
            manifest.append({
                "occurrence": occurrence,
                "category": category,
                "source_documents": [document for document, _ in passages],
                "source_pages": source_names,
                "packet_sha256": hashlib.sha256(packet.read_bytes()).hexdigest(),
                "gold": gold,
            })

    if not manifest:
        raise RuntimeError("no eligible held-out document pairs")
    (output / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    results = []
    for entry in manifest:
        count = len(entry["source_pages"])
        previews = [preview(entry["occurrence"], size) for size in CHUNKS if size <= count]
        first = previews[0]
        if not all(other == first for other in previews[1:]):
            raise RuntimeError(f"chunk decisions differ for packet {entry['occurrence']}")
        assert first["source_sha256"] == entry["packet_sha256"]
        pages = first["pages"]
        assert len(pages) == count and first["provisional"]
        starts = (first["partitions"] or {}).get("start_pages", [])
        results.append({
            **entry,
            "predicted": [page for page in starts if page != 1],
            "folio_resets": first.get("folio_resets", []),
            "readable_pages": sum(page["readable"] for page in pages),
            "numbered_pages": sum(page["page_number"] is not None for page in pages),
            "identified_pages": sum(page["document_key"] is not None for page in pages),
        })
    (output / "packet-results.json").write_text(json.dumps(results, indent=2) + "\n")

    def score(rows, method):
        return metrics([set(method(row)) for row in rows], [set(row["gold"]) for row in rows])

    categories = {
        category: score(list(rows), lambda row: row["predicted"])
        for category, rows in itertools.groupby(results, key=lambda row: row["category"])
    }
    summary = {
        "sample": SAMPLE_ID,
        "split": args.split,
        "chunk_sizes": CHUNKS,
        "previews": sum(len(row["source_pages"]) for row in results),
        "algorithm_b": score(results, lambda row: row["predicted"]),
        "independent_pages": score(results, lambda row: range(2, len(row["source_pages"]) + 1)),
        "never_split": score(results, lambda _: ()),
        "by_category": categories,
        "readable_pages": sum(row["readable_pages"] for row in results),
        "numbered_pages": sum(row["numbered_pages"] for row in results),
        "identified_pages": sum(row["identified_pages"] for row in results),
        "folio_reset_cues": sum(len(row["folio_resets"]) for row in results),
        "elapsed_seconds": round(time.monotonic() - started, 3),
    }
    (output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
