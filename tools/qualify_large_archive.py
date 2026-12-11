#!/usr/bin/env python3
"""Verify an 800 MiB TAR.GZ expands on disk inside a 2.5 GiB host."""

import argparse
import gzip
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile

MEMBERS = 16
MEMBER_BYTES = 50 << 20
MEASURE = """\
import resource
import subprocess
import sys
from pathlib import Path
subprocess.run(sys.argv[2:], check=True, timeout=600)
Path(sys.argv[1]).write_text(str(resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss))
"""


def payload(ordinal):
    words = "alpha beta gamma delta epsilon zeta eta theta iota kappa".split()
    rows = bytearray()
    line = 0
    prefix = f"{ordinal:02d},".encode()
    while len(rows) < MEMBER_BYTES:
        fields = ",".join(words[(line + step) % len(words)] for step in range(8))
        rows += prefix + f"{line:09d},{fields}\n".encode()
        line += 1
    return bytes(rows[:MEMBER_BYTES])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("prior", type=Path)
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(mode=0o700)
    binary = args.binary.resolve()
    prior = args.prior.resolve()
    archive = root / "large.tar.gz"
    expected = {}
    with tempfile.TemporaryDirectory(prefix="large-inputs-", dir=root) as work:
        folder = Path(work)
        for ordinal in range(1, MEMBERS + 1):
            data = payload(ordinal)
            name = f"member-{ordinal:02d}.bin"
            (folder / name).write_bytes(data)
            expected[name] = hashlib.sha256(data).hexdigest()
        with tarfile.open(archive, "w:gz", compresslevel=1, format=tarfile.USTAR_FORMAT) as tar:
            for name in expected:
                tar.add(folder / name, arcname=name)
    with gzip.open(archive, "rb") as decoded:
        tar_bytes = sum(len(block) for block in iter(lambda: decoded.read(1 << 20), b""))
    assert tar_bytes > MEMBERS * MEMBER_BYTES
    batch = root / "batch"
    cap = tar_bytes + 1
    rss = root / "admit.rss-kib"
    command = [binary, "batch", batch, "admit-archive", archive.name, archive, cap]
    measured = json.loads(
        subprocess.check_output(
            [sys.executable, "-c", MEASURE, rss, *map(str, command)], timeout=600,
        )
    )
    assert measured["discovery_complete"], measured
    census = measured["census"]
    assert census["entries"] == MEMBERS and census["verified_payloads"] == MEMBERS, census
    assert census["verified_expanded_bytes"] == MEMBERS * MEMBER_BYTES, census
    spooled = measured["spool_high_water_bytes"]
    assert MEMBERS * MEMBER_BYTES <= spooled and spooled < cap, (spooled, cap)
    peak_kib = int(rss.read_text())
    assert peak_kib < 256 << 10, peak_kib

    short = json.loads(
        subprocess.check_output(
            list(map(str, [binary, "batch", batch, "admit-archive", "short", archive,
                           MEMBERS * MEMBER_BYTES - (4 << 20)])), timeout=600,
        )
    )
    assert not short["discovery_complete"] and short["census"]["verified_payloads"] == 0, short

    seal = json.loads(subprocess.check_output([binary, "batch", batch, "seal"], timeout=120))
    assert seal["occurrences"] == MEMBERS + 2, seal
    seen = set()
    for partition in range(1, seal["partitions"] + 1):
        assert json.loads(
            subprocess.check_output([binary, "batch", batch, "work", str(partition)], timeout=300)
        )["status"] == "published"
        for line in subprocess.check_output(
            [binary, "batch", batch, "records", str(partition)], timeout=120
        ).splitlines():
            row = json.loads(line)
            if row["global_parent"] is None:
                continue
            record = row["record"]
            assert record["source"]["sha256"] == expected[record["name"]], record
            assert record["source"]["bytes"] == MEMBER_BYTES
            seen.add(record["name"])
    assert len(seen) == MEMBERS
    assert json.loads(
        subprocess.check_output([binary, "batch", batch, "publish"], timeout=120)
    )["metrics"]["occurrences"] == seal["occurrences"]

    # Seven-zip above the previous 256 MiB ceiling, in its own batch root.
    seven_members = 8
    seven_bytes = 40 << 20
    seven = root / "large.7z"
    seven_root = root / "large-inputs"
    seven_root.mkdir()
    seven_expected = {}
    for ordinal in range(1, seven_members + 1):
        data = payload(ordinal)[:seven_bytes]
        name = f"seven-{ordinal:02d}.bin"
        (seven_root / name).write_bytes(data)
        seven_expected[name] = hashlib.sha256(data).hexdigest()
    subprocess.run(
        ["7z", "a", "-bd", "-bso0", "-mx=1", "-ms=on", "-mmt=1", seven, "."],
        cwd=seven_root, check=True, timeout=600,
    )
    seven_cap = seven_members * seven_bytes
    seven_batch = root / "seven-batch"
    seven_rss = root / "seven.rss-kib"
    seven_measured = json.loads(
        subprocess.check_output(
            [sys.executable, "-c", MEASURE, seven_rss,
             *map(str, [binary, "batch", seven_batch, "admit-archive",
                        seven.name, seven, seven_cap])], timeout=600,
        )
    )
    assert seven_measured["discovery_complete"], seven_measured
    assert seven_measured["census"]["verified_payloads"] == seven_members, seven_measured
    assert seven_measured["census"]["verified_expanded_bytes"] == seven_cap, seven_measured
    assert seven_measured["spool_high_water_bytes"] == seven_cap, seven_measured
    seven_peak = int(seven_rss.read_text())
    assert seven_peak < 256 << 10, seven_peak
    prior_state = json.loads(
        subprocess.check_output(
            list(map(str, [prior, "batch", root / "seven-prior", "admit-archive",
                           seven.name, seven, seven_cap])), timeout=600,
        )
    )
    assert not prior_state["discovery_complete"], prior_state
    assert prior_state["census"]["verified_payloads"] == 0, prior_state

    result = {
        "members": MEMBERS,
        "expanded_bytes": MEMBERS * MEMBER_BYTES,
        "wire_bytes": archive.stat().st_size,
        "spool_high_water_bytes": spooled,
        "admit_max_rss_kib": peak_kib,
        "budget_deferral": short["failure"],
        "occurrences": seal["occurrences"],
        "seven_zip": {
            "members": seven_members,
            "expanded_bytes": seven_cap,
            "spool_high_water_bytes": seven_measured["spool_high_water_bytes"],
            "admit_max_rss_kib": seven_peak,
            "prior_build": prior_state["failure"],
        },
    }
    (root / "summary.json").write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps(result))


if __name__ == "__main__":
    main()
