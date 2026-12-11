#!/usr/bin/env python3
"""Read one RGB PPM from stdin and emit positioned PP-OCR words as JSON."""

import argparse
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
from contextlib import nullcontext
import hashlib
from importlib.metadata import version
import json
import os
from pathlib import Path
import socket
import struct
import sys

import cv2
import numpy as np
import onnxruntime as ort
from rapidocr import LangRec, OCRVersion, RapidOCR
from rapidocr.ch_ppocr_rec.typings import TextRecInput


MODELS = {
    "Det": ("ch_PP-OCRv5_det_mobile.onnx", "4d97c44a20d30a81aad087d6a396b08f786c4635742afc391f6621f5c6ae78ae"),
    "Cls": ("ch_PP-LCNet_x0_25_textline_ori_cls_mobile.onnx", "54379ae5174d026780215fc748a7f31910dee36818e63d49e17dc598ecc82df7"),
    "Rec": ("latin_PP-OCRv5_rec_mobile.onnx", "b20bd37c168a570f583afbc8cd7925603890efbcdc000a59e22c269d160b5f5a"),
}
V6_TINY_MODELS = {
    "Det": ("PP-OCRv6_det_tiny.onnx", "f42c0fbd294d95eac1a550e131b277dac97462c8025fa4b6c3cec1b7894bd3d5"),
    "Rec": ("PP-OCRv6_rec_tiny.onnx", "e16e242de5937ad92609223f19bc2aff3727ee40b095f996907c24749bad251b"),
}
V6_TINY_COMPACT_HEAD_SHA256 = "1a17e4fc620d24c47d26252a76b2b143eb88d4113fc6d27ba33873f21ee94508"
V6_TINY_DETECTOR_OPTIONS = {"Det.thresh": .2, "Det.box_thresh": .40, "Det.unclip_ratio": 1.4}
PACKAGES = {"rapidocr": "3.8.1", "onnxruntime": "1.24.4"}
MAX_INPUT_BYTES = 40 * 1024 * 1024
MAX_REPLY_BYTES = 2 * 1024 * 1024
MAX_WORDS = 4096
LAYOUT_SHA256 = "45bf71750b00739a41fc209f132eb104a4d6b5bb29483c9078164d8b87cf28ba"
HYBRID_PROFILE = "ppocr-hybrid-precondition-and-xycut-v1"
HYBRID_MARKERS = {
    "0": None, "1": HYBRID_PROFILE, "image": "ppocr-hybrid-image-v1",
    "layout": "ppocr-hybrid-layout-v1", "receipt": "ppocr-hybrid-receipt-v1",
    "residual": "ppocr-residual-ink-lines-v1",
    "issuer": "ppocr-issuer-header-graph-v1",
    "line-contrast": "ppocr-recognition-crop-contrast-v1",
    "ctc-beam": "ppocr-bounded-ctc-prefix-beam-v1",
    "parallel-layout": "ppocr-tiny-shared-cpu-layout-v1",
}


def open_engine(model_directory, *, options_override=None, model_override=None):
    for package, expected_version in PACKAGES.items():
        if version(package) != expected_version:
            raise ValueError(f"unsupported {package} version")
    options = {
        "Rec.lang_type": LangRec.LATIN,
        "Global.log_level": "error",
        "EngineConfig.onnxruntime.intra_op_num_threads": 1,
        "EngineConfig.onnxruntime.inter_op_num_threads": 1,
    }
    overrides = model_override or {}
    for role, (name, expected_hash) in MODELS.items():
        path, expected_hash = overrides.get(role, (model_directory / name, expected_hash))
        with path.open("rb") as stream:
            if hashlib.file_digest(stream, "sha256").hexdigest() != expected_hash:
                raise ValueError(f"model hash changed: {path}")
        options[f"{role}.model_path"] = str(path.resolve())
        options[f"{role}.ocr_version"] = OCRVersion.PPOCRV5
    options.update(options_override or {})
    cv2.setNumThreads(1)
    return RapidOCR(params=options)


