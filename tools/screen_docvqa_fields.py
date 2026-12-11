#!/usr/bin/env python3
"""Measure local answers to DocVQA questions without passing answers to Doxray."""

import argparse
from bisect import bisect_right
from collections import Counter
from contextlib import nullcontext
import hashlib
import json
import os
from pathlib import Path
import re
import time

from qualify_curated_receipts import resolve_under, sha256
from qualify_hybrid_accuracy import FORMATS, normalized, write_json
from qualify_rotating_accuracy import process, warm_worker


QUESTION = re.compile(
    r"(?i)^(?:what|which)\s+(?:is|was|are)\s+(?:the\s+)?"
    r"(?P<label>.+?)(?:\s+(?:on|in|of)\s+(?:this|the)\s+(?:document|page|invoice|receipt|form))?\?$"
)
PRINTABLE_LABEL = re.compile(r"[A-Za-z][A-Za-z0-9 /-]{1,59}\Z")
LABELS = {
    "invoice number": ("Invoice number", ["Invoice no", "Invoice #"]),
    "invoice date": ("Invoice date", ["Date of invoice"]),
    "purchase order number": ("Purchase order number", ["PO number", "PO no", "P.O. #"]),
    "receipt number": ("Receipt number", ["Receipt no"]),
    "due date": ("Due date", ["Payment due"]),
    "total amount": ("Total amount", ["Total", "Amount due"]),
}
SEMANTIC_WORDS = {"according", "appears", "color", "displayed", "located", "mentioned",
                  "printed", "shown", "written", "represented"}
QUERY_STOP = {"the", "this", "that", "what", "which", "of", "in", "is", "are", "was", "on", "a", "an"}
LOCAL_QA_DIGESTS = {
    "tokenizer.json": "343989712a36cd8b253efeaf8baf6a08b9d2583f78e395e83832e8ee9f8d8ee1",
    "model_quantized.onnx": "fb134f63a53c22ce070ccaedd3a299b57ed546e71ab391579e418e8d0bd69ee6",
}
LAYOUT_QA_WEIGHT_SHA = "4701d46621fc4a83f62c16246805be8b410ad17cae6038cade6b363b860a5f9b"
LAYOUT_TOKENIZER_GIT_BLOB = "bd0a3c6dd8dd35c62a99f1ef931c95b03c685a58"
YEAR = re.compile(r"(?:1[6789]\d\d|20\d\d|21\d\d)")
DATE = re.compile(r"(?i)(?:\d{1,4}[/.-]\d{1,2}(?:[/.-]\d{1,4})?|"
                  r"(?:\d{1,2}(?:st|nd|rd|th)?\s+)?(?:jan(?:uary)?|feb(?:ruary)?|mar(?:ch)?|"
                  r"apr(?:il)?|may|jun(?:e)?|jul(?:y)?|aug(?:ust)?|sep(?:tember)?|oct(?:ober)?|"
                  r"nov(?:ember)?|dec(?:ember)?)(?:[\s,]+\d{1,4}(?:st|nd|rd|th)?)"
                  r"(?:[\s,]+\d{2,4})?)")
PHONE = re.compile(r"\+?(?=(?:\D*\d){7,16}\D*$)[0-9 ()+.-]+")
EMAIL = re.compile(r"(?i)[a-z0-9._%+-]+@[a-z0-9.-]+\.[a-z]{2,}")


def answer_pattern(question):
    question = question.casefold()
    if re.match(r"^(?:in\s+)?(?:what|which)\s+year\b", question):
        return YEAR
    if re.search(r"\b(?:what|which)\s+(?:is\s+the\s+|was\s+the\s+)?(?:\w+\s+)?date\b", question):
        return DATE
    if re.search(r"\b(?:fax|phone|telephone)\s+(?:number|no\.)", question):
        return PHONE
    if re.search(r"\b(?:e-mail|email)\s+address\b", question):
        return EMAIL
    return None


