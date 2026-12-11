#!/usr/bin/env python3
"""Verify large top-level TAR/7z inventories and pinned replay."""

import argparse
import hashlib
import io
import json
from pathlib import Path
import subprocess
import tarfile
import tempfile


COUNT = 4096
BUDGET = 32 << 20


def payload(index):
    fingerprint = hashlib.sha256(f"qualify-top-level-archive:{index}".encode()).hexdigest()
    return f"Record {index}\n{fingerprint}\n".encode()


def make_tar(path, count, mode):
    with tarfile.open(path, mode, format=tarfile.USTAR_FORMAT) as archive:
        for index in range(1, count + 1):
            member = tarfile.TarInfo(f"record-{index:05d}.txt")
            data = payload(index)
            member.size = len(data)
            archive.addfile(member, io.BytesIO(data))


def run(binary, batch, *args):
    data = subprocess.check_output([binary, "batch", batch, *map(str, args)], timeout=420)
    if args[0] == "records":
        return [json.loads(line) for line in data.splitlines()]
    return json.loads(data)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("previous", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(mode=0o700)
    tar = root / "wide.tar.gz"
    seven = root / "wide.7z"
    overflow = root / "excess.tar.gz"
    make_tar(tar, COUNT, "w:gz")
    make_tar(overflow, COUNT + 1, "w:gz")
    with tempfile.TemporaryDirectory(prefix="sevenzip-stage-", dir=root) as tmp:
        folder = Path(tmp)
        for index in range(1, COUNT + 1):
            (folder / f"record-{index:05d}.txt").write_bytes(payload(index))
        subprocess.run(
            ["7z", "a", "-bd", "-bso0", "-m0=LZMA2:d=1m", "-mmt=1", seven, "."],
            cwd=folder, check=True, timeout=120,
        )
    candidate = args.candidate.resolve()
    previous = args.previous.resolve()
    prior_batch = root / "previous"
    prior = run(previous, prior_batch, "admit-archive", "prior-48-entry-profile", tar, BUDGET)
    assert not prior["discovery_complete"] and "container_entry_limit" in prior["failure"], prior
    assert prior == run(candidate, prior_batch, "admit-archive", "prior-48-entry-profile", tar, BUDGET)

    batch = root / "current"
    parents = {}
    for archive in (tar, seven):
        result = run(candidate, batch, "admit-archive", archive.name, archive, BUDGET)
        assert result["discovery_complete"], result
        assert result["census"]["verified_payloads"] == result["census"]["entries"] == COUNT, result
        with archive.open("rb") as source:
            assert hashlib.file_digest(source, "sha256").hexdigest() == result["archive_sha256"]
        parents[result["parent"]] = (archive, result)
    capped = run(candidate, batch, "admit-archive", "excess", overflow, BUDGET)
    assert not capped["discovery_complete"] and "container_entry_limit" in capped["failure"], capped
    assert capped["census"]["verified_payloads"] == 0, capped
    sealed = run(candidate, batch, "seal")
    assert sealed["occurrences"] == COUNT * 2 + 3, sealed

    seen = set()
    seen_payloads = set()
    roots = set()
    for partition in range(1, sealed["partitions"] + 1):
        assert run(candidate, batch, "work", partition)["status"] == "published"
        for row in run(candidate, batch, "records", partition):
            parent = row["global_parent"]
            record = row["record"]
            if parent is None:
                roots.add(row["global_occurrence"])
                continue
            assert parent in parents, row
            ordinal = record["archive_origin"]["member"]["ordinal"]
            assert 1 <= ordinal <= COUNT and (parent, ordinal) not in seen, row
            # TAR order is pinned to its headers. 7z order belongs to its
            # member directory, so read the expected ID from the name.
            index = int(Path(record["name"]).stem.split("-")[-1])
            assert 1 <= index <= COUNT and (parent, index) not in seen_payloads, row
            if parents[parent][0] == tar:
                assert index == ordinal, row
            assert record["source"]["sha256"] == hashlib.sha256(payload(index)).hexdigest(), row
            seen.add((parent, ordinal))
            seen_payloads.add((parent, index))
    assert roots == {*parents, capped["parent"]} and len(seen) == len(seen_payloads) == COUNT * 2
    assert run(candidate, batch, "publish")["metrics"]["occurrences"] == sealed["occurrences"]
    for archive, result in parents.values():
        assert result == run(candidate, batch, "admit-archive", archive.name, archive, BUDGET)
    summary = {"archives": [tar.name, seven.name], "verified_members": len(seen),
               "verified_roots": len(roots), "partitions": sealed["partitions"],
               "limit_rejected": True, "legacy_replay_unchanged": True}
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