def bounds(quad, width, height):
    xs, ys = zip(*quad)
    return [max(0.0, float(min(xs))), max(0.0, float(min(ys))),
            min(float(width), float(max(xs))), min(float(height), float(max(ys)))]


def positioned_words(result):
    if not len(result):
        return []
    height, width = result.img.shape[:2]
    words = []
    for line, (text, score, quad) in enumerate(zip(result.txts, result.scores, result.boxes, strict=True)):
        boxes = result.word_results or ()
        parts = boxes[line] if len(boxes) == len(result.txts) else None
        if not parts or not all(part[2] is not None for part in parts) or (
            " ".join(part[0] for part in parts) != " ".join(text.split())
        ):
            parts = [(text, score, quad)]
        for value, confidence, box in parts:
            left, top, right, bottom = bounds(box, width, height)
            if value.strip() and left < right and top < bottom:
                words.append({"text": value.strip(), "bbox": [left, top, right, bottom],
                              "confidence": float(confidence), "line_id": line})
    if len(words) > MAX_WORDS:
        raise ValueError("PP-OCR word limit exceeded")
    return words


def load_layout(path, *, threads=1):
    with path.open("rb") as stream:
        if hashlib.file_digest(stream, "sha256").hexdigest() != LAYOUT_SHA256:
            raise ValueError("expected the pinned PP-DocLayoutV3 ONNX model")
    options = ort.SessionOptions()
    options.intra_op_num_threads = threads
    options.inter_op_num_threads = 1
    return ort.InferenceSession(str(path), sess_options=options, providers=["CPUExecutionProvider"])


def layout_inputs(image):
    height, width = image.shape[:2]
    rgb = cv2.cvtColor(cv2.resize(image, (800, 800), interpolation=cv2.INTER_CUBIC), cv2.COLOR_BGR2RGB)
    tensor = np.ascontiguousarray(rgb.transpose(2, 0, 1)[None].astype(np.float32) / 255.0)
    return {
        "image": tensor,
        "im_shape": np.array([[800, 800]], dtype=np.float32),
        "scale_factor": np.array([[800 / height, 800 / width]], dtype=np.float32),
    }


def detect_layout(session, image):
    detections, counts, _ = session.run(None, layout_inputs(image))
    if detections.ndim != 2 or detections.shape[1] != 7 or int(counts[0]) != len(detections):
        raise ValueError("unexpected layout detection output")
    return sorted((tuple(map(float, row)) for row in detections if row[1] >= .5), key=lambda row: row[6])


def openvino_request(path, threads):
    from openvino import Core

    model = Core().compile_model(str(path), "CPU", {
        "INFERENCE_NUM_THREADS": threads,
        "INFERENCE_PRECISION_HINT": "f32",
        "NUM_STREAMS": 1,
        "PERFORMANCE_HINT": "LATENCY",
        "ENABLE_CPU_PINNING": False,
    })
    return model.create_infer_request()


def open_tiny_engine(models, runtime):
    model_overrides = {role: (models / name, digest) for role, (name, digest) in V6_TINY_MODELS.items()}
    if os.environ.get("DOXRAY_PPOCR_COMPACT_HEAD") == "1":
        model_overrides["Rec"] = (model_overrides["Rec"][0], V6_TINY_COMPACT_HEAD_SHA256)
    return open_engine(models, options_override=runtime | V6_TINY_DETECTOR_OPTIONS, model_override=model_overrides)


def use_openvino_recognizer(engine, models, threads, *, model_path=None):
    request = openvino_request(model_path or models / MODELS["Rec"][0], threads)

    def recognize(batch):
        request.infer([batch])
        return request.get_output_tensor(0).data

    # Retain RapidOCR preprocessing and the pinned ONNX CTC dictionary.
    engine.text_rec.session = recognize


