# Local invoice-to-PO workflow (M0/M1)

This is an optional saved preset in the [Doxray document intelligence engine](../README.md). It verifies explicit native invoices and credit notes against a caller-supplied PO snapshot. The caller owns the workspace directory and supplies trusted PO data. Store a run on a local filesystem accessible only to the process and authorized users. The preset uses no API credentials or model calls. It reports scans, coverage gaps and formats outside its verification profile for review.

The `invoice-po` shortcut explicitly selects this workflow; in a generic workspace, select `invoice-po` when sealing or starting. Existing sealed manifests retain their workflow. See the [M2/M3 guide](m2-m3.md) for the shared engine commands, reader versions and current admission limits.

## M0 baseline

The [import](https://github.com/wellfriend1/Doxray/commit/111ac6ae5c0a910338bf55331d8fa1f2cdf73d9e) supplied PDF `f29eee6f2c26433e65a473e618e3594ec7d15358`, OCR `6046ab06ec022c24952789a16281112951a86328`, and the in-house supplement `b79f1959de56a7adc0b52ef7650a9e06097d5c3e`. Its Git object IDs are:

| Imported path | Git object ID |
| --- | --- |
| `pdf/` | `b6be4beaaaae172ad70b7966846a59e81c1407c0` |
| `ocr/` | `2eb3d93646731e2bd013eacb31f2fef2c61b4589` |
| `Cargo.lock` | `5875cff2de01d57fa81a9ae2de5bfb4866165e4c` |
| `tests/inspect.rs` | `0543905d10e45978e608a3aa0cf2d4f8f147ee29` |
| `docs/architecture-plan.pdf` | `67cd7b668b4eec6b8bc25d4467dba41e5aa41d0a` |

The imported baseline recorded 2 passing root integration tests and 181 passing OCR component tests. The later VPS checks passed the signed-total regression and the worked CLI correction, with results of `USD 95.00` and `USD 115.00`. See [M2/M3 qualification](m2-m3.md#vps-qualification) for the current scope. `inspect` retains its v1 CLI and response shapes; workflow contracts are Doxray-owned under [`src/contracts.rs`](../src/contracts.rs).

## Input profile

Each native PDF contains one document across up to 64 pages. It uses visible `Label: value` lines. The same labels can be supplied in a UTF-8 comma-separated file with header `field,value` and one label/value per record. Labels are case-insensitive. Identifiers are exact ASCII tokens: letters, digits, `-`, `_`, `.`, or `/`. Leading zeros and case are preserved. Unknown or repeated single-valued fields block acceptance. Each `Line` is a separate field. Files with image-bearing or unreadable PDF pages require review; native acceptance does not certify general PDF coverage.

| Field | Invoice | Credit |
| --- | --- | --- |
| `Type`, `Number`, `Buyer`, `Supplier`, `PO` | Required, type `invoice` | Required, type `credit` or `credit note` |
| `Date` | Optional; if present, valid `YYYY-MM-DD` | Same |
| `Currency` | Required unless supplied as the three-letter suffix on `Total`; both must agree if specified | Same |
| `Total` | Printed signed decimal, optionally followed by a currency, e.g. `105.00 USD` | Strictly negative printed decimal, e.g. `-10.00 USD` |
| `Tax`, `Discount` | Required: nonnegative magnitudes in the invoice currency, or explicit `None` | Credit breakdowns are outside this profile |
| `Line` | One or more `PO_LINE_ID SKU UOM QUANTITY UNIT_PRICE` values; each referenced PO line appears once | Outside this profile |
| `Original Invoice` | Absent | Required; references an accepted invoice for the same buyer, supplier, PO and currency |

The v1 invoice schema is limited to line amounts, tax and header discount. It does not encode shipping, installments, document-level fees or separate payment/due amounts. Quantity and unit price can have up to six fractional digits. Round each extended line half away from zero at the currency scale; sum the rounded lines, add tax and subtract discount. The result must equal the printed total exactly. Decimal points, explicit signs and parenthesized negatives are accepted; grouping, locale inference and implicit or trailing credit markers go to review. Scales: 0 for `JPY`/`KRW`, 3 for `BHD`/`KWD`, and 2 for `USD`/`EUR`/`GBP`/`CAD`/`AUD`/`CHF`/`NZD`.

Supply a single UTF-8 PO snapshot with this exact header:

```csv
po_id,buyer,supplier,po_ref,active,line_id,sku,uom,currency,quantity,unit_price
```

Each row is one PO line; `active` is `true` or `false`. The snapshot is a caller-authorized view of the active authority for this run. Join on exact `(buyer, supplier, po_ref)`. More than one active PO is ambiguous; an invalid snapshot blocks all authority-based joins. Invoice lines must match the authorized SKU, UOM, currency and unit price and stay within their PO line quantity. v1 does not reserve or reconcile cumulative PO quantities across invoices. Credits are linked to their original and can't cumulatively exceed its accepted total. Repeated exact bytes under distinct keys stay visible; the first of identical documents contributes. Distinct bytes claiming the same business identity are reviewed together.

## Worked example for the VPS

From the repository root, use a new workspace:

```sh
cargo build --locked
doxray=./target/debug/doxray
inputs=examples/invoice-po
run=./local-invoice-run

"$doxray" invoice-po "$run" admit authority-v1 po "$inputs/po.csv"
"$doxray" invoice-po "$run" admit invoice-1 document "$inputs/inv-1.csv"
"$doxray" invoice-po "$run" admit credit-1 document "$inputs/cr-1.csv"
"$doxray" invoice-po "$run" admit invoice-2 document "$inputs/inv-2.csv"
"$doxray" invoice-po "$run" admit invoice-1-resend document "$inputs/inv-1.csv"
"$doxray" invoice-po "$run" seal
"$doxray" invoice-po "$run" publish
"$doxray" invoice-po "$run" report 1
```

The expected first report is `USD 95.00`: invoice `105.00`, credit `-10.00`, and no contribution from the resend or `INV-2`. `INV-2` has both an unresolved total with a cell locator and an ambiguous PO with candidate evidence. Publish returns the directory for `report.json`, `report.docx`, `report.pdf`, `evidence.json` and the hash manifest. Cited spans can be resolved by joining on occurrence, source hash, evidence block index and text hash; ranges are half-open UTF-8 byte offsets.

To submit a corrected document and corrected PO snapshot together:

```sh
"$doxray" invoice-po "$run" revise 1 correction-1 "Verified reissue and PO snapshot" \
  1 "$inputs/po-corrected.csv" 4 "$inputs/inv-2-corrected.csv"
"$doxray" invoice-po "$run" report 2
```

The expected revised report is `USD 115.00`. The replacement bytes, actor-supplied reason, links to replaced occurrences, and report are published in a new bundle. Revision 1 and its original evidence remain addressable. The new revision recomputes the full bounded run. A stale revision fails; retrying the same correction key, reason and replacements returns its existing revision.

## Accounting and limits

- The workspace keeps content by SHA-256, separate occurrences by arrival sequence, and a sealed cutoff. A repeat with the same delivery key and fingerprint returns the prior receipt. Missing or oversized files are filed as rejected inputs. Open inputs once, copy the same byte stream that is hashed, and publish source objects before admissions. Per workspace, one writer holds an OS lock. Each report bundle is staged on the same filesystem, synced, and renamed into place only after its artifacts and hashes exist.
- Each top-level document and enumerated member has its own outcome. Simple ZIP members are tracked by central-directory ordinal; named or explicit EML attachments by MIME part path. Nested container bytes remain pending. Duplicate ZIP names, overlapping entries, and incomplete or over-limit discovery are reported explicitly. The EML parent remains pending because this slice does not certify the complete message census. Attachments cannot become the PO snapshot.
- The shared workspace caps admission at 50 MiB per ordinary file, up to 1,000,000,000 bytes per eligible file-backed PDF/ZIP document, 12,000,000,000 admitted bytes, 256 receipts across original and revised inputs, and 32 publication revisions. Automatic ZIP expansion allows 48 entries and 32 MiB of expanded payload under a ratio guard; EML discovery is capped at 4 MiB. These are local implementation bounds. PDF verification and other preset reader limits still apply.
- The VPS gates include a locked build, existing inspect fixtures, the example and equivalent PDF inputs, native/scan evidence and mixed-page abstention, cross-format totals and finding identifiers, repeat deliveries, stale edits, and interruption/restart during admission and publication. Windows power-loss durability and shared-filesystem behavior have not been qualified.
