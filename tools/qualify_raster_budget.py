#!/usr/bin/env python3
"""Probe raster inputs at and beyond the native decode budget.

A valid image under the 60-million-pixel inventory cap, a PNG that declares
144 million pixels with almost no data, and a JPEG that declares 400 million
pixels are admitted together. Analysis and page_plan must refuse the oversized
rasters explicitly without allocating them or crashing.
"""

import argparse
import io
import json
from pathlib import Path
import struct
import subprocess
import sys
import zlib

MEASURE = """\
import resource
import subprocess
import sys
from pathlib import Path
started = __import__("time").monotonic()
subprocess.run(sys.argv[2:], check=True, timeout=300)
Path(sys.argv[1]).write_text(str(resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss) + " "
                             + str(__import__("time").monotonic() - started))
"""


def chunk(kind, body):
    return (struct.pack(">I", len(body)) + kind + body
            + struct.pack(">I", zlib.crc32(kind + body) & 0xFFFFFFFF))


def declared_png(width, height):
    header = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header)
            + chunk(b"IDAT", zlib.compress(b"")) + chunk(b"IEND", b""))


def declared_jpeg(width, height):
    app0 = b"\xff\xe0" + struct.pack(">H", 16) + b"JFIF\x00\x01\x01\x00\x00\x01\x00\x01\x00\x00"
    sof = b"\xff\xc0" + struct.pack(">H", 11) + b"\x08" + struct.pack(">HH", height, width) + b"\x01\x01\x11\x00"
    return b"\xff\xd8" + app0 + sof + b"\xff\xd9"


def run(*args, timeout=180):
    return subprocess.check_output(list(map(str, args)), timeout=timeout)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(mode=0o700)
    binary = args.binary.resolve()
    inputs = root / "inputs"
    inputs.mkdir()

    from PIL import Image
    Image.new("L", (7600, 7600), 255).save(inputs / "near-cap.png")
    (inputs / "declared.png").write_bytes(declared_png(12_000, 12_000))
    (inputs / "declared.jpg").write_bytes(declared_jpeg(20_000, 20_000))
    (inputs / "control.txt").write_bytes(b"Raster budget control 105.00 USD\n")

    workspace = root / "workspace"
    command = binary, "workspace", workspace
    receipts = {}
    for path in sorted(inputs.iterdir()):
        reply = json.loads(run(*command, "admit", path.name, path))
        receipts[reply["occurrence"]] = path.name
    run(*command, "seal", "document-analysis")
    run(*command, "start", "raster-budget")
    measure = root / "work.measure"
    status = json.loads(subprocess.check_output(
        [sys.executable, "-c", MEASURE, measure, *map(str, command + ("work",))], timeout=600,
    ))
    assert status["phase"] == "published", status
    peak_kib, seconds = (float(value) for value in measure.read_text().split())

    report = json.loads(run(*command, "report", 1))
    records = {record["name"]: record for record in report["records"]}
    assert records["control.txt"]["disposition"] == "observed"
    near = records["near-cap.png"]
    assert near["disposition"] == "pending", near
    assert "recognition_required" in [finding["code"] for finding in near["findings"]], near
    oversized = {}
    for name in ("declared.png", "declared.jpg"):
        record = records[name]
        assert record["disposition"] == "pending", (name, record["disposition"])
        findings = [finding["code"] for finding in record["findings"]]
        assert "native_read_unavailable" in findings, (name, findings)
        detail = next(finding["detail"] for finding in record["findings"]
                      if finding["code"] == "native_read_unavailable")
        assert any(token in detail.lower() for token in ("pixel", "60", "limit", "image")), detail
        oversized[name] = detail

    def page_plan(occurrence, budget):
        request = {"version": 1, "operation": "page_plan", "occurrence": occurrence,
                   "page": 1, "pixel_budget": budget}
        reply = subprocess.run(
            [str(binary), "service-v1", str(workspace)],
            input=json.dumps(request).encode() + b"\n", capture_output=True, timeout=60,
        )
        parsed = json.loads(reply.stdout)
        if "result" in parsed:
            return {"planned": True, "skipped": parsed["result"].get("skipped_render_objects")}
        return {"planned": False, "code": parsed["error"]["code"],
                "message": parsed["error"]["message"][:160]}

    occurrence_of = {name: occurrence for occurrence, name in receipts.items()}
    near_plan = page_plan(occurrence_of["near-cap.png"], 4_000_000)
    over_plan = page_plan(occurrence_of["declared.png"], 4_000_000)
    for plan in (near_plan, over_plan):
        assert not plan["planned"], plan
        assert plan["code"] == "invalid_request", plan
        assert "PDF" in plan["message"], plan

    summary = {
        "near_cap_pixels": 7600 * 7600,
        "declared_png_pixels": 12000 * 12000,
        "declared_jpeg_pixels": 20000 * 20000,
        "oversized_findings": oversized,
        "near_cap_plan": near_plan,
        "declared_png_plan": over_plan,
        "work_seconds": round(seconds, 3),
        "work_max_rss_kib": int(peak_kib),
        "occurrences": len(report["records"]),
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
