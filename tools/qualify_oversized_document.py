#!/usr/bin/env python3
"""Qualify oversized native work: a PDF beyond the bounded page window and
partition limits outside the supported envelope.

The batch must analyze the first 4096 pages, mark the remainder pending with an
explicit finding, publish the partition, and refuse partition limits that
exceed the supported envelope.
"""

import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys

PAGES = 4097
ANALYSIS_PAGES = 4096


def pdf(path, tag, pages):
    objects = [b"<< /Type /Catalog /Pages 2 0 R >>"]
    kids = " ".join(f"{4 + 2 * page} 0 R" for page in range(pages))
    objects.append(f"<< /Type /Pages /Kids [{kids}] /Count {pages} >>".encode())
    objects.append(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>")
    for page in range(pages):
        content = 5 + 2 * page
        objects.append((
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] "
            f"/Resources << /Font << /F1 3 0 R >> >> /Contents {content} 0 R >>"
        ).encode())
        stream = f"BT /F1 12 Tf 42 740 Td ({tag} page {page + 1}) Tj ET\n".encode()
        objects.append(f"<< /Length {len(stream)} >>\nstream\n".encode() + stream + b"endstream")
    data = bytearray(b"%PDF-1.7\n")
    offsets = []
    for marker, body in enumerate(objects, 1):
        offsets.append(len(data))
        data.extend(f"{marker} 0 obj\n".encode() + body + b"\nendobj\n")
    start = len(data)
    data.extend(f"xref\n0 {len(objects) + 1}\n0000000000 65535 f \n".encode())
    for offset in offsets:
        data.extend(f"{offset:010} 00000 n \n".encode())
    data.extend(
        f"trailer\n<< /Root 1 0 R /Size {len(objects) + 1} >>\nstartxref\n{start}\n%%EOF\n".encode()
    )
    path.write_bytes(data)


def run(*args, success=True, timeout=300):
    result = subprocess.run(list(map(str, args)), capture_output=True, timeout=timeout)
    if (result.returncode == 0) != success:
        raise RuntimeError((args, result.returncode, result.stdout, result.stderr))
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(mode=0o700)
    binary = args.binary.resolve()
    batch = root / "batch"

    limits = root / "limits.json"
    limits.write_text(json.dumps({"occurrences": 128, "source_bytes": 2_000_000_000}))
    accepted = json.loads(run(binary, "batch", batch, "configure-partitions", limits).stdout)
    assert accepted == {"occurrences": 128, "source_bytes": 2_000_000_000}, accepted

    refusals = {}
    for name, payload in (
        ("too_many_occurrences", {"occurrences": 257, "source_bytes": 2_000_000_000}),
        ("too_many_bytes", {"occurrences": 128, "source_bytes": 13_000_000_000}),
        ("too_few_occurrences", {"occurrences": 63, "source_bytes": 2_000_000_000}),
        ("zero_bytes", {"occurrences": 128, "source_bytes": 0}),
    ):
        path = root / f"{name}.json"
        path.write_text(json.dumps(payload))
        result = run(binary, "batch", batch, "configure-partitions", path, success=False)
        assert result.returncode != 0, name
        refusals[name] = result.stderr.decode().strip()

    oversized = root / "oversized.pdf"
    pdf(oversized, "Oversized native document", PAGES)
    small = root / "small.txt"
    small.write_bytes(b"Oversized qualification companion document\n")
    run(binary, "batch", batch, "admit", oversized.name, oversized)
    run(binary, "batch", batch, "admit", small.name, small)
    run(binary, "batch", batch, "append", "1")
    seal = json.loads(run(binary, "batch", batch, "seal").stdout)
    assert seal["occurrences"] == 2 and seal["partitions"] == 1, seal

    rss = root / "work.rss-kib"
    measure = (
        "import resource, subprocess, sys\n"
        "from pathlib import Path\n"
        "subprocess.run(sys.argv[2:], check=True, timeout=600)\n"
        "Path(sys.argv[1]).write_text(str(resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss))\n"
    )
    work = json.loads(subprocess.check_output(
        [sys.executable, "-c", measure, rss,
         *map(str, [binary, "batch", batch, "work", "1"])], timeout=600,
    ))
    peak_kib = int(rss.read_text())
    assert work["status"] == "published", work

    rows = [json.loads(line) for line in run(binary, "batch", batch, "records", "1").stdout.splitlines()]
    assert len(rows) == 2, len(rows)
    by_name = {row["record"]["name"]: row["record"] for row in rows}
    big = by_name[oversized.name]
    assert big["disposition"] == "pending", big["disposition"]
    codes = [finding["code"] for finding in big["findings"]]
    assert codes.count("pdf_page_limit") == 1, codes
    detail = next(
        finding["detail"] for finding in big["findings"]
        if finding["code"] == "pdf_page_limit"
    )
    assert str(PAGES) in detail, detail
    assert detail.endswith("native page allowance reached"), detail
    assert big["analysis"]["physical_units"] == PAGES, big["analysis"]
    assert big["analysis"]["native_blocks"] == ANALYSIS_PAGES, big["analysis"]
    companion = by_name[small.name]
    assert companion["disposition"] == "observed", companion["disposition"]

    root_report = json.loads(run(binary, "batch", batch, "publish").stdout)
    metrics = root_report["metrics"]
    assert metrics["occurrences"] == 2, metrics
    assert metrics["census"]["pending"] >= 1, metrics
    assert metrics["reported_physical_units"] >= PAGES, metrics

    summary = {
        "binary": hashlib.sha256(binary.read_bytes()).hexdigest(),
        "document_pages": PAGES,
        "analyzed_pages": ANALYSIS_PAGES,
        "finding": {"code": "pdf_page_limit", "detail": detail},
        "disposition": big["disposition"],
        "reported_physical_units": big["analysis"]["physical_units"],
        "native_blocks": big["analysis"]["native_blocks"],
        "work_max_rss_kib": peak_kib,
        "limit_refusals": refusals,
        "root_occurrences": metrics["occurrences"],
        "root_pending": metrics["census"]["pending"],
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
