#!/usr/bin/env python3
"""Publish a heterogeneous mixed-format run and verify report round-trips.

Office packages, PDF, mail, delimited text, JSON/JSONL, XML, Markdown, HTML
and UTF-16 text are admitted together, with ambiguous inputs (PDF bytes named
.txt, CSV bytes named .json, empty Markdown). Every record must resolve to an
explicit disposition and finding, and the pinned report artifacts must agree
with the canonical report.
"""

import argparse
import hashlib
import html
import json
from pathlib import Path
import shutil
import subprocess
import sys
import zipfile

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

WORD = '<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Heterogeneous Word report 105.00 USD</w:t></w:r></w:p></w:body></w:document>'
SHEET = ('<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">'
         '<sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Name</t></is></c>'
         '<c r="B1" t="inlineStr"><is><t>Amount</t></is></c></row>'
         '<row r="2"><c r="A2" t="inlineStr"><is><t>Ada</t></is></c>'
         '<c r="B2" t="inlineStr"><is><t>105.00</t></is></c></row></sheetData></worksheet>')
SLIDE = ('<?xml version="1.0" encoding="UTF-8"?><p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" '
         'xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:txBody>'
         '<a:p><a:r><a:t>Heterogeneous Slide report 105.00 USD</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>')


def office(name, main_part, main_type, parts):
    buffer = __import__("io").BytesIO()
    with zipfile.ZipFile(buffer, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=1) as package:
        package.writestr(
            "[Content_Types].xml",
            '<?xml version="1.0" encoding="UTF-8"?>'
            '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
            '<Default Extension="xml" ContentType="application/xml"/>'
            f'<Override PartName="/{main_part}" '
            f'ContentType="application/vnd.openxmlformats-officedocument.{main_type}"/></Types>',
        )
        for part, body in parts.items():
            package.writestr(part, body)
    return buffer.getvalue()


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