def compile_field(index, question):
    match = QUESTION.fullmatch(" ".join(question.split()))
    if match is None:
        return None
    candidate = match["label"]
    if (not PRINTABLE_LABEL.fullmatch(candidate) or len(candidate.split()) > 6
            or SEMANTIC_WORDS.intersection(candidate.lower().split())):
        return None
    name, aliases = LABELS.get(candidate.lower(), (candidate, []))
    words = set(candidate.lower().split())
    kind = "date" if "date" in words else "money" if {"total", "amount"} <= words else "text"
    return {"id": f"answer_{index}", "kind": kind, "label": name, "aliases": aliases,
            "description": "Read the value bound to this printed field."}


def answer_outcome(field, source, expected):
    values = set()
    for record in source.get("records", []):
        item = record["fields"].get(field)
        if item and item.get("value"):
            values.add(normalized(item["value"]))
    if not values:
        return "missing"
    if len(values) != 1:
        return "ambiguous"
    return "correct" if values <= expected else "wrong"


def count_answers(counts, outcomes, question_count):
    counts["without_reference"] += question_count - len(outcomes)
    counts["labeled_questions"] += len(outcomes)
    for answer in outcomes:
        counts[f"candidate_{answer['candidate']}"] += 1
        counts[f"verified_{answer['verified']}"] += 1
        if answer.get("reference_span_in_retained_ocr"):
            counts["reference_span_present"] += 1
            counts[f"reference_span_present_{answer['candidate']}"] += 1


def contexts(source, layout=False):
    result = []
    for receipt in source.get("local_ocr", []):
        if receipt["crop"] != [0, 0, *receipt["size"]]:
            continue
        text = ""
        anchors = []
        boxes = []
        width, height = receipt["size"]
        for index, line in enumerate(receipt["lines"]):
            value = line["text"]
            if not value or len(value) > 1200:
                continue
            if text and len(text) + len(value) > 1200:
                result.append((text, anchors, boxes))
                text = ""
                anchors = []
                boxes = []
            offset = len(text)
            text += value + "\n"
            anchors.append((offset, offset + len(value), receipt["id"], index, value, line["bounds"]))
            if layout:
                encoded = value.encode()
                for word in line["words"]:
                    start = offset + len(encoded[:word["start"]].decode())
                    end = offset + len(encoded[:word["end"]].decode())
                    bounds = [min(1000, round(1000 * pixel / size))
                              for pixel, size in zip(word["bounds"], (width, height, width, height), strict=True)]
                    boxes.append((start, end, bounds))
        if text:
            result.append((text, anchors, boxes))
    return result


def exact_span(evidence, start, end, multiline):
    covered = [line for line in evidence if line[0] < end and start < line[1]]
    if not covered or not covered[0][0] <= start or not end <= covered[-1][1]:
        return None
    if len(covered) > 1:
        if not multiline or len(covered) > 3:
            return None
        for above, below in zip(covered, covered[1:]):
            [left, top, right, bottom], [next_left, next_top, next_right, next_bottom] = above[5], below[5]
            overlap = min(right, next_right) - max(left, next_left)
            height = max(bottom - top, next_bottom - next_top)
            if (above[2] != below[2] or above[3] + 1 != below[3] or next_top <= top
                    or not -height // 4 <= next_top - bottom <= height
                    or 2 * overlap < min(right - left, next_right - next_left)):
                return None
    pieces = []
    spans = []
    for first, last, _, index, value, _ in covered:
        left, right = max(first, start) - first, min(last, end) - first
        part = value[left:right]
        if not part.strip():
            return None
        pieces.append(part)
        spans.append({"line": index, "start": len(value[:left].encode()), "end": len(value[:right].encode())})
    identity = {"receipt_id": covered[0][2]}
    return " ".join(pieces), {**identity, **(spans[0] if len(spans) == 1 else {"parts": spans})}


