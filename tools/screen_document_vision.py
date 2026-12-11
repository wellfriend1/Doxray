#!/usr/bin/env python3
"""Score an offline document-vision model against paired development pages."""

import argparse
import base64
from collections import defaultdict
import hashlib
from io import BytesIO
from itertools import islice
import json
from pathlib import Path
import re
import subprocess
import time
from urllib.error import HTTPError, URLError
from urllib.request import ProxyHandler, Request, build_opener
import zipfile

from PIL import Image, ImageOps
from rapidfuzz.distance.Levenshtein import distance

from ppocr_worker import detect_layout, load_layout, open_engine
from qualify_hybrid_accuracy import normalized, write_json
from screen_doclayout_order import development_pages, layout_order, line_units
from screen_neural_ocr import examples as receipt_examples


SPOTTING_ENTRY = re.compile(
    r"(?P<text>[^<]+?)(?P<coords>(?:<\|LOC_[0-9]{1,4}\|>){8})(?!<\|LOC_)",
)
SPOTTING_COORDINATE = re.compile(r"<\|LOC_([0-9]{1,4})\|>")
SPOTTING_MARKER = re.compile(r"<\|(?:TEXT_START|TEXT_END|LOC_BEGIN|LOC_END|im_start|im_end|endoftext)\|>")


def spotted_lines(response):
    source = SPOTTING_MARKER.sub("", response).rstrip().removesuffix("</s>")
    observations = []
    cursor = 0
    for entry in SPOTTING_ENTRY.finditer(source):
        if source[cursor:entry.start()].strip():
            break
        coords = [int(value) for value in SPOTTING_COORDINATE.findall(entry["coords"])]
        xs, ys = coords[::2], coords[1::2]
        text = entry["text"].strip()
        if not (text and max(coords) <= 1000 and min(xs) < max(xs) and min(ys) < max(ys)):
            break
        observations.append({"text": text, "quadrilateral_1000": list(zip(xs, ys))})
        cursor = entry.end()
    return observations, bool(source[cursor:].strip())


def verify_file(path, expected):
    with path.open("rb") as stream:
        observed = hashlib.file_digest(stream, "sha256").hexdigest()
    if observed != expected:
        raise ValueError(f"unexpected model hash for {path}")
    return observed


def ready(worker, opener, endpoint):
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        if worker.poll() is not None:
            raise RuntimeError(f"llama-server exited during startup with code {worker.returncode}")
        try:
            with opener.open(f"{endpoint}/health", timeout=2) as reply:
                if json.load(reply)["status"] == "ok":
                    return
        except (URLError, TimeoutError):
            pass
        time.sleep(.5)
    raise TimeoutError("local inference server did not become ready")


def model_input(payload):
    with Image.open(BytesIO(payload)) as original:
        image = ImageOps.exif_transpose(original).convert("RGB")
        image.thumbnail((1540, 1540), Image.Resampling.LANCZOS)
        with BytesIO() as stream:
            image.save(stream, "PNG")
            return stream.getvalue()


def infer(opener, endpoint, pixels, prompt, max_tokens):
    data_url = "data:image/png;base64," + base64.b64encode(pixels).decode("ascii")
    content = [{"type": "image_url", "image_url": {"url": data_url}}]
    if prompt:
        content.append({"type": "text", "text": prompt})
    request = Request(
        f"{endpoint}/v1/chat/completions",
        data=json.dumps({
            "model": "qualification", "messages": [{"role": "user", "content": content}],
            "max_tokens": max_tokens, "temperature": 0, "seed": 0, "cache_prompt": False,
        }).encode(),
        headers={"Content-Type": "application/json"},
    )
    start = time.monotonic()
    try:
        with opener.open(request, timeout=360) as reply:
            response = reply.read(512 * 1024 + 1)
        if len(response) > 512 * 1024:
            raise RuntimeError("local model response exceeded bound")
        result = json.loads(response)
        choice, = result["choices"]
        transcript = choice["message"]["content"]
        if not isinstance(transcript, str):
            raise TypeError("local model did not return text")
        finish = choice["finish_reason"]
        tokens = result.get("usage", {}).get("completion_tokens", 0)
        if finish not in {"stop", "length"}:
            raise RuntimeError(f"unexpected model finish reason {finish!r}")
        return transcript, finish, tokens, time.monotonic() - start
    except HTTPError as error:
        preview = error.read(2048).decode(errors="replace")
        raise RuntimeError(f"local inference returned HTTP {error.code}: {preview}") from error


