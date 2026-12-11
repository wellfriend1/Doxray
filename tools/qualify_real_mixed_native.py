#!/usr/bin/env python3
"""Verify the native batch contract on 10,000 distinct public-corpus assets."""

import argparse
from collections import Counter, defaultdict
import hashlib
from itertools import islice, zip_longest
import json
from pathlib import Path
import shutil
import subprocess
import tarfile
import time
import zipfile


def sample_names(core, count):
    categories = defaultdict(list)
    seen = set()
    for split in ("test", "val", "train"):
        images = json.loads(core.read(f"COCO/{split}.json"))["images"]
        for image in sorted(images, key=lambda item: item["file_name"]):
            name = image["file_name"]
            if image["precedence"] or name in seen:
                continue
            seen.add(name)
            categories[image["doc_category"]].append(name)
        if len(seen) >= count:
            break
    ordered = (categories[name] for name in sorted(categories))
    return list(islice((name for row in zip_longest(*ordered) for name in row if name), count))


def percentile_ms(samples, percent):
    ordered = sorted(samples)
    rank = (len(ordered) * percent + 99) // 100
    return round(ordered[rank - 1] * 1000, 2)


def build_fixture(corpora, root):
    bundle = root / "real-mixed.zip"
    sources = []
    digests = set()
    formats = Counter()
    pdf_count = png_count = 3500
    jpeg_count = 3000
    with (
        zipfile.ZipFile(corpora / "doclaynet/DocLayNet_core.zip") as core,
        zipfile.ZipFile(corpora / "doclaynet/DocLayNet_extra.zip") as extra,
        zipfile.ZipFile(bundle, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=1) as output,
    ):
        def append(name, data):
            digest = hashlib.sha256(data).hexdigest()
            if digest in digests:
                return False
            digests.add(digest)
            output.writestr(name, data)
            sources.append((name, digest, len(data)))
            formats[Path(name).suffix] += 1
            return True

        names = iter(sample_names(core, pdf_count + png_count + 1800))
        for name in names:
            pdf = Path(name).with_suffix(".pdf").name
            append(f"doclaynet/{pdf}", extra.read(f"PDF/{pdf}"))
            if formats[".pdf"] == pdf_count:
                break
        for name in names:
            append(f"doclaynet/{name}", core.read(f"PNG/{name}"))
            if formats[".png"] == png_count:
                break
        pubtables = corpora / "pubtables-1m-detection/PubTables-1M-Detection_Images_Test.tar.gz"
        with tarfile.open(pubtables, "r|gz") as archive:
            for member in archive:
                if member.isfile() and member.name.endswith(".jpg"):
                    append(f"pubtables/{Path(member.name).name}", archive.extractfile(member).read())
                    if formats[".jpg"] == jpeg_count:
                        break
    if formats != {".pdf": pdf_count, ".png": png_count, ".jpg": jpeg_count}:
        raise RuntimeError(f"the source corpus could not fill the pinned sample: {formats}")
    (root / "source-manifest.json").write_text(json.dumps(sources) + "\n")


