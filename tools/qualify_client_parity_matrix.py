#!/usr/bin/env python3
"""Compare CLI, stdio and HTTP clients on one heterogeneous published run.

Builds ten mixed-format inputs, publishes the run, then reads records,
exceptions, evidence blocks, the operator summary and artifact bytes through
the workspace CLI, the JSONL stdio service and the loopback HTTP service. All
clients must return identical results.
"""

import argparse
import hashlib
import io
import json
from pathlib import Path
import socket
import subprocess
import sys
import time
import urllib.request
import zipfile

TOKEN = "client-parity-token-0123456789abcdef"


def run(*args, timeout=180):
    return subprocess.check_output(list(map(str, args)), timeout=timeout)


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


def docx_bytes():
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w", compression=zipfile.ZIP_DEFLATED) as package:
        package.writestr(
            "[Content_Types].xml",
            '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
            '<Default Extension="xml" ContentType="application/xml"/>'
            '<Override PartName="/word/document.xml" '
            'ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>',
        )
        package.writestr(
            "word/document.xml",
            '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">'
            "<w:body><w:p><w:r><w:t>Parity Word report</w:t></w:r></w:p></w:body></w:document>",
        )
    return buffer.getvalue()


def xlsx_bytes():
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w", compression=zipfile.ZIP_DEFLATED) as package:
        package.writestr(
            "[Content_Types].xml",
            '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
            '<Default Extension="xml" ContentType="application/xml"/>'
            '<Override PartName="/xl/workbook.xml" '
            'ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/></Types>',
        )
        package.writestr(
            "xl/worksheets/sheet1.xml",
            '<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>'
            '<row r="1"><c r="A1" t="inlineStr"><is><t>Name</t></is></c>'
            '<c r="B1" t="inlineStr"><is><t>Amount</t></is></c></row></sheetData></worksheet>',
        )
    return buffer.getvalue()


