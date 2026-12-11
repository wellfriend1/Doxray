#!/usr/bin/env python3
"""Verify HTTP and stdio contract edges.

Checks suffix/open-ended/single-byte Range requests, that a malformed Range is
ignored, that oversized page limits and foreign cursors are rejected, and that
an oversized stdio frame gets an explicit error instead of being parsed.
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import time
import urllib.error
import urllib.request

TOKEN = "edges-token-0123456789abcdef0123"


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
    workspace = root / "workspace"
    command = binary, "workspace", workspace
    for index in range(1, 4):
        source = root / f"note-{index}.txt"
        source.write_bytes(f"Contract edge fixture {index} 105.00 USD\n".encode())
        run(*command, "admit", f"note-{index}", source)
    run(*command, "seal", "document-analysis")
    run(*command, "start", "edges")
    run(*command, "work")

    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    server = subprocess.Popen(
        [str(binary), "serve-v1", str(workspace), f"127.0.0.1:{port}"],
        env={**os.environ, "DOXRAY_HTTP_TOKEN": TOKEN},
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    base = f"http://127.0.0.1:{port}"
    artifact = "/v1/runs/current/artifacts/1/report.docx"

    def fetch(path, headers=None):
        request = urllib.request.Request(
            base + path, headers={"Authorization": f"Bearer {TOKEN}", **(headers or {})}
        )
        try:
            response = urllib.request.urlopen(request, timeout=30)
            return response.status, {k.lower(): v for k, v in response.headers.items()}, response.read()
        except urllib.error.HTTPError as error:
            return error.code, {k.lower(): v for k, v in error.headers.items()}, error.read()

    deadline = time.monotonic() + 20
    while True:
        try:
            status, _, body = fetch(artifact)
            if status == 200:
                break
        except Exception:
            pass
        if time.monotonic() > deadline:
            raise RuntimeError("HTTP service did not start")
        time.sleep(0.2)
    full = body
    length = len(full)

    status, headers, suffix = fetch(artifact, {"Range": "bytes=-100"})
    assert status == 206 and suffix == full[-100:], (status, len(suffix))
    assert headers.get("content-range") == f"bytes {length - 100}-{length - 1}/{length}", headers

    status, headers, tail = fetch(artifact, {"Range": "bytes=100-"})
    assert status == 206 and tail == full[100:], (status, len(tail))
    assert headers.get("content-range") == f"bytes 100-{length - 1}/{length}", headers

    status, headers, one = fetch(artifact, {"Range": "bytes=0-0"})
    assert status == 206 and one == full[:1], (status, one)

    status, headers, ignored = fetch(artifact, {"Range": "bytes=5-2"})
    assert status == 416 and ignored == b"", (status, len(ignored))

    status, _, body = fetch("/v1/runs/current/records?revision=1&limit=257")
    assert status == 400, status
    assert b"invalid_request" in body, body

    status, _, page = fetch("/v1/runs/current/records?revision=1&limit=1")
    assert status == 200, status
    cursor = json.loads(page)["result"]["next"]
    assert cursor, page
    status, _, body = fetch(
        f"/v1/runs/current/exceptions?revision=1&limit=1&cursor={cursor}"
    )
    assert status == 400, status
    assert b"invalid_request" in body, body

    server.terminate()
    server.wait(timeout=10)

    stdio = subprocess.Popen(
        [str(binary), "service-v1", str(workspace)],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
    )
    oversized = json.dumps({"version": 1, "operation": "workflows", "pad": "x" * 300_000}) + "\n"
    stdio.stdin.write(oversized)
    stdio.stdin.flush()
    reply = json.loads(stdio.stdout.readline())
    stdio.stdin.close()
    stdio.wait(timeout=10)
    assert "error" in reply and "frame limit" in reply["error"]["message"], reply

    summary = {
        "artifact_bytes": length,
        "artifact_sha256": hashlib.sha256(full).hexdigest(),
        "suffix_range": len(suffix),
        "open_range": len(tail),
        "single_byte_range": len(one),
        "malformed_range_status": 416,
        "page_limit_257_status": 400,
        "foreign_cursor_status": 400,
        "stdio_oversized_error": reply["error"]["code"],
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