def make_volumes(bundle, sources, root):
    """Use ordinary independent ZIP sources below the 1 GB admission limit."""
    ranges = []
    first = total = 0
    for index, (_, _, size) in enumerate(sources):
        if index > first and total + size > 650_000_000:
            ranges.append((first, index, total))
            first, total = index, 0
        total += size
    ranges.append((first, len(sources), total))
    with zipfile.ZipFile(bundle) as source:
        if source.namelist() != [name for name, _, _ in sources]:
            raise ValueError("the prepared ZIP does not match the source manifest")
        volumes = []
        for number, (first, end, total) in enumerate(ranges, 1):
            path = root / f"real-mixed-{number:02d}.zip"
            with zipfile.ZipFile(path, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=1) as volume:
                for name, _, size in sources[first:end]:
                    if source.getinfo(name).file_size != size:
                        raise ValueError(f"the prepared member has the wrong size: {name}")
                    with source.open(name) as src, volume.open(name, "w") as dst:
                        shutil.copyfileobj(src, dst, length=1 << 20)
            assert path.stat().st_size <= 1_000_000_000, path
            volumes.append((path, first, end, total))
    return volumes


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("corpora", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--prepared", type=Path, help="reuse a frozen source manifest and compressed bundle")
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(mode=0o700)
    binary = args.binary.resolve()
    batch = root / "batch"
    manifest_path = root / "source-manifest.json"
    expected = 10_000

    def run(*command):
        return subprocess.check_output([binary, "batch", batch, *map(str, command)], timeout=900)

    assemble_started = time.monotonic()
    if args.prepared:
        shutil.copyfile(args.prepared / "source-manifest.json", manifest_path)
    else:
        build_fixture(args.corpora, root)
    sources = json.loads(manifest_path.read_bytes())
    digests = {digest for _, digest, _ in sources}
    formats = Counter(Path(name).suffix for name, _, _ in sources)
    assert len(sources) == len(digests) == expected
    bundle = (args.prepared or root) / "real-mixed.zip"
    volumes = make_volumes(bundle, sources, root)
    wire_bytes = sum(path.stat().st_size for path, _, _, _ in volumes)
    expanded_bytes = sum(size for _, _, size in sources)
    admitted_started = time.monotonic()
    parents = {}
    for path, first, end, total in volumes:
        intake = json.loads(run("admit-zip", path.stem, path, total))
        assert intake["discovery_complete"] and intake["census"]["verified_payloads"] == end - first, intake
        parents[intake["parent"]] = (first, end, intake["archive_sha256"])
    seal = json.loads(run("seal"))
    assert seal["occurrences"] == expected + len(volumes), seal
    admitted = time.monotonic()
    first_published = None
    work_times = []
    dispositions = Counter()
    findings = Counter()
    seen = set()
    verified_roots = set()
    for partition in range(1, seal["partitions"] + 1):
        started = time.monotonic()
        publication = json.loads(run("work", partition))
        finished = time.monotonic()
        assert publication["status"] == "published", publication
        if first_published is None:
            first_published = finished
        work_times.append(finished - started)
        for row in map(json.loads, run("records", partition).splitlines()):
            record = row["record"]
            if row["global_parent"] is None:
                parent = row["global_occurrence"]
                assert parent in parents and parent not in verified_roots, row
                assert record["source"]["sha256"] == parents[parent][2], row
                assert any(item["code"] == "batch_archive_inventory" for item in record["findings"]), row
                verified_roots.add(parent)
                continue
            first, end, _ = parents[row["global_parent"]]
            ordinal = record["archive_origin"]["member"]["ordinal"]
            index = first + ordinal - 1
            assert 1 <= ordinal <= end - first and index not in seen, row
            name, digest, size = sources[index]
            assert record["name"] in {name, Path(name).name}, row
            assert (record["source"]["sha256"], record["source"]["bytes"]) == (digest, size), row
            seen.add(index)
            dispositions[record["disposition"]] += 1
            findings.update(item["code"] for item in record["findings"])
    assert verified_roots == parents.keys() and len(seen) == expected, (verified_roots, len(seen))
    publication = json.loads(run("publish"))
    assert publication["metrics"]["occurrences"] == expected + len(volumes), publication
    finished = time.monotonic()

    control_path = next(line[3:] for line in Path("/proc/self/cgroup").read_text().splitlines()
                        if line.startswith("0::"))
    controls = Path("/sys/fs/cgroup") / control_path.lstrip("/")
    summary = {
        "verified_sources": len(seen),
        "verified_archive_roots": len(verified_roots),
        "distinct_payload_hashes": len(digests),
        "wire_bytes": wire_bytes,
        "expanded_bytes": expanded_bytes,
        "formats": dict(formats),
        "partitions": seal["partitions"],
        "dispositions": dict(dispositions),
        "findings": dict(findings),
        "fixture_seconds": round(admitted_started - assemble_started, 3),
        "admission_to_seal_seconds": round(admitted - admitted_started, 3),
        "admission_to_first_partition_seconds": round(first_published - admitted_started, 3),
        "admission_to_publication_seconds": round(finished - admitted_started, 3),
        "partition_work_ms": {f"p{p}": percentile_ms(work_times, p) for p in (50, 95, 99)},
        "memory_peak_bytes": int((controls / "memory.peak").read_text()),
        "memory_events": (controls / "memory.events").read_text(),
        "cpu_max": (controls / "cpu.max").read_text().strip(),
        "memory_max": (controls / "memory.max").read_text().strip(),
        "retained_allocated_bytes": int(subprocess.check_output(
            ["du", "-s", "-B1", root], text=True, timeout=120
        ).split()[0]),
        "manifest_sha256": hashlib.sha256(manifest_path.read_bytes()).hexdigest(),
        "binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