def pptx_bytes():
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w", compression=zipfile.ZIP_DEFLATED) as package:
        package.writestr(
            "[Content_Types].xml",
            '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
            '<Default Extension="xml" ContentType="application/xml"/>'
            '<Override PartName="/ppt/presentation.xml" '
            'ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/></Types>',
        )
        package.writestr(
            "ppt/slides/slide1.xml",
            '<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" '
            'xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp>'
            "<p:txBody><a:p><a:r><a:t>Parity Slide report</a:t></a:r></a:p></p:txBody>"
            "</p:sp></p:spTree></p:cSld></p:sld>",
        )
    return buffer.getvalue()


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

    report_pdf = pdf_bytes("Parity PDF report 105.00 USD")
    sources = {
        "report.docx": docx_bytes(),
        "sheet.xlsx": xlsx_bytes(),
        "slides.pptx": pptx_bytes(),
        "report.pdf": report_pdf,
        "mislabelled.txt": report_pdf,
        "table.csv": b"name,amount\nAda,105.00\n",
        "table.tsv": b"name\tamount\nAda\t105.00\n",
        "data.json": b'{"name":"Ada","amount":105.00}\n',
        "data.jsonl": b'{"name":"Ada"}\n{"name":"Grace"}\n',
        "page.xml": b"<report><name>Ada</name><amount>105.00</amount></report>\n",
        "notes.md": b"# Parity Markdown 105.00 USD\n",
        "page.html": b"<html><body><p>Parity HTML 105.00 USD</p></body></html>\n",
        "mail.eml": (b"From: Ada <ada@example.test>\r\nTo: billing@example.test\r\n"
                     b"Subject: Parity mail\r\nMIME-Version: 1.0\r\n"
                     b"Content-Type: text/plain; charset=us-ascii\r\n\r\nParity mail body 105.00 USD\r\n"),
        "plain.txt": b"Parity plain text 105.00 USD\n",
        "utf16.txt": "Parity UTF-16 report 105.00 USD\n".encode("utf-16"),
    }
    for name, body in sources.items():
        path = inputs / name
        path.write_bytes(body)

    workspace = root / "workspace"
    command = binary, "workspace", workspace
    for name in sources:
        run(*command, "admit", name, inputs / name)
    for step in (("seal", "document-analysis"), ("start", "parity"), ("work",)):
        run(*command, *step)

    def cli_pages(action, limit=64):
        pages = []
        cursor = None
        while True:
            args = [binary, "workspace", workspace, action, 1]
            if cursor:
                args.append(cursor)
            page = json.loads(run(*args))
            pages.append(page)
            cursor = page.get("next")
            if not cursor:
                return pages

    stdio = subprocess.Popen(
        [str(binary), "service-v1", str(workspace)],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, bufsize=1,
    )

    def stdio_page(operation, **fields):
        request = {"version": 1, "operation": operation, **fields}
        stdio.stdin.write(json.dumps(request) + "\n")
        stdio.stdin.flush()
        reply = json.loads(stdio.stdout.readline())
        assert "error" not in reply, reply
        return reply["result"]

    def stdio_pages(action, limit=64):
        pages = []
        cursor = None
        while True:
            fields = {"revision": 1, "limit": limit}
            if cursor:
                fields["cursor"] = cursor
            page = stdio_page(action, **fields)
            pages.append(page)
            cursor = page.get("next")
            if not cursor:
                return pages

    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]

    server = subprocess.Popen(
        [str(binary), "serve-v1", str(workspace), f"127.0.0.1:{port}"],
        env={**__import__("os").environ, "DOXRAY_HTTP_TOKEN": TOKEN},
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    base = f"http://127.0.0.1:{port}"

    def http(path):
        request = urllib.request.Request(base + path, headers={"Authorization": f"Bearer {TOKEN}"})
        return urllib.request.urlopen(request, timeout=30)

    deadline = time.monotonic() + 20
    while True:
        try:
            http("/v1/workflows").read()
            break
        except Exception:
            if time.monotonic() > deadline:
                raise
            time.sleep(0.2)

    def http_page(action, limit=64):
        body = json.loads(http(f"/v1/runs/current/{action}?revision=1&limit={limit}").read())
        assert "error" not in body, body
        return body["result"]

    def http_pages(action, limit=64):
        pages = []
        cursor = None
        while True:
            query = f"revision=1&limit={limit}"
            if cursor:
                query += f"&cursor={cursor}"
            page = json.loads(http(f"/v1/runs/current/{action}?{query}").read())["result"]
            pages.append(page)
            cursor = page.get("next")
            if not cursor:
                return pages

    try:
        cli_records = cli_pages("records")
        stdio_records = stdio_pages("records")
        http_records = http_pages("records")
        assert cli_records == stdio_records == http_records, "records pages differ"
        assert sum(len(page["records"]) for page in cli_records) == len(sources)

        cli_exceptions = cli_pages("exceptions")
        stdio_exceptions = stdio_pages("exceptions")
        http_exceptions = http_pages("exceptions")
        assert cli_exceptions == stdio_exceptions == http_exceptions, "exceptions differ"

        cli_blocks = json.loads(run(binary, "workspace", workspace, "evidence-blocks", 1, 1))
        stdio_blocks = stdio_page("evidence_blocks", revision=1, occurrence=1, start=0, limit=32)
        http_blocks = json.loads(
            http("/v1/runs/current/evidence/blocks?revision=1&occurrence=1&start=0&limit=32").read()
        )["result"]
        assert cli_blocks == stdio_blocks == http_blocks, "evidence blocks differ"

        cli_summary = json.loads(run(binary, "workspace", workspace, "operator-summary", 1))
        http_summary = json.loads(http("/v1/operator/summary?revision=1").read())["result"]
        assert cli_summary == http_summary, "operator summaries differ"

        artifacts = {}
        for name in ("report.json", "records.jsonl", "report.docx"):
            cli = run(binary, "workspace", workspace, "export", 1, name)
            http_bytes = http(f"/v1/runs/current/artifacts/1/{name}").read()
            assert cli == http_bytes, name
            artifacts[name] = hashlib.sha256(cli).hexdigest()

        summary = {
            "inputs": len(sources),
            "record_pages": len(cli_records),
            "records": sum(len(page["records"]) for page in cli_records),
            "exception_records": sum(len(page["records"]) for page in cli_exceptions),
            "clients": ["cli", "stdio", "http"],
            "records_match": True,
            "exceptions_match": True,
            "evidence_match": True,
            "operator_summary_match": True,
            "artifact_hashes": artifacts,
        }
        (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
        print(json.dumps(summary))
    finally:
        server.terminate()
        server.wait(timeout=10)
        stdio.stdin.close()
        stdio.terminate()
        stdio.wait(timeout=10)


if __name__ == "__main__":
    main()
