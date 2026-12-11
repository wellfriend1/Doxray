#!/usr/bin/env python3
"""Exercise a bounded matrix of damaged and hostile PDFs."""

import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import time

MEASURE = """\
import resource
import subprocess
import sys
from pathlib import Path
started = __import__("time").monotonic()
subprocess.run(sys.argv[2:], check=True, timeout=180)
Path(sys.argv[1]).write_text(str(resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss) + " "
                             + str(__import__("time").monotonic() - started))
"""


def assemble(objects):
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
    return bytes(data)


def valid_pdf(pages=2, rotate=None, font_extra=b"", media=b"0 0 612 792",
              count=None, kids=None, lie_length=None):
    objects = [b"<< /Type /Catalog /Pages 2 0 R >>"]
    kids = kids or " ".join(f"{4 + 2 * p} 0 R" for p in range(pages))
    count = pages if count is None else count
    objects.append(f"<< /Type /Pages /Kids [{kids}] /Count {count} >>".encode())
    objects.append(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica" + font_extra + b" >>")
    for page in range(pages):
        content = 5 + 2 * page
        rotation = f" /Rotate {rotate}" if rotate else ""
        objects.append((
            "<< /Type /Page /Parent 2 0 R /MediaBox [" + media.decode() + "]"
            + rotation +
            f" /Resources << /Font << /F1 3 0 R >> >> /Contents {content} 0 R >>"
        ).encode())
        stream = f"BT /F1 12 Tf 42 740 Td (Control page {page + 1}) Tj ET\n".encode()
        declared = lie_length if lie_length is not None else len(stream)
        objects.append(f"<< /Length {declared} >>\nstream\n".encode() + stream + b"endstream")
    return assemble(objects)


def form_pdf(depth, recursive):
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [4 0 R] /Count 1 >>",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] "
        b"/Resources << /XObject << /X1 6 0 R >> >> /Contents 5 0 R >>",
    ]
    page = b"/X1 Do\n"
    objects.append(b"<< /Length " + str(len(page)).encode() + b" >>\nstream\n" + page + b"endstream")
    first_form = len(objects) + 1
    for index in range(depth):
        target = first_form if recursive else first_form + index + 1
        body = b"/X1 Do\n"
        objects.append((
            "<< /Type /XObject /Subtype /Form /FormType 1 /BBox [0 0 612 792] "
            f"/Resources << /XObject << /X1 {target} 0 R >> >> /Length {len(body)} >>"
            "\nstream\n"
        ).encode() + body + b"endstream")
    if not recursive:
        objects.append(
            b"<< /Type /XObject /Subtype /Form /FormType 1 /BBox [0 0 612 792] "
            b"/Length 0 >>\nstream\nendstream")
    return assemble(objects)


def name_tree_pdf():
    page = b"BT /F1 12 Tf 42 740 Td (Control page 1) Tj ET\n"
    return assemble([
        b"<< /Type /Catalog /Pages 2 0 R /Names << /Dests 6 0 R >> >>",
        b"<< /Type /Pages /Kids [4 0 R] /Count 1 >>",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] "
        b"/Resources << /Font << /F1 3 0 R >> >> /Contents 5 0 R >>",
        f"<< /Length {len(page)} >>\nstream\n".encode() + page + b"endstream",
        b"<< /Names [] /Kids [6 0 R] /Limits [(a) (z)] >>",
    ])


def broken_font_pdf():
    page = b"BT /F1 12 Tf 42 740 Td (Control page 1) Tj ET\n"
    font_file = b"not-a-truetype-font-payload"
    return assemble([
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [4 0 R] /Count 1 >>",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] "
        b"/Resources << /Font << /F1 3 0 R /F2 6 0 R >> >> /Contents 5 0 R >>",
        f"<< /Length {len(page)} >>\nstream\n".encode() + page + b"endstream",
        b"<< /Type /Font /Subtype /Type0 /BaseFont /Broken /Encoding /Identity-H "
        b"/DescendantFonts [7 0 R] >>",
        b"<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Broken "
        b"/CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> "
        b"/FontDescriptor 8 0 R /CIDToGIDMap /Identity >>",
        b"<< /Type /FontDescriptor /FontName /Broken /Flags 4 /FontBBox [0 0 1000 1000] "
        b"/ItalicAngle 0 /Ascent 800 /Descent -200 /CapHeight 700 /StemV 80 "
        b"/FontFile2 9 0 R >>",
        f"<< /Length {len(font_file)} >>\nstream\n".encode() + font_file + b"endstream",
    ])


def crypto_damaged(protected):
    import re

    for key in (b"O", b"U"):
        match = re.search(rb"/" + key + rb"\s*<([0-9A-Fa-f]+)>", protected)
        if match:
            erased = b"/" + key + b" <" + b"0" * len(match.group(1)) + b">"
            return protected[: match.start()] + erased + protected[match.end():]
    raise AssertionError("encrypted PDF has no hex O/U value")


def rtl_pdf():
    stream = b"BT /F1 12 Tf 42 740 Td <0645062D063106280627> Tj ET\n"
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [4 0 R] /Count 1 >>",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] "
        b"/Resources << /Font << /F1 3 0 R >> >> /Contents 5 0 R >>",
        b"<< /Length " + str(len(stream)).encode() + b" >>\nstream\n" + stream + b"endstream",
    ]
    return assemble(objects)


