#!/usr/bin/env python3
"""Check native TIFF accounting for curated scans and a large valid second frame."""

import argparse
import csv
import hashlib
import json
from pathlib import Path
import subprocess
import sys

from PIL import Image, ImageDraw


def samples(curated):
    manifest = curated / "high_quality_200k_manifest.tsv"
    selected = {}
    with manifest.open(encoding="utf-8", newline="") as file:
        for row in csv.DictReader(file, delimiter="\t"):
            kind = row["type"]
            if row["source"] != "rvl_cdip" or kind not in ("handwritten", "invoice") or kind in selected:
                continue
            path = (curated / row["curated_path"]).resolve()
            if not path.is_relative_to(curated) or hashlib.sha1(path.read_bytes()).hexdigest() != row["sha1"]:
                raise ValueError("curated input does not match manifest")
            selected[kind] = (path, row["sha1"])
            if len(selected) == 2:
                return selected
    raise ValueError("missing curated handwriting or invoice TIFF")


def write_packets(root, selected):
    with Image.open(selected["invoice"][0]) as image:
        invoice = image.convert("L")
    with Image.open(selected["handwritten"][0]) as image:
        handwritten = image.convert("L")
    duplex = root / "mixed-duplex.tif"
    blank = Image.new("L", invoice.size, 255)
    turned = handwritten.transpose(Image.Transpose.ROTATE_90)
    invoice.save(duplex, compression="tiff_deflate", save_all=True, append_images=[blank, turned])
    oversize = root / "oversized-second-frame.tif"
    large = Image.new("1", (10_000, 7_000), 1)
    ImageDraw.Draw(large).rectangle((800, 800, 1700, 1800), fill=0)
    # A valid multipage TIFF tests the later-frame cap after a small first
    # image has passed the dimension check.
    small = invoice.convert("1")
    small.save(oversize, compression="group4", save_all=True, append_images=[large])
    with Image.open(oversize) as check:
        assert check.n_frames == 2
        check.seek(1)
        assert check.size == (10_000, 7_000)
    return duplex, oversize


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("curated", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(mode=0o700)
    selected = samples(args.curated.resolve())
    duplex, oversized = write_packets(root, selected)
    inputs = {
        "curated-handwritten": selected["handwritten"][0], "curated-invoice": selected["invoice"][0],
        "duplex": duplex, "oversized": oversized,
    }
    workspace = root / "workspace"
    command = args.binary.resolve(), "workspace", workspace
    receipts = {}
    for name, path in inputs.items():
        reply = subprocess.check_output([*command, "admit", name, path], timeout=45)
        receipt = json.loads(reply)
        assert receipt["source"]["sha256"] == hashlib.sha256(path.read_bytes()).hexdigest()
        receipts[receipt["occurrence"]] = name
    subprocess.check_call([*command, "start", "tiff-native-v1"], stdout=subprocess.DEVNULL, timeout=45)
    timing = root / "work-rss-kib.txt"
    measured = """\
import resource
import subprocess
import sys
from pathlib import Path
subprocess.run(sys.argv[2:], check=True, timeout=75)
Path(sys.argv[1]).write_text(str(resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss))
"""
    work = subprocess.check_output(
        [sys.executable, "-c", measured, timing, *command, "work"], timeout=90,
    )
    assert json.loads(work)["phase"] == "published", work
    report = json.loads(subprocess.check_output([*command, "report", "1"], timeout=45))
    evidence = {}
    for record in report["records"]:
        name = receipts[record["occurrence"]]
        assert record["disposition"] == "pending", record
        evidence[name] = record["findings"]
        if name == "oversized":
            assert record["analysis"].get("physical_units") is None
            assert any(
                item["code"] == "native_read_unavailable"
                and "10000" in item["detail"] and "7000" in item["detail"]
                for item in record["findings"]
            ), record
        else:
            if name == "duplex":
                assert record["analysis"]["physical_units"] == 3, record
            else:
                assert record["analysis"]["physical_units"] >= 1, record
            assert any(item["code"] == "recognition_required" for item in record["findings"]), record
    assert len(evidence) == len(inputs)
    result = {
        "verified_receipts": len(evidence), "duplex_frames": 3, "oversized_pixels": 70_000_000,
        "native_work_max_rss_kib": int(timing.read_text()),
        "curated_sha1": {name: digest for name, (_, digest) in selected.items()},
        "findings": evidence,
    }
    (root / "summary.json").write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(result))


if __name__ == "__main__":
    main()