def normalize_recognition_crops(engine):
    """Stretch faint local contrast without changing detection or crop geometry."""
    crop_regions = engine.crop_text_regions

    def crop_with_contrast(image, boxes):
        crops = crop_regions(image, boxes)
        for index, crop in enumerate(crops):
            height, width = crop.shape[:2]
            if height < 12 or width < 24:
                continue
            gray = cv2.cvtColor(crop, cv2.COLOR_BGR2GRAY)
            # Decimation is only for estimating levels; recognition sees
            # every original pixel of the contrast-adjusted crop.
            foreground, paper = np.percentile(gray[::2, ::2], (8, 86))
            contrast = paper - foreground
            if 95 <= paper and 14 <= contrast <= 100:
                gain = min(2.2, 170 / contrast)
                crops[index] = cv2.addWeighted(crop, gain, crop, 0, 245 - gain * paper)
        return crops

    engine.crop_text_regions = crop_with_contrast


def ctc_prefix_beam(probabilities):
    """Return the leading collapsed sequence across alternate frame alignments."""
    beam = {(): (1.0, 0.0)}
    top = np.argpartition(probabilities, -4, axis=1)[:, -4:]
    for frame, tokens in zip(probabilities, top, strict=True):
        candidates = defaultdict(lambda: [0.0, 0.0])
        for prefix, (blank, active) in beam.items():
            total = blank + active
            candidates[prefix][0] += total * frame[0]
            for token in tokens:
                if token == 0:
                    continue
                appended = prefix + (int(token),)
                if prefix and token == prefix[-1]:
                    candidates[prefix][1] += active * frame[token]
                    candidates[appended][1] += blank * frame[token]
                else:
                    candidates[appended][1] += total * frame[token]
        retained = sorted(candidates.items(), key=lambda item: (-sum(item[1]), item[0]))[:6]
        mass = sum(sum(path) for _, path in retained)
        beam = {prefix: (blank / mass, active / mass) for prefix, (blank, active) in retained}
    return next(iter(beam))


def ctc_align(probabilities, sequence):
    """Compute sequence log probability and its most likely positioned path."""
    states = np.zeros(2 * len(sequence) + 1, dtype=np.intp)
    states[1::2] = sequence
    skip = np.zeros(len(states), dtype=bool)
    skip[2:] = (states[2:] != 0) & (states[2:] != states[:-2])
    frames = np.log(np.maximum(probabilities[:, states], 1e-30))
    totals = np.full(len(states), -np.inf)
    totals[0] = 0
    best = totals.copy()
    paths = np.zeros(frames.shape, dtype=np.int8)

    def transitions(values):
        step = np.roll(values, 1)
        step[0] = -np.inf
        leap = np.where(skip, np.roll(values, 2), -np.inf)
        return np.stack((values, step, leap))

    for index, frame in enumerate(frames):
        totals = np.logaddexp.reduce(transitions(totals), axis=0) + frame
        paths[index] = np.argmax(options := transitions(best), axis=0)
        best = options.max(axis=0) + frame
    last = 1 if not sequence else 2
    state = len(states) - last + int(best[-last:].argmax())
    path = np.empty(len(frames), dtype=np.intp)
    for index in range(len(path) - 1, -1, -1):
        path[index] = states[state]
        state -= paths[index, state]
    return float(np.logaddexp.reduce(totals[-last:])), path


