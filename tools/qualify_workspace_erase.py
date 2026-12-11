"""Verify standalone workspace erasure, its tombstone and legal hold."""

import json
from pathlib import Path
import subprocess
import sys


binary = Path(sys.argv[1]).resolve()
root = Path(sys.argv[2]).resolve()
root.mkdir(mode=0o700)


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


def run(*args, success=True):
    result = subprocess.run(list(map(str, args)), capture_output=True, timeout=60)
    if (result.returncode == 0) != success:
        raise RuntimeError((args, result.returncode, result.stdout, result.stderr))
    return result


def payload_files(workspace):
    return [
        path for path in workspace.rglob("*")
        if path.is_file() and path.name not in
        ("workspace.lock", "retention.lock", "source-use.lock", "notes.txt", "erasure.json")
    ]


def prepare(label):
    workspace = root / f"workspace-{label}"
    document = root / f"{label}.pdf"
    pdf(document, f"Erasure {label}")
    command = binary, "workspace", workspace
    run(*command, "admit", label, document)
    run(*command, "seal", "document-analysis")
    run(*command, "start", label)
    run(*command, "work")
    run(*command, "publish")
    (workspace / "provider-ledger-v1").mkdir(exist_ok=True)
    (workspace / "provider-ledger-v1" / "stub.reserve.json").write_text(json.dumps({
        "route": "inference",
        "reserved_micro_usd": 1000,
        "timestamp": 1796790000,
    }) + "\n")
    (workspace / "provider-ledger-v1" / "stub.result.json").write_text(json.dumps({
        "model": "fixture-model",
        "charged_micro_usd": 900,
    }) + "\n")
    (workspace / "notes.txt").write_text("operator note\n")
    snapshot = json.loads(run(*command, "snapshot", root / f"snapshot-{label}").stdout)
    return command, workspace, snapshot


command, workspace, snapshot = prepare("erase")
assert payload_files(workspace), "the fixture produced no payload"
refused = run(*command, "erase", "erase-request", success=False)
assert refused.returncode != 0 and b"offline-confirmed" in refused.stderr, refused.stderr
assert not (workspace / "erasure.json").exists()
first = json.loads(run(*command, "erase", "erase-request", "--offline-confirmed").stdout)
assert first["request"] == "erase-request" and first["complete"] is True, first
assert first["provider_calls"] == 1 and first["remote_provider_copies"] is True, first
assert len(first["provider_copies"]) == 1, first
provider = first["provider_copies"][0]
assert provider["ledger_id"] == "stub", provider
assert provider["route"] == "inference" and provider["model"] == "fixture-model", provider
assert provider["reserved_micro_usd"] == 1000 and provider["charged_micro_usd"] == 900, provider
assert len(first["external_snapshots"]) == 1, first
unrecognized = {entry["path"]: entry for entry in first["unrecognized"]}
assert "notes.txt" in unrecognized, first["unrecognized"]
assert unrecognized["notes.txt"]["directory"] is False, unrecognized
assert unrecognized["notes.txt"]["bytes"] == len("operator note\n"), unrecognized
copy = first["external_snapshots"][0]
assert copy["present"] is True and Path(copy["path"]).is_dir(), copy
assert copy["receipt_count"] == 1 and copy["revision_count"] == snapshot["revision_count"], copy
assert copy["manifest_sha256"] == snapshot["manifest_sha256"], copy
assert first["lanes"]["objects"]["entries"] >= 1, first
assert first["lanes"]["revisions"]["entries"] >= 1, first
assert sum(row["entries"] for row in first["lanes"].values()) >= 4, first
assert not payload_files(workspace), payload_files(workspace)
assert (workspace / "notes.txt").read_text() == "operator note\n"
assert (workspace / "erasure.json").exists()
second = json.loads(run(*command, "erase", "erase-request", "--offline-confirmed").stdout)
assert second == first
conflict = run(*command, "erase", "other-request", "--offline-confirmed", success=False)
assert conflict.returncode != 0
blocked = run(*command, "report", 1, success=False)
assert blocked.returncode != 0
blocked = run(*command, "publish", success=False)
assert blocked.returncode != 0

held_command, held_workspace, held_snapshot = prepare("held")
(held_workspace / "legal-hold.json").write_text(
    json.dumps({"active": True, "reason": "regulator request"}) + "\n"
)
state = json.loads(run(*held_command, "operator-summary").stdout)
assert state["occurrences"] == 1
hold = run(*held_command, "erase", "held-request", "--offline-confirmed", success=False)
assert hold.returncode != 0 and b"legal hold" in hold.stderr, hold.stderr
assert payload_files(held_workspace)
(held_workspace / "legal-hold.json").write_text(
    json.dumps({"active": False, "reason": "released"}) + "\n"
)
released = json.loads(run(*held_command, "erase", "held-request", "--offline-confirmed").stdout)
assert released["complete"] and not payload_files(held_workspace)
assert released["external_snapshots"][0]["present"] is True

summary = {
    "erased": first, "idempotent": second == first,
    "external_snapshot": copy,
    "operator_file_preserved": True, "post_erasure_blocked": True,
    "legal_hold_refused": True, "released_then_erased": True,
}
(root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
print(json.dumps(summary))