def run(*args, timeout=300):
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

    report_pdf = pdf_bytes("Heterogeneous PDF report 105.00 USD")
    sources = {
        "report.docx": office("report.docx", "word/document.xml",
                              "wordprocessingml.document.main+xml", {"word/document.xml": WORD}),
        "sheet.xlsx": office("sheet.xlsx", "xl/workbook.xml",
                             "spreadsheetml.sheet.main+xml", {"xl/worksheets/sheet1.xml": SHEET}),
        "slides.pptx": office("slides.pptx", "ppt/presentation.xml",
                              "presentationml.presentation.main+xml", {"ppt/slides/slide1.xml": SLIDE}),
        "report.pdf": report_pdf,
        "mislabelled.txt": report_pdf,
        "notes.md": b"# Heterogeneous Markdown 105.00 USD\n",
        "data.json": b'{"name":"Ada","amount":105.00}\n',
        "data.jsonl": b'{"name":"Ada"}\n{"name":"Grace"}\n',
        "table.csv": b"name,amount\nAda,105.00\n",
        "table.tsv": b"name\tamount\nAda\t105.00\n",
        "page.html": b"<html><body><h1>Heterogeneous HTML</h1><p>105.00 USD</p></body></html>\n",
        "page.xml": b"<report><name>Ada</name><amount>105.00</amount></report>\n",
        "utf16.txt": "Heterogeneous UTF-16 report 105.00 USD\n".encode("utf-16"),
        "plain.txt": b"Heterogeneous plain text 105.00 USD\n",
        "bad.json": b"name,amount\nAda,105.00\n",
        "empty.md": b"",
        "mail.eml": (b"From: Ada <ada@example.test>\r\nTo: billing@example.test\r\n"
                     b"Subject: Heterogeneous mail 105.00 USD\r\nMIME-Version: 1.0\r\n"
                     b"Content-Type: text/plain; charset=us-ascii\r\n\r\n"
                     b"Heterogeneous mail body 105.00 USD\r\n"),
    }
    for name, body in sources.items():
        path = inputs / name
        path.write_bytes(body)

    workspace = root / "workspace"
    command = binary, "workspace", workspace
    for name in sources:
        run(*command, "admit", name, inputs / name)
    run(*command, "seal", "document-analysis")
    run(*command, "start", "heterogeneous")
    rss = root / "work.measure"
    measured = subprocess.check_output(
        [sys.executable, "-c", MEASURE, rss, *map(str, command + ("work",))], timeout=600,
    )
    status = json.loads(measured)
    assert status["phase"] == "published", status
    peak_kib, seconds = (float(value) for value in rss.read_text().split())

    report = json.loads(run(*command, "report", 1))
    expected = {
        "report.docx": ("pending", "docx", "office_review_required"),
        "sheet.xlsx": ("pending", "xlsx", "office_review_required"),
        "slides.pptx": ("pending", "pptx", "office_review_required"),
        "report.pdf": ("observed", "pdf", None),
        "mislabelled.txt": ("observed", "pdf", None),
        "notes.md": ("observed", "markdown", None),
        "data.json": ("observed", "json", None),
        "data.jsonl": ("observed", "jsonl", None),
        "table.csv": ("observed", "csv", None),
        "table.tsv": ("observed", "tsv", None),
        "page.html": ("pending", "html", "html_coverage_unverified"),
        "page.xml": ("observed", "xml", None),
        "utf16.txt": ("observed", "text", None),
        "plain.txt": ("observed", "text", None),
        "bad.json": ("pending", "unknown", "native_read_unavailable"),
        "empty.md": ("pending", "markdown", "no_native_content"),
        "mail.eml": ("pending", "eml", "mail_discovery_unqualified"),
    }
    records = {record["name"]: record for record in report["records"]}
    assert set(records) == set(expected), (set(records) ^ set(expected))
    for name, (disposition, fmt, finding) in expected.items():
        record = records[name]
        assert record["disposition"] == disposition, (name, record["disposition"])
        assert record["analysis"]["format"] == fmt, (name, record["analysis"])
        codes = [item["code"] for item in record["findings"]]
        if finding is not None:
            assert finding in codes, (name, codes)

    evidence = {}
    for occurrence, name in ((record["occurrence"], record["name"]) for record in report["records"]):
        blocks = json.loads(run(*command, "evidence-blocks", 1, occurrence))
        texts = [item["block"]["text"] for item in blocks["blocks"]]
        if records[name]["analysis"]["native_blocks"] > 0:
            assert texts, name
        else:
            assert texts == [], (name, texts)
        evidence[name] = texts
    for name in ("mislabelled.txt", "report.pdf", "utf16.txt", "notes.md"):
        assert any("Heterogeneous" in text for text in evidence[name]), (name, evidence[name])

    publication = json.loads((workspace / "revisions" / f"{1:020}" / "publication.json").read_text())
    artifacts = {artifact["name"]: artifact for artifact in publication["artifacts"]}
    assert set(artifacts) >= {"report.json", "report.docx", "report.pdf", "evidence.json",
                              "records.jsonl"}, publication
    exported = {}
    for name in sorted(artifacts):
        body = run(*command, "export", 1, name)
        digest = hashlib.sha256(body).hexdigest()
        assert digest == artifacts[name]["sha256"], (name, digest)
        assert len(body) == artifacts[name]["bytes"], (name, len(body))
        exported[name] = body
    exported_report = json.loads(exported["report.json"])
    assert exported_report == report, "exported report differs from the canonical report"
    assert len(exported["records.jsonl"].splitlines()) == len(report["records"])

    document_xml = zipfile.ZipFile(__import__("io").BytesIO(exported["report.docx"])).read("word/document.xml")
    document_text = html.unescape(document_xml.decode("utf-8"))
    for name in ("report.pdf", "table.csv", "notes.md", "mail.eml"):
        assert name in document_text, (name, document_text[:200])

    assert exported["report.pdf"].startswith(b"%PDF-")
    pdf_text = None
    if shutil.which("pdftotext"):
        pdf_path = root / "exported-report.pdf"
        pdf_path.write_bytes(exported["report.pdf"])
        text_path = root / "exported-report.txt"
        subprocess.run(["pdftotext", pdf_path, text_path], check=True, timeout=120)
        pdf_text = text_path.read_text(errors="replace")
        assert any(name in pdf_text for name in ("report.pdf", "table.csv", "notes.md")), pdf_text[:200]

    summary = {
        "formats": {name: records[name]["analysis"]["format"] for name in expected},
        "dispositions": {name: records[name]["disposition"] for name in expected},
        "artifacts": sorted(artifacts),
        "artifact_hashes_match": True,
        "records": len(report["records"]),
        "work_seconds": round(seconds, 3),
        "work_max_rss_kib": int(peak_kib),
        "docx_report_roundtrip": True,
        "pdf_report_roundtrip": pdf_text is not None,
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
