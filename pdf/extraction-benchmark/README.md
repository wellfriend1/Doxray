# Extraction-Quality Benchmark

The **extraction** benchmark for Wellfriend: ground-truth scoring of structured
extraction (text, reading order, tables, key-value fields, structure) head-to-head
vs PyMuPDF / qpdf / Poppler `pdftotext` / Docling-when-available.

This is **separate** from the rendering-fidelity benchmark (`../renderer-benchmark/`):
extraction scoring is fast and the metrics are crisp, so this can run regularly.
It is **measurement only** — it does not change the parser; weaknesses are recorded
as a punch list in the report.

## Layout

```
extraction-benchmark/
  corpus/        generated labeled PDFs (digital-born + scanned variants)
  expected/      ground-truth JSON labels, one per corpus doc
  results/       results.json (raw scores + availability + speed/size)
  scripts/
    generate_corpus.py        author the labeled corpus (reportlab + PyMuPDF rasterizer)
    extraction_benchmark.py   run every available tool, score via `wellfriendpdf eval-score`
    write_report.py           render results.json -> docs/parser_benchmark.md
    test_harness.py           self-tests for the scorer + tool detection
```

## Metrics (all computed by the pure-Rust scorer, `wellfriendpdf eval-score`)

- **Text**: character accuracy (`1 − CER`), word accuracy (`1 − WER`) — edit distance.
- **Reading order**: normalized Kendall-tau over block order (1.0 perfect, 0.5 random).
- **Tables**: cell-level precision/recall/F1 and a TEDS approximation.
- **Key-value**: SROIE/FUNSD-style field-F1 with normalized values.
- **Structure**: block-type classification accuracy.
- **Structural ops**: page-count agreement + qpdf cross-validation of Wellfriend output.
- **Speed / footprint**: startup, per-call time, single-binary size.

Keeping the metrics in pure Rust (`crates/engine/src/eval/`) makes them
unit-tested in `cargo test` and means **every** tool — Wellfriend and each competitor —
is scored by the *same* implementation.

## Label schema (`expected/<doc>.json`)

```json
{
  "doc_type": "invoice|receipt|form|generic",
  "mode": "digital|scanned",
  "text": "reading-order plain text (empty → text not scored for this doc)",
  "order": ["block-identity-key", "..."],
  "tables": [ [["cell","..."], "..."] ],
  "fields": [ {"key": "...", "value": "normalized"} ],
  "block_types": ["heading","paragraph","table","figure","..."]
}
```

## Corpus & sources

All corpus documents are **synthetic and self-authored** (PDF and labels authored
together → exact ground truth). No third-party corpus is redistributed, so the
corpus is freely usable. Public datasets (DocLayNet, FUNSD, SROIE, PubLayNet) can
be dropped into `corpus/` with matching `expected/*.json` using the schema above.

## Running

```sh
cargo build -p wellfriendpdf-cli --features ocr          # OCR path for scanned docs
python3 -m pip install pymupdf reportlab          # dev tooling (competitors/generation)
python3 extraction-benchmark/scripts/generate_corpus.py
python3 extraction-benchmark/scripts/extraction_benchmark.py
python3 extraction-benchmark/scripts/write_report.py        # -> docs/parser_benchmark.md
python3 extraction-benchmark/scripts/test_harness.py        # self-tests
```

Competitors are detected at runtime; absent ones are skipped cleanly and never
fabricated. Docling (heavy ML/torch) is marked **not run locally** when absent.

The Session 2 SDK change for sparse two-column reports was checked with all
four digital fixtures that have text labels. The report's Markdown character
accuracy rose from 64.97% to 98.09%, and word accuracy rose from 56.60% to
100%. The figure, paper and tables scores were unchanged. The development
comparison used the existing scorer and the same Markdown serialization in
both builds. See [the scored results](results/session2-sparse-column-accuracy.json).

A second development comparison generated 16 one-page PDFs with known text
order. On the six sparse-column cases, mean character accuracy was 76.71%
before the reading-order change and 96.93% after. Mean word accuracy rose
from 69.51% to 100%. The five staggered single-flow controls retained 100%
word accuracy in both builds.

The five figure cases scored 88% character accuracy in both builds when the
synthetic empty `![Figure]()` Markdown marker was counted as text. Both builds
scored 100% after the harness excluded that exact marker. Captions and
descriptive image text are kept. Historical reports retain their original
scoring method. These generated cases measure these page layouts and do not
establish accuracy for other figure-heavy documents.
[Raw results](results/session2-layout-probe.json)

```sh
python3 extraction-benchmark/scripts/layout_accuracy_probe.py \
  /path/to/baseline/wellfriendpdf /path/to/candidate/wellfriendpdf /path/to/generated-pdfs
```