def variants(root):
    control = valid_pdf()
    cases = {"control": control}
    cases["truncated"] = control[: int(len(control) * 0.55)]
    cases["broken-startxref"] = control.replace(b"startxref\n", b"startxref\n9")
    cases["cyclic-pages"] = valid_pdf(kids="2 0 R 2 0 R")
    cases["huge-count"] = valid_pdf(count=999_999_999)
    cases["absurd-mediabox"] = valid_pdf(media=b"0 0 100000000 100000000")
    cases["length-lie"] = valid_pdf(lie_length=999_999_999)
    cases["no-xref-marker"] = control.replace(b"xref\n", b"xrEf\n")
    cases["empty"] = b""
    cases["not-a-pdf"] = b"PK\x03\x04\x00\x00not a document"
    encrypted = root / "encrypted-source.pdf"
    encrypted.write_bytes(control)
    protected = root / "protected.pdf"
    subprocess.run(
        ["qpdf", "--encrypt", "secret-pass", "secret-owner", "256", "--",
         str(encrypted), str(protected)],
        check=True, timeout=60,
    )
    cases["protected-no-password"] = protected.read_bytes()
    cases["crypto-damaged"] = crypto_damaged(protected.read_bytes())
    cases["cyclic-name-tree"] = name_tree_pdf()
    cases["broken-embedded-font"] = broken_font_pdf()
    cases["bad-font-widths"] = valid_pdf(
        font_extra=b" /FirstChar 65 /LastChar 67 /Widths [600]")
    cases["rotated-page"] = valid_pdf(rotate=90)
    cases["rtl-text"] = rtl_pdf()
    cases["recursive-form"] = form_pdf(1, True)
    cases["deep-form-chain"] = form_pdf(120, False)
    return cases


def run(*args, measurement=None):
    command = list(map(str, args))
    if measurement is not None:
        command = [sys.executable, "-c", MEASURE, measurement, *command]
    return subprocess.check_output(command, timeout=200)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(mode=0o700)
    binary = args.binary.resolve()
    cases = variants(root)
    workspace = root / "workspace"
    command = binary, "workspace", workspace
    receipts = {}
    for name, data in cases.items():
        path = root / f"{name}.pdf"
        path.write_bytes(data)
        reply = json.loads(run(*command, "admit", name, path))
        if data:
            assert reply["source"]["sha256"] == hashlib.sha256(data).hexdigest(), name
        receipts[reply["occurrence"]] = name
    run(*command, "seal", "document-analysis")
    run(*command, "start", "pdf-damage-v1")
    rss = root / "work.time"
    worked = json.loads(run(*command, "work", measurement=rss))
    assert worked["phase"] == "published", worked
    peak_kib, seconds = (float(value) for value in rss.read_text().split())
    assert seconds < 90, seconds
    assert peak_kib < 700_000, peak_kib
    report = json.loads(run(*command, "report", 1))
    results = {}
    for record in report["records"]:
        name = receipts[record["occurrence"]]
        codes = [finding["code"] for finding in record["findings"]]
        results[name] = {"disposition": record["disposition"], "findings": codes}
    assert results["control"]["disposition"] == "observed", results["control"]
    assert results["control"]["findings"] == [], results["control"]
    must_fail = {"empty", "not-a-pdf", "protected-no-password"}
    occurrence_of = {name: occurrence for occurrence, name in receipts.items()}
    recovered = []
    failed = []
    for name in cases:
        if name == "control":
            continue
        record = results[name]
        if record["disposition"] in ("pending", "excluded"):
            assert record["findings"], (name, record)
            assert not any(
                code in ("", "internal_error", "panic") for code in record["findings"]
            ), record
            assert name not in must_fail or record["findings"], (name, record)
            failed.append(name)
            continue
        assert name not in must_fail, (name, record)
        # A recovered document must still resolve the control text.
        assert record["disposition"] == "observed", (name, record)
        blocks = json.loads(run(*command, "evidence-blocks", 1, occurrence_of[name]))
        texts = [item["block"]["text"] for item in blocks["blocks"]]
        assert any("Control page" in text for text in texts), (name, texts[:4])
        recovered.append(name)
    assert {"control", *must_fail} <= set(results)
    assert len(recovered) + len(failed) == len(cases) - 1
    def page_plan(occurrence):
        request = {"version": 1, "operation": "page_plan", "occurrence": occurrence,
                   "page": 1, "pixel_budget": 4_000_000}
        try:
            reply = subprocess.run(
                [str(binary), "service-v1", str(workspace)],
                input=json.dumps(request).encode() + b"\n", capture_output=True, timeout=30,
            )
        except subprocess.TimeoutExpired:
            return {"planned": False, "code": "timeout"}
        if reply.returncode != 0 and not reply.stdout.strip():
            return {"planned": False, "code": "crashed",
                    "returncode": reply.returncode}
        parsed = json.loads(reply.stdout)
        if "result" in parsed:
            return {"planned": True,
                    "skipped": parsed["result"].get("skipped_render_objects")}
        return {"planned": False, "code": parsed["error"]["code"],
                "message": parsed["error"]["message"][:120]}

    renders = {name: page_plan(occurrence) for occurrence, name in receipts.items()}
    assert renders["control"]["planned"], renders["control"]
    for name in renders:
        assert renders[name].get("code") not in ("timeout", "crashed"), (name, renders[name])
    for name in ("recursive-form", "deep-form-chain"):
        outcome = renders[name]
        assert outcome["planned"] or outcome["code"] in (
            "invalid_request", "conflict"), outcome
    run(*command, "publish")
    summary = {
        "cases": len(cases),
        "control_observed": True,
        "explicit_failures": failed,
        "recovered_with_evidence": recovered,
        "work_seconds": round(seconds, 3),
        "work_max_rss_kib": int(peak_kib),
        "render_plans": renders,
        "results": results,
        "input_sha256": {name: hashlib.sha256(data).hexdigest() for name, data in cases.items()},
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps({key: summary[key] for key in
                      ("cases", "explicit_failures", "recovered_with_evidence",
                       "work_seconds", "work_max_rss_kib")}))


if __name__ == "__main__":
    main()
