#!/usr/bin/env python3
"""Screen learned reading order without changing the recognized text."""

import argparse
from collections import Counter, defaultdict
import hashlib
from pathlib import Path
import random
from statistics import median
import time
import zipfile
import json

import cv2
import numpy as np
import onnxruntime as ort
from langdetect import DetectorFactory, LangDetectException, detect_langs
from rapidfuzz.distance.Levenshtein import distance
from rapidocr import LangRec
from rapidocr.ch_ppocr_rec.typings import TextRecInput

from ppocr_worker import (
    LAYOUT_SHA256, V6_TINY_DETECTOR_OPTIONS, V6_TINY_MODELS, detect_layout, load_layout,
    open_engine, openvino_request, positioned_words, use_openvino_recognizer,
)
from qualify_hybrid_accuracy import normalized, sha256, write_json


ENGLISH_MODEL_SHA256 = "c3461add59bb4323ecba96a492ab75e06dda42467c9e3d0c18db5d1d21924be8"
TEXT_REGION_CATEGORIES = {0, 2, 4, 6, 7, 8, 10, 12, 17, 18, 19, 22}
V6_SMALL_MODELS = {
    "Det": ("PP-OCRv6_det_small.onnx", "090f04abcd9d9a7498bc4ebf677e4cb9bdce1fe4197ddb7e529f1ef44e1ff94f"),
    "Rec": ("PP-OCRv6_rec_small.onnx", "6f327246b50388f3c176ae304bd95767ea6dc0c9ae92153ef8cbe210b3c14884"),
}
V6_MEDIUM_MODELS = {
    "Det": ("PP-OCRv6_det_medium.onnx", "92078b7355007ccfffcd4c8cd441a3afd4538904d06881b29a155e1e679907c2"),
    "Rec": ("PP-OCRv6_rec_medium.onnx", "eef444829dbbe18d7fea59a3f6eb75647518d2b3a9568d27c92e42940204894b"),
}
PARSEQ_VOCAB = (
    "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ"
    "!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~°£€¥¢฿àâéèêëîïôùûüçÀÂÉÈÊËÎÏÔÙÛÜÇ"
)
PARSEQ_SHA256 = "5b04d9f75d0d397aa194fa6c3113b82c05b2a9079d9adb6ab8b7edc7ed4f2b66"


def reference_is_english(text):
    try:
        language = detect_langs(text[:2400])[0]
    except LangDetectException:
        return False
    return language.lang == "en" and language.prob >= .95


def line_observations(result):
    groups = defaultdict(list)
    for word in positioned_words(result):
        groups[word["line_id"]].append(word)
    lines = []
    for index, words in groups.items():
        bounds = [word["bbox"] for word in words]
        quad = (min(b[0] for b in bounds), min(b[1] for b in bounds),
                max(b[2] for b in bounds), max(b[3] for b in bounds))
        confidence = min(word["confidence"] for word in words)
        lines.append((index, " ".join(word["text"] for word in words), quad, confidence))
    return lines


def scored_lines(result):
    return [(text, box, confidence) for _, text, box, confidence in line_observations(result)]


def line_units(result, *, minimum_confidence=0):
    return [(text, box) for text, box, confidence in scored_lines(result) if confidence >= minimum_confidence]


def reread_weak_lines(reader, stronger, result):
    """Spend one bounded recognition batch on the weakest eligible lines."""
    if not len(result):
        return [], 0, 0
    candidates = []
    for index, (text, confidence, quad) in enumerate(zip(result.txts, result.scores, result.boxes, strict=True)):
        x, y = zip(*quad, strict=True)
        width, height = max(x) - min(x), max(y) - min(y)
        if 0 < height and width <= 24 * height and len(text.strip()) >= 6 and confidence < .85:
            candidates.append((confidence, index))
    selected = [index for _, index in sorted(candidates)[:4]]
    replacements = {}
    if selected:
        crops = reader.crop_text_regions(result.img, result.boxes[selected])
        crops, _ = reader.cls_and_rotate(crops)
        alternatives = stronger.text_rec(TextRecInput(img=crops, return_word_box=False))
        for index, text, confidence in zip(selected, alternatives.txts, alternatives.scores, strict=True):
            text = text.strip()
            if confidence >= .90 and len(text) >= 6 and text != result.txts[index].strip():
                replacements[index] = text
    lines = [(replacements.get(index, text), box) for index, text, box, _ in line_observations(result)]
    return lines, len(selected), len(replacements)


def reread_weak_words(session, result):
    words = positioned_words(result)
    candidates = []
    for index, word in enumerate(words):
        x0, y0, x1, y1 = word["bbox"]
        text = word["text"]
        if (y1 <= y0 or x1 - x0 > 8 * (y1 - y0) or not 3 <= len(text) <= 20
                or any(character not in PARSEQ_VOCAB for character in text)
                or word["confidence"] >= .92):
            continue
        candidates.append((word["confidence"], index))

    selected = [index for _, index in sorted(candidates)[:8]]
    replacements = {}
    if selected:
        images = np.zeros((len(selected), 32, 128, 3), dtype=np.float32)
        for batch_index, index in enumerate(selected):
            left, top, right, bottom = words[index]["bbox"]
            crop = result.img[int(top):int(np.ceil(bottom)), int(left):int(np.ceil(right))]
            ratio = min(32 / crop.shape[0], 128 / crop.shape[1])
            height, width = (max(1, round(edge * ratio)) for edge in crop.shape[:2])
            rgb = cv2.cvtColor(cv2.resize(crop, (width, height), interpolation=cv2.INTER_LINEAR), cv2.COLOR_BGR2RGB)
            images[batch_index, :height, :width] = rgb / np.float32(255)
        images -= np.array([.694, .695, .693], dtype=np.float32)
        images /= np.array([.299, .296, .301], dtype=np.float32)
        tensor = np.ascontiguousarray(images.transpose(0, 3, 1, 2))
        logits, = session.run(None, {session.get_inputs()[0].name: tensor})
        for index, scores in zip(selected, logits, strict=True):
            tokens = scores.argmax(axis=1)
            eos = np.flatnonzero(tokens == len(PARSEQ_VOCAB))
            if not len(eos) or not 3 <= eos[0] <= 20:
                continue
            scores, tokens = scores[:eos[0]], tokens[:eos[0]]
            if np.any(tokens >= len(PARSEQ_VOCAB)):
                continue
            probabilities = 1 / np.exp(scores - scores.max(axis=1, keepdims=True)).sum(axis=1)
            text = "".join(PARSEQ_VOCAB[token] for token in tokens)
            if probabilities.mean() >= .955 and text != words[index]["text"]:
                replacements[index] = text

    groups = defaultdict(list)
    for index, word in enumerate(words):
        groups[word["line_id"]].append(replacements.get(index, word["text"]))
    lines = [(" ".join(groups[index]), box) for index, _, box, _ in line_observations(result)]
    return lines, len(selected), len(replacements)


