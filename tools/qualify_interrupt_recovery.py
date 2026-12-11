"""Kill a partition worker mid-run, replay it, and reconcile the batch."""

import hashlib
import json
from pathlib import Path
import signal
import subprocess
import sys
import time

binary = Path(sys.argv[1]).resolve()
root = Path(sys.argv[2]).resolve()
root.mkdir(mode=0o700)
batch = root / "batch"
small = 40
heavy = 8
heavy_pages = 200


def pdf(path, tag, pages):
    objects = [b"<< /Type /Catalog /Pages 2 0 R >>"]
    kids = " ".join(f"{4 + 2 * p} 0 R" for p in range(pages))
    objects.append(f"<< /Type /Pages /Kids [{kids}] /Count {pages} >>".encode())
    objects.append(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>")
    for page in range(pages):
        content = 5 + 2 * page
        objects.append((
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] "
            f"/Resources << /Font << /F1 3 0 R >> >> /Contents {content} 0 R >>"
        ).encode())
        stream = f"BT /F1 12 Tf 42 740 Td ({tag} page {page + 1}) Tj ET\n".encode()
        objects.append(f"<< /Length {len(stream)} >>\nstream\n".encode() + stream + b"endstream")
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


def run(*args, success=True, timeout=180):
    result = subprocess.run(list(map(str, args)), capture_output=True, timeout=timeout)
    if (result.returncode == 0) != success:
        raise RuntimeError((args, result.returncode, result.stdout, result.stderr))
    return result


def work(partition, timeout=240):
    for _ in range(90):
        result = subprocess.run(
            [str(binary), "batch", str(batch), "work", str(partition)],
            capture_output=True, timeout=timeout,
        )
        if result.returncode == 0:
            state = json.loads(result.stdout)
            if state["status"] == "published":
                return state
            time.sleep(0.5)
            continue
        if b"leased" in result.stderr or b"busy" in result.stderr:
            time.sleep(1)
            continue
        raise RuntimeError((partition, result.returncode, result.stdout, result.stderr))
    raise RuntimeError(("partition did not publish", partition))


expected = {}
for partition in range(1, 7):
    count = heavy if partition == 2 else small
    for index in range(count):
        if partition == 2:
            name = f"heavy-{index:02d}.pdf"
            path = root / name
            pdf(path, f"Heavy document {index}", heavy_pages)
        else:
            name = f"doc-{partition:02d}-{index:02d}.txt"
            path = root / name
            path.write_bytes(f"Recovery partition {partition} document {index}\n".encode())
        expected[hashlib.sha256(path.read_bytes()).hexdigest()] = name
        run(binary, "batch", batch, "admit", name, path)
    run(binary, "batch", batch, "append", partition)
total = small * 5 + heavy
cutoff = json.loads(run(binary, "batch", batch, "seal").stdout)
assert cutoff["occurrences"] == total, cutoff
assert cutoff["partitions"] == 6, cutoff

worker = subprocess.Popen(
    [str(binary), "batch", str(batch), "work", "2"],
    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
)
time.sleep(0.2)
killed = worker.poll() is None
if killed:
    started = time.monotonic()
    worker.send_signal(signal.SIGKILL)
    worker.wait(timeout=10)
    kill_millis = round(200 + (time.monotonic() - started) * 1000, 1)
else:
    worker.wait(timeout=10)
    kill_millis = None

replayed = work(2)
assert replayed["status"] == "published", replayed
for partition in range(1, 7):
    work(partition)
root_report = json.loads(run(binary, "batch", batch, "publish").stdout)
assert root_report["metrics"]["occurrences"] == total, root_report

seen = set()
duplicates = 0
global_ids = set()
names = {}
for partition in range(1, 7):
    rows = [json.loads(line) for line in run(binary, "batch", batch, "records", partition).stdout.splitlines()]
    assert len(rows) == (heavy if partition == 2 else small), (partition, len(rows))
    for row in rows:
        global_ids.add(row["global_occurrence"])
        digest = row["record"]["source"]["sha256"]
        duplicates += digest in seen
        seen.add(digest)
        names[digest] = row["record"]["name"]
assert duplicates == 0, duplicates
assert len(seen) == total, (len(seen), total)
assert sorted(global_ids) == list(range(1, total + 1)), len(global_ids)
assert {digest: names[digest] for digest in expected} == expected, "name binding changed"

for partition in range(1, 7):
    assert work(partition)["status"] == "published"
assert json.loads(run(binary, "batch", batch, "publish").stdout) == root_report

summary = {
    "partitions": 6,
    "documents": total,
    "heavy_partition_pages": heavy * heavy_pages,
    "killed_mid_work": killed,
    "kill_after_millis": kill_millis,
    "replayed_partition": replayed["status"],
    "unique_occurrences": len(seen),
    "duplicates": duplicates,
    "root_occurrences": root_report["metrics"]["occurrences"],
}
(root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
print(json.dumps(summary))
