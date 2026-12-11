#!/usr/bin/env python3
"""Compare native PDF reading with the frozen DocLayNet raster cohort."""

import argparse
from collections import Counter, defaultdict
from pathlib import Path
import json
import subprocess
import time
import zipfile

from rapidfuzz.distance.Levenshtein import distance

from qualify_hybrid_accuracy import normalized, sha256, write_json


def pack_originals(originals, archive, references):
    manifest = {}
    payload_bytes = 0
    with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_STORED) as packed:
        for reference in references:
            stem = Path(reference["name"]).stem
            name = f"{stem}.pdf"
            document = originals.read(f"PDF/{name}")
            ref_data = originals.read(f"JSON/{stem}.json")
            digest = sha256(document)
            if (not document.startswith(b"%PDF-") or digest in manifest
                    or sha256(ref_data) != reference["reference_sha256"]):
                raise ValueError(f"invalid paired PDF or frozen reference for {name}")
            manifest[digest] = (name, reference)
            packed.writestr(name, document)
            payload_bytes += len(document)
    return manifest, payload_bytes


def read_group(binary, group, originals, references, fallback):
    group.mkdir()
    archive = group / "inputs.zip"
    batch = group / "batch"
    manifest, payload_bytes = pack_originals(originals, archive, references)

    def run(*args):
        return json.loads(subprocess.check_output([binary, "batch", batch, *map(str, args)], timeout=150))

    admission = run("admit-zip", "original-pdf-pairs", archive, payload_bytes)
    assert admission["discovery_complete"] and admission["census"]["verified_payloads"] == len(manifest)
    assert run("seal")["partitions"] == 1
    assert run("work", 1)["status"] == "published"
    shard = batch / "shards/00000001"
    assert not (shard / "provider-ledger-v1").exists()
    report = shard / "revisions/00000000000000000001"
    blocks = defaultdict(list)
    for block in json.loads((report / "evidence.json").read_bytes()):
        assert block["text_sha256"] == sha256(block["text"].encode())
        if block["locator"]["kind"] == "pdf_line":
            assert block["locator"]["page"] == 1
            blocks[block["occurrence"]].append(block)
    records = [record for record in json.loads((report / "report.json").read_bytes())["records"]
               if record["source"]["format"] == "pdf"]
    empty = [record["occurrence"] for record in records if not blocks[record["occurrence"]]]
    recognized = {}
    if fallback and empty:
        request = group / "request.json"
        write_json(request, {
            "revision": 1, "max_calls": 0, "occurrences": empty,
            "selection": {"kind": "custom", "plan": {
                "fields": [{"id": "page_title", "label": "Title", "kind": "text",
                            "description": "Printed document title"}],
                "recognize": True, "ocr_languages": references[0]["languages"], "formats": ["json"],
            }},
        })
        publication = run("extract", 1, "native-empty-fallback", request)
        assert publication["stage"] == "ready"
        pub = publication["publication"]
        bundle = shard / "extractions" / pub["id"] / "published"
        for artifact in pub["artifacts"]:
            assert sha256((bundle / artifact["name"]).read_bytes()) == artifact["sha256"]
        sources = json.loads((bundle / "records.json").read_bytes())["sources"]
        assert {source["occurrence"] for source in sources} == set(empty)
        assert not (shard / "provider-ledger-v1").exists()
        for source in sources:
            whole_pages = [receipt for receipt in source["local_ocr"] if receipt["crop"] == [0, 0, *receipt["size"]]]
            assert len(whole_pages) <= 1 and all(receipt["page"] == 1 for receipt in whole_pages)
            recognized[source["occurrence"]] = normalized(" ".join(
                line["text"] for receipt in whole_pages for line in receipt["lines"]
            ))
    for record in records:
        digest = record["source"]["sha256"]
        name, reference = manifest.pop(digest)
        assert record["name"] == name
        lines = sorted(blocks[record["occurrence"]], key=lambda block: block["block"])
        assert all(block["source_sha256"] == digest for block in lines)
        expected = normalized(reference["text"])
        found = normalized(" ".join(block["text"] for block in lines))
        expected_words = expected.split()
        found_words = found.split()
        matches = sum((Counter(expected_words) & Counter(found_words)).values())
        recognized_text = recognized.get(record["occurrence"], "")
        hybrid = found or recognized_text
        yield {
            "name": name, "pdf_sha256": digest, "paired_png_sha256": reference["sha256"],
            "language_route": reference["languages"], "ref_chars": len(expected),
            "char_errors": distance(expected, found), "exact": expected == found,
            "native_nonempty": bool(found), "native_blocks": len(lines),
            "reference_words": len(expected_words), "read_words": len(found_words),
            "matching_words": matches, "findings": [finding["code"] for finding in record["findings"]],
            "fallback_requested": record["occurrence"] in recognized,
            "fallback_nonempty": bool(recognized_text),
            "hybrid_char_errors": distance(expected, hybrid),
            "hybrid_exact": expected == hybrid,
        }
    assert not manifest


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("doclaynet_extra", type=Path)
    parser.add_argument("raster_run", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--fallback", action="store_true", help="run zero-call OCR for the PDFs without native text")
    args = parser.parse_args()
    args.output.mkdir(mode=0o700)
    start = time.monotonic()
    raw_reference = (args.raster_run / "gold.jsonl").read_bytes()
    references = [row for line in raw_reference.splitlines() if (row := json.loads(line))["corpus"] == "doclaynet"]
    raster = {row["sha256"]: row for line in (args.raster_run / "pages.jsonl").read_text().splitlines()
              if (row := json.loads(line))["corpus"] == "doclaynet"}
    assert len(references) == len(raster) == 542
    route_groups = defaultdict(list)
    for reference in references:
        route_groups[tuple(reference["languages"])].append(reference)
    groups = [selected[offset:offset + 32] for selected in route_groups.values()
              for offset in range(0, len(selected), 32)]
    rows = []
    with zipfile.ZipFile(args.doclaynet_extra) as originals, (args.output / "pages.jsonl").open("w") as log:
        for index, group_references in enumerate(groups, 1):
            group = args.output / f"group-{index:02}"
            group_start = time.monotonic()
            observed = list(read_group(args.binary, group, originals, group_references, args.fallback))
            elapsed = time.monotonic() - group_start
            for row in observed:
                prior = raster.pop(row["paired_png_sha256"])
                assert prior["reference_chars"] == row["ref_chars"]
                row["paired_ocr_char_errors"] = prior["char_errors"]
                row["batch_seconds"] = elapsed
                rows.append(row)
                log.write(json.dumps(row) + "\n")
            log.flush()
            print(f"{len(rows)}/{len(references)} paired PDFs", flush=True)
    assert not raster and len({row["pdf_sha256"] for row in rows}) == len(rows) == 542
    cgroup = next(line[3:] for line in Path("/proc/self/cgroup").read_text().splitlines() if line.startswith("0::"))
    controls = Path("/sys/fs/cgroup") / cgroup.lstrip("/")
    cpu = dict(line.split() for line in (controls / "cpu.stat").read_text().splitlines())
    characters = sum(row["ref_chars"] for row in rows)
    tokens = sum(row["reference_words"] + row["read_words"] for row in rows)
    summary = {
        "binary_sha256": sha256(args.binary.read_bytes()), "reference_manifest_sha256": sha256(raw_reference),
        "pdf_pages": len(rows), "native_nonempty": sum(row["native_nonempty"] for row in rows),
        "exact_transcripts": sum(row["exact"] for row in rows), "provider_calls": 0,
        "native_cer": sum(row["char_errors"] for row in rows) / characters,
        "paired_png_ocr_cer": sum(row["paired_ocr_char_errors"] for row in rows) / characters,
        "native_word_f1_ignoring_order": 2 * sum(row["matching_words"] for row in rows) / tokens,
        "elapsed_seconds": time.monotonic() - start, "cpu_seconds": int(cpu["usage_usec"]) / 1e6,
        "peak_memory_bytes": int((controls / "memory.peak").read_text()),
    }
    if args.fallback:
        summary["empty_native_fallback"] = {
            "pages_requested": sum(row["fallback_requested"] for row in rows),
            "nonempty_ocr_reads": sum(row["fallback_nonempty"] for row in rows),
            "hybrid_exact_transcripts": sum(row["hybrid_exact"] for row in rows),
            "hybrid_cer": sum(row["hybrid_char_errors"] for row in rows) / characters,
        }
    write_json(args.output / "summary.json", summary)
    print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
