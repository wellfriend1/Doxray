"""Compare equal and 1:3 weights with measured native service costs."""

from pathlib import Path
import sys


sys.argv.append("layout-shuffle")
source = (Path.home() / "doxray-quorum-layout-shuffle.py").read_text()
source = source.replace("def qualify_layout_shuffle(", "def unused_layout_shuffle(", 1)
fixture = '''
def qualify_layout_shuffle(config, _policy, _catalog):
    settings = json.loads(config.read_text())
    scratch_b = root / "scratch-b"
    scratch_b.mkdir()
    workers = [("worker-a", Path(settings["scratch"])), ("worker-b", scratch_b)]
    shapes = {"one-page": 1, "many-pages": 96}

    def build(label):
        for namespace, pages in shapes.items():
            batch = root / f"batch-{label}-{namespace}"
            for partition in range(1, 21):
                path = root / f"{label}-{namespace}-{partition}.pdf"
                pdf(path, pages, [f"Weighted drain {label} {namespace} {partition}"])
                workspace = batch / "shards" / f"{partition:08}"
                run(binary, "workspace", workspace, "admit", "document", path)
                run(binary, "batch", batch, "append", partition)
            run(binary, "batch", batch, "seal")
            for worker, scratch in workers:
                entry = root / f"{label}-{namespace}-{worker}.json"
                entry.write_text(json.dumps({
                    **settings, "namespace": f"{label}-{namespace}", "worker": worker,
                    "scratch": str(scratch),
                }))
                if worker == "worker-a":
                    run(binary, "quorum", entry, "initialize", batch)

    build("equal")
    build("weighted")

    def schedule(label, weight_heavy, worker, iterations):
        path = root / f"drain-{label}-{worker}.json"
        path.write_text(json.dumps({
            "shared_group": f"weighted-{label}",
            "shared_cost": "measured_native",
            "iterations": iterations,
            "workspaces": [
                {"config": f"{label}-{namespace}-{worker}.json",
                 "weight": weight_heavy if namespace == "many-pages" else 1}
                for namespace in shapes
            ],
        }))
        return path

    for label in ("equal", "weighted"):
        for namespace in shapes:
            path = root / f"{label}-{namespace}-worker-a.json"
            for partition in range(1, 6):
                run(binary, "quorum", path, "work", partition)

    def sample(label, weight_heavy):
        path = schedule(label, weight_heavy, "worker-a", 1)
        drawn = {"one-page": [], "many-pages": []}
        for _ in range(12):
            result = json.loads(run(binary, "quorum-dispatch", path))
            drawn[result["workspace"].removeprefix(f"{label}-")].append(result["elapsed_millis"])
        assert sum(len(rows) for rows in drawn.values()) == 12, drawn
        assert drawn["one-page"] and drawn["many-pages"], drawn
        # The remaining queue drains under the same group from another scratch root.
        finish = schedule(label, weight_heavy, "worker-b", 64)
        result = json.loads(run(binary, "quorum-dispatch", finish))
        remaining = {"one-page": [], "many-pages": []}
        for row in result["claim_log"]:
            remaining[row["workspace"].removeprefix(f"{label}-")].append(row["elapsed_millis"])
        return {
            "first_twelve": {name: len(rows) for name, rows in drawn.items()},
            "first_twelve_millis": {name: sum(rows) for name, rows in drawn.items()},
            "drained_claims": result["claims"],
            "drain_stopped": result["stopped"],
            "drain_service_millis": {name: sum(rows) for name, rows in remaining.items()},
        }

    equal = sample("equal", 1)
    weighted = sample("weighted", 3)
    assert equal["first_twelve"]["one-page"] > equal["first_twelve"]["many-pages"], equal
    assert weighted["first_twelve"]["many-pages"] > weighted["first_twelve"]["one-page"], weighted
    ratio = (weighted["first_twelve_millis"]["many-pages"] /
             max(1, weighted["first_twelve_millis"]["one-page"]))
    assert ratio > 2, weighted
    assert equal["drained_claims"] == weighted["drained_claims"] == 18, (equal, weighted)
    assert equal["drain_stopped"] == weighted["drain_stopped"] == "exhausted", (equal, weighted)
    result = {"equal": equal, "weighted": weighted, "weighted_service_ratio": round(ratio, 2)}
    (root / "summary.json").write_text(json.dumps(result, indent=2) + "\\n")
    log("weighted_measured_drain_verified", equal=equal["first_twelve"],
        weighted=weighted["first_twelve"], service_ratio=result["weighted_service_ratio"])
'''
exec(compile(source.replace("def qualify():", fixture + "\n\ndef qualify():", 1),
             "quorum-weighted-drain", "exec"))
