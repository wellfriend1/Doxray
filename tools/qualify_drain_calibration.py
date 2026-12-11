"""Calibrate the queue drain projection against an in-process worker loop."""

from pathlib import Path
import sys


sys.argv.append("layout-shuffle")
source = (Path.home() / "doxray-quorum-layout-shuffle.py").read_text()
source = source.replace("def qualify_layout_shuffle(", "def unused_layout_shuffle(", 1)
fixture = '''
def qualify_layout_shuffle(config, _policy, _catalog):
    import statistics

    settings = json.loads(config.read_text())
    workspaces = {"many-pages": 192, "one-page": 1}
    scratch_b = root / "scratch-b"
    scratch_b.mkdir()
    workers = [("worker-a", Path(settings["scratch"])), ("worker-b", scratch_b)]
    for namespace, count in workspaces.items():
        batch = root / f"batch-{namespace}"
        for partition in range(1, 13):
            path = root / f"{namespace}-{partition}.pdf"
            pdf(path, count, [f"Drain calibration: {namespace} {partition}"])
            workspace = batch / "shards" / f"{partition:08}"
            run(binary, "workspace", workspace, "admit", "document", path)
            run(binary, "batch", batch, "append", partition)
        run(binary, "batch", batch, "seal")
        for worker, scratch in workers:
            path = root / f"{namespace}-{worker}.json"
            path.write_text(json.dumps({
                **settings, "namespace": namespace, "worker": worker, "scratch": str(scratch),
            }))
            if worker == "worker-a":
                run(binary, "quorum", path, "initialize", batch)

    def schedule(worker, iterations):
        path = root / f"drain-{worker}.json"
        path.write_text(json.dumps({
            "shared_group": "drain-calibration",
            "shared_cost": "measured_native",
            "iterations": iterations,
            "workspaces": [
                {"config": f"{namespace}-{worker}.json", "weight": 1}
                for namespace in workspaces
            ],
        }))
        return path

    single = schedule("worker-a", 1)
    for namespace in workspaces:
        path = root / f"{namespace}-worker-a.json"
        for partition in range(1, 6):
            run(binary, "quorum", path, "work", partition)
    before = json.loads(run(binary, "quorum-queue-eta", single, 1))
    predicted = before["native_drain_millis"]["typical_millis"]
    remaining = sum(row["ready_partitions"] for row in before["workspaces"].values())
    assert remaining == 14, before

    drain = schedule("worker-b", 128)
    result = json.loads(run(binary, "quorum-dispatch", drain))
    assert result["claims"] == remaining and result["stopped"] == "exhausted", result
    assert sorted(result["partitions"]) == sorted(list(range(6, 13)) * 2), result["partitions"]
    assert result["deferred"] == 0, result
    actual = [row["elapsed_millis"] for row in result["claim_log"]]
    estimated = [row["predicted_native_millis"] for row in result["claim_log"]]
    assert all(value is not None and value > 0 for value in estimated), result["claim_log"]
    assert all(partition > 5 for partition in result["partitions"]), result["partitions"]
    assert result["workspaces"] == {"many-pages": 7, "one-page": 7}, result

    after = json.loads(run(binary, "quorum-queue-eta", drain, 1))
    assert after["native_drain_millis"] == {"typical_millis": 0, "tail_scenario_millis": 0}, after
    assert all(row["ready_partitions"] == 0 and row["published_partitions"] == 12
               for row in after["workspaces"].values()), after
    for namespace in workspaces:
        command = binary, "quorum", root / f"{namespace}-worker-b.json"
        final = json.loads(run(*command, "publish"))
        assert final["metrics"]["occurrences"] == 12, final

    claim_sum = sum(actual)
    estimate_sum = sum(estimated)
    wall = result["elapsed_millis"]
    result = {
        "remaining_at_snapshot": remaining,
        "queue_projection_millis": predicted,
        "loop_wall_millis": wall,
        "claim_stage_sum_millis": claim_sum,
        "claim_stage_overhead_millis": wall - claim_sum,
        "predicted_sum_millis": estimate_sum,
        "claim_median_millis": statistics.median(actual),
        "claim_median_prediction_millis": statistics.median(estimated),
        "ratio_predicted_to_actual": round(estimate_sum / claim_sum, 3),
        "workspaces": result["workspaces"],
    }
    assert 0.5 <= result["ratio_predicted_to_actual"] <= 1.5, result
    assert wall >= claim_sum, result
    (root / "summary.json").write_text(json.dumps(result, indent=2) + "\\n")
    log("drain_calibration_verified", remaining=remaining,
        queue_projection_millis=predicted, ratio=result["ratio_predicted_to_actual"],
        wall_millis=wall, claim_sum_millis=claim_sum)
'''
exec(compile(source.replace("def qualify():", fixture + "\n\ndef qualify():", 1),
             "quorum-drain-calibration", "exec"))