def samples(volume, manifest, doc_count, receipt_count, selected, skip):
    frozen = [json.loads(line) for line in manifest.read_bytes().splitlines()]
    corpus = volume / "doxray-corpora-ext/doclaynet"
    if "doclaynet" in selected:
        with (zipfile.ZipFile(corpus / "DocLayNet_core.zip") as images,
              zipfile.ZipFile(corpus / "DocLayNet_extra.zip") as references):
            for name, pixels, digest, reference_hash, transcript in islice(
                development_pages(images, references, frozen), skip, skip + doc_count,
            ):
                yield "doclaynet", name, pixels, digest, reference_hash, transcript
    if not selected.intersection({"cord", "sroie"}):
        return
    counts = defaultdict(int)
    for corpus, image, pixels, digest, transcript in receipt_examples(
        volume / "pool", {row["sha256"] for row in frozen},
    ):
        if corpus not in selected:
            continue
        index = counts[corpus]
        counts[corpus] += 1
        if not skip <= index < skip + receipt_count:
            continue
        label_bytes = image.with_suffix(".json").read_bytes()
        yield corpus, image.name, pixels, digest, hashlib.sha256(label_bytes).hexdigest(), transcript


def baseline_text(engine, layout, corpus, pixels):
    recognition = engine(pixels, return_word_box=True)
    lines = line_units(recognition)
    indices = range(len(lines))
    if lines and corpus == "doclaynet":
        indices = layout_order(lines, detect_layout(layout, recognition.img))
    return normalized(" ".join(lines[index][0] for index in indices))


def metrics(rows):
    total = sum(row["reference_chars"] for row in rows)
    return {
        "pages": len(rows),
        "baseline_character_error_rate": sum(row["baseline_edits"] for row in rows) / total,
        "vision_character_error_rate": sum(row["vision_edits"] for row in rows) / total,
        "vision_exact": sum(row["vision_edits"] == 0 for row in rows),
        "blank": sum(not row["vision_chars"] for row in rows),
        "truncated": sum(row["finish_reason"] == "length" for row in rows),
        "improved": sum(row["vision_edits"] < row["baseline_edits"] for row in rows),
        "regressed": sum(row["vision_edits"] > row["baseline_edits"] for row in rows),
        "mean_vision_seconds": sum(row["vision_seconds"] for row in rows) / len(rows),
    }


