#!/usr/bin/env python3
"""Verify invoice identity duplicates and non-forced totals.

Publishes one authoritative PO and six invoices: a valid invoice, a byte-identical
copy, a distinct document with the same buyer/supplier/number, the same number
from another supplier, a tax-inclusive total and a partial total. Only the copy
and the conflicting identity may be flagged as duplicates; mismatched totals must
stay unverified rather than being forced through subtotal+tax.
"""

import argparse
import json
from pathlib import Path
import subprocess
import sys


def invoice(number, supplier, total, tax, line="L01 SKU1 EA 2 50.00", buyer="B01", po="P01"):
    return (
        "field,value\n"
        "Type,Invoice\n"
        f"Number,{number}\n"
        f"Buyer,{buyer}\n"
        f"Supplier,{supplier}\n"
        f"PO,{po}\n"
        "Date,2026-12-01\n"
        f"Line,{line}\n"
        f"Tax,{tax}\n"
        "Discount,None\n"
        f"Total,{total}\n"
    ).encode()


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
    (inputs / "po.csv").write_bytes(
        b"po_id,buyer,supplier,po_ref,active,line_id,sku,uom,currency,quantity,unit_price\n"
        b"P01A,B01,S01,P01,true,L01,SKU1,EA,USD,2,50.00\n"
        b"P02A,B01,S01,P02,true,L01,SKU2,EA,USD,1,20.00\n"
    )
    valid = invoice("INV-9", "S01", "105.00 USD", "5.00")
    sources = {
        "po.csv": (inputs / "po.csv").read_bytes(),
        "valid.csv": valid,
        "copy.csv": valid,
        "conflict.csv": invoice("INV-9", "S01", "100.00 USD", "None",
                                line="L01 SKU1 EA 1 100.00"),
        "valid-unique.csv": invoice("INV-20", "S01", "20.00 USD", "None",
                                    line="L01 SKU2 EA 1 20.00", po="P02"),
        "dup-a.csv": invoice("INV-30", "S01", "20.00 USD", "None",
                             line="L01 SKU2 EA 1 20.00", po="P02"),
        "dup-b.csv": invoice("INV-30", "S01", "20.00 USD", "None",
                             line="L01 SKU2 EA 1 20.00", po="P02"),
        "other-supplier.csv": invoice("INV-9", "S02", "105.00 USD", "5.00"),
        "tax-included.csv": invoice("INV-10", "S01", "100.00 USD", "15.00"),
        "partial.csv": invoice("INV-11", "S01", "60.00 USD", "None"),
    }
    for name, body in sources.items():
        (inputs / name).write_bytes(body)

    workspace = root / "workspace"
    command = binary, "workspace", workspace
    run(*command, "admit", "po", "po", inputs / "po.csv")
    for name in sources:
        if name != "po.csv":
            run(*command, "admit", name, "document", inputs / name)
    run(*command, "seal", "invoice-po")
    run(*command, "start", "invoice-edges")
    run(*command, "work")
    report = json.loads(run(*command, "report", 1))
    records = {record["name"]: record for record in report["records"]}
    findings = {name: [finding["code"] for finding in record["findings"]]
                for name, record in records.items()}

    assert records["valid-unique.csv"]["disposition"] == "accepted", records["valid-unique.csv"]
    assert findings["valid-unique.csv"] == [], findings["valid-unique.csv"]
    assert records["dup-a.csv"]["disposition"] == "accepted", records["dup-a.csv"]
    assert findings["dup-a.csv"] == [], findings["dup-a.csv"]
    assert "duplicate_delivery" in findings["dup-b.csv"], findings["dup-b.csv"]
    assert records["dup-b.csv"]["disposition"] != "accepted", records["dup-b.csv"]
    for name in ("valid.csv", "copy.csv", "conflict.csv"):
        assert "conflicting_document_identity" in findings[name], findings[name]
        assert records[name]["disposition"] != "accepted", records[name]
    assert "duplicate_delivery" not in findings["other-supplier.csv"], findings["other-supplier.csv"]
    assert "conflicting_document_identity" not in findings["other-supplier.csv"], findings["other-supplier.csv"]
    assert "po_not_found" in findings["other-supplier.csv"], findings["other-supplier.csv"]
    for name in ("tax-included.csv", "partial.csv"):
        assert "invoice_total_mismatch" in findings[name], findings[name]
        assert records[name]["disposition"] != "accepted", records[name]

    summary = {
        "records": len(records),
        "unique_invoice_accepted": True,
        "identical_copy_duplicate": "duplicate_delivery" in findings["dup-b.csv"],
        "identity_conflict": "conflicting_document_identity" in findings["conflict.csv"],
        "identity_group_not_accepted": True,
        "other_supplier_not_duplicate": True,
        "tax_inclusive_unverified": "invoice_total_mismatch" in findings["tax-included.csv"],
        "partial_unverified": "invoice_total_mismatch" in findings["partial.csv"],
        "findings": findings,
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary))


if __name__ == "__main__":
    main()
