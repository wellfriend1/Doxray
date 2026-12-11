"""Measure the interactive HTTP queue: ten one-page invoices, upload to record."""

import json
import os
from pathlib import Path
import socket
import statistics
import subprocess
import sys
import time
import urllib.error
import urllib.request


binary = Path(sys.argv[1]).resolve()
root = Path(sys.argv[2]).resolve()
root.mkdir(mode=0o700)
workspace = root / "workspace"
token = "interactive-" * 4


def pdf(path, amount, number):
    lines = [
        "Invoice number: INV-{0:04d}".format(number),
        "Supplier: Example Vendor {0}".format(number),
        "Purchase order: PO-{0:04d}".format(number),
        "Amount: {0}".format(amount),
        "Subtotal: 100.00 USD",
        "Tax: 5.00 USD",
    ]
    objects = [b"<< /Type /Catalog /Pages 2 0 R >>"]
    objects.append(b"<< /Type /Pages /Kids [4 0 R] /Count 1 >>")
    objects.append(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>")
    objects.append(
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] "
        b"/Resources << /Font << /F1 3 0 R >> >> /Contents 5 0 R >>"
    )
    stream = b"".join(
        "BT /F1 12 Tf 42 {0} Td ({1}) Tj ET\n".format(740 - index * 28, text).encode()
        for index, text in enumerate(lines)
    )
    objects.append(b"<< /Length " + str(len(stream)).encode() + b" >>\nstream\n" + stream + b"endstream")
    data = bytearray(b"%PDF-1.7\n")
    offsets = []
    for marker, content in enumerate(objects, 1):
        offsets.append(len(data))
        data.extend("{0} 0 obj\n".format(marker).encode() + content + b"\nendobj\n")
    start = len(data)
    data.extend("xref\n0 {0}\n0000000000 65535 f \n".format(len(objects) + 1).encode())
    for offset in offsets:
        data.extend("{0:010} 00000 n \n".format(offset).encode())
    data.extend(
        "trailer\n<< /Root 1 0 R /Size {0} >>\nstartxref\n{1}\n%%EOF\n".format(
            len(objects) + 1, start
        ).encode()
    )
    path.write_bytes(data)


def free_port():
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        return listener.getsockname()[1]


def call(port, method, path, body=None, accept_error=False, json_body=False):
    headers = {"Authorization": "Bearer " + token}
    if json_body:
        headers["Content-Type"] = "application/json"
    request = urllib.request.Request(
        "http://127.0.0.1:{0}{1}".format(port, path),
        data=body,
        method=method,
        headers=headers,
    )
    try:
        with urllib.request.urlopen(request, timeout=30) as reply:
            return reply.status, reply.read()
    except urllib.error.HTTPError as error:
        payload = error.read()
        if not accept_error:
            raise RuntimeError("{0} {1} -> {2}: {3}".format(method, path, error.code, payload[:400]))
        return error.code, payload


def main():
    port = free_port()
    environment = dict(os.environ, DOXRAY_HTTP_TOKEN=token)
    process = subprocess.Popen(
        [str(binary), "serve-v1", str(workspace), "127.0.0.1:{0}".format(port)],
        env=environment,
    )
    try:
        for _ in range(100):
            if process.poll() is not None:
                raise RuntimeError("interactive service exited early")
            try:
                status, _ = call(port, "GET", "/v1/drafts")
                break
            except urllib.error.URLError:
                time.sleep(0.05)
        else:
            raise RuntimeError("interactive service did not answer")
        assert status == 200
        invoices = []
        upload_latencies = []
        for number in range(1, 11):
            amount = "-10.00 USD" if number == 7 else "{0:.2f} USD".format(100 + number)
            path = root / "invoice-{0:02d}.pdf".format(number)
            pdf(path, amount, number)
            invoices.append((number, amount, path))
            started = time.monotonic()
            status, reply = call(
                port,
                "POST",
                "/v1/drafts/attach?key=invoice-{0:02d}&name=invoice-{0:02d}.pdf".format(number, number),
                path.read_bytes(),
            )
            upload_latencies.append((time.monotonic() - started) * 1000)
            assert status == 200 and json.loads(reply)["result"]["occurrence"] == number

        started = time.monotonic()
        status, reply = call(
            port,
            "POST",
            "/v1/runs",
            json.dumps({"key": "interactive-1", "workflow": "document_analysis"}).encode(),
            json_body=True,
        )
        assert status == 200, reply
        statuses = []
        calls = 0
        for _ in range(400):
            status, reply = call(port, "POST", "/v1/runs/current/work", accept_error=True)
            calls += 1
            if status == 200:
                run = json.loads(reply)["result"]
            else:
                # A background worker or an overlapping call can hold the run;
                # watch the observable state instead of treating that as failure.
                status, reply = call(port, "GET", "/v1/runs/current")
                assert status == 200, reply
                run = json.loads(reply)["result"]
            statuses.append(run["phase"])
            if run["phase"] == "published":
                break
            if run["phase"] == "failed":
                raise RuntimeError(reply)
            time.sleep(0.01)
        else:
            raise RuntimeError("run did not publish: {0}".format(statuses[-5:]))
        published_millis = (time.monotonic() - started) * 1000

        rows = []
        cursor = ""
        for _ in range(20):
            status, records = call(
                port,
                "GET",
                "/v1/runs/current/records?revision=1&limit=4{0}".format(
                    "&cursor=" + cursor if cursor else ""
                ),
            )
            assert status == 200, records
            page = json.loads(records)["result"]
            rows.extend(page["records"])
            cursor = page["next"] or ""
            if not cursor:
                break
        assert len(rows) == len(invoices), (len(rows), invoices)
        assert sorted(row["name"] for row in rows) == sorted(
            path.name for _, _, path in invoices
        )
        blocks = {
            row["name"]: (row.get("analysis") or {}).get("native_blocks", 0) for row in rows
        }
        assert all(value >= 6 for value in blocks.values()), blocks
        assert all(row["disposition"] == "observed" for row in rows), [
            (row["name"], row["disposition"]) for row in rows
        ]
        status, evidence = call(
            port,
            "GET",
            "/v1/runs/current/evidence/blocks?revision=1&occurrence=7&limit=64",
        )
        assert status == 200, evidence
        quoted = [
            item["block"]["text"] for item in json.loads(evidence)["result"]["blocks"]
        ]
        assert any("-10.00 USD" in line for line in quoted), quoted

        status, summary = call(port, "GET", "/v1/runs/current")
        run = json.loads(summary)["result"]
        assert run["phase"] == "published" and run["revision"] == 1, run
        status, report = call(port, "GET", "/v1/runs/current/artifacts/1/report.json")
        assert status == 200 and len(json.loads(report)["records"]) == len(invoices)
        status, metrics = call(port, "GET", "/v1/metrics")
        assert status == 200 and b"doxray_workspace_requests_total" in metrics
        result = {
            "invoices": len(invoices),
            "upload_p95_millis": round(sorted(upload_latencies)[-2], 3),
            "submit_to_published_millis": round(published_millis, 3),
            "work_calls": calls,
            "phases": statuses,
            "signed_credit_preserved": True,
            "native_blocks_per_invoice": sorted(blocks.values()),
            "records": len(rows),
            "report_bytes": len(report),
            "metrics_bytes": len(metrics),
        }
        (root / "summary.json").write_text(json.dumps(result, indent=2) + "\n")
        print(json.dumps(result))
    finally:
        process.terminate()
        process.wait(timeout=10)


if __name__ == "__main__":
    main()
