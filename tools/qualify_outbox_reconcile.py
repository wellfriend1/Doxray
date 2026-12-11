"""Verify stable outbox delivery, acknowledgement and revision reconciliation."""

import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import time
import urllib.error
import urllib.request


binary = Path(sys.argv[1]).resolve()
root = Path(sys.argv[2]).resolve()
root.mkdir(mode=0o700)
workspace = root / "workspace"


def pdf(path, text):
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
    data.extend(
        f"trailer\n<< /Root 1 0 R /Size {len(objects) + 1} >>\nstartxref\n{start}\n%%EOF\n".encode()
    )
    path.write_bytes(data)


def cli(*args, success=True):
    result = subprocess.run(list(map(str, args)), capture_output=True, timeout=90)
    if (result.returncode == 0) != success:
        raise RuntimeError((args, result.returncode, result.stdout, result.stderr))
    return result


def service(operation, **fields):
    request = {"version": 1, "operation": operation, **fields}
    result = subprocess.run(
        [str(binary), "service-v1", str(workspace)],
        input=json.dumps(request).encode() + b"\n",
        capture_output=True, timeout=60, check=True,
    )
    reply = json.loads(result.stdout)
    if "error" in reply:
        raise RuntimeError(reply)
    return reply["result"]


def batch(subscriber, limit=64):
    return service("outbox", subscriber=subscriber, limit=limit)


def ack(subscriber, cursor, success=True):
    request = {"version": 1, "operation": "acknowledge", "subscriber": subscriber, "cursor": cursor}
    result = subprocess.run(
        [str(binary), "service-v1", str(workspace)],
        input=json.dumps(request).encode() + b"\n",
        capture_output=True, timeout=60,
    )
    reply = json.loads(result.stdout or b"{}")
    if success:
        assert "result" in reply, reply
        return reply["result"]
    assert "error" in reply, reply
    return reply["error"]


one = root / "one.pdf"
two = root / "two.pdf"
pdf(one, "Outbox one")
pdf(two, "Outbox two")
pdf(root / "one-v2.pdf", "Outbox one revised")
pdf(root / "two-v2.pdf", "Outbox two revised")
command = binary, "workspace", workspace
cli(*command, "admit", "one", one)
cli(*command, "admit", "two", two)
cli(*command, "seal", "document-analysis")
cli(*command, "start", "outbox-run")
cli(*command, "work")
cli(*command, "publish")

first = batch("reconciler")
assert first["acknowledge"], first
assert len(first["deliveries"]) == len({row["id"] for row in first["deliveries"]})
assert any(row["status"]["phase"] == "published" for row in first["deliveries"])
sequences = [row["status"]["sequence"] for row in first["deliveries"]]
assert sequences == sorted(set(sequences)) and sequences
again = batch("reconciler")
assert again == first, "the offered batch changed between polls"
assert batch("other-subscriber")["acknowledge"] != first["acknowledge"]

old_cursor = first["acknowledge"]
acked = ack("reconciler", old_cursor)
assert acked > 0
assert batch("reconciler")["deliveries"] == []
assert batch("reconciler")["acknowledge"] is None
assert ack("reconciler", old_cursor) == acked
replayed = ack("other-subscriber", old_cursor, success=False)
assert "cursor" in replayed["message"], replayed

# A replacement publishes revision 2; only its events are offered.
cli(*command, "revise", 1, "outbox-revision", "reconciler check", 1, root / "one-v2.pdf")
second = batch("reconciler")
assert second["acknowledge"] and second["deliveries"], second
ids = [row["id"] for row in second["deliveries"]]
assert not set(ids) & {row["id"] for row in first["deliveries"]}, "a delivery repeated"
assert any(row["status"]["revision"] == 2 for row in second["deliveries"]), second
assert batch("reconciler") == second
assert ack("reconciler", second["acknowledge"]) > 0
assert batch("reconciler")["deliveries"] == []

# HTTP outbox and ack share the state.
port = socket.socket()
port.bind(("127.0.0.1", 0))
address = port.getsockname()[1]
port.close()
token = "outbox-" * 8
env = dict(os.environ, DOXRAY_HTTP_TOKEN=token)
process = subprocess.Popen([str(binary), "serve-v1", str(workspace), f"127.0.0.1:{address}"], env=env)


def http(method, path, body=None):
    headers = {"Authorization": "Bearer " + token}
    if body is not None:
        headers["Content-Type"] = "application/json"
    request = urllib.request.Request(
        f"http://127.0.0.1:{address}{path}", data=body, method=method, headers=headers
    )
    with urllib.request.urlopen(request, timeout=10) as reply:
        return json.load(reply)["result"]


try:
    for _ in range(100):
        if process.poll() is not None:
            raise RuntimeError("service exited early")
        try:
            http("GET", "/v1/runs/current/outbox?subscriber=reconciler")
            break
        except urllib.error.URLError:
            time.sleep(0.05)
    else:
        raise RuntimeError("service did not answer")
    cli(*command, "revise", 2, "outbox-http", "http reconciliation", 2, root / "two-v2.pdf")
    offered = http("GET", "/v1/runs/current/outbox?subscriber=reconciler")
    assert offered["acknowledge"] and offered["deliveries"]
    assert http("GET", "/v1/runs/current/outbox?subscriber=reconciler") == offered
    acked = http("POST", "/v1/runs/current/outbox/ack",
                 json.dumps({"subscriber": "reconciler", "cursor": offered["acknowledge"]}).encode())
    assert acked > 0
    assert http("GET", "/v1/runs/current/outbox?subscriber=reconciler")["deliveries"] == []
finally:
    process.terminate()
    process.wait(timeout=10)

summary = {
    "revisions": 3,
    "stable_repeated_batches": True,
    "isolated_subscribers": True,
    "ack_clears_batch": True,
    "replayed_ack_refused": True,
    "new_revision_ids_disjoint": True,
    "http_parity": True,
}
(root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
print(json.dumps(summary))