def overlap_fraction(box, other):
    left, top, right, bottom = box
    x0, y0, x1, y1 = other
    area = (right - left) * (bottom - top)
    if area <= 0:
        return 0.
    return max(0, min(right, x1) - max(left, x0)) * max(0, min(bottom, y1) - max(top, y0)) / area


def fuse_lines(primary, secondary, detections, *, replace=True):
    """Replace weak readings at the same location and recover missing text in layout regions."""
    alternatives = defaultdict(list)
    additions = []
    text_regions = [entry[2:6] for entry in detections
                    if entry[0] in TEXT_REGION_CATEGORIES and entry[1] >= .70]
    for text, box, confidence in secondary:
        if confidence < .90:
            continue
        overlaps = []
        for index, (_, bounds, _) in enumerate(primary):
            coverage = (overlap_fraction(box, bounds), overlap_fraction(bounds, box))
            if max(coverage) >= .15:
                overlaps.append((index, min(coverage)))
        if len(overlaps) == 1 and overlaps[0][1] >= .70:
            alternatives[overlaps[0][0]].append((text, confidence))
        if overlaps or sum(character.isalnum() for character in text) < 4:
            continue
        if any(overlap_fraction(box, region) >= .85 for region in text_regions):
            additions.append((text, box))

    result = []
    replacements = 0
    for index, (text, box, confidence) in enumerate(primary):
        matches = alternatives[index]
        if replace and confidence < .80 and len(matches) == 1:
            candidate, candidate_confidence = matches[0]
            if candidate_confidence >= .95 and candidate != text:
                text = candidate
                replacements += 1
        result.append((text, box))

    def visual_key(line):
        _, (left, top, _, bottom) = line
        return ((top + bottom) / 2, left)

    # Insert by geometry while retaining the primary order for existing lines.
    for addition in sorted(additions, key=visual_key):
        y, x = visual_key(addition)
        if not result:
            result.append(addition)
            continue
        index = min(range(len(result)), key=lambda i: abs(y - visual_key(result[i])[0])
                    + abs(x - visual_key(result[i])[1]))
        result.insert(index + (visual_key(result[index]) <= (y, x)), addition)
    return result, replacements, len(additions)


def recover_from_region_atlas(engine, image, primary, detections):
    """Upscale small or unobserved text regions and recognize them together once."""
    height, width = image.shape[:2]
    regions = []
    for category, score, left, top, right, bottom, _ in detections:
        if category not in TEXT_REGION_CATEGORIES or score < .75:
            continue
        x0, y0 = max(0, int(left)), max(0, int(top))
        x1, y1 = min(width, int(right) + 1), min(height, int(bottom) + 1)
        region = (x0, y0, x1, y1)
        if not (40 <= x1 - x0 <= 600 and 12 <= y1 - y0 <= 190):
            continue
        line_heights = [box[3] - box[1] for _, box, _ in primary if overlap_fraction(box, region) >= .75]
        if line_heights and median(line_heights) >= 14:
            continue
        regions.append((bool(line_heights), -score, region))
    selected = [box for _, _, box in sorted(regions)[:4]]
    if not selected:
        return [(text, box) for text, box, _ in primary], 0, 0

    padding = 24
    atlas_width = max(2 * (box[2] - box[0]) for box in selected) + 2 * padding
    atlas_height = sum(2 * (box[3] - box[1]) + padding for box in selected) + padding
    atlas = np.full((atlas_height, atlas_width, 3), 255, dtype=image.dtype)
    placements = []
    y = padding
    for x0, y0, x1, y1 in selected:
        crop = cv2.resize(image[y0:y1, x0:x1], None, fx=2, fy=2, interpolation=cv2.INTER_CUBIC)
        crop_height, crop_width = crop.shape[:2]
        atlas[y:y + crop_height, padding:padding + crop_width] = crop
        placements.append((x0, y0, (padding, y, padding + crop_width, y + crop_height)))
        y += crop_height + padding
    secondary = []
    for text, box, confidence in scored_lines(engine(atlas, return_word_box=True)):
        for x0, y0, placement in placements:
            if overlap_fraction(box, placement) >= .98:
                left, top, right, bottom = box
                ax, ay, _, _ = placement
                back = (x0 + (left - ax) / 2, y0 + (top - ay) / 2,
                        x0 + (right - ax) / 2, y0 + (bottom - ay) / 2)
                if not any(overlap_fraction(back, old) >= .15 or overlap_fraction(old, back) >= .15
                           for _, old, _ in secondary):
                    secondary.append((text, back, confidence))
                break
    fused, _, added = fuse_lines(primary, secondary, detections, replace=False)
    return fused, len(selected), added


