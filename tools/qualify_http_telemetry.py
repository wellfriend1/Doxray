#!/usr/bin/env python3
"""Verify the loopback HTTP telemetry surface.

Starts serve-v1 for a published workspace, issues unauthenticated and
authenticated requests, and checks the Prometheus counters, storage gauges and
cgroup memory/CPU/IO gauges reported by /v1/metrics.
"""

import argparse
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import time
import urllib.error
import urllib.request

TOKEN = "telemetry-token-0123456789abcdef"


def run(*args, timeout=180):
    return subprocess.check_output(list(map(str, args)), timeout=timeout)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(mode=0o700)
    binary = args.binary.resolve()
    workspace = root / "workspace"
    source = root / "note.txt"
    source.write_bytes(b"Telemetry fixture 105.00 USD\n")
    command = binary, "workspace", workspace
    run(*command, "admit", "note", source)
    run(*command, "seal", "document-analysis")
    run(*command, "start", "telemetry")
    run(*command, "work")

    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    server = subprocess.Popen(
        [str(binary), "serve-v1", str(workspace), f"127.0.0.1:{port}"],
        env={**os.environ, "DOXRAY_HTTP_TOKEN": TOKEN},
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    base = f"http://127.0.0.1:{port}"

    def request(path, authorized=True):
        headers = {"Authorization": f"Bearer {TOKEN}"} if authorized else {}
        req = urllib.request.Request(base + path, headers=headers)
        try:
            return urllib.request.urlopen(req, timeout=30)
        except urllib.error.HTTPError as error:
            return error

    deadline = time.monotonic() + 20
    while True:
        try:
            if request("/v1/workflows").status == 200:
                break
        except Exception:
            pass
        if time.monotonic() > deadline:
            raise RuntimeError("HTTP service did not start")
        time.sleep(0.2)

    for _ in range(3):
        response = request("/v1/workflows", authorized=False)
        assert response.status == 401, response.status
    for _ in range(2):
        response = request("/v1/workflows")
        assert response.status == 200, response.status
    response = request("/v1/runs/current/records?revision=1&limit=64")
    assert response.status == 200, response.status
    payload = json.loads(response.read())
    assert payload["result"]["records"][0]["name"] == "note.txt", payload

    denied = request("/v1/metrics", authorized=False)
    assert denied.status == 401, denied.status
    metrics = request("/v1/metrics").read().decode()

    values = {}
    for line in metrics.splitlines():
        if line.startswith("#") or not line.strip():
            continue
        name, value = line.split(" ", 1)
        values[name] = float(value)

    stat = os.statvfs(workspace)
    summary = {
        "requests_total": values["doxray_workspace_requests_total"],
        "forbidden_total": values["doxray_workspace_forbidden_total"],
        "server_errors_total": values["doxray_workspace_server_errors_total"],
        "storage_available_bytes": values["doxray_storage_available_bytes"],
        "storage_available_inodes": values["doxray_storage_available_inodes"],
        "memory_current_bytes": values["doxray_cgroup_memory_current_bytes"],
        "memory_peak_bytes": values["doxray_cgroup_memory_peak_bytes"],
        "memory_limit_bytes": values["doxray_cgroup_memory_limit_bytes"],
        "cpu_seconds_total": values["doxray_cgroup_cpu_seconds_total"],
        "read_bytes_total": values.get("doxray_cgroup_read_bytes_total"),
        "written_bytes_total": values.get("doxray_cgroup_written_bytes_total"),
    }
    assert summary["requests_total"] >= 4, summary
    assert summary["forbidden_total"] == 0, summary
    assert summary["server_errors_total"] == 0, summary
    assert 0 < summary["storage_available_bytes"] <= stat.f_blocks * stat.f_frsize, summary
    assert summary["storage_available_inodes"] > 0, summary
    assert 0 < summary["memory_current_bytes"] < summary["memory_limit_bytes"], summary
    assert 0 < summary["memory_peak_bytes"], summary
    assert summary["memory_limit_bytes"] <= 4 << 30, summary
    assert summary["cpu_seconds_total"] > 0, summary
    for name in ("read_bytes_total", "written_bytes_total"):
        assert summary[name] is None or summary[name] >= 0, summary

    server.terminate()
    server.wait(timeout=10)
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
