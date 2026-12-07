#!/usr/bin/env python3
"""Measure sparse columns, figure captions and staggered flow on labelled PDFs."""

import argparse
from hashlib import file_digest
import json
from pathlib import Path

import extraction_benchmark as benchmark


def text_row(x, y, text, size=11):
    return f"BT /F1 {size} Tf 1 0 0 1 {x} {y} Tm ({text}) Tj ET\n".encode("ascii")


def figure(x, y, width, height):
    return f"q {width} 0 0 {height} {x} {y} cm /Im0 Do Q\n".encode("ascii")


def one_page_pdf(contents):
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] "
        b"/Resources << /Font << /F1 5 0 R >> /XObject << /Im0 6 0 R >> >> "
        b"/Contents 4 0 R >>",
        f"<< /Length {len(contents)} >>\nstream\n".encode() + contents + b"\nendstream",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        b"<< /Type /XObject /Subtype /Image /Width 2 /Height 2 "
        b"/ColorSpace /DeviceGray /BitsPerComponent 8 /Length 4 >>\n"
        b"stream\n\x10\x7f\xa0\xef\nendstream",
    ]
    output = bytearray(b"%PDF-1.7\n")
    entries = [b"0000000000 65535 f \n"]
    for index, body in enumerate(objects, 1):
        entries.append(f"{len(output):010d} 00000 n \n".encode())
        output.extend(f"{index} 0 obj\n".encode() + body + b"\nendobj\n")
    xref = len(output)
    output.extend(f"xref\n0 {len(entries)}\n".encode() + b"".join(entries))
    output.extend(f"trailer\n<< /Size {len(entries)} /Root 1 0 R >>\n".encode())
    output.extend(f"startxref\n{xref}\n%%EOF\n".encode())
    return output


def cases():
    for i in range(6):
        left = [f"Left report {i} section {row}." for row in range(3 + i % 3)]
        right = [f"Right report {i} topic {row}." for row in range(3 + (i + 1) % 3)]
        spacing = 18 + i * 2
        stream = b"".join(
            text_row(54 + i * 2, 740 - row * spacing, line)
            for row, line in enumerate(left)
        )
        stream += b"".join(
            text_row(298 + i * 6, 740 - row * spacing, line)
            for row, line in enumerate(right)
        )
        yield f"columns-{i + 1}", "sparse-columns", stream, left + right

    for i in range(5):
        heading = f"Quarterly results {i}"
        caption = f"Figure {i + 1}. Distribution of reported cases."
        body = f"The analysis is complete for sample {i}."
        x = 56 + 8 * i
        stream = text_row(x, 740, heading, 16)
        stream += figure(x, 500, 210 + 12 * i, 140 + i * 8)
        stream += text_row(x, 481 - i * 2, caption, 9) + text_row(x, 275, body)
        yield f"figure-{i + 1}", "figures", stream, [heading, caption, body]

    heading = "Field observations"
    first = "Figure 1. Moisture by elevation."
    second = "Figure 2. Samples by surface type."
    conclusion = "The samples were collected on the same day."
    top = text_row(54, 744, heading, 16)
    bottom = text_row(54, 212, conclusion)
    yield "figure-stacked", "figure-layouts", (
        top + figure(54, 550, 225, 140) + text_row(54, 532, first, 9)
        + figure(54, 308, 260, 180) + text_row(54, 290, second, 9) + bottom
    ), [heading, first, second, conclusion]
    yield "figure-side-by-side", "figure-layouts", (
        top + figure(54, 530, 218, 130) + figure(322, 530, 218, 130)
        + text_row(54, 512, first, 9) + text_row(322, 512, second, 9) + bottom
    ), [heading, first, second, conclusion]
    yield "figure-caption-above", "figure-layouts", (
        top + text_row(54, 680, first, 9) + figure(54, 510, 225, 151) + bottom
    ), [heading, first, conclusion]
    yield "figure-caption-wrapped", "figure-layouts", (
        top + figure(54, 530, 280, 132) + text_row(80, 512, second, 9)
        + text_row(80, 499, "The whiskers show the observed range.", 9) + bottom
    ), [heading, second, "The whiskers show the observed range.", conclusion]
    yield "figure-text-before-and-after", "figure-layouts", (
        top + text_row(54, 699, "The charts summarize two sites.")
        + figure(292, 512, 220, 145) + text_row(292, 495, first, 9) + bottom
    ), [heading, "The charts summarize two sites.", first, conclusion]

    for i in range(5):
        lines = [f"Stage {row + 1} of the review {i}." for row in range(6 + i % 2)]
        stream = b"".join(
            text_row(70 if row % 2 == 0 else 310 + i * 6, 737 - row * (20 + i), line)
            for row, line in enumerate(lines)
        )
        yield f"flow-{i + 1}", "staggered-flow", stream, lines


def sha256(file):
    with file.open("rb") as stream:
        return file_digest(stream, "sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path, help="baseline Wellfriend SDK CLI")
    parser.add_argument("candidate", type=Path, help="candidate Wellfriend SDK CLI")
    parser.add_argument("output", type=Path, help="directory for generated PDFs")
    parser.add_argument("--check", type=Path, help="fail if candidate accuracy is below this report")
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    binaries = {"baseline": args.baseline.resolve(), "candidate": args.candidate.resolve()}
    rows = []
    for name, category, contents, lines in cases():
        document = args.output / f"{name}.pdf"
        document.write_bytes(one_page_pdf(contents))
        row = {
            "case": name,
            "category": category,
            "expectedLines": len(lines),
            "sha256": sha256(document),
        }
        for label, binary in binaries.items():
            benchmark.WELLFRIENDPDF = str(binary)
            text, _, error = benchmark.wellfriendpdf_text(str(document))
            if text is None:
                raise RuntimeError(f"{label} could not parse {name}: {error}")
            scores = benchmark.wellfriendpdf_score({
                "ref_text": "\n".join(lines),
                "hyp_text": text,
            })
            if "_error" in scores:
                raise RuntimeError(f"{label} could not score {name}: {scores['_error']}")
            row[label] = scores
        rows.append(row)
    report = {
        "binarySha256": {label: sha256(binary) for label, binary in binaries.items()},
        "cases": rows,
    }
    print(json.dumps(report, indent=2))
    if args.check:
        actual = {row["case"]: row for row in rows}
        failures = []
        for expected in json.loads(args.check.read_text())["cases"]:
            name = expected["case"]
            row = actual.get(name)
            if row is None or row["sha256"] != expected["sha256"]:
                failures.append(f"{name} fixture is missing or has changed")
                continue
            for metric in ("char_accuracy", "word_accuracy"):
                if row["candidate"][metric] < expected["candidate"][metric]:
                    failures.append(
                        f"{name} {metric} fell from {expected['candidate'][metric]:.2%} "
                        f"to {row['candidate'][metric]:.2%}"
                    )
        if failures:
            raise SystemExit("\n".join(failures))


if __name__ == "__main__":
    main()
