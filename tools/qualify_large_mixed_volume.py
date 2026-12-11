#!/usr/bin/env python3
"""Publish a large mixed-format archive and reconcile coverage end to end.

A ZIP of 4,000 members (text, CSV, JSON and one-page PDFs) is admitted with
256 occurrences per partition, every partition is published, and the root
report is reconciled by format, hash and disposition. Admission through root
publication is timed, and one partition's work RSS is measured.
"""

import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import time
import zipfile

TEXT = 2_500
CSV = 800
JSON = 500
PDF = 200
MEMBERS = TEXT + CSV + JSON + PDF
PER_PARTITION = 256
MEASURE = """\
import resource
import subprocess
import sys
from pathlib import Path
subprocess.run(sys.argv[2:], check=True, timeout=900)
Path(sys.argv[1]).write_text(str(resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss))
"""


def pdf_bytes(text):
    objects = [b"<< /Type /Catalog /Pages 2 0 R >>",
               b"<< /Type /Pages /Kids [4 0 R] /Count 1 >>",
               b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
               b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] "
               b"/Resources << /Font << /F1 3 0 R >> >> /Contents 5 0 R >>"]
    stream = f"BT /F1 12 Tf 42 740 Td ({text}) Tj ET\n".encode()
    objects.append(b"<< /Length " + str(len(stream)).encode() + b">>\nstream\n" + stream + b"endstream")
    data = bytearray(b"%PDF-1.7\n")
    offsets = []
    for marker, body in enumerate(objects, 1):
        offsets.append(len(data))
        data.extend(f"{marker} 0 obj\n".encode() + body + b"\nendobj\n")
    start = len(data)
    data.extend(f"xref\n0 {len(objects) + 1}\n0000000000 65535 f \n".encode())
    for offset in offsets:
        data.extend(f"{offset:010} 00000 n \n".encode())
    data.extend(f"trailer\n<< /Root 1 0 R /Size {len(objects) + 1} >>\nstartxref\n{start}\n%%EOF\n".encode())
    return bytes(data)


def run(*args, timeout=900):
    return subprocess.check_output(list(map(str, args)), timeout=timeout)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(mode=0o700)
    binary = args.binary.resolve()
    batch = root / "batch"
    archive = root / "mixed-volume.zip"
    expected = {}
    formats = {}
    with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=1) as output:
        ordinal = 0
        for kind, count in (("txt", TEXT), ("csv", CSV), ("json", JSON), ("pdf", PDF)):
            for index in range(1, count + 1):
                ordinal += 1
                name = f"{kind}-{index:05d}.{kind}"
                if kind == "txt":
                    body = f"Mixed volume text {index:05d} 105.00 USD\n".encode()
                elif kind == "csv":
                    body = f"name,amount\nAda,{index:05d}.00\n".encode()
                elif kind == "json":
                    body = json.dumps({"name": "Ada", "amount": index, "kind": "mixed"}).encode() + b"\n"
                else:
                    body = pdf_bytes(f"Mixed volume PDF page {index:05d}")
                expected[name] = hashlib.sha256(body).hexdigest()
                formats[name] = kind
                info = zipfile.ZipInfo(name, date_time=(2026, 1, 1, 0, 0, 0))
                info.compress_type = zipfile.ZIP_DEFLATED
                output.writestr(info, body)

    limits = root / "limits.json"
    limits.write_text(json.dumps({"occurrences": PER_PARTITION, "source_bytes": 1_000_000_000}))
    run(binary, "batch", batch, "configure-partitions", limits)
    started = time.monotonic()
    budget = sum(len(f"Mixed volume text {i:05d} 105.00 USD\n") for i in range(1, TEXT + 1)) + (4 << 20)
    intake = json.loads(run(binary, "batch", batch, "admit-zip", "mixed-volume.zip", archive, budget))
    admitted = time.monotonic()
    assert intake["discovery_complete"], intake
    assert intake["census"]["verified_payloads"] == MEMBERS, intake
    cutoff = json.loads(run(binary, "batch", batch, "seal"))
    assert cutoff["occurrences"] == MEMBERS + 1, cutoff
    partitions = cutoff["partitions"]
    sealed = time.monotonic()

    partition_rss = {}
    for partition in range(1, partitions + 1):
        rss = root / f"work-{partition}.rss-kib"
        if partition_rss:
            state = json.loads(run(binary, "batch", batch, "work", partition))
        else:
            state = json.loads(subprocess.check_output(
                [sys.executable, "-c", MEASURE, rss,
                 *map(str, [binary, "batch", batch, "work", partition])], timeout=900,
            ))
            partition_rss["partition_1"] = int(rss.read_text())
        assert state["status"] == "published", (partition, state)
    worked = time.monotonic()
    publish_rss = root / "publish.rss-kib"
    report = json.loads(subprocess.check_output(
        [sys.executable, "-c", MEASURE, publish_rss,
         *map(str, [binary, "batch", batch, "publish"])], timeout=900,
    ))
    published = time.monotonic()
    assert report["metrics"]["occurrences"] == MEMBERS + 1, report
    assert report["metrics"]["census"]["observed"] >= MEMBERS, report

    seen = {}
    dispositions = {}
    exceptions = 0
    for partition in range(1, partitions + 1):
        rows = [json.loads(line) for line in run(binary, "batch", batch, "records", partition).splitlines()]
        assert len(rows) <= PER_PARTITION, (partition, len(rows))
        exceptions += len(run(binary, "batch", batch, "exceptions", partition).splitlines())
        for row in rows:
            record = row["record"]
            if row["global_parent"] is None:
                continue
            assert record["source"]["sha256"] == expected[record["name"]], record
            seen[record["name"]] = record["analysis"]["format"]
            dispositions[record["analysis"]["format"]] = dispositions.get(
                record["analysis"]["format"], 0) + 1
    assert len(seen) == MEMBERS, len(seen)
    assert dispositions == {"text": TEXT, "csv": CSV, "json": JSON, "pdf": PDF}, dispositions
    assert exceptions == 1, exceptions

    summary = {
        "members": MEMBERS,
        "formats": {"text": TEXT, "csv": CSV, "json": JSON, "pdf": PDF},
        "partitions": partitions,
        "per_partition_limit": PER_PARTITION,
        "occurrences": report["metrics"]["occurrences"],
        "admission_seconds": round(admitted - started, 3),
        "work_seconds": round(worked - sealed, 3),
        "publish_seconds": round(published - worked, 3),
        "end_to_end_seconds": round(published - started, 3),
        "partition_1_max_rss_kib": partition_rss["partition_1"],
        "publish_max_rss_kib": int(publish_rss.read_text()),
        "exceptions": exceptions,
        "zip_wire_bytes": archive.stat().st_size,
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