def run(args):
    model_hash = verify_file(args.model, args.model_sha256)
    projector_hash = verify_file(args.projector, args.projector_sha256)
    selected = set(args.corpus or ("doclaynet", "cord", "sroie"))
    if not (1 <= args.doc_pages <= 36 and 1 <= args.receipt_pages <= 18) or args.skip < 0:
        raise ValueError("development screen requires 1–36 document and 1–18 receipt pages per corpus")
    if selected.intersection({"cord", "sroie"}) and args.skip + args.receipt_pages > 18:
        raise ValueError("receipt selection exceeds the 18-page per-corpus development sample")
    args.output.mkdir(mode=0o700)
    engine = open_engine(args.ppocr_models)
    layout = load_layout(args.layout)
    opener = build_opener(ProxyHandler({}))
    endpoint = f"http://127.0.0.1:{args.port}"
    started = time.monotonic()
    prompt = "Spotting:" if args.spotting else args.prompt
    server_options = ["--special"] if args.spotting else []
    with (args.output / "server.stderr").open("w") as errors:
        with subprocess.Popen([
            args.binary, "--model", args.model, "--mmproj", args.projector, "--alias", "qualification",
            "--host", "127.0.0.1", "--port", str(args.port), "--threads", str(args.threads),
            "--threads-batch", str(args.threads), "--ctx-size", "8192", "--parallel", "1",
            "--temp", "0", "--no-warmup", *server_options,
        ], stdin=subprocess.DEVNULL, stdout=errors, stderr=errors) as worker:
            try:
                ready(worker, opener, endpoint)
                rows = []
                with (args.output / "pages.jsonl").open("w", encoding="utf-8") as report:
                    for corpus, name, pixels, digest, label_hash, ref in samples(
                        args.volume, args.frozen, args.doc_pages, args.receipt_pages, selected, args.skip,
                    ):
                        baseline = baseline_text(engine, layout, corpus, pixels)
                        image = model_input(pixels)
                        transcript, finish, tokens, elapsed = infer(
                            opener, endpoint, image, prompt, 4096 if args.spotting else 3072,
                        )
                        if args.spotting:
                            positioned, malformed = spotted_lines(transcript)
                            found = normalized(" ".join(line["text"] for line in positioned))
                        else:
                            found = normalized(transcript)
                        row = {
                            "corpus": corpus, "name": name, "source_sha256": digest, "reference_sha256": label_hash,
                            "submitted_image_sha256": hashlib.sha256(image).hexdigest(),
                            "reference_chars": len(ref), "baseline_edits": distance(ref, baseline),
                            "vision_edits": distance(ref, found), "vision_chars": len(found),
                            "finish_reason": finish, "completion_tokens": tokens, "vision_seconds": elapsed,
                            "vision_transcript": transcript,
                        }
                        if args.spotting:
                            row.update({"positioned_lines": positioned, "malformed_spotting_tail": malformed})
                        report.write(json.dumps(row, ensure_ascii=False) + "\n")
                        report.flush()
                        rows.append(row)
                        print(f"{len(rows)} {corpus} {elapsed:.2f}s ({finish})", flush=True)
            finally:
                if worker.poll() is None:
                    worker.terminate()
                    try:
                        worker.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        worker.kill()
    assert len(rows) == sum(args.doc_pages if corpus == "doclaynet" else args.receipt_pages for corpus in selected)
    cgroup = next(line[3:] for line in Path("/proc/self/cgroup").read_text().splitlines() if line.startswith("0::"))
    controls = Path("/sys/fs/cgroup") / cgroup.lstrip("/")
    cpu = dict(line.split() for line in (controls / "cpu.stat").read_text().splitlines())
    summary = {
        "model_sha256": model_hash, "projector_sha256": projector_hash, "prompt": prompt,
        "development_corpora": sorted(selected), "skipped_pages_per_corpus": args.skip,
        "outside_provider_calls": 0, "local_calls": len(rows), "elapsed_seconds": time.monotonic() - started,
        "cpu_seconds": int(cpu["usage_usec"]) / 1e6, "memory_peak_bytes": int((controls / "memory.peak").read_text()),
        "combined": metrics(rows),
        "by_corpus": {corpus: metrics([row for row in rows if row["corpus"] == corpus])
                      for corpus in sorted(selected)},
    }
    if args.spotting:
        summary["spotting"] = {
            "nonempty_positioned_pages": sum(bool(row["positioned_lines"]) for row in rows),
            "positioned_lines": sum(len(row["positioned_lines"]) for row in rows),
            "malformed_tails": sum(row["malformed_spotting_tail"] for row in rows),
        }
    write_json(args.output / "summary.json", summary)
    print(json.dumps(summary, indent=2))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("binary", "model", "projector", "ppocr_models", "layout", "volume", "frozen", "output"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--model-sha256", required=True)
    parser.add_argument("--projector-sha256", required=True)
    parser.add_argument("--doc-pages", type=int, default=8)
    parser.add_argument("--receipt-pages", type=int, default=4)
    parser.add_argument("--corpus", choices=("doclaynet", "cord", "sroie"), action="append")
    parser.add_argument("--skip", type=int, default=0, help="skip earlier pages in each development cohort")
    parser.add_argument("--threads", type=int, default=3)
    parser.add_argument("--port", type=int, default=18113)
    task = parser.add_mutually_exclusive_group()
    task.add_argument("--prompt", default="")
    task.add_argument("--spotting", action="store_true")
    run(parser.parse_args())


if __name__ == "__main__":
    main()
