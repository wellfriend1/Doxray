#!/usr/bin/env python3
"""Measure template retrieval on real DocLayNet pages without provider calls."""

import argparse
import collections
import hashlib
import json
import os
from pathlib import Path
import subprocess
import zipfile


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("extras", type=Path, help="DocLayNet_extra.zip")
    parser.add_argument("packet_manifest", type=Path, help="test manifest from qualify_doclaynet_packets.py")
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    manifest = json.loads(args.packet_manifest.read_text())
    root = args.output.resolve()
    root.mkdir(mode=0o700)
    workspace = root / "workspace"
    binary = args.binary.resolve()
    env = os.environ.copy()
    env.pop("DOXRAY_PROVIDER_CONFIG", None)

    def service(operation, *, review_errors=(), **params):
        request = {"version": 1, "operation": operation, **params}
        response = subprocess.check_output(
            [binary, "service-v1", workspace], input=json.dumps(request).encode() + b"\n",
            env=env, timeout=60,
        )
        result = json.loads(response)
        if "error" in result:
            message = result["error"].get("message", "")
            if message.startswith(review_errors):
                return None, message
            raise RuntimeError(result["error"])
        return (result["result"], None) if review_errors else result["result"]

    thresholds = {"max_residual": 220, "max_mean_cost": 160, "min_margin": 60}
    recipes = []
    anchors_by_page = []
    with zipfile.ZipFile(args.extras) as corpus:
        for packet in manifest:
            documents = packet["source_documents"]
            pages = packet["source_pages"]
            if len(documents) != 2 or len(pages) != 6 or packet["gold"] != [4]:
                raise ValueError("layout probe requires the three-plus-three test packet manifest")
            for offset, _ in enumerate(documents):
                recipe_id = f"packet-{packet['occurrence']}-source-{offset + 1}"
                for index, page in enumerate(pages[offset * 3:offset * 3 + 3]):
                    data = corpus.read(f"PDF/{Path(page).stem}.pdf")
                    path = root / f"{recipe_id}-{index + 1}.pdf"
                    path.write_bytes(data)
                    receipt = json.loads(subprocess.check_output(
                        [binary, "workspace", workspace, "admit", path.stem, path],
                        env=env, timeout=60,
                    ))
                    anchors, finding = service(
                        "pdf_anchors", occurrence=receipt["occurrence"], page=1,
                        review_errors=("PDF analysis could not read the page:",),
                    )
                    if anchors:
                        _, finding = service(
                            "match_template", recipes=[], observed=anchors, thresholds=thresholds,
                            review_errors=("duplicate landmark at the same position",),
                        )
                    anchors = anchors if not finding and anchors is not None else []
                    anchors_by_page.append(
                        (recipe_id, index, page, receipt["source"]["sha256"], anchors, finding)
                    )
                    if index == 0:
                        counts = collections.Counter(anchor["label"] for anchor in anchors)
                        unique = [anchor["label"] for anchor in anchors if counts[anchor["label"]] == 1]
                        if len(unique) >= 3:
                            required = set(unique[:3])
                            recipes.append({
                                "id": recipe_id,
                                "anchors": [
                                    {**anchor, "required": anchor["label"] in required}
                                    for anchor in anchors
                                ],
                            })

    if not recipes or len(recipes) > 64:
        raise RuntimeError("sample must yield one to sixty-four recipes for bounded comparison")
    enrolled = {recipe["id"] for recipe in recipes}
    recipes_by_hash = {
        digest: key for key, index, _, digest, _, _ in anchors_by_page if index == 0 and key in enrolled
    }
    results = []
    groups = collections.defaultdict(collections.Counter)
    for recipe_id, index, page, digest, anchors, finding in anchors_by_page:
        if index == 0 and recipe_id in enrolled:
            cohort = "enrolled_control"
        elif index != 0 and recipe_id in enrolled:
            cohort = "unseen_same_source"
        else:
            cohort = "no_enrolled_source"
        matched = service("match_template", recipes=recipes, observed=anchors, thresholds=thresholds)
        suggested = matched["suggested"]
        exact = recipes_by_hash.get(digest)
        counts = groups[cohort]
        counts["pages"] += 1
        counts["input_findings"] += finding is not None
        counts["exact_hash_hits"] += exact is not None
        counts["same_source_suggestions"] += suggested == recipe_id
        counts["cross_source_suggestions"] += suggested is not None and suggested != recipe_id
        counts["abstentions"] += suggested is None
        results.append({
            "cohort": cohort, "page": page, "source_recipe": recipe_id,
            "sha256": digest, "anchor_count": len(anchors), "exact_hash_recipe": exact,
            "input_finding": finding, **matched,
        })

    summary = {
        "recipes": len(recipes),
        "thresholds": thresholds,
        "by_cohort": dict(groups),
        "reasons": dict(collections.Counter(row["reason"] for row in results)),
        "packet_manifest_sha256": hashlib.sha256(args.packet_manifest.read_bytes()).hexdigest(),
    }
    (root / "recipe-inventory.json").write_text(json.dumps(recipes, indent=2) + "\n")
    (root / "results.json").write_text(json.dumps(results, indent=2) + "\n")
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
