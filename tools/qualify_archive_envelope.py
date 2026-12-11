#!/usr/bin/env python3
"""Probe the archive envelope edges: 1 GiB decoded and 50 MiB per member.

A control TAR.GZ just under 1 GiB must admit all members. A TAR.GZ just over 1 GiB,
a solid 7z just over 1 GiB, and a TAR with one member just over 50 MiB must
defer explicitly with no partial children and a bounded spool.
"""

import argparse
import json
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile

MEMBER_BYTES = 50 << 20
CONTROL_MEMBERS = 20
OVER_MEMBERS = 21
MEASURE = """\
import resource
import subprocess
import sys
from pathlib import Path
subprocess.run(sys.argv[2:], check=True, timeout=600)
Path(sys.argv[1]).write_text(str(resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss))
"""


def fill(path, size):
    line = b"archive envelope payload line\n"
    text = (line * (((768 << 10) // len(line)) + 1))[: 768 << 10]
    random = __import__("random").Random(20261209).randbytes(256 << 10)
    block = random + text
    assert len(block) == 1 << 20
    written = 0
    with path.open("wb") as output:
        while written < size:
            chunk = min(len(block), size - written)
            output.write(block[:chunk])
            written += chunk


def tarball(path, folder, names, compress=False):
    mode = "w:gz" if compress else "w"
    extra = {"compresslevel": 1} if compress else {}
    with tarfile.open(path, mode, format=tarfile.USTAR_FORMAT, **extra) as tar:
        for name in names:
            tar.add(folder / name, arcname=name)


def run(*args):
    return subprocess.check_output(list(map(str, args)), timeout=600).decode()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(mode=0o700)
    binary = args.binary.resolve()

    members = root / "members"
    members.mkdir()
    names = [f"member-{index:02d}.bin" for index in range(1, OVER_MEMBERS + 1)]
    with tempfile.TemporaryDirectory(prefix="envelope-", dir=root) as work:
        folder = Path(work)
        for name in names:
            fill(folder / name, MEMBER_BYTES)
        control = root / "control.tar.gz"
        tarball(control, folder, names[:CONTROL_MEMBERS], compress=True)
        over_tar = root / "over.tar.gz"
        tarball(over_tar, folder, names, compress=True)
        over_7z = root / "over.7z"
        subprocess.run(
            ["7z", "a", "-bd", "-bso0", "-mx=1", "-ms=on", "-mmt=1", over_7z, "."],
            cwd=folder, check=True, timeout=900,
        )
        oversized = root / "oversized-member.tar"
        fill(folder / "oversized.bin", MEMBER_BYTES + 1)
        tarball(oversized, folder, ["oversized.bin"])

    def admit(name, archive, budget):
        result = subprocess.run(
            list(map(str, [binary, "batch", root / f"batch-{name}", "admit-archive",
                           name, archive, budget])),
            capture_output=True, timeout=900,
        )
        assert result.returncode == 0, (name, result.stdout, result.stderr)
        return json.loads(result.stdout)

    control_state = admit("control.tar.gz", control, CONTROL_MEMBERS * MEMBER_BYTES + (64 << 20))
    assert control_state["discovery_complete"], control_state
    census = control_state["census"]
    assert census["verified_payloads"] == CONTROL_MEMBERS, census
    assert census["verified_expanded_bytes"] == CONTROL_MEMBERS * MEMBER_BYTES, census

    spool_cap = 1 << 30
    rss = root / "over.rss-kib"
    over_state = json.loads(subprocess.check_output(
        [sys.executable, "-c", MEASURE, rss,
         *map(str, [binary, "batch", root / "batch-over", "admit-archive", "over.tar.gz",
                    over_tar, 2 << 30])], timeout=900,
    ))
    peak_kib = int(rss.read_text())
    assert not over_state["discovery_complete"], over_state
    assert over_state["census"]["verified_payloads"] == 0, over_state
    assert "tar_expansion_limit" in over_state["failure"], over_state
    spooled = over_state.get("spool_high_water_bytes") or 0
    assert 0 <= spooled <= spool_cap + (1 << 20), (spooled, spool_cap)
    assert peak_kib < 256 << 10, peak_kib

    seven_state = admit("over.7z", over_7z, 2 << 30)
    assert not seven_state["discovery_complete"], seven_state
    assert seven_state["census"]["verified_payloads"] == 0, seven_state
    assert "archive_expansion_limit" in seven_state["failure"], seven_state
    assert (seven_state.get("spool_high_water_bytes") or 0) <= spool_cap + (1 << 20), seven_state

    member_state = admit("oversized-member.tar", oversized, 200 << 20)
    assert member_state["discovery_complete"], member_state
    assert member_state["failure"] is None, member_state
    member_census = member_state["census"]
    assert member_census["verified_payloads"] == 0 and member_census["rejected"] == 1, member_census
    member_batch = root / "batch-oversized-member.tar"
    sealed = json.loads(run(binary, "batch", member_batch, "seal"))
    assert sealed["occurrences"] == 2, sealed
    assert json.loads(run(binary, "batch", member_batch, "work", "1"))["status"] == "published"
    run(binary, "batch", member_batch, "publish")
    rows = [
        json.loads(line)
        for line in run(binary, "batch", member_batch, "records", "1").splitlines()
    ]
    excluded = [row["record"] for row in rows if row["record"]["disposition"] == "excluded"]
    assert len(excluded) == 1, rows
    member_findings = [finding["code"] for finding in excluded[0]["findings"]]
    assert "tar_member_rejected" in member_findings, excluded[0]
    assert "over-limit" in excluded[0]["findings"][0]["detail"], excluded[0]

    summary = {
        "control": {
            "members": census["verified_payloads"],
            "expanded_bytes": census["verified_expanded_bytes"],
        },
        "over_1_gib_tar": {
            "failure": over_state["failure"],
            "spool_high_water_bytes": spooled,
            "admit_max_rss_kib": peak_kib,
        },
        "over_1_gib_7z": {
            "failure": seven_state["failure"],
            "spool_high_water_bytes": seven_state.get("spool_high_water_bytes"),
        },
        "over_50_mib_member": {
            "rejected": 1,
            "finding": member_findings[0],
            "occurrences": sealed["occurrences"],
        },
        "wire_bytes": {
            "control.tar.gz": control.stat().st_size,
            "over.tar.gz": over_tar.stat().st_size,
            "over.7z": over_7z.stat().st_size,
            "oversized-member.tar": oversized.stat().st_size,
        },
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
