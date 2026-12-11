#!/usr/bin/env python3
"""Verify large top-level TAR.GZ and 7z expansion, accounting and legacy replay."""

import argparse
import gzip
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile


MEMBERS = 8
MEMBER_BYTES = 20 << 20
MEASURE = """\
import resource
import subprocess
import sys
from pathlib import Path
subprocess.run(sys.argv[2:], check=True, timeout=180)
Path(sys.argv[1]).write_text(str(resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss))
"""


def payload(ordinal):
    words = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu".split()
    rows = bytearray()
    line = 0
    while len(rows) < MEMBER_BYTES:
        fields = ",".join(words[(line + step) % len(words)] for step in range(10))
        rows += f"{ordinal:02d},{line:09d},{fields}\n".encode()
        line += 1
    return bytes(rows[:MEMBER_BYTES])


def archives(root):
    expected = {}
    tar_path = root / "documents.tar.gz"
    seven_path = root / "documents.7z"
    with tempfile.TemporaryDirectory(prefix="archive-inputs-", dir=root) as work:
        folder = Path(work)
        for ordinal in range(1, MEMBERS + 1):
            data = payload(ordinal)
            name = f"document-{ordinal:02d}.bin"
            (folder / name).write_bytes(data)
            expected[name] = hashlib.sha256(data).hexdigest()
        with tarfile.open(tar_path, "w:gz", compresslevel=1, format=tarfile.USTAR_FORMAT) as tar:
            for name in expected:
                tar.add(folder / name, arcname=name)
        raw_path = root / "documents.tar"
        with tarfile.open(raw_path, "w", format=tarfile.USTAR_FORMAT) as tar:
            for name in expected:
                tar.add(folder / name, arcname=name)
        subprocess.run(
            ["7z", "a", "-bd", "-bso0", "-m0=LZMA2:d=1m", "-ms=on", "-mmt=1", seven_path, "."],
            cwd=folder, check=True, timeout=200,
        )
    with gzip.open(tar_path, "rb") as decoded:
        tar_bytes = sum(len(block) for block in iter(lambda: decoded.read(1 << 20), b""))
    assert tar_bytes > MEMBERS * MEMBER_BYTES
    # The compressed forms stay inside the 50 MiB non-ZIP wire lane. The raw
    # TAR exceeds it, so it also proves the widened batch lane.
    assert max(tar_path.stat().st_size, seven_path.stat().st_size) <= 40 << 20
    assert raw_path.stat().st_size > 100 << 20
    return expected, {
        tar_path: tar_bytes + 1,
        seven_path: MEMBERS * MEMBER_BYTES,
        raw_path: raw_path.stat().st_size + 1,
    }


def batch_command(binary, batch, *args, measurement=None):
    command = [binary, "batch", batch, *map(str, args)]
    if measurement is not None:
        command = [sys.executable, "-c", MEASURE, measurement, *command]
    data = subprocess.check_output(command, timeout=200)
    if args[0] == "records":
        return [json.loads(line) for line in data.splitlines()]
    return json.loads(data)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("prior_binary", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(mode=0o700)
    batch = root / "batch"
    binary = args.binary.resolve()
    prior = args.prior_binary.resolve()
    expected, limits = archives(root)
    accepted = {}
    result = {}
    for path, cap in limits.items():
        rss = root / f"{path.name}.rss-kib"
        delivery = ("admit-archive", path.name, path, cap)
        first = batch_command(binary, batch, *delivery, measurement=rss)
        assert first["discovery_complete"] and first["census"]["verified_payloads"] == MEMBERS, first
        assert first["census"]["verified_expanded_bytes"] == MEMBERS * MEMBER_BYTES
        spooled = first["spool_high_water_bytes"]
        assert MEMBERS * MEMBER_BYTES <= spooled <= cap, (spooled, cap)
        assert spooled < (MEMBERS * MEMBER_BYTES) + (2 << 20), spooled
        accepted[first["parent"]] = (delivery, first)
        # Cut enough decoding to fail before the final member finishes: a
        # whole-number byte allowance can legitimately fit an uncompressed TAR.
        short = cap - {".gz": 512, ".7z": 1}.get(path.suffix, 4_096)
        refused = batch_command(binary, batch, "admit-archive", f"short-{path.name}", path, short)
        assert not refused["discovery_complete"] and refused["census"]["verified_payloads"] == 0, refused
        assert refused["census"]["charged_expanded_bytes"] <= short
        assert refused["spool_high_water_bytes"] <= cap, refused
        # The prior build either stopped at its smaller decoded bound or refused
        # the wire size outright. It must never certify this inventory.
        past = subprocess.run(
            [str(prior), "batch", str(root / "prior"), "admit-archive", path.name, str(path), str(cap)],
            capture_output=True, timeout=200,
        )
        if past.returncode == 0:
            past = json.loads(past.stdout)
            assert not past["discovery_complete"] and past["census"]["verified_payloads"] == 0
            # The new build replays the prior incomplete census unchanged; only
            # the added watermark field differs from the older binary's shape.
            replayed = batch_command(binary, root / "prior", *delivery)
            assert replayed["census"] == past["census"]
            assert not replayed["discovery_complete"]
            legacy = past["failure"]
        else:
            legacy = past.stderr.decode().strip().splitlines()[-1]
            assert "supported batch archive format" in legacy, legacy
        peak_rss_kib = int(rss.read_text())
        assert peak_rss_kib < MEMBERS * MEMBER_BYTES // 1024 // 2, peak_rss_kib
        result[path.name] = {
            "wire_bytes": path.stat().st_size,
            "verified_payload_bytes": first["census"]["verified_expanded_bytes"],
            "charged_bytes": first["census"]["charged_expanded_bytes"],
            "native_admit_rss_kib": peak_rss_kib,
            "spool_high_water_bytes": spooled,
            "budget_deferral": refused["failure"],
            "prior_build": legacy,
        }
    seal = batch_command(binary, batch, "seal")
    assert seal["occurrences"] == MEMBERS * len(limits) + 2 * len(limits), seal
    seen = set()
    for partition in range(1, seal["partitions"] + 1):
        assert batch_command(binary, batch, "work", partition)["status"] == "published"
        for row in batch_command(binary, batch, "records", partition):
            parent = row["global_parent"]
            if parent is None:
                continue
            record = row["record"]
            name = record["name"]
            assert parent in accepted and (parent, name) not in seen, row
            assert record["source"]["sha256"] == expected[name]
            assert record["source"]["bytes"] == MEMBER_BYTES
            seen.add((parent, name))
    assert len(seen) == MEMBERS * len(limits)
    assert batch_command(binary, batch, "publish")["metrics"]["occurrences"] == seal["occurrences"]
    for delivery, first in accepted.values():
        assert batch_command(binary, batch, *delivery) == first
        # `archive-status` reads the persisted watermark, not a recomputation.
        status = batch_command(binary, batch, "archive-status", delivery[1])
        assert status["spool_high_water_bytes"] == first["spool_high_water_bytes"], status
    summary = {"members_verified": len(seen), "final_occurrences": seal["occurrences"], "archives": result}
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