def use_ctc_beam(engine):
    decoder = engine.text_rec.postprocess_op

    def decode(predictions, return_word_box, *, wh_ratio_list, max_wh_ratio):
        indices = predictions.argmax(axis=2)
        positions = np.arange(indices.shape[1])
        scores = np.take_along_axis(predictions, indices[:, :, None], axis=2).squeeze(2)
        if indices.shape[1] <= 192:
            for index, path in enumerate(indices):
                if engine.ctc_beam_budget == 0:
                    break
                changed = np.r_[True, path[1:] != path[:-1]] & (path != 0)
                if not 4 <= changed.sum() <= 48 or not .60 <= scores[index][changed].mean() <= .93:
                    continue
                engine.ctc_beam_budget -= 1
                frames = predictions[index]
                original = tuple(path[changed])
                candidate = ctc_prefix_beam(frames)
                if candidate == original or len(candidate) < 3:
                    continue
                before, _ = ctc_align(frames, original)
                after, aligned = ctc_align(frames, candidate)
                if after - before >= .25:
                    indices[index] = aligned
                    scores[index] = frames[positions, aligned]
        return decoder.decode(indices, scores, return_word_box, wh_ratio_list, max_wh_ratio,
                              remove_duplicate=True)

    engine.text_rec.postprocess_op = decode


def recognition_profile(engine, hybrid):
    if hybrid == "line-contrast":
        normalize_recognition_crops(engine)
    elif hybrid == "ctc-beam":
        use_ctc_beam(engine)


