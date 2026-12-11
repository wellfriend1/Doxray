#!/usr/bin/env python3
"""Verify ranged artifact downloads from the loopback HTTP service.

Publishes a small workspace, then downloads one artifact whole and in fixed
byte ranges. Ranges must return 206 with matching Content-Range spans, rebuild
the exact artifact hash, and an out-of-bounds range must be refused.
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

TOKEN = "range-token-0123456789abcdef0123"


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
    source = root / "note.txt"
    source.write_bytes(b"Ranged download fixture 105.00 USD\n")
    command = binary, "workspace", workspace
    run(*command, "admit", "note", source)
    run(*command, "seal", "document-analysis")
    run(*command, "start", "ranges")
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
    path = "/v1/runs/current/artifacts/1/report.docx"

    def fetch(headers=None):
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
            status, _, body = fetch()
            if status == 200:
                break
        except Exception:
            pass
        if time.monotonic() > deadline:
            raise RuntimeError("HTTP service did not start")
        time.sleep(0.2)

    full = body
    full_sha = hashlib.sha256(full).hexdigest()
    assert len(full) > 512, len(full)

    chunk = 100
    rebuilt = bytearray()
    ranges = 0
    for start in range(0, len(full), chunk):
        end = min(start + chunk, len(full)) - 1
        status, headers, part = fetch({"Range": f"bytes={start}-{end}"})
        assert status == 206, (status, headers)
        assert headers.get("content-range") == f"bytes {start}-{end}/{len(full)}", headers
        assert headers.get("accept-ranges") == "bytes", headers
        rebuilt.extend(part)
        ranges += 1
    assert bytes(rebuilt) == full, "ranged bytes differ from the full artifact"
    assert hashlib.sha256(bytes(rebuilt)).hexdigest() == full_sha

    status, headers, _ = fetch({"Range": f"bytes={len(full) + 10}-" })
    assert status == 416, (status, headers)

    server.terminate()
    server.wait(timeout=10)
    summary = {
        "artifact": path,
        "artifact_bytes": len(full),
        "artifact_sha256": full_sha,
        "range_bytes": chunk,
        "ranges": ranges,
        "rebuilt_matches": True,
        "out_of_bounds_status": 416,
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