def recover_small_text(engine, image, lines, detections):
    height, width = image.shape[:2]
    proposals = []
    for category, confidence, left, top, right, bottom, _ in detections:
        if category not in TEXT_REGION_CATEGORIES or confidence < .70:
            continue
        x0, y0 = max(0, int(left)), max(0, int(top))
        x1, y1 = min(width, int(right) + 1), min(height, int(bottom) + 1)
        if x1 - x0 < 48 or y1 - y0 < 14 or (x1 - x0) * (y1 - y0) * 3 > width * height:
            continue
        box = (x0, y0, x1, y1)
        sizes = sorted(b[3] - b[1] for _, b in lines if overlap_fraction(b, box) >= .65)
        if not sizes or sizes[len(sizes) // 2] < 16:
            proposals.append((len(sizes) > 0, -confidence, box))
    recovered = list(lines)
    for _, _, (x0, y0, x1, y1) in sorted(proposals)[:8]:
        cropped = image[y0:y1, x0:x1]
        resized = cv2.resize(cropped, None, fx=2, fy=2, interpolation=cv2.INTER_CUBIC)
        for text, box in line_units(engine(resized, return_word_box=True), minimum_confidence=.85):
            if sum(character.isalnum() for character in text) < 8:
                continue
            point = (x0 + box[0] / 2, y0 + box[1] / 2, x0 + box[2] / 2, y0 + box[3] / 2)
            overlaps = any(overlap_fraction(point, old) >= .2 or overlap_fraction(old, point) >= .2
                           for _, old in recovered)
            if not overlaps:
                recovered.append((text, point))
    # The layout grouping preserves stream sequence inside each region.
    # Insert the new lines into local visual order before grouping regions.
    return sorted(recovered, key=lambda line: (line[1][1], line[1][0])) if len(recovered) != len(lines) else recovered


def recover_tiled_text(engine, image, lines):
    height, width = image.shape[:2]
    recovered = list(lines)
    # Overlap the two full-width bands so that lines crossing the midpoint
    # are inspected without clipping. Only keep text from the tile's own half.
    middle = height // 2
    padding = height // 8
    for top, bottom, own_top, own_bottom in (
        (0, middle + padding, 0, middle), (middle - padding, height, middle, height),
    ):
        tile = cv2.resize(image[top:bottom], None, fx=1.5, fy=1.5, interpolation=cv2.INTER_CUBIC)
        sy = (bottom - top) / tile.shape[0]
        sx = width / tile.shape[1]
        for text, (x0, y0, x1, y1) in line_units(engine(tile, return_word_box=True), minimum_confidence=.80):
            box = (x0 * sx, top + y0 * sy, x1 * sx, top + y1 * sy)
            center = (box[1] + box[3]) / 2
            if not (own_top <= center < own_bottom) or sum(character.isalnum() for character in text) < 4:
                continue
            if any(overlap_fraction(box, old) >= .15 or overlap_fraction(old, box) >= .15 for _, old in recovered):
                continue
            recovered.append((text, box))
    return sorted(recovered, key=lambda line: (line[1][1], line[1][0])) if len(recovered) != len(lines) else recovered


def layout_order(lines, detections, *, geometry=False, spatial_anchors=False):
    assignments = []
    for _, (left, top, right, bottom) in lines:
        area = (right - left) * (bottom - top)
        matches = []
        for index, (_, score, x0, y0, x1, y1, _) in enumerate(detections):
            overlap = max(0, min(right, x1) - max(left, x0)) * max(0, min(bottom, y1) - max(top, y0))
            if area > 0 and 2 * overlap >= area:
                matches.append((overlap, score, -index))
        assignments.append(-max(matches)[2] if matches else None)
    assigned = {index for index in assignments if index is not None}
    if len(assigned) < 2 or 4 * assignments.count(None) > len(lines):
        return list(range(len(lines)))
    # Attach unassigned lines to the closest assigned neighbor in the original
    # stream. This keeps every line while preserving its local sequence.
    following = [None] * len(lines)
    neighbor = None
    for index in range(len(lines) - 1, -1, -1):
        if assignments[index] is not None:
            neighbor = assignments[index]
        following[index] = neighbor
    previous = None
    anchors = []
    for index, assignment in enumerate(assignments):
        if assignment is not None:
            previous = assignment
        anchors.append(previous if previous is not None else following[index])
    recovered = {}
    if spatial_anchors:
        recovered = recover_unmatched_anchors(lines, assignments)
        for index, anchor in recovered.items():
            anchors[index] = anchor
    order = sorted(range(len(lines)), key=lambda index: (anchors[index], index))
    if not geometry:
        return order

    positions_by_region = defaultdict(list)
    for position, index in enumerate(order):
        region = assignments[index]
        if region is None:
            if index in recovered:
                positions_by_region[recovered[index]].append(position)
            continue
        category, confidence, *bounds, _ = detections[region]
        if (category in TEXT_REGION_CATEGORIES and confidence >= .70
                and overlap_fraction(lines[index][1], bounds) >= .85):
            positions_by_region[region].append(position)
    for positions in positions_by_region.values():
        indices = [order[position] for position in positions]
        if len(indices) >= 2:
            for position, index in zip(positions, visual_rows(lines, indices), strict=True):
                order[position] = index
    return order


def recover_unmatched_anchors(lines, assignments):
    typical_height = max(1, median(box[3] - box[1] for _, box in lines))
    known = [(lines[index][1], region) for index, region in enumerate(assignments) if region is not None]
    recovered = {}
    for index, region in enumerate(assignments):
        if region is not None:
            continue
        _, (left, top, right, bottom) = lines[index]
        matches = []
        for (x0, y0, x1, y1), anchor in known:
            x_overlap = min(right, x1) - max(left, x0)
            y_overlap = min(bottom, y1) - max(top, y0)
            dy = abs((top + bottom - y0 - y1) / 2)
            dx = max(0, -x_overlap)
            same_column = x_overlap >= min(right - left, x1 - x0) * .35 and dy <= typical_height * 4
            same_row = y_overlap >= min(bottom - top, y1 - y0) * .5 and dx <= typical_height * 3
            if same_column or same_row:
                matches.append((dy + dx * 1.5, abs(left - x0), anchor))
        if matches:
            recovered[index] = min(matches)[2]
    return recovered


def visual_rows(lines, indices):
    """Sort text by baseline bands, then left-to-right inside each band."""
    boxes = {index: lines[index][1] for index in indices}
    tolerance = .35 * median(box[3] - box[1] for box in boxes.values())
    centers = {index: (box[1] + box[3]) / 2 for index, box in boxes.items()}
    bands = []
    for index in sorted(indices, key=centers.__getitem__):
        if not bands or centers[index] - centers[bands[-1][0]] > tolerance:
            bands.append([])
        bands[-1].append(index)
    return [index for band in bands for index in sorted(band, key=lambda index: boxes[index][0])]


def character_count_lower_bound(target, observed):
    reference, prediction = Counter(target), Counter(observed)
    return max((reference - prediction).total(), (prediction - reference).total())


def measure_geometry(lines, detections, target, baseline_edits):
    start = time.monotonic()
    order = layout_order(lines, detections, geometry=True)
    assert sorted(order) == list(range(len(lines)))
    transcript = normalized(" ".join(lines[index][0] for index in order))
    return {
        "seconds": time.monotonic() - start,
        "edits": distance(target, transcript),
        "baseline_edits": baseline_edits,
        "minimum_edits_at_fixed_character_counts": character_count_lower_bound(target, transcript),
    }


def summarize_geometry(results, chars):
    return {
        "baseline_character_error_rate": sum(row["baseline_edits"] for row in results) / chars,
        "character_error_rate": sum(row["edits"] for row in results) / chars,
        "cer_lower_bound_at_fixed_character_counts": sum(
            row["minimum_edits_at_fixed_character_counts"] for row in results
        ) / chars,
        "pages_improved": sum(row["edits"] < row["baseline_edits"] for row in results),
        "pages_regressed": sum(row["edits"] > row["baseline_edits"] for row in results),
        "mean_seconds": sum(row["seconds"] for row in results) / len(results),
    }


def straightforward_column(lines):
    """Recognize pages whose OCR lines already follow a single column."""
    if len(lines) < 2:
        return True
    boxes = [box for _, box in lines]
    left = max(box[0] for box in boxes)
    right = min(box[2] for box in boxes)
    if right <= left:
        return False
    previous_bottom = boxes[0][3]
    for box in boxes[1:]:
        height = box[3] - box[1]
        if box[1] < previous_bottom - height / 4:
            return False
        previous_bottom = box[3]
    return True


def development_pages(images, references, frozen, excluded_sha1=()):
    excluded = {row["sha256"] for row in frozen}
    excluded_docs = {json.loads(references.read(f"JSON/{Path(row['name']).stem}.json"))
                     ["metadata"]["original_filename"] for row in frozen if row["corpus"] == "doclaynet"}
    catalog = json.loads(images.read("COCO/train.json"))["images"]
    names = sorted({Path(page["file_name"]).name for page in catalog})
    random.Random(50419).shuffle(names)
    for name in names:
        sidecar = references.read(f"JSON/{Path(name).stem}.json")
        metadata = json.loads(sidecar)
        document = metadata["metadata"]["original_filename"]
        target = normalized(" ".join(cell["text"] for cell in metadata["cells"] if cell.get("text")))
        if document in excluded_docs or len(target) < 180:
            continue
        content = images.read(f"PNG/{name}")
        digest = sha256(content)
        if digest in excluded or hashlib.sha1(content).hexdigest() in excluded_sha1:
            continue
        excluded.add(digest)
        excluded_docs.add(document)
        yield name, content, digest, sha256(sidecar), target


class OpenVinoLayout:
    def __init__(self, path, threads, output_names):
        self.request = openvino_request(path, threads)
        self.output_names = output_names

    def run(self, output_names, inputs):
        values = self.request.infer(inputs)
        by_name = {name: value for port, value in values.items() for name in port.get_names()}
        return [by_name[name] for name in (output_names or self.output_names)]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("corpus", type=Path)
    parser.add_argument("gold_manifest", type=Path)
    parser.add_argument("ocr_models", type=Path)
    parser.add_argument("layout_model", type=Path)
    parser.add_argument("output", type=Path)
    reread = parser.add_mutually_exclusive_group()
    reread.add_argument("--region-reread", action="store_true", help="screen targeted additions for small document text")
    reread.add_argument("--tiled-reread", action="store_true", help="screen additions from overlapping page bands")
    parser.add_argument("--english-model", type=Path, help="compare a dedicated English recognizer on English reference routes")
    speed = parser.add_mutually_exclusive_group()
    speed.add_argument("--fast-edge", type=int, choices=(768, 896, 1280, 1600), help="screen a smaller recognition raster")
    speed.add_argument("--rec-batch", type=int, choices=(2, 3, 12), help="screen a different recognizer batch size")
    speed.add_argument("--openvino-rec", action="store_true", help="compare the same recognizer through OpenVINO")
    speed.add_argument("--openvino-pipeline", action="store_true", help="compare OpenVINO recognition and layout")
    speed.add_argument("--ppocr-v6-small", type=Path, help="compare pinned PP-OCRv6 Small ONNX models")
    speed.add_argument("--ppocr-v6-medium", type=Path, help="compare pinned PP-OCRv6 Medium ONNX models")
    speed.add_argument("--ppocr-v6-tiny", type=Path, help="compare pinned PP-OCRv6 Tiny ONNX models")
    speed.add_argument("--ppocr-v6-tiny-det", type=Path, help="compare the pinned v6 Tiny detector with the v5 recognizer")
    speed.add_argument("--ppocr-v6-det", type=Path, help="compare only the pinned v6 Small detector")
    parser.add_argument("--runtime-threads", type=int, choices=(1, 2, 4, 6, 8), default=1)
    parser.add_argument("--layout-gate", action="store_true", help="screen skipping learned layout on clear columns")
    parser.add_argument("--line-fusion", action="store_true", help="screen v5/v6 Tiny fusion of aligned text lines")
    parser.add_argument("--region-geometry", action="store_true", help="screen visual line sorting inside learned text regions")
    parser.add_argument("--spatial-anchors", action="store_true",
                        help="attach unmatched OCR lines to the nearest aligned text in observed geometry")
    parser.add_argument("--medium-line-reread", type=Path, help="reread at most four weak Tiny lines using v6 Medium")
    parser.add_argument("--region-atlas", action="store_true", help="batch enlarged small text regions into one Tiny read")
    parser.add_argument("--parseq-word-reread", type=Path, help="reread at most eight weak Tiny word crops using PARSeq ONNX")
    parser.add_argument("--exclude-sha1", type=Path, help="exclude one benchmark input digest per line")
    args = parser.parse_args()
    if args.line_fusion and not args.ppocr_v6_tiny:
        parser.error("--line-fusion requires --ppocr-v6-tiny")
    if args.medium_line_reread and not (args.ppocr_v6_tiny and args.region_geometry):
        parser.error("--medium-line-reread requires --ppocr-v6-tiny and --region-geometry")
    if args.region_atlas and not (args.ppocr_v6_tiny and args.region_geometry):
        parser.error("--region-atlas requires --ppocr-v6-tiny and --region-geometry")
    if args.parseq_word_reread and not (args.ppocr_v6_tiny and args.region_geometry):
        parser.error("--parseq-word-reread requires --ppocr-v6-tiny and --region-geometry")
    if args.spatial_anchors and not (args.ppocr_v6_tiny and args.region_geometry and args.exclude_sha1):
        parser.error("--spatial-anchors requires --ppocr-v6-tiny, --region-geometry and --exclude-sha1")
    excluded_sha1 = set(args.exclude_sha1.read_text().splitlines()) if args.exclude_sha1 else set()
    args.output.mkdir(mode=0o700)
    frozen = [json.loads(line) for line in args.gold_manifest.read_bytes().splitlines()]
    runtime = {"EngineConfig.onnxruntime.intra_op_num_threads": args.runtime_threads}
    openvino = args.openvino_rec or args.openvino_pipeline
    engine = open_engine(args.ocr_models, options_override=runtime)
    layout = load_layout(args.layout_model, threads=args.runtime_threads)
    DetectorFactory.seed = 0
    english = None
    fast_options = ({"Global.max_side_len": args.fast_edge} if args.fast_edge
                    else {"Rec.rec_batch_num": args.rec_batch} if args.rec_batch else {})
    fast = open_engine(args.ocr_models, options_override=runtime | fast_options) if fast_options or openvino else None
    if openvino:
        use_openvino_recognizer(fast, args.ocr_models, args.runtime_threads)
    tiny_root = args.ppocr_v6_tiny or args.ppocr_v6_tiny_det
    detector_only = args.ppocr_v6_det is not None or args.ppocr_v6_tiny_det is not None
    v6_root = args.ppocr_v6_medium or args.ppocr_v6_small or tiny_root or args.ppocr_v6_det
    if v6_root:
        # Isolate the model change: both lanes use the same FP32 recognizer
        # runtime, orientation model, layout model, and thread budget.
        use_openvino_recognizer(engine, args.ocr_models, args.runtime_threads)
        if args.ppocr_v6_medium:
            variant = V6_MEDIUM_MODELS
        elif tiny_root:
            variant = V6_TINY_MODELS
        else:
            variant = V6_SMALL_MODELS
        models = {role: (v6_root / name, digest) for role, (name, digest) in variant.items()
                  if role == "Det" or not detector_only}
        fast_options = (V6_TINY_DETECTOR_OPTIONS if tiny_root else
                        {"Det.thresh": .2, "Det.box_thresh": .45, "Det.unclip_ratio": 1.4})
        fast = open_engine(args.ocr_models, options_override=runtime | fast_options, model_override=models)
        if "Rec" in models:
            use_openvino_recognizer(fast, args.ocr_models, args.runtime_threads, model_path=models["Rec"][0])
        else:
            fast.text_rec.session = engine.text_rec.session
    fast_layout = (OpenVinoLayout(args.layout_model, args.runtime_threads, [node.name for node in layout.get_outputs()])
                   if args.openvino_pipeline else None)
    if args.english_model:
        english = open_engine(
            args.ocr_models,
            options_override={"Rec.lang_type": LangRec.EN},
            model_override={"Rec": (args.english_model, ENGLISH_MODEL_SHA256)},
        )
    stronger = None
    if args.medium_line_reread:
        filename, digest = V6_MEDIUM_MODELS["Rec"]
        model = args.medium_line_reread / filename
        stronger = open_engine(args.ocr_models, options_override=runtime, model_override={"Rec": (model, digest)})
        use_openvino_recognizer(stronger, args.ocr_models, args.runtime_threads, model_path=model)
    parseq = None
    if args.parseq_word_reread:
        with args.parseq_word_reread.open("rb") as stream:
            model_hash = hashlib.file_digest(stream, "sha256").hexdigest()
        if model_hash != PARSEQ_SHA256:
            raise ValueError("expected the pinned OnnxTR PARSeq dynamic 8-bit export")
        options = ort.SessionOptions()
        options.intra_op_num_threads = args.runtime_threads
        options.inter_op_num_threads = 1
        parseq = ort.InferenceSession(str(args.parseq_word_reread), sess_options=options, providers=["CPUExecutionProvider"])
    rows = []
    with (zipfile.ZipFile(args.corpus / "DocLayNet_core.zip") as images,
          zipfile.ZipFile(args.corpus / "DocLayNet_extra.zip") as references,
          (args.output / "pages.jsonl").open("w") as log):
        for name, content, digest, reference_hash, target in development_pages(images, references, frozen, excluded_sha1):
            recognize_start = time.monotonic()
            result = engine(content, return_word_box=True)
            lines = line_units(result)
            begin = time.monotonic()
            detections = detect_layout(layout, result.img) if lines else []
            indices = layout_order(lines, detections)
            assert sorted(indices) == list(range(len(lines)))
            initial = normalized(" ".join(text for text, _ in lines))
            ordered = normalized(" ".join(lines[index][0] for index in indices))
            layout_seconds = time.monotonic() - begin
            row = {
                "name": name, "source_sha256": digest, "reference_sha256": reference_hash,
                "reference_chars": len(target), "raw_order_edits": distance(target, initial),
                "layout_order_edits": distance(target, ordered), "regions": len(detections),
                "layout_seconds": layout_seconds, "recognition_seconds": begin - recognize_start,
            }
            if (args.region_reread or args.tiled_reread) and lines:
                reread_start = time.monotonic()
                expanded = (recover_tiled_text(engine, result.img, lines) if args.tiled_reread
                            else recover_small_text(engine, result.img, lines, detections))
                index = layout_order(expanded, detections)
                assert sorted(index) == list(range(len(expanded)))
                reread = normalized(" ".join(expanded[position][0] for position in index))
                row["region_reread_edits"] = distance(target, reread)
                row["added_lines"] = len(expanded) - len(lines)
                row["region_reread_seconds"] = time.monotonic() - reread_start
            if english is not None and reference_is_english(target):
                english_start = time.monotonic()
                alternative = line_units(english(content, return_word_box=True))
                order = layout_order(alternative, detections)
                observed = normalized(" ".join(alternative[position][0] for position in order))
                row["english_model_edits"] = distance(target, observed)
                row["english_model_seconds"] = time.monotonic() - english_start
            if fast is not None:
                fast_start = time.monotonic()
                fast_result = fast(content, return_word_box=True)
                if fast_result.img.shape[:2] != result.img.shape[:2]:
                    raise ValueError("fast OCR boxes must be expressed in the original image frame")
                alternative = line_units(fast_result)
                fast_read_seconds = time.monotonic() - fast_start
                layout_start = time.monotonic()
                candidate_detections = (
                    detect_layout(fast_layout, fast_result.img) if alternative else []
                ) if fast_layout is not None else detections
                order = layout_order(alternative, candidate_detections)
                observed = normalized(" ".join(alternative[position][0] for position in order))
                row["fast_seconds"] = time.monotonic() - fast_start
                row["fast_read_seconds"] = fast_read_seconds
                row["fast_layout_seconds"] = time.monotonic() - layout_start if fast_layout is not None else layout_seconds
                row["fast_edits"] = distance(target, observed)
                row["source_long_edge"] = max(result.img.shape[:2])
                row["same_ordered_text"] = ordered == observed
                row["baseline_elapsed_stages"] = getattr(result, "elapse_list", None)
                row["alternative_elapsed_stages"] = getattr(fast_result, "elapse_list", None)
                if args.line_fusion:
                    fusion_start = time.monotonic()
                    fused, replaced, added = fuse_lines(scored_lines(result), scored_lines(fast_result), detections)
                    order = layout_order(fused, detections)
                    transcript = normalized(" ".join(fused[position][0] for position in order))
                    row["fusion_seconds"] = (row["recognition_seconds"] + layout_seconds + fast_read_seconds
                                             + time.monotonic() - fusion_start)
                    row["fusion_edits"] = distance(target, transcript)
                    row["fusion_replacements"] = replaced
                    row["fusion_additions"] = added
            if args.region_geometry:
                row["v5_geometry"] = measure_geometry(lines, detections, target, row["layout_order_edits"])
                if fast is not None:
                    row["alternative_geometry"] = measure_geometry(
                        alternative, candidate_detections, target, row["fast_edits"]
                    )
            if args.spatial_anchors:
                started = time.monotonic_ns()
                anchored = layout_order(alternative, candidate_detections, geometry=True, spatial_anchors=True)
                assert sorted(anchored) == list(range(len(alternative)))
                anchored_text = normalized(" ".join(alternative[index][0] for index in anchored))
                row["spatial_anchor_edits"] = distance(target, anchored_text)
                row["spatial_anchor_order_ns"] = time.monotonic_ns() - started
            if stronger is not None:
                reread_start = time.monotonic()
                content_lines, attempted, changed = reread_weak_lines(fast, stronger, fast_result)
                if changed:
                    reread_order = layout_order(content_lines, candidate_detections, geometry=True)
                    transcript = normalized(" ".join(content_lines[index][0] for index in reread_order))
                    edits = distance(target, transcript)
                else:
                    edits = row["alternative_geometry"]["edits"]
                row["medium_line_reread"] = {
                    "attempted": attempted, "changed": changed, "edits": edits,
                    "added_seconds": time.monotonic() - reread_start,
                }
            if args.region_atlas:
                atlas_start = time.monotonic()
                atlas_lines, crops, added = (recover_from_region_atlas(
                    fast, fast_result.img, scored_lines(fast_result), candidate_detections
                ) if candidate_detections else ([], 0, 0))
                edits = row["alternative_geometry"]["edits"]
                if added:
                    atlas_indices = layout_order(atlas_lines, candidate_detections, geometry=True)
                    atlas_text = normalized(" ".join(atlas_lines[index][0] for index in atlas_indices))
                    edits = distance(target, atlas_text)
                row["region_atlas"] = {
                    "crops": crops, "added_lines": added, "edits": edits,
                    "added_seconds": time.monotonic() - atlas_start,
                }
            if parseq is not None:
                parseq_start = time.monotonic()
                content_lines, attempted, changed = reread_weak_words(parseq, fast_result)
                edits = row["alternative_geometry"]["edits"]
                if changed:
                    revised_order = layout_order(content_lines, candidate_detections, geometry=True)
                    transcript = normalized(" ".join(content_lines[index][0] for index in revised_order))
                    edits = distance(target, transcript)
                row["parseq_word_reread"] = {
                    "attempted": attempted, "changed": changed, "edits": edits,
                    "added_seconds": time.monotonic() - parseq_start,
                }
            if args.layout_gate:
                gate_start = time.monotonic()
                test_lines = alternative if fast is not None else lines
                skip_layout = straightforward_column(test_lines)
                transcript = normalized(" ".join(text for text, _ in test_lines)) if skip_layout else (
                    observed if fast is not None else ordered
                )
                reader_seconds = row.get("fast_read_seconds", row["recognition_seconds"])
                region_seconds = row.get("fast_layout_seconds", row["layout_seconds"])
                row["gated_skipped_layout"] = skip_layout
                row["gated_seconds"] = reader_seconds + (0 if skip_layout else region_seconds) + time.monotonic() - gate_start
                row["gated_edits"] = distance(target, transcript)
            rows.append(row)
            log.write(json.dumps(row) + "\n")
            log.flush()
            if len(rows) == 36:
                break
    assert len(rows) == 36
    chars = sum(row["reference_chars"] for row in rows)
    summary = {
        "development_pages": len(rows), "model_sha256": LAYOUT_SHA256, "provider_calls": 0,
        "raw_order_cer": sum(row["raw_order_edits"] for row in rows) / chars,
        "layout_order_cer": sum(row["layout_order_edits"] for row in rows) / chars,
        "improved": sum(row["layout_order_edits"] < row["raw_order_edits"] for row in rows),
        "regressed": sum(row["layout_order_edits"] > row["raw_order_edits"] for row in rows),
        "mean_layout_seconds": sum(row["layout_seconds"] for row in rows) / len(rows),
    }
    if args.region_reread or args.tiled_reread:
        summary["region_reread"] = {
            "method": "tiled" if args.tiled_reread else "layout_regions",
            "character_error_rate": sum(row.get("region_reread_edits", row["layout_order_edits"]) for row in rows) / chars,
            "added_lines": sum(row.get("added_lines", 0) for row in rows),
            "pages_improved": sum(row.get("region_reread_edits", row["layout_order_edits"]) < row["layout_order_edits"]
                                  for row in rows),
            "pages_regressed": sum(row.get("region_reread_edits", row["layout_order_edits"]) > row["layout_order_edits"]
                                   for row in rows),
            "mean_seconds": sum(row.get("region_reread_seconds", 0) for row in rows) / len(rows),
        }
    if args.english_model:
        routed = [row for row in rows if "english_model_edits" in row]
        if not routed:
            raise ValueError("development sample has no high-confidence English reference routes")
        routed_chars = sum(row["reference_chars"] for row in routed)
        summary["english_model"] = {
            "model_sha256": ENGLISH_MODEL_SHA256,
            "reference_routed_pages": len(routed),
            "latin_character_error_rate": sum(row["layout_order_edits"] for row in routed) / routed_chars,
            "english_character_error_rate": sum(row["english_model_edits"] for row in routed) / routed_chars,
            "pages_improved": sum(row["english_model_edits"] < row["layout_order_edits"] for row in routed),
            "pages_regressed": sum(row["english_model_edits"] > row["layout_order_edits"] for row in routed),
        }
    if fast is not None:
        baseline_seconds = [row["recognition_seconds"] + row["layout_seconds"] for row in rows]
        fast_seconds = [row["fast_read_seconds"] + row["fast_layout_seconds"] for row in rows]
        name = ("ppocr_v6_medium" if args.ppocr_v6_medium else "ppocr_v6_small" if args.ppocr_v6_small
                else "ppocr_v6_tiny" if args.ppocr_v6_tiny
                else "ppocr_v6_tiny_detector" if args.ppocr_v6_tiny_det
                else "ppocr_v6_detector" if args.ppocr_v6_det
                else "openvino_pipeline" if args.openvino_pipeline else "openvino_recognizer" if args.openvino_rec
                else "fast_edge" if args.fast_edge else "recognizer_batch")
        summary[name] = {
            "options": fast_options,
            "inference_threads": args.runtime_threads,
            "baseline_character_error_rate": summary["layout_order_cer"],
            "character_error_rate": sum(row["fast_edits"] for row in rows) / chars,
            "pages_improved": sum(row["fast_edits"] < row["layout_order_edits"] for row in rows),
            "pages_regressed": sum(row["fast_edits"] > row["layout_order_edits"] for row in rows),
            "baseline_mean_seconds": sum(baseline_seconds) / len(rows),
            "mean_seconds": sum(fast_seconds) / len(rows),
            "mean_layout_seconds": sum(row["fast_layout_seconds"] for row in rows) / len(rows),
            "pages_under_three_seconds": sum(elapsed < 3 for elapsed in fast_seconds),
            "max_seconds": max(fast_seconds),
            "identical_text": sum(row["same_ordered_text"] for row in rows),
        }
        if args.fast_edge:
            summary["fast_edge"]["pages_above_requested_edge"] = sum(
                row["source_long_edge"] > args.fast_edge for row in rows
            )
        if v6_root:
            summary[name]["model_hashes"] = {role: digest for role, (_, digest) in models.items()}
    if args.layout_gate:
        totals = [row["gated_seconds"] for row in rows]
        summary["layout_gate"] = {
            "skipped_layout": sum(row["gated_skipped_layout"] for row in rows),
            "character_error_rate": sum(row["gated_edits"] for row in rows) / chars,
            "pages_regressed": sum(row["gated_edits"] > row.get("fast_edits", row["layout_order_edits"]) for row in rows),
            "mean_seconds": sum(totals) / len(totals),
            "max_seconds": max(totals),
            "pages_under_three_seconds": sum(value < 3 for value in totals),
        }
    if args.line_fusion:
        totals = [row["fusion_seconds"] for row in rows]
        summary["line_fusion"] = {
            "character_error_rate": sum(row["fusion_edits"] for row in rows) / chars,
            "pages_improved_vs_v5": sum(row["fusion_edits"] < row["layout_order_edits"] for row in rows),
            "pages_regressed_vs_v5": sum(row["fusion_edits"] > row["layout_order_edits"] for row in rows),
            "replaced_lines": sum(row["fusion_replacements"] for row in rows),
            "added_lines": sum(row["fusion_additions"] for row in rows),
            "mean_seconds": sum(totals) / len(totals),
            "max_seconds": max(totals),
            "pages_under_three_seconds": sum(value < 3 for value in totals),
            "excluded_benchmark_digests": len(excluded_sha1),
        }
    if args.region_geometry:
        summary["region_geometry"] = {
            "excluded_benchmark_digests": len(excluded_sha1),
            "ppocr_v5": summarize_geometry([row["v5_geometry"] for row in rows], chars),
        }
        if fast is not None:
            summary["region_geometry"][name] = summarize_geometry([row["alternative_geometry"] for row in rows], chars)
    if args.spatial_anchors:
        pairs = [(row["alternative_geometry"]["edits"], row["spatial_anchor_edits"]) for row in rows]
        summary["spatial_anchors"] = {
            "reference_chars": chars,
            "baseline_edits": sum(before for before, _ in pairs),
            "candidate_edits": sum(after for _, after in pairs),
            "pages_improved": sum(after < before for before, after in pairs),
            "pages_regressed": sum(after > before for before, after in pairs),
            "median_order_ns": median(row["spatial_anchor_order_ns"] for row in rows),
        }
    if stronger is not None:
        pairs = [(row["alternative_geometry"], row["medium_line_reread"]) for row in rows]
        totals = [row["fast_read_seconds"] + row["fast_layout_seconds"] + baseline["seconds"] + lane["added_seconds"]
                  for row, (baseline, lane) in zip(rows, pairs, strict=True)]
        summary["medium_line_reread"] = {
            "recognizer_sha256": V6_MEDIUM_MODELS["Rec"][1],
            "baseline_character_error_rate": sum(base["edits"] for base, _ in pairs) / chars,
            "character_error_rate": sum(lane["edits"] for _, lane in pairs) / chars,
            "attempted_lines": sum(lane["attempted"] for _, lane in pairs),
            "changed_lines": sum(lane["changed"] for _, lane in pairs),
            "pages_improved": sum(lane["edits"] < base["edits"] for base, lane in pairs),
            "pages_regressed": sum(lane["edits"] > base["edits"] for base, lane in pairs),
            "mean_added_seconds": sum(lane["added_seconds"] for _, lane in pairs) / len(pairs),
            "max_reader_seconds": max(totals),
            "reader_pages_under_three_seconds": sum(seconds < 3 for seconds in totals),
        }
    if args.region_atlas:
        pairs = [(row["alternative_geometry"], row["region_atlas"]) for row in rows]
        totals = [row["fast_read_seconds"] + row["fast_layout_seconds"] + baseline["seconds"] + lane["added_seconds"]
                  for row, (baseline, lane) in zip(rows, pairs, strict=True)]
        summary["region_atlas"] = {
            "baseline_character_error_rate": sum(base["edits"] for base, _ in pairs) / chars,
            "character_error_rate": sum(lane["edits"] for _, lane in pairs) / chars,
            "crops": sum(lane["crops"] for _, lane in pairs),
            "added_lines": sum(lane["added_lines"] for _, lane in pairs),
            "pages_improved": sum(lane["edits"] < base["edits"] for base, lane in pairs),
            "pages_regressed": sum(lane["edits"] > base["edits"] for base, lane in pairs),
            "mean_added_seconds": sum(lane["added_seconds"] for _, lane in pairs) / len(pairs),
            "max_reader_seconds": max(totals),
            "reader_pages_under_three_seconds": sum(seconds < 3 for seconds in totals),
        }
    if parseq is not None:
        pairs = [(row["alternative_geometry"], row["parseq_word_reread"]) for row in rows]
        totals = [row["fast_read_seconds"] + row["fast_layout_seconds"] + baseline["seconds"] + lane["added_seconds"]
                  for row, (baseline, lane) in zip(rows, pairs, strict=True)]
        summary["parseq_word_reread"] = {
            "recognizer_sha256": model_hash,
            "baseline_character_error_rate": sum(base["edits"] for base, _ in pairs) / chars,
            "character_error_rate": sum(lane["edits"] for _, lane in pairs) / chars,
            "attempted_words": sum(lane["attempted"] for _, lane in pairs),
            "changed_words": sum(lane["changed"] for _, lane in pairs),
            "pages_improved": sum(lane["edits"] < base["edits"] for base, lane in pairs),
            "pages_regressed": sum(lane["edits"] > base["edits"] for base, lane in pairs),
            "mean_added_seconds": sum(lane["added_seconds"] for _, lane in pairs) / len(pairs),
            "max_reader_seconds": max(totals),
            "reader_pages_under_three_seconds": sum(seconds < 3 for seconds in totals),
        }
    write_json(args.output / "summary.json", summary)
    print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