def precondition(image):
    """Improve uneven illumination or measurable skew without binarizing the page."""
    h, w = image.shape[:2]
    scale = min(1.0, 384 / max(h, w))
    thumb = cv2.resize(image, (max(1, round(w * scale)), max(1, round(h * scale))),
                       interpolation=cv2.INTER_AREA)
    gray = cv2.cvtColor(thumb, cv2.COLOR_BGR2GRAY)
    if min(gray.shape) < 48:
        return image, None
    background = cv2.morphologyEx(gray, cv2.MORPH_CLOSE, np.ones((19, 19), np.uint8))
    background = cv2.GaussianBlur(background, (21, 21), 0)
    shadow, paper = np.percentile(background, (15, 85))
    ink, _ = np.percentile(gray, (2, 85))
    if 85 < shadow and paper - shadow >= 25:
        plane = cv2.resize(background, (w, h), interpolation=cv2.INTER_LINEAR)
        luma = cv2.cvtColor(image, cv2.COLOR_BGR2GRAY)
        image = cv2.cvtColor(cv2.divide(luma, plane, scale=244), cv2.COLOR_GRAY2BGR)
    elif 150 < paper and 18 <= paper - ink <= 65:
        luma = cv2.cvtColor(image, cv2.COLOR_BGR2GRAY)
        radius = max(11, min(61, (min(w, h) // 32) | 1))
        mean = cv2.blur(luma, (radius, radius)).astype(np.float32)
        detail = luma.astype(np.float32) - mean
        boosted = np.clip(luma + 0.45 * np.minimum(detail, 0), 0, 255).astype(np.uint8)
        image = cv2.cvtColor(boosted, cv2.COLOR_GRAY2BGR)
    # Require evidence of horizontal text, and a projection improvement over
    # zero rotation. Flat or sparse pages should not acquire an arbitrary angle.
    dark = np.maximum(background.astype(np.int16) - gray, 0)
    dark = (dark >= 24).astype(np.uint8)
    if not 0.015 < dark.mean() < 0.32:
        return image, None
    th, tw = dark.shape
    margin = max(2, th // 12)

    def score(angle):
        rotation = cv2.getRotationMatrix2D((tw / 2, th / 2), angle, 1)
        mask = cv2.warpAffine(dark, rotation, (tw, th), flags=cv2.INTER_NEAREST)
        return float(np.var(mask[margin:-margin].sum(axis=1)))

    baseline = score(0)
    angle = max(range(-4, 5), key=score)
    angle = max((angle + offset for offset in (-.5, 0, .5) if abs(angle + offset) <= 4),
                key=score)
    if abs(angle) < 0.75 or score(angle) <= baseline * 1.28:
        return image, None
    rotation = cv2.getRotationMatrix2D((w / 2, h / 2), angle, 1)
    return (cv2.warpAffine(image, rotation, (w, h), flags=cv2.INTER_LINEAR,
                           borderValue=(255, 255, 255)),
            cv2.invertAffineTransform(rotation))


def restore_bounds(box, transform, width, height):
    if transform is None:
        return box
    left, top, right, bottom = box
    corners = np.array([[[left, top], [right, top], [right, bottom], [left, bottom]]],
                       dtype=np.float64)
    return bounds(cv2.transform(corners, transform)[0], width, height)


def residual_line_boxes(image, detected):
    """Find glyph clusters in ink the main OCR pass did not claim."""
    height, width = image.shape[:2]
    scale = min(1.0, 1280 / max(height, width))
    thumb = cv2.resize(
        image, (max(1, round(width * scale)), max(1, round(height * scale))),
        interpolation=cv2.INTER_AREA,
    )
    gray = cv2.cvtColor(thumb, cv2.COLOR_BGR2GRAY)
    scaled_h, scaled_w = gray.shape
    if min(gray.shape) < 64:
        return []
    if detected:
        cap_height = float(np.clip(np.median([(box[3] - box[1]) * scale for box in detected]), 7, 40))
    else:
        cap_height = float(np.clip(scaled_h / 75, 7, 24))
    block = max(19, int(cap_height * 3) | 1)
    ink = cv2.adaptiveThreshold(gray, 255, cv2.ADAPTIVE_THRESH_GAUSSIAN_C,
                                cv2.THRESH_BINARY_INV, block, 11)
    if not 0.003 < np.count_nonzero(ink) / ink.size < 0.31:
        return []
    margin = max(1, round(cap_height * .12))
    for left, top, right, bottom in detected:
        x0, y0 = max(0, int(left * scale) - margin), max(0, int(top * scale) - margin)
        x1, y1 = min(scaled_w, int(np.ceil(right * scale)) + margin), min(scaled_h, int(np.ceil(bottom * scale)) + margin)
        ink[y0:y1, x0:x1] = 0

    count, labels, stats, centers = cv2.connectedComponentsWithStats(ink)
    if count > 12_000:
        return []
    _, _, widths, heights, areas = stats.T
    glyph = (
        (heights >= max(3, cap_height * .24)) & (heights <= cap_height * 1.34)
        & (widths >= 1) & (widths <= cap_height * 1.8)
        & (areas >= 4) & (areas >= widths * heights * .08)
        & (areas <= widths * heights * .92)
    )
    glyph[0] = False
    if np.count_nonzero(glyph) < 4:
        return []
    clean = glyph[labels].astype(np.uint8)
    # Join characters horizontally without closing vertical line gaps.
    joined = cv2.morphologyEx(clean, cv2.MORPH_CLOSE,
                             np.ones((1, max(3, round(cap_height * .7) | 1)), np.uint8))
    _, _, clusters, _ = cv2.connectedComponentsWithStats(joined)
    points = centers[glyph]
    candidates = []
    for x, y, w, h, _ in clusters[1:]:
        if not (cap_height * .34 <= h <= cap_height * 1.45 and 2.4 * h <= w <= 26 * h):
            continue
        enclosed = (
            (x <= points[:, 0]) & (points[:, 0] < x + w)
            & (y <= points[:, 1]) & (points[:, 1] < y + h)
        )
        support = np.count_nonzero(enclosed)
        if support < 4 or np.count_nonzero(clean[y:y + h, x:x + w]) / (w * h) < .08:
            continue
        pad_x, pad_y = max(2, round(h * .20)), max(1, round(h * .12))
        box = (
            max(0, int((x - pad_x) / scale)), max(0, int((y - pad_y) / scale)),
            min(width, int(np.ceil((x + w + pad_x) / scale))),
            min(height, int(np.ceil((y + h + pad_y) / scale))),
        )
        area = (box[2] - box[0]) * (box[3] - box[1])
        if any(5 * box_overlap(box, used) > area for used in detected):
            continue
        candidates.append((-support, box))
    return [box for _, box in sorted(candidates)[:6]]


def box_overlap(a, b):
    return max(0, min(a[2], b[2]) - max(a[0], b[0])) * max(0, min(a[3], b[3]) - max(a[1], b[1]))


def recover_residual_lines(image, engine, result, words):
    height, width = image.shape[:2]
    detected = [bounds(quad, width, height) for quad in result.boxes] if len(result) else []
    boxes = residual_line_boxes(image, detected)
    if not boxes:
        return words
    crops = [image[top:bottom, left:right].copy() for left, top, right, bottom in boxes]
    recovered = engine.text_rec(TextRecInput(img=crops))
    additions = []
    for box, text, confidence in zip(boxes, recovered.txts, recovered.scores, strict=True):
        text = text.strip()
        if (confidence >= .88 and len(text) <= 256
                and sum(character.isalnum() for character in text) >= 4):
            additions.append({"text": text, "bbox": list(box), "confidence": float(confidence)})
    if not additions or len(words) + len(additions) > MAX_WORDS:
        return words
    # Preserve baseline line order; insert new lines at nearby visual anchors.
    # The Rust layout pass may subsequently group them into learned regions.
    anchors = []
    for index, word in enumerate(words):
        if index == 0 or word["line_id"] != words[index - 1]["line_id"]:
            anchors.append((index, word["bbox"]))
    insertions = {}
    next_id = max((word["line_id"] for word in words), default=-1) + 1
    for word in sorted(additions, key=lambda item: (item["bbox"][1], item["bbox"][0])):
        left, top, _, bottom = word["bbox"]
        middle = (top + bottom) / 2
        position = next((index for index, box in anchors
                         if (box[1] + box[3]) / 2 > middle + (bottom - top) * .35
                         or (abs((box[1] + box[3]) / 2 - middle) <= (bottom - top) * .35
                             and box[0] > left)), len(words))
        word["line_id"] = next_id
        insertions.setdefault(position, []).append(word)
        next_id += 1
    final = []
    for index, original in enumerate(words):
        final.extend(insertions.get(index, ()))
        final.append(original)
    final.extend(insertions.get(len(words), ()))
    return final


def read_page(content, engine, get_layout=None, *, region_geometry=False, hybrid="0", layout_executor=None):
    if not content.startswith(b"P6\n") or len(content) > MAX_INPUT_BYTES:
        raise ValueError("expected a bounded RGB PPM")
    transform = None
    parallel_regions = None
    if hybrid == "ctc-beam":
        engine.ctc_beam_budget = 3
    if layout_executor is not None:
        image = cv2.imdecode(np.frombuffer(content, np.uint8), cv2.IMREAD_COLOR)
        if image is None:
            raise ValueError("invalid PPM raster")
        layout = layout_executor.submit(detect_layout, get_layout(), image)
        try:
            result = engine(image, return_word_box=True)
        finally:
            parallel_regions = layout.result()
    elif hybrid in {"1", "image", "residual"}:
        image = cv2.imdecode(np.frombuffer(content, np.uint8), cv2.IMREAD_COLOR)
        if image is None:
            raise ValueError("invalid PPM raster")
        if hybrid in {"1", "image"}:
            image, transform = precondition(image)
        result = engine(image, return_word_box=True)
    else:
        result = engine(content, return_word_box=True)
    words = positioned_words(result)
    if hybrid == "residual":
        words = recover_residual_lines(image, engine, result, words)
    if transform is not None:
        height, width = result.img.shape[:2]
        for word in words:
            word["bbox"] = restore_bounds(word["bbox"], transform, width, height)
        words = [word for word in words
                 if word["bbox"][0] < word["bbox"][2] and word["bbox"][1] < word["bbox"][3]]
    if get_layout is None:
        return words
    layout_image = image if hybrid == "residual" else result.img
    regions = [] if not words else (
        detect_layout(get_layout(), layout_image) if parallel_regions is None else parallel_regions
    )
    result_regions = [{"bbox": list(row[2:6]), "score": row[1]} for row in regions]
    if transform is not None:
        for item in result_regions:
            item["bbox"] = restore_bounds(item["bbox"], transform, width, height)
    if region_geometry:
        for item, row in zip(result_regions, regions, strict=True):
            item["category"] = int(row[0])
    return {"words": words, "regions": result_regions}


def warm_fingerprints(home, layout, threads, *, region_geometry=False, tiny_layout=False, hybrid="0"):
    paths = [home / "venv/bin/python", Path(__file__)]

    def file_digest(path):
        with path.open("rb") as stream:
            return hashlib.file_digest(stream, "sha256").hexdigest()

    def model_digests(models):
        return [file_digest(home / "models" / name) for name, _ in models.values()]

    installation = [file_digest(path) for path in paths]
    base = installation + model_digests(MODELS)
    suffix = []
    if marker := HYBRID_MARKERS[hybrid]:
        suffix.append(marker)
    if threads != 1:
        label = {2: "two", 4: "four", 6: "six", 8: "eight"}[threads]
        suffix.append(f"ppocr-{label}-inference-threads")
    suffix.append("ppocr-unix-v2-openvino-rec-2026.5.1")

    def digest(files):
        return hashlib.sha256(json.dumps(files, separators=(",", ":")).encode()).hexdigest().encode()

    fingerprints = {b"R": digest(base + suffix)}
    if tiny_layout:
        tiny_base = installation + model_digests(MODELS | V6_TINY_MODELS)
        fingerprints[b"F"] = digest(tiny_base + suffix)
    if layout is not None:
        layout_files = [file_digest(layout)]
        if region_geometry:
            layout_files.append("ppocr-text-region-visual-rows-v1")
        fingerprints[b"L"] = digest(base + layout_files + suffix)
        if tiny_layout:
            tiny_base = installation + model_digests(MODELS | V6_TINY_MODELS)
            fingerprints[b"T"] = digest(tiny_base + layout_files + suffix)
    return fingerprints


def recv_exact(connection, size):
    data = bytearray(size)
    view = memoryview(data)
    while view:
        count = connection.recv_into(view)
        if count == 0:
            raise EOFError("incomplete OCR request")
        view = view[count:]
    return bytes(data)


def serve(path, home, engine, layout_path, threads, *, region_geometry=False, tiny_engine=None, hybrid="0"):
    # The directory must already be private so the bind cannot expose data
    # before the socket's own permissions are set.
    parent = path.parent.stat()
    if (not path.is_absolute() or parent.st_uid != os.geteuid() or parent.st_mode & 0o077):
        raise ValueError("warm OCR requires an absolute socket in a private owner directory")
    sys.path.insert(0, str(home / "openvino_python"))
    if version("openvino") != "2026.5.1":
        raise ValueError("warm OCR requires OpenVINO 2026.5.1")
    use_openvino_recognizer(engine, home / "models", threads)
    split = hybrid == "parallel-layout" and tiny_engine is not None and threads >= 4
    layout_threads = threads // 2 if split else threads
    if tiny_engine is not None:
        use_openvino_recognizer(tiny_engine, home / "models", threads - layout_threads if split else threads,
                                model_path=home / "models" / V6_TINY_MODELS["Rec"][0])
    recognition_profile(engine, hybrid)
    if tiny_engine is not None:
        recognition_profile(tiny_engine, hybrid)
    layout = load_layout(layout_path, threads=layout_threads) if layout_path is not None else None

    def get_layout():
        return layout

    fingerprints = warm_fingerprints(home, layout_path, threads, region_geometry=region_geometry,
                                      tiny_layout=tiny_engine is not None, hybrid=hybrid)
    with (socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener,
          ThreadPoolExecutor(max_workers=1) if split else nullcontext() as executor):
        listener.bind(str(path))
        try:
            path.chmod(0o600)
            listener.listen(8)
            while True:
                connection, _ = listener.accept()
                with connection:
                    connection.settimeout(10)
                    try:
                        header = recv_exact(connection, 69)
                        size, mode, fingerprint = struct.unpack("!Ic64s", header)
                        if not (0 < size <= MAX_INPUT_BYTES and fingerprints.get(mode) == fingerprint):
                            continue
                        connection.sendall(b"\x01")
                        content = recv_exact(connection, size)
                        reader = tiny_engine if mode in (b"T", b"F") else engine
                        result = read_page(content, reader, get_layout if mode not in (b"R", b"F") else None,
                                           region_geometry=region_geometry, hybrid=hybrid,
                                           layout_executor=executor if mode == b"T" else None)
                        reply = json.dumps(result, allow_nan=False, ensure_ascii=False).encode()
                        if len(reply) <= MAX_REPLY_BYTES:
                            connection.sendall(struct.pack("!I", len(reply)) + reply)
                    except (EOFError, OSError, ValueError):
                        continue
        finally:
            path.unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("layout", type=Path, nargs="?")
    parser.add_argument("--threads", type=int, choices=(1, 2, 4, 6, 8), default=1)
    parser.add_argument("--socket", type=Path, help="serve bounded local reads using warm models")
    parser.add_argument("--tiny", action="store_true", help="read an English layout page using PP-OCRv6 Tiny")
    args = parser.parse_args()
    geometry_option = os.environ.get("DOXRAY_PPOCR_REGION_GEOMETRY", "0")
    if geometry_option not in {"0", "1"}:
        parser.error("DOXRAY_PPOCR_REGION_GEOMETRY must be 0 or 1")
    tiny_option = os.environ.get("DOXRAY_PPOCR_TINY_LAYOUT", "0")
    if tiny_option not in {"0", "1"}:
        parser.error("DOXRAY_PPOCR_TINY_LAYOUT must be 0 or 1")
    if args.tiny and (args.socket is not None or args.layout is None):
        parser.error("--tiny requires a layout model and a single read")
    hybrid_option = os.environ.get("DOXRAY_PPOCR_HYBRID", "0")
    if hybrid_option not in HYBRID_MARKERS:
        parser.error("invalid DOXRAY_PPOCR_HYBRID profile")
    region_geometry = geometry_option == "1"
    home = Path(__file__).resolve().parent
    models = home / "models"
    runtime = {"EngineConfig.onnxruntime.intra_op_num_threads": args.threads}
    fast_tiny_option = os.environ.get("DOXRAY_PPOCR_FAST_TINY", "0")
    if fast_tiny_option not in {"0", "1"}:
        parser.error("DOXRAY_PPOCR_FAST_TINY must be 0 or 1")
    if args.socket is not None:
        engine = open_engine(models, options_override=runtime)
        tiny_runtime = runtime
        if hybrid_option == "parallel-layout" and args.threads >= 4:
            tiny_runtime = {"EngineConfig.onnxruntime.intra_op_num_threads": args.threads - args.threads // 2}
        want_tiny = (tiny_option == "1" and args.layout is not None) or fast_tiny_option == "1"
        tiny_engine = open_tiny_engine(models, tiny_runtime) if want_tiny else None
        serve(args.socket, home, engine, args.layout, args.threads,
               region_geometry=region_geometry, tiny_engine=tiny_engine, hybrid=hybrid_option)
        return
    engine = open_tiny_engine(models, runtime) if args.tiny else open_engine(models, options_override=runtime)
    recognition_profile(engine, hybrid_option)
    content = sys.stdin.buffer.read(MAX_INPUT_BYTES + 1)

    def get_layout():
        return load_layout(args.layout, threads=args.threads)

    result = read_page(content, engine, get_layout if args.layout is not None else None,
                        region_geometry=region_geometry, hybrid=hybrid_option)
    sys.stdout.write(json.dumps(result, allow_nan=False, ensure_ascii=False))


if __name__ == "__main__":
    main()
