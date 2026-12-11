#!/usr/bin/env python3
"""Verify audit entries omit raw documents and credentials.

Uploads a document containing a canary string through the HTTP service, makes
authenticated reads, then inspects the audit journal. Entries must record
actor, role, method, status and digests, but never the canary text, the bearer
token, or the raw route.
"""

import argparse
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

TOKEN = "audit-token-0123456789abcdef012345"
CANARY = "CANARY-DOCUMENT-TEXT-9f3c1e7d"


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
    run(binary, "workspace", workspace, "status")
    # Ensure the workspace exists before the server binds it.
    source = root / "canary.txt"
    source.write_bytes(f"{CANARY} 105.00 USD\n".encode())

    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    server = subprocess.Popen(
        [str(binary), "serve-v1", str(workspace), f"127.0.0.1:{port}"],
        env={**os.environ, "DOXRAY_HTTP_TOKEN": TOKEN},
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    base = f"http://127.0.0.1:{port}"

    def request(path, body=None, authorized=True):
        headers = {"Authorization": f"Bearer {TOKEN}"} if authorized else {}
        req = urllib.request.Request(base + path, data=body, headers=headers,
                                     method="POST" if body is not None else "GET")
        try:
            return urllib.request.urlopen(req, timeout=30).status
        except urllib.error.HTTPError as error:
            return error.code

    deadline = time.monotonic() + 20
    while True:
        try:
            if request("/v1/workflows") == 200:
                break
        except Exception:
            pass
        if time.monotonic() > deadline:
            raise RuntimeError("HTTP service did not start")
        time.sleep(0.2)

    query = urllib.parse.urlencode({"key": "canary", "name": "canary.txt"})
    assert request(f"/v1/drafts/attach?{query}", source.read_bytes()) == 200
    assert request("/v1/drafts", authorized=False) == 401
    assert request("/v1/drafts/receipts") == 200
    time.sleep(0.3)
    server.terminate()
    server.wait(timeout=10)

    audit = workspace / "audit-v1"
    lines = []
    for path in sorted(audit.glob("*.jsonl")):
        lines.extend(path.read_text().splitlines())
    assert len(lines) >= 2, lines

    text = "\n".join(lines)
    assert CANARY not in text, "document text leaked into audit"
    assert TOKEN not in text, "bearer token leaked into audit"
    assert "canary.txt" not in text, "raw filename leaked into audit"
    for line in lines:
        entry = json.loads(line)
        assert entry["actor"], entry
        assert entry["role"], entry
        assert entry["method"] in ("GET", "POST"), entry
        assert entry["status"] is None or entry["status"] in (200, 401), entry
        assert len(entry["request"]) == 64 and len(entry["target_sha256"]) == 64, entry

    summary = {
        "audit_entries": len(lines),
        "canary_absent": True,
        "token_absent": True,
        "filename_absent": True,
        "fields": sorted(json.loads(lines[0]).keys()),
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
