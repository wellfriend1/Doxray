#!/usr/bin/env python3
"""Compare native packet previews and a thumbnail cue on real WooIR scans."""

import argparse
from collections import defaultdict
import csv
import gzip
import hashlib
import io
from itertools import accumulate
import json
from pathlib import Path
import subprocess
import tempfile
import zipfile

from PIL import Image

from qualify_wooir_transcripts import score, sha256


THRESHOLDS = (0.005, 0.01, 0.02, 0.04, 0.08, 0.12)
CHUNKS = (1, 2, 3, 5, 12)


def packets(path):
    opener = gzip.open if path.suffix == ".gz" else open
    grouped = defaultdict(list)
    csv.field_size_limit(16 << 20)
    with opener(path, "rt", encoding="utf-8", newline="") as source:
        for row in csv.DictReader(source):
            grouped[row["name"]].append((int(row["page"]), int(row["label"])))
    return grouped


def sample(grouped):
    for name, pages in sorted(grouped.items()):
        if not 3 <= len(pages) <= 12:
            continue
        order, labels = zip(*sorted(pages))
        if order != tuple(range(order[0], order[0] + len(pages))):
            raise ValueError(f"noncontiguous image sequence for {name}")
        if any(label not in (0, 1) for label in labels):
            raise ValueError(f"invalid boundary label for {name}")
        yield name, order, {index for index, label in enumerate(labels, 1) if index > 1 and label}


def read_pages(archive, stream, order):
    for page in order:
        member = f"png/{stream}-{page}.png"
        file = archive.getinfo(member)
        if file.file_size > 32 << 20:
            raise ValueError(f"image exceeds the fixture limit: {member}")
        data = archive.read(file)
        with Image.open(io.BytesIO(data)) as source:
            if source.width * source.height > 16_000_000:
                raise ValueError(f"image exceeds the fixture pixel limit: {member}")
            yield member, hashlib.sha256(data).hexdigest(), source.convert("RGB")


def thumbnail(image):
    gray = image.convert("L")
    pixels = gray.width * gray.height
    background = next(
        shade for shade, count in enumerate(accumulate(gray.histogram())) if count * 10 >= pixels * 9
    )
    # WooIR's published color-normalized thumbnails need a threshold tied to
    # their own background, before spatial averaging can erase thin glyphs.
    ink = gray.point([255 if shade + 24 <= background else 0 for shade in range(256)])
    return tuple(ink.resize((8, 12), Image.Resampling.BOX).getdata())


def comparisons(features):
    return [
        sum(abs(a - b) for a, b in zip(left, right, strict=True)) / (255 * len(left))
        for left, right in zip(features[:-1], features[1:], strict=True)
    ]


def cuts(distances, threshold):
    return {index for index, distance in enumerate(distances, 2) if distance >= threshold}


def service(binary, workspace, **kwargs):
    data = json.dumps({"version": 1, **kwargs}).encode() + b"\n"
    response = json.loads(subprocess.check_output(
        [binary, "service-v1", workspace], input=data, timeout=90,
    ))
    if "error" in response:
        raise RuntimeError(response["error"])
    return response["result"]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("images", type=Path)
    parser.add_argument("training", type=Path)
    parser.add_argument("evaluation", type=Path)
    parser.add_argument("gold", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    binary = args.binary.resolve()
    root = args.output.resolve()
    root.mkdir(mode=0o700)
    train, test = packets(args.training), packets(args.evaluation)
    gold = json.loads(args.gold.read_bytes())
    if train.keys() & test.keys() or test.keys() != gold.keys():
        raise ValueError("training and evaluation streams or gold inventory differ")
    if any([label for _, label in sorted(rows)] != gold[name] for name, rows in test.items()):
        raise ValueError("evaluation boundary labels differ from the published gold standard")

    expected = []
    training_distances = []
    rows = []
    checks = 0
    with zipfile.ZipFile(args.images) as archive:
        for stream, pages, boundaries in sample(train):
            images = read_pages(archive, stream, pages)
            training_distances.append(comparisons([thumbnail(image) for _, _, image in images]))
            expected.append(boundaries)
        training = {
            threshold: score(expected, [cuts(distances, threshold) for distances in training_distances])
            for threshold in THRESHOLDS
        }
        threshold = max(THRESHOLDS, key=lambda item: (training[item]["f1"] or 0, item))

        for index, (stream, pages, boundaries) in enumerate(sample(test), 1):
            sources = list(read_pages(archive, stream, pages))
            images = [image for _, _, image in sources]
            with tempfile.TemporaryDirectory(prefix="wooir-packet-", dir=root) as scratch:
                workspace = Path(scratch) / "workspace"
                path = Path(scratch) / "scan-packet.pdf"
                images[0].save(path, format="PDF", save_all=True, append_images=images[1:], resolution=100)
                receipt = json.loads(subprocess.check_output(
                    [binary, "workspace", workspace, "admit", f"packet-{index}", path], timeout=60,
                ))
                native = []
                structural = []
                distances = comparisons([thumbnail(image) for image in images])
                visual = cuts(distances, threshold)
                transitions = [
                    [6 if page in visual else -4, 0, 6 if page in visual else -4, 0]
                    for page in range(2, len(pages) + 1)
                ]
                graph = {
                    "initial": [0, None], "terminal": [0, 0], "start_states": [True, False],
                    "transitions": transitions,
                }
                for chunk in sorted({size for size in CHUNKS if size <= len(pages)} | {len(pages)}):
                    preview = service(
                        binary, workspace, operation="pdf_packet",
                        occurrence=receipt["occurrence"], chunk=chunk,
                    )
                    assert preview["provisional"] and len(preview["pages"]) == len(pages)
                    assert not any(page["readable"] for page in preview["pages"])
                    native.append(preview["partitions"])
                    result = service(binary, workspace, operation="segment_packet", packet=graph, chunk=chunk)
                    assert result["provisional"]
                    structural.append(result["suggestion"])
                    checks += 2
                assert all(result == native[0] for result in native)
                assert all(result == structural[0] for result in structural)
                native_cuts = set(native[0]["start_pages"]) - {1}
                visual_cuts = set(structural[0]["start_pages"]) - {1}
                assert visual_cuts == visual
                rows.append({
                    "stream": stream, "pages": len(pages), "gold": sorted(boundaries),
                    "native": sorted(native_cuts), "thumbnail": sorted(visual_cuts),
                    "scan_pdf_sha256": receipt["source"]["sha256"],
                    "images": [{"member": member, "sha256": digest} for member, digest, _ in sources],
                })
    expected = [set(row["gold"]) for row in rows]
    manifest = root / "packets.json"
    manifest.write_text(json.dumps(rows, indent=2) + "\n", encoding="utf-8")
    result = {
        "train_streams": len(training_distances),
        "test_streams": len(rows),
        "test_pages": sum(row["pages"] for row in rows),
        "serial_chunk_checks": checks,
        "visual_profile": "background-relative-ink-grid-v2",
        "threshold": threshold,
        "training": training,
        "test": {
            **{key: score(expected, [set(row[key]) for row in rows]) for key in ("native", "thumbnail")},
            "split_every_page": score(expected, [set(range(2, row["pages"] + 1)) for row in rows]),
        },
        "sha256": {
            name: sha256(getattr(args, name)) for name in ("binary", "images", "training", "evaluation", "gold")
        },
        "packet_manifest_sha256": sha256(manifest),
    }
    (root / "summary.json").write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(result))


if __name__ == "__main__":
    main()
