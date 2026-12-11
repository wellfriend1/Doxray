"""Verify a correction recomputes only the replaced source."""

import hashlib
import json
from pathlib import Path
import subprocess
import sys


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


def run(*args):
    return subprocess.check_output(list(map(str, args)), timeout=90)


def checkpoint_state():
    directory = workspace / "native-checkpoints"
    return {
        path.name: hashlib.sha256(path.read_bytes()).hexdigest()
        for path in sorted(directory.glob("*.json"))
    }


files = {}
for number in (1, 2, 3):
    path = root / f"source-{number}.pdf"
    pdf(path, f"Revision reuse source {number}")
    files[number] = path
command = binary, "workspace", workspace
for number, path in files.items():
    run(*command, "admit", f"source-{number}", path)
run(*command, "seal", "document-analysis")
run(*command, "start", "revision-reuse")
run(*command, "work")
run(*command, "publish")

before_checkpoints = checkpoint_state()
before_report = json.loads(run(*command, "report", 1))
before_blocks = json.loads((workspace / "revisions" / f"{1:020}" / "evidence.json").read_bytes())
shas = {row["occurrence"]: row["source"]["sha256"] for row in before_report["records"]}
assert len(set(shas.values())) == 3, shas

replacement = root / "source-2-revised.pdf"
pdf(replacement, "Revision reuse source 2 corrected total")
run(*command, "revise", 1, "revision-reuse-correction", "corrected total", 2, replacement)
after_checkpoints = checkpoint_state()
added = set(after_checkpoints) - set(before_checkpoints)
removed = set(before_checkpoints) - set(after_checkpoints)
changed = {
    name for name in set(before_checkpoints) & set(after_checkpoints)
    if before_checkpoints[name] != after_checkpoints[name]
}
assert not removed, removed
assert 1 <= len(added) <= 2, added
assert not changed, changed

after_report = json.loads(run(*command, "report", 2))
after_shas = {row["occurrence"]: row["source"]["sha256"] for row in after_report["records"]}
assert after_shas[1] == shas[1] and after_shas[3] == shas[3], after_shas
assert after_shas[2] == shas[2], after_shas
replacement_sha = hashlib.sha256(replacement.read_bytes()).hexdigest()
assert after_shas[4] == replacement_sha, after_shas
disposition = {row["occurrence"]: row["disposition"] for row in after_report["records"]}
assert disposition[2] == "superseded" and disposition[4] == "observed", disposition
after_blocks = json.loads((workspace / "revisions" / f"{2:020}" / "evidence.json").read_bytes())
def blocks_for(blocks, occurrence):
    return [block for block in blocks if block["occurrence"] == occurrence]
assert blocks_for(after_blocks, 1) == blocks_for(before_blocks, 1)
assert blocks_for(after_blocks, 3) == blocks_for(before_blocks, 3)
assert blocks_for(after_blocks, 2) == []
assert blocks_for(after_blocks, 4) and blocks_for(after_blocks, 4) != blocks_for(before_blocks, 2)
assert json.loads(run(*command, "report", 1)) == before_report

summary = {
    "revisions": 2,
    "new_checkpoints": sorted(added),
    "unchanged_checkpoints": len(before_checkpoints),
    "reused_evidence_occurrences": [1, 3],
    "recomputed_occurrence": 4,
    "revision_1_replayable": True,
}
(root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
print(json.dumps({key: summary[key] for key in
                  ("new_checkpoints", "unchanged_checkpoints", "reused_evidence_occurrences")}))
