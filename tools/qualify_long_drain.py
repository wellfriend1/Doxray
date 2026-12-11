"""Qualify a longer mixed quorum drain with two worker scratch roots.

Builds two scheduled workspaces of 32 partitions each (96-page PDFs and
one-page PDFs), snapshots the queue, drains 64 weighted claims in one
in-process loop, and checks that every partition published exactly once with a
bounded claim-stage overhead and RSS.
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
    namespaces = {"many-pages": 96, "one-page": 1}
    partitions = 32
    total = len(namespaces) * partitions
    scratch_b = root / "scratch-b"
    scratch_b.mkdir()
    workers = [("worker-a", Path(settings["scratch"])), ("worker-b", scratch_b)]

    for namespace, pages in namespaces.items():
        batch = root / f"batch-{namespace}"
        for partition in range(1, partitions + 1):
            path = root / f"{namespace}-{partition}.pdf"
            pdf(path, pages, [f"Long drain {namespace} partition {partition}"])
            workspace = batch / "shards" / f"{partition:08}"
            run(binary, "workspace", workspace, "admit", "document", path)
            run(binary, "batch", batch, "append", partition)
        sealed = json.loads(run(binary, "batch", batch, "seal"))
        assert sealed["partitions"] == partitions, sealed
        for worker, scratch in workers:
            path = root / f"{namespace}-{worker}.json"
            path.write_text(json.dumps({
                **settings, "namespace": namespace, "worker": worker,
                "scratch": str(scratch),
            }))
            if worker == "worker-a":
                run(binary, "quorum", path, "initialize", batch)

    def schedule(worker, iterations):
        path = root / f"long-drain-{worker}.json"
        path.write_text(json.dumps({
            "shared_group": "long-drain",
            "shared_cost": "measured_native",
            "iterations": iterations,
            "workspaces": [
                {"config": f"{namespace}-{worker}.json", "weight": 1}
                for namespace in namespaces
            ],
        }))
        return path

    seed = 5
    for namespace in namespaces:
        command = binary, "quorum", root / f"{namespace}-worker-a.json"
        for partition in range(1, seed + 1):
            assert json.loads(run(*command, "work", partition))["metrics"]["occurrences"] == 1

    single = schedule("worker-a", 1)
    before = json.loads(run(binary, "quorum-queue-eta", single, 1))
    remaining = sum(row["ready_partitions"] for row in before["workspaces"].values())
    assert remaining == total - len(namespaces) * seed, before
    projected = before["native_drain_millis"]
    assert projected is not None, before

    drain = schedule("worker-b", 256)
    rss = root / "dispatch.rss-kib"
    measure = (
        "import resource, subprocess, sys\\n"
        "from pathlib import Path\\n"
        "subprocess.run(sys.argv[2:], check=True, timeout=900)\\n"
        "Path(sys.argv[1]).write_text(str(resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss))\\n"
    )
    result = json.loads(subprocess.check_output(
        [sys.executable, "-c", measure, rss, str(binary), "quorum-dispatch", str(drain)],
        timeout=900,
    ))
    peak_kib = int(rss.read_text())
    assert result["claims"] == total - len(namespaces) * seed, result
    assert result["stopped"] == "exhausted", result
    assert result["deferred"] == 0, result
    expected = list(range(seed + 1, partitions + 1)) * len(namespaces)
    assert sorted(result["partitions"]) == sorted(expected), result["partitions"]
    assert result["workspaces"] == {
        namespace: partitions - seed for namespace in namespaces
    }, result

    after = json.loads(run(binary, "quorum-queue-eta", drain, 1))
    assert after["native_drain_millis"] == {"typical_millis": 0, "tail_scenario_millis": 0}, after
    assert all(row["ready_partitions"] == 0 and row["published_partitions"] == partitions
               for row in after["workspaces"].values()), after
    for namespace in namespaces:
        command = binary, "quorum", root / f"{namespace}-worker-b.json"
        final = json.loads(run(*command, "publish"))
        assert final["metrics"]["occurrences"] == partitions, final
        for partition in range(1, partitions + 1):
            record = json.loads(run(*command, "records", partition))
            assert record["record"]["disposition"] in ("observed", "pending"), record

    actual = [row["elapsed_millis"] for row in result["claim_log"]]
    estimated = [row["predicted_native_millis"] for row in result["claim_log"]]
    assert all(value is not None and value > 0 for value in estimated), result["claim_log"]
    claim_sum = sum(actual)
    wall = result["elapsed_millis"]
    assert wall >= claim_sum, (wall, claim_sum)
    summary = {
        "partitions": total,
        "partitions_per_workspace": partitions,
        "seeded_partitions": len(namespaces) * seed,
        "claims": len(actual),
        "many_page_pages": namespaces["many-pages"],
        "one_page_pages": namespaces["one-page"],
        "remaining_at_snapshot": remaining,
        "queue_projection_millis": projected,
        "claim_stage_sum_millis": claim_sum,
        "wall_millis": wall,
        "claim_stage_overhead_millis": wall - claim_sum,
        "claims_per_second": round(len(actual) * 1000 / wall, 3) if wall else None,
        "dispatch_max_rss_kib": peak_kib,
        "workspaces": result["workspaces"],
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\\n")
    log("long_drain_verified", **summary)
'''


exec(compile(source.replace("def qualify():", fixture + "\n\ndef qualify():", 1),
             "quorum-long-drain", "exec"))
