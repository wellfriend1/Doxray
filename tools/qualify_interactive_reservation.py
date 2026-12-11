"""Verify the one-heavy-or-two-light compute-lane contract.

Runs inside the single-VM quorum fixture. Partition one holds 65 twenty-page
PDFs (a heavy work profile). While that claim is executing, a light claim must
be refused as lane-busy rather than run concurrently or hang; after the heavy
claim publishes, the light partition must publish normally.
"""

import json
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

    batch = root / "reserve-batch"
    for ordinal in range(1, 66):
        path = root / f"heavy-{ordinal:02d}.pdf"
        pdf(path, 20, [f"Reserved lane heavy document {ordinal}"])
        workspace = batch / "shards" / "00000001"
        run(binary, "workspace", workspace, "admit", path.name, path)
    run(binary, "batch", batch, "append", 1)
    light = root / "light.pdf"
    pdf(light, 800, ["Reserved lane interactive document"])
    run(binary, "workspace", batch / "shards" / "00000002", "admit", light.name, light)
    run(binary, "batch", batch, "append", 2)
    second_light = root / "light-two.pdf"
    pdf(second_light, 800, ["Reserved lane second interactive document"])
    run(binary, "workspace", batch / "shards" / "00000003",
        "admit", second_light.name, second_light)
    run(binary, "batch", batch, "append", 3)
    cutoff = json.loads(run(binary, "batch", batch, "seal"))
    assert cutoff["partitions"] == 3 and cutoff["occurrences"] == 67, cutoff

    command = (binary, "quorum", config)
    assert json.loads(run(*command, "initialize", batch)) == cutoff

    heavy = subprocess.Popen(
        [str(binary), "quorum", str(config), "work", "1"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    )
    time.sleep(0.2)
    assert heavy.poll() is None, "heavy partition finished before the light claim"
    refused = subprocess.run(
        [str(binary), "quorum", str(config), "work", "2"],
        capture_output=True, timeout=120,
    )
    assert refused.returncode != 0, (refused.stdout, refused.stderr)
    reason = (refused.stdout + refused.stderr).decode().strip()
    assert "compute lane is busy" in reason, reason
    output, error = heavy.communicate(timeout=180)
    assert heavy.returncode == 0, (output, error)

    first = subprocess.Popen(
        [str(binary), "quorum", str(config), "work", "2"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    )
    second = subprocess.Popen(
        [str(binary), "quorum", str(config), "work", "3"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    )
    time.sleep(0.3)
    overlapped = first.poll() is None and second.poll() is None
    first.communicate(timeout=180)
    second.communicate(timeout=180)
    assert first.returncode == 0, first.returncode
    assert second.returncode == 0, second.returncode
    final = json.loads(run(*command, "publish"))
    assert final["metrics"]["occurrences"] == 67, final
    summary = {
        "heavy_partition_occurrences": 65,
        "heavy_partition_pages": 65 * 20,
        "light_partition_pages": 800,
        "second_light_partition_pages": 800,
        "light_refused_while_heavy": True,
        "light_refusal": reason,
        "two_light_claims_overlapped": overlapped,
        "publication_occurrences": final["metrics"]["occurrences"],
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\\n")
    log("lane_capacity_verified", **summary)
'''


exec(compile(source.replace("def qualify():", fixture + "\n\ndef qualify():", 1),
             "quorum-interactive-reservation", "exec"))
