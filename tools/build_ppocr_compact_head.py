#!/usr/bin/env python3
"""Build a development-only PP-OCRv6 Tiny head for predominantly Latin pages."""

import argparse
import hashlib
import json
from pathlib import Path
import unicodedata

import onnx
from onnx import numpy_helper

from ppocr_worker import V6_TINY_MODELS


EXCLUDED_SCRIPTS = (
    "CJK UNIFIED IDEOGRAPH", "CJK COMPATIBILITY IDEOGRAPH",
    "HANGUL ", "HIRAGANA LETTER ", "KATAKANA LETTER ", "BOPOMOFO LETTER ",
)


def compact(source, output):
    with source.open("rb") as stream:
        original_hash = hashlib.file_digest(stream, "sha256").hexdigest()
    if original_hash != V6_TINY_MODELS["Rec"][1]:
        raise ValueError("expected the pinned PP-OCRv6 Tiny recognizer")
    model = onnx.load(source)
    graph = model.graph
    vocabulary, = [item for item in model.metadata_props if item.key == "character"]
    symbols = vocabulary.value.splitlines()
    # RapidOCR adds the blank at zero and a space at the end. Keep both
    # classes and preserve the relative ordering of every remaining class.
    indices = [0, *(index for index, value in enumerate(symbols, 1)
                    if not any(unicodedata.name(char, "").startswith(EXCLUDED_SCRIPTS)
                               for char in value)), len(symbols) + 1]
    nodes = list(graph.node)[-4:]
    if ([node.op_type for node in nodes] != ["MatMul", "Add", "Identity", "Softmax"]
            or any(first.output[0] != second.input[0] for first, second in zip(nodes, nodes[1:]))
            or nodes[-1].output[0] != graph.output[0].name):
        raise ValueError("unexpected recognizer output graph")
    weights, bias = (next(item for item in graph.initializer if item.name == node.input[1])
                     for node in nodes[:2])
    classes = len(symbols) + 2
    if list(weights.dims) != [80, classes] or list(bias.dims) != [classes]:
        raise ValueError("unexpected recognizer projection shape")
    weights.CopyFrom(numpy_helper.from_array(numpy_helper.to_array(weights)[:, indices], weights.name))
    bias.CopyFrom(numpy_helper.from_array(numpy_helper.to_array(bias)[indices], bias.name))
    for value in graph.value_info:
        if value.name in {node.output[0] for node in nodes}:
            value.type.tensor_type.shape.dim[-1].dim_value = len(indices)
    graph.output[0].type.tensor_type.shape.dim[-1].dim_value = len(indices)
    vocabulary.value = "\n".join(symbols[index - 1] for index in indices[1:-1])
    onnx.checker.check_model(model, full_check=True)
    with output.open("xb") as stream:
        stream.write(model.SerializeToString())
    with output.open("rb") as stream:
        output_hash = hashlib.file_digest(stream, "sha256").hexdigest()
    return {"source_sha256": original_hash, "sha256": output_hash,
            "input_classes": classes, "output_classes": len(indices)}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    print(json.dumps(compact(args.source, args.output)))
