"""Qualify quorum lease-expiry recovery and mixed submission-to-publication latency.

Worker A claims a 400-page partition then dies, leaving its lease. An immediate
claim must be refused as leased; other partitions complete meanwhile. After the
lease expires, a new claim recovers the partition, and the root publishes every
mixed-format occurrence exactly once with stable replay.
"""

import json
import os
from pathlib import Path
import subprocess
import sys
import time

sys.argv.append("layout-shuffle")
source = (Path.home() / "doxray-quorum-layout-shuffle.py").read_text()
source = source.replace("def qualify_layout_shuffle(", "def unused_layout_shuffle(", 1)

fixture = '''
def qualify_layout_shuffle(config, _policy, _catalog):
    import time

    settings = json.loads(config.read_text())
    batch = root / "lease-batch"
    pdf(root / "lease-heavy.pdf", 400, ["Lease recovery heavy page"])
    pdf(root / "lease-small.pdf", 12, ["Lease recovery small page"])
    (root / "lease-note.txt").write_bytes(b"Lease recovery text source\\n")
    (root / "lease-note.md").write_bytes(b"# Lease recovery\\n\\nMarkdown source.\\n")
    (root / "lease-note.json").write_bytes(b'{"lease":"recovery","value":7}\\n')
    (root / "lease-note.html").write_bytes(b"<html><body><p>Lease recovery HTML</p></body></html>\\n")
    names = ["lease-heavy.pdf", "lease-small.pdf", "lease-note.txt",
             "lease-note.md", "lease-note.json", "lease-note.html"]
    submission = time.monotonic()
    for index, name in enumerate(names, 1):
        workspace = batch / "shards" / f"{index:08}"
        run(binary, "workspace", workspace, "admit", "document", root / name)
        run(binary, "batch", batch, "append", index)
    cutoff = json.loads(run(binary, "batch", batch, "seal"))
    assert cutoff["occurrences"] == len(names), cutoff
    assert cutoff["partitions"] == len(names), cutoff

    command = (binary, "quorum", config)
    assert json.loads(run(*command, "initialize", batch)) == cutoff
    sealed = time.monotonic()

    worker = subprocess.Popen(
        [str(binary), "quorum", str(config), "work", "1"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    time.sleep(0.2)
    assert worker.poll() is None, "heavy partition finished before the kill"
    worker.kill()
    worker.wait(timeout=10)
    killed = time.monotonic()

    result = subprocess.run(
        [str(binary), "quorum", str(config), "work", "1"],
        capture_output=True, timeout=600,
    )
    assert result.returncode != 0, (result.stdout, result.stderr)
    conflict = (result.stdout + result.stderr).decode().strip()
    assert "leased" in conflict, conflict

    for partition in range(2, len(names) + 1):
        assert json.loads(run(*command, "work", partition))["metrics"]["occurrences"] == 1
    others = time.monotonic()

    time.sleep(int(settings["lease_seconds"]) + 5)
    recovered = json.loads(run(*command, "work", 1))
    assert recovered["metrics"]["reported_physical_units"] == 400, recovered
    recovered_at = time.monotonic()

    final = json.loads(run(*command, "publish"))
    published = time.monotonic()
    assert final["metrics"]["occurrences"] == len(names), final
    assert final["metrics"]["reported_physical_units"] >= 400, final

    first = run(*command, "records", 1)
    dispositions = {}
    for partition in range(1, len(names) + 1):
        record = json.loads(run(*command, "records", partition))
        dispositions[partition] = record["record"]["disposition"]
    assert set(dispositions.values()) <= {"observed", "pending"}, dispositions
    assert run(*command, "publish") == run(*command, "publish")
    assert run(*command, "records", 1) == first

    summary = {
        "partitions": len(names),
        "occurrences": final["metrics"]["occurrences"],
        "reported_physical_units": final["metrics"]["reported_physical_units"],
        "lease_seconds": settings["lease_seconds"],
        "lease_conflict": conflict,
        "killed_after_millis": round((killed - sealed) * 1000, 1),
        "other_partitions_millis": round((others - killed) * 1000, 1),
        "recovery_after_millis": round((recovered_at - others) * 1000, 1),
        "publish_after_recovery_millis": round((published - recovered_at) * 1000, 1),
        "submission_to_publication_millis": round((published - submission) * 1000, 1),
        "seal_to_publication_millis": round((published - sealed) * 1000, 1),
        "dispositions": {str(key): value for key, value in dispositions.items()},
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\\n")
    log("lease_expiry_verified", **summary)
'''


exec(compile(source.replace("def qualify():", fixture + "\n\ndef qualify():", 1),
             "quorum-lease-expiry", "exec"))
