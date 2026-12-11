#!/usr/bin/env python3
"""Verify HTTP upload limits and delivery-key idempotency.

A small upload repeated under the same delivery key must return the same
occurrence, identical bytes under a new key must be a new occurrence, and a
body one byte over the 50 MiB limit must be refused without admitting anything.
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
import urllib.parse
import urllib.request

TOKEN = "upload-token-0123456789abcdef0123"
LIMIT = 50 << 20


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

    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    server = subprocess.Popen(
        [str(binary), "serve-v1", str(workspace), f"127.0.0.1:{port}"],
        env={**os.environ, "DOXRAY_HTTP_TOKEN": TOKEN},
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    base = f"http://127.0.0.1:{port}"

    def request(path, body=None, method=None):
        data = body if body is not None else b""
        req = urllib.request.Request(
            base + path, data=data if method == "POST" else None,
            headers={"Authorization": f"Bearer {TOKEN}"},
            method=method,
        )
        try:
            response = urllib.request.urlopen(req, timeout=120)
            return response.status, response.read()
        except urllib.error.HTTPError as error:
            return error.code, error.read()

    deadline = time.monotonic() + 20
    while True:
        try:
            status, _ = request("/v1/workflows")
            if status == 200:
                break
        except Exception:
            pass
        if time.monotonic() > deadline:
            raise RuntimeError("HTTP service did not start")
        time.sleep(0.2)

    def unwrap(body):
        parsed = json.loads(body)
        return parsed["result"] if "result" in parsed else parsed

    small = b"Upload limit fixture 105.00 USD\n"
    query = urllib.parse.urlencode({"key": "dup", "name": "small.txt"})
    status, body = request(f"/v1/drafts/attach?{query}", small, "POST")
    assert status == 200, (status, body)
    first = unwrap(body)
    status, body = request(f"/v1/drafts/attach?{query}", small, "POST")
    assert status == 200, (status, body)
    second = unwrap(body)
    assert first["occurrence"] == second["occurrence"], (first, second)

    query = urllib.parse.urlencode({"key": "dup-other", "name": "small.txt"})
    status, body = request(f"/v1/drafts/attach?{query}", small, "POST")
    assert status == 200, (status, body)
    other = unwrap(body)
    assert other["occurrence"] != first["occurrence"], (first, other)
    assert other["source"]["sha256"] == first["source"]["sha256"], (first, other)

    status, body = request("/v1/drafts/receipts")
    assert status == 200, (status, body)
    receipts = unwrap(body)
    assert len(receipts) == 2, receipts

    changed = b"Changed upload bytes 205.00 USD\n"
    query = urllib.parse.urlencode({"key": "dup", "name": "small.txt"})
    status, body = request(f"/v1/drafts/attach?{query}", changed, "POST")
    assert status == 409, (status, body[:200])
    assert b"conflict" in body, body[:200]

    query = urllib.parse.urlencode({"key": "dup-same-name", "name": "small.txt"})
    status, body = request(f"/v1/drafts/attach?{query}", changed, "POST")
    assert status == 200, (status, body)
    changed_record = unwrap(body)
    assert changed_record["occurrence"] == 3, changed_record
    assert changed_record["name"] == "small.txt", changed_record
    assert changed_record["source"]["sha256"] == hashlib.sha256(changed).hexdigest(), changed_record

    status, body = request("/v1/drafts/receipts")
    assert len(unwrap(body)) == 3, body

    oversized = b"x" * (LIMIT + 1)
    query = urllib.parse.urlencode({"key": "too-big", "name": "big.bin"})
    status, body = request(f"/v1/drafts/attach?{query}", oversized, "POST")
    assert status == 413, (status, body[:200])
    assert b"upload_size_limit" in body, body[:200]
    status, body = request("/v1/drafts/receipts")
    assert len(unwrap(body)) == 3, body

    server.terminate()
    server.wait(timeout=10)
    summary = {
        "repeated_key_occurrence": first["occurrence"],
        "other_key_occurrence": other["occurrence"],
        "same_bytes": True,
        "changed_bytes_conflict": 409,
        "duplicate_name_occurrence": changed_record["occurrence"],
        "receipts": 3,
        "oversized_status": 413,
        "oversized_code": "upload_size_limit",
        "oversized_bytes": len(oversized),
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
