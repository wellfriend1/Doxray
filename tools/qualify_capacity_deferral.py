"""Qualify capacity-based deferral of an oversized native partition.

Runs inside the single-VM quorum fixture. A partition whose declared source
bytes exceed the configured disk headroom must be deferred with `awaiting_disk`
while a fitting partition publishes; once the floor is removed it must publish.
A huge memory floor must defer the remaining partition with `awaiting_memory`,
and clearing it must publish. No work is lost or double-published.
"""

import json
import os
from pathlib import Path
import subprocess
import sys

sys.argv.append("layout-shuffle")
source = (Path.home() / "doxray-quorum-layout-shuffle.py").read_text()
source = source.replace("def qualify_layout_shuffle(", "def unused_layout_shuffle(", 1)

fixture = '''
def qualify_layout_shuffle(config, _policy, _catalog):
    settings = json.loads(config.read_text())
    batch = root / "capacity-batch"
    heavy = []
    for ordinal in (1, 2):
        path = root / f"heavy-{ordinal}.txt"
        line = f"capacity deferral source {ordinal} line ".encode()
        path.write_bytes((line * ((48 << 20) // len(line) + 1))[: 48 << 20])
        heavy.append((f"heavy-{ordinal}", path))
    light = []
    for ordinal in (1, 2):
        path = root / f"light-{ordinal}.txt"
        path.write_bytes(f"capacity deferral light {ordinal}\\n".encode())
        light.append((f"light-{ordinal}", path))

    items = heavy + light
    for index, (name, path) in enumerate(items, 1):
        workspace = batch / "shards" / f"{index:08}"
        run(binary, "workspace", workspace, "admit", name, path)
        run(binary, "batch", batch, "append", index)
    cutoff = json.loads(run(binary, "batch", batch, "seal"))
    assert cutoff["occurrences"] == 4 and cutoff["partitions"] == 4, cutoff

    command = (binary, "quorum", config)
    initialized = json.loads(run(*command, "initialize", batch))
    assert initialized == cutoff, initialized

    scratch = Path(settings["scratch"])
    free = os.statvfs(scratch).f_bavail * os.statvfs(scratch).f_frsize
    margin = 96 << 20
    assert free > margin
    floor = free - margin
    disk_env = dict(os.environ, DOXRAY_MIN_FREE_BYTES=str(floor))

    def expect_failure(partition, env, fragment):
        result = subprocess.run(
            [str(binary), "quorum", str(config), "work", str(partition)],
            capture_output=True, env=env, timeout=600,
        )
        assert result.returncode != 0, (partition, result.stdout, result.stderr)
        text = (result.stdout + result.stderr).decode()
        assert fragment in text, (partition, fragment, text)
        return text.strip()

    disk_refusal = expect_failure(1, disk_env, "awaiting_disk")
    assert json.loads(run(*command, "work", 3, env=disk_env))["metrics"]["occurrences"] == 1
    assert json.loads(run(*command, "work", 1))["metrics"]["occurrences"] == 1
    assert json.loads(run(*command, "work", 2))["metrics"]["occurrences"] == 1

    memory_env = dict(os.environ, DOXRAY_MIN_MEMORY_HEADROOM_BYTES=str(1 << 40))
    memory_refusal = expect_failure(4, memory_env, "awaiting_memory")
    assert json.loads(run(*command, "work", 4))["metrics"]["occurrences"] == 1

    final = json.loads(run(*command, "publish"))
    assert final["metrics"]["occurrences"] == 4, final
    for partition in range(1, 5):
        record = json.loads(run(*command, "records", partition))
        assert record["record"]["disposition"] in ("observed", "pending"), record
    log("capacity_deferral_verified",
        free_bytes=free, disk_floor=floor, margin=margin,
        disk_refusal=disk_refusal, memory_refusal=memory_refusal,
        occurrences=final["metrics"]["occurrences"])
    (root / "summary.json").write_text(json.dumps({
        "binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
        "partitions": 4,
        "free_bytes": free,
        "disk_floor": floor,
        "disk_margin_bytes": margin,
        "disk_refusal": disk_refusal,
        "memory_refusal": memory_refusal,
        "occurrences": final["metrics"]["occurrences"],
    }, indent=2) + "\\n")
'''


exec(compile(source.replace("def qualify():", fixture + "\n\ndef qualify():", 1),
             "quorum-capacity-deferral", "exec"))
