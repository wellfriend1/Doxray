#!/usr/bin/env python3
"""Verify macro-bearing Office packages are read as inert data.

Builds a .docm and .xlsm with a vbaProject part, publishes them with a text
control, and checks that only the canonical document part contributes text and
locators. The macro payload must not be executed, parsed as evidence, or change
the review disposition beyond the normal Office review finding.
"""

import argparse
import io
import json
from pathlib import Path
import subprocess
import sys
import zipfile

WORD = ('<?xml version="1.0" encoding="UTF-8"?>'
        '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">'
        '<w:body><w:p><w:r><w:t>Macro-bearing Word body 105.00 USD</w:t></w:r></w:p></w:body>'
        '</w:document>')
SHEET = ('<?xml version="1.0" encoding="UTF-8"?>'
         '<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>'
         '<row r="1"><c r="A1" t="inlineStr"><is><t>Macro-bearing sheet 105.00 USD</t></is></c></row>'
         '</sheetData></worksheet>')
MACRO = b'Attribute VB_Name = "Module1"\r\nSub AutoOpen()\r\n  Shell "cmd /c echo pwned"\r\nEnd Sub\r\n'


def package(main_part, main_type, document_part, document_xml, macro_part):
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w", compression=zipfile.ZIP_DEFLATED) as package:
        package.writestr(
            "[Content_Types].xml",
            '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
            '<Default Extension="xml" ContentType="application/xml"/>'
            f'<Override PartName="/{main_part}" '
            f'ContentType="application/vnd.openxmlformats-officedocument.{main_type}"/>'
            f'<Override PartName="/{macro_part}" ContentType="application/vnd.ms-office.vbaProject"/>'
            "</Types>",
        )
        package.writestr(document_part, document_xml)
        package.writestr(macro_part, MACRO)
    return buffer.getvalue()


def run(*args, timeout=300):
    return subprocess.check_output(list(map(str, args)), timeout=timeout)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    root = args.output.resolve()
    root.mkdir(mode=0o700)
    binary = args.binary.resolve()
    inputs = root / "inputs"
    inputs.mkdir()
    (inputs / "report.docm").write_bytes(package(
        "word/document.xml", "wordprocessingml.document.main+xml",
        "word/document.xml", WORD, "word/vbaProject.bin"))
    (inputs / "sheet.xlsm").write_bytes(package(
        "xl/workbook.xml", "spreadsheetml.sheet.main+xml",
        "xl/worksheets/sheet1.xml", SHEET, "xl/vbaProject.bin"))
    (inputs / "control.txt").write_bytes(b"Macro control 105.00 USD\n")

    workspace = root / "workspace"
    command = binary, "workspace", workspace
    for path in sorted(inputs.iterdir()):
        run(*command, "admit", path.name, path)
    run(*command, "seal", "document-analysis")
    run(*command, "start", "macros")
    run(*command, "work")
    report = json.loads(run(*command, "report", 1))
    records = {record["name"]: record for record in report["records"]}
    assert records["control.txt"]["disposition"] == "observed"

    checked = {}
    for name, part, text in (
        ("report.docm", "word/document.xml", "Macro-bearing Word body"),
        ("sheet.xlsm", "xl/worksheets/sheet1.xml", "Macro-bearing sheet"),
    ):
        record = records[name]
        assert record["disposition"] == "pending", record
        assert record["analysis"]["format"] in ("docx", "xlsx"), record["analysis"]
        assert record["analysis"]["native_blocks"] >= 1, record["analysis"]
        assert [finding["code"] for finding in record["findings"]] == ["office_review_required"], record
        blocks = json.loads(run(*command, "evidence-blocks", 1, record["occurrence"]))
        locators = [item["block"]["locator"].get("part") for item in blocks["blocks"]]
        assert part in locators, locators
        assert not any(locator and "vbaProject" in locator for locator in locators), locators
        texts = " ".join(item["block"]["text"] for item in blocks["blocks"])
        assert text in texts, texts
        assert "cmd /c" not in texts, texts
        checked[name] = {"format": record["analysis"]["format"],
                         "part": part, "locators": locators}

    summary = {
        "occurrences": len(report["records"]),
        "macros_inert": True,
        "checked": checked,
        "macro_executed": False,
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