class LocalSpanReader:
    def __init__(self, directory, typed, layout=False, batched=False, multiline=False):
        import numpy as np
        import onnxruntime
        from tokenizers import Tokenizer

        model = directory / ("model_int8.onnx" if layout else "model_quantized.onnx")
        tokenizer = directory / "tokenizer.json"
        self.model_hashes = {path.name: sha256(path) for path in (tokenizer, model)}
        if layout:
            blob = tokenizer.read_bytes()
            digest = hashlib.sha1(f"blob {len(blob)}\0".encode() + blob).hexdigest()
            if self.model_hashes[model.name] != LAYOUT_QA_WEIGHT_SHA or digest != LAYOUT_TOKENIZER_GIT_BLOB:
                raise ValueError("LayoutLM weights or tokenizer differ from the pinned files")
        elif self.model_hashes != LOCAL_QA_DIGESTS:
            raise ValueError("local QA weights or tokenizer differ from the pinned model")
        self.np = np
        self.typed = typed
        self.layout = layout
        self.batched = batched
        self.multiline = multiline
        self.tokenizer = Tokenizer.from_file(str(tokenizer))
        self.tokenizer.enable_truncation(max_length=384, strategy="only_second")
        options = onnxruntime.SessionOptions()
        options.intra_op_num_threads = 4
        options.inter_op_num_threads = 1
        self.session = onnxruntime.InferenceSession(str(model), sess_options=options,
                                                   providers=["CPUExecutionProvider"])
        self.inputs = [item.name for item in self.session.get_inputs()]

    def encode_window(self, question, text, boxes):
        encoding = self.tokenizer.encode(question, text)
        candidates = {"input_ids": encoding.ids, "attention_mask": encoding.attention_mask,
                      "token_type_ids": encoding.type_ids}
        if self.layout:
            locations = []
            word_starts = [box[0] for box in boxes]
            for offset, identity, token in zip(encoding.offsets, encoding.sequence_ids,
                                               encoding.tokens, strict=True):
                location = [1000] * 4 if token == "[SEP]" else [0] * 4
                if identity == 1:
                    index = bisect_right(word_starts, offset[0]) - 1
                    if index >= 0 and offset[0] < boxes[index][1]:
                        location = boxes[index][2]
                locations.append(location)
            candidates["bbox"] = locations
        return encoding, candidates

    def evaluate(self, candidates):
        length = max(len(item["input_ids"]) for item in candidates)
        pad = self.tokenizer.token_to_id("[PAD]") or 0
        tokens = {"input_ids": pad, "attention_mask": 0, "token_type_ids": 0, "bbox": [0] * 4}
        inputs = {
            name: self.np.array([item[name] + [tokens[name]] * (length - len(item[name]))
                                 for item in candidates], dtype=self.np.int64)
            for name in self.inputs
        }
        starts, ends = self.session.run(["start_logits", "end_logits"], inputs)
        return zip(starts, ends, strict=True)

    def query(self, question, windows):
        if (not windows or not 0 < len(question) <= 512
                or len(self.tokenizer.encode(question, add_special_tokens=False).ids) > 150):
            return None
        terms = set(re.findall(r"\w+", question.casefold())) - QUERY_STOP
        pattern = answer_pattern(question) if self.typed else None
        ranked = sorted(windows, key=lambda block: -len(terms.intersection(re.findall(r"\w+", block[0].casefold()))))
        selected = ranked[:1 if self.typed else 3]
        encoded = [self.encode_window(question, text, boxes) for text, _, boxes in selected]
        if self.batched:
            predictions = self.evaluate([candidates for _, candidates in encoded])
        else:
            predictions = (next(self.evaluate([candidates])) for _, candidates in encoded)
        answer = None
        best = float("-inf")
        for (text, evidence, _), (encoding, _), (starts, ends) in zip(
            selected, encoded, predictions, strict=True,
        ):
            context_tokens = [index for index, sequence in enumerate(encoding.sequence_ids) if sequence == 1]
            top_starts = sorted(context_tokens, key=lambda index: -starts[index])[:12]
            top_ends = sorted(context_tokens, key=lambda index: -ends[index])[:12]
            for left in top_starts:
                for right in top_ends:
                    score = float(starts[left] + ends[right] - starts[0] - ends[0])
                    if not left <= right <= left + 24:
                        continue
                    start, end = encoding.offsets[left][0], encoding.offsets[right][1]
                    if start >= end or end - start > 160:
                        continue
                    if score <= best and not self.typed:
                        continue
                    grounded = exact_span(evidence, start, end, self.multiline)
                    if grounded is None:
                        continue
                    value, locator = grounded
                    if pattern and not pattern.fullmatch(value.strip()):
                        continue
                    if self.typed:
                        # Prefer the OCR line that also prints the question's
                        # landmarks; it is stronger evidence than window rank.
                        original = next(item[4] for item in evidence if item[3] == locator["line"])
                        line_terms = re.findall(r"\w+", original.casefold())
                        score += min(3, len(terms.intersection(line_terms))) * .75
                    if score <= best:
                        continue
                    answer = (value, locator)
                    best = score
        return answer


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("volume", type=Path)
    parser.add_argument("output", type=Path)
    models = parser.add_mutually_exclusive_group()
    models.add_argument("--local-qa", type=Path, help="use a local OCR-grounded span reader")
    models.add_argument("--layout-qa", type=Path, help="use LayoutLM with word boxes on validation data only")
    parser.add_argument("--layout-batched", action="store_true",
                        help="evaluate a question's LayoutLM windows in one CPU call")
    parser.add_argument("--adjacent-lines", action="store_true",
                        help="allow exact answer spans across adjacent lines in one column")
    parser.add_argument("--compact-tesseract", type=Path, metavar="TESSDATA",
                        help="use compact best-pack Tesseract in place of PP-OCR")
    parser.add_argument("--typed-qa", action="store_true",
                        help="constrain unambiguous answer shapes and rerank printed label lines")
    args = parser.parse_args()
    if args.typed_qa and not args.local_qa:
        parser.error("--typed-qa requires --local-qa")
    if args.layout_batched and not args.layout_qa:
        parser.error("--layout-batched requires --layout-qa")
    if args.adjacent_lines and not args.layout_qa:
        parser.error("--adjacent-lines requires --layout-qa")
    if args.compact_tesseract and not args.layout_qa:
        parser.error("--compact-tesseract requires --layout-qa")
    args.output.mkdir(mode=0o700, exist_ok=True)
    round_path = args.volume / "doxray-qualification/rotating-200k-real-v2/round-000004"
    selected = sorted(
        (row for raw in (round_path / "sample.jsonl").read_bytes().splitlines()
         if (row := json.loads(raw))["source"] == "docvqa"),
        key=lambda row: row["sha1"],
    )[:24]
    counts = Counter()
    model = args.layout_qa or args.local_qa
    reader = LocalSpanReader(model, args.typed_qa, layout=bool(args.layout_qa),
                             batched=args.layout_batched, multiline=args.adjacent_lines) if model else None
    mode = ("layout-validation-batched" if args.layout_batched else "layout-validation" if args.layout_qa
            else "typed-span-reader" if args.typed_qa
            else "local-span-reader" if reader else "printed-label-compiler")
    if args.adjacent_lines:
        mode += "-adjacent-lines"
    if args.compact_tesseract:
        args.compact_tesseract = args.compact_tesseract.resolve(strict=True)
        os.environ.pop("DOXRAY_PPOCR_HOME", None)
        os.environ["DOXRAY_TESSDATA"] = str(args.compact_tesseract)
        os.environ["DOXRAY_TESSERACT_COMPACT"] = "1"
        mode += "-tesseract"
    with ((args.output / "pages.jsonl").open("a+b") as stream,
          nullcontext() if args.compact_tesseract else warm_worker(args.output)):
        stream.seek(0)
        prior = []
        while line := stream.readline():
            if not line.endswith(b"\n"):
                stream.truncate(stream.tell() - len(line))
                break
            prior.append(json.loads(line))
        if len(prior) > len(selected):
            raise ValueError("retained evidence is longer than the planned screen")
        for position, row in enumerate(selected):
            sidecar = resolve_under(args.volume / "pool", row["sidecar"]).read_bytes()
            qa = json.loads(sidecar)["qa"]
            if args.layout_qa:
                validation = [item for item in qa if item.get("data_split") == "val"]
                counts["excluded_nonvalidation_questions"] += len(qa) - len(validation)
                qa = validation
            annotation_sha256 = hashlib.sha256(sidecar).hexdigest()
            if position < len(prior):
                previous = prior[position]
                if (previous["sha1"] != row["sha1"] or previous["annotation_sha256"] != annotation_sha256
                        or previous.get("mode", "printed-label-compiler") != mode):
                    raise ValueError("retained observation belongs to a different source or reference")
                count_answers(counts, previous["question_outcomes"], len(qa))
                continue
            fields = [field for index, item in enumerate(qa)
                      if (field := compile_field(index, item["question"])) is not None][:16]
            if reader and qa:
                fields = [{"id": "page_title", "kind": "text", "label": "Title",
                           "description": "Read the printed title if present."}]
            field_ids = {field["id"] for field in fields}
            observation = {"id": row["id"], "sha1": row["sha1"],
                           "annotation_sha256": annotation_sha256, "mode": mode}
            source = {}
            if fields:
                # The request consists of labels compiled from questions.
                # Answer strings are accessed only after extraction returns.
                request = {"revision": 1, "max_calls": 0, "selection": {"kind": "custom", "plan": {
                    "fields": fields, "formats": FORMATS, "recognize": True, "ocr_languages": ["eng"],
                }}}
                image = resolve_under(args.volume / "curated", row["curated_path"])
                with image.open("rb") as file:
                    if hashlib.file_digest(file, "sha1").hexdigest() != row["sha1"]:
                        raise ValueError("curated source changed")
                source = process(args.binary, args.output, image, sha256(image), request, observation)
            answers = []
            windows = contexts(source, layout=bool(args.layout_qa)) if reader else []
            retained_lines = {normalized(anchor[4]) for _, anchors, _ in windows for anchor in anchors}
            started = time.monotonic()
            predictions = [reader.query(item["question"], windows) for item in qa] if reader else []
            observation["qa_wall_seconds"] = time.monotonic() - started if reader else None
            for index, item in enumerate(qa):
                target = {normalized(answer) for answer in (item.get("answers") or [])
                          if isinstance(answer, str) and answer.strip()}
                if not target:
                    continue
                field = f"answer_{index}"
                if reader:
                    predicted = predictions[index]
                    candidate = ("correct" if normalized(predicted[0]) in target else "wrong") if predicted else "missing"
                    grounding = predicted[1] if predicted else None
                else:
                    candidate = answer_outcome(field, source, target) if field in field_ids else "unsupported_question"
                    grounding = None
                verified = "review_required" if candidate == "correct" and (
                    reader or source.get("required_data") != "verified"
                ) else candidate
                has_reference_span = reader is not None and any(
                    re.search(rf"(?<!\w){re.escape(reference)}(?!\w)", line)
                    for reference in target if reference for line in retained_lines
                )
                answers.append({"question_id": item["questionId"], "candidate": candidate,
                                "verified": verified, "grounding": grounding,
                                "reference_span_in_retained_ocr": has_reference_span})
            observation["question_outcomes"] = answers
            count_answers(counts, answers, len(qa))
            stream.write((json.dumps(observation) + "\n").encode())
            stream.flush()
    report = {
        "documents": len(selected), "results": counts, "provider_calls": 0, "mode": mode,
        "stage": "DocVQA question-plan development screen; independent of the rotating gate",
    }
    if reader:
        report["reader_sha256"] = reader.model_hashes
    if args.compact_tesseract:
        report["tessdata_sha256"] = sha256(args.compact_tesseract / "eng.traineddata")
    write_json(args.output / "summary.json", report)
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
