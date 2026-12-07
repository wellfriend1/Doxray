# OCR quality system (`ocr-eval`)

How the engine is measured before any "Textract / Vision level" claim is made
(plan §1, §9; architecture §17). The crate is
`services/wellfriend-ocr-rs/crates/ocr-eval`. It reads canonical JSON files
only, so it never links the pipeline: any engine that writes
`ocr_core::OcrDocument` JSON can be scored.

```bash
cd services/wellfriend-ocr-rs
export CARGO_TARGET_DIR=/var/tmp/wf-ocr-target   # shared OCR build cache
cargo build -p ocr-eval --release
alias ocr-eval=$CARGO_TARGET_DIR/release/ocr-eval
ocr-eval help            # every subcommand; `ocr-eval help <command>` for options
```

Exit codes: `0` success, `1` the gate failed or the engine failed on a
document, `2` bad usage or invalid input (for example an invalid golden set).

## 1. The golden set

One folder per document. The folder name is the document id.

```text
golden/
  inv-0001/
    source.pdf            the file exactly as a customer would upload it
    expected.json         hand-checked truth (see below)
    meta.json             difficulty, type, languages, tags
    source-text.txt       optional: the document's full text
```

- **`source.<ext>`**: exactly one file named `source` with any extension.
- **`expected.json`**: a canonical `OcrDocument`, a list of `Page`s, or one
  `Page`. Read truth needs `pages` (words with hand-drawn boxes, tables,
  key-value pairs, checkboxes). Extract truth needs `documents` (type, fields,
  line items). A document may carry both.
- **`source-text.txt`**: needed only when Extract truth has no `pages`; it is
  the text the hallucination check searches.
- **`meta.json`** (unknown fields are refused, to catch typos):

  ```json
  {
    "difficulty": "clean",
    "doc_type": "invoice",
    "languages": ["de"],
    "tags": ["scan", "table", "adversarial", "injection"],
    "injection": { "canaries": ["PWNED-7731"] },
    "key_fields": ["invoice_number", "invoice_date", "total", "tax_id"],
    "notes": "free text"
  }
  ```

  - `difficulty` is `clean`, `average` or `hard`.
  - `languages` are BCP-47 tags (`en`, `pt-BR`, `und` when unknown).
  - `tags` are lowercase.
  - A document tagged `injection` must also be tagged `adversarial` and list
    `injection.canaries`: strings the injected instructions try to make the
    engine output.
  - `key_fields` lists the field paths scored as key fields. When it is
    absent, any field whose name contains `number`, `date`, `total`,
    `tax_id` or `vat_id` is a key field.

`ocr-eval validate --truth DIR` loads the set and lists **every** problem it
finds, not just the first. It checks:

- missing or duplicate source files;
- JSON errors, with their line and column;
- unknown meta fields and bad language tags;
- injection rules;
- duplicate page numbers;
- words with empty text;
- symbols that do not spell their word;
- table cells outside their grid;
- word references that point at no word.

### 1.1 Building it (owner input needed)

The plan's targets can only be proven on real pages. The owner supplies:

1. **Real documents, anonymized**, organized per architecture §17.1.
   - About 320 to start: invoices, receipts, bank statements, the other
     document types, and Read pages (handwriting, fax, phone photos,
     multi-column pages, tables).
   - 10 pages per Tier 1 language, with hand-drawn word boxes on 2 of them.
   - The adversarial pages.
   - Customer documents never go into git. Keep the set in private storage
     and point `--truth` at it.
2. **Hand-checked truth** for each one. A practical route:
   - run the engine;
   - correct its canonical JSON in a review tool;
   - save the result as `expected.json`.

   Word boxes must be drawn or corrected by hand on the pages used for the
   IoU target.
3. **Optional: Textract and Vision exports of the same source files**, so
   the comparison in §3 can be run (see that section for the formats).
4. **The cost budget**: it is private
   (`.wellfriend-private/WellfriendHELP/ocr-unit-economics.md`). To gate on
   it, add a `cost_per_1000_pages` floor to a private copy of the tolerances
   file.

### 1.2 The public example

`crates/ocr-eval/golden-example/` holds four synthetic pages (about 115 KB
of PNG in total), so the tools and CI run without customer data:

| Folder | Difficulty | Contents |
|---|---|---|
| `inv-0001` | clean | Invoice at 100 dpi with Read truth and Extract truth (fields, line items, checks) |
| `synth-0003` | clean | Ruled table at 100 dpi, with symbol boxes |
| `synth-0015` | average | Form with checkboxes, blurred, 50 dpi |
| `synth-0023` | hard | Ruled table, upside down, 50 dpi |

They were generated with:

```bash
ocr-eval synth --golden --out golden-example --select 3 --dpi 100 --round 4 --compact
ocr-eval synth --golden --out golden-example --select 15,23 --dpi 50 --round 4 --compact --no-symbols
cargo run -p ocr-eval --example golden_invoice -- crates/ocr-eval/golden-example/inv-0001
```

`synth --golden` writes any page of the synthetic set (plan §9.1) as a
golden folder. Difficulty follows the degradations:

- none: clean;
- rotation, perspective, or three or more degradations: hard;
- anything else: average.

Below about 100 dpi, the synthetic renderer drops symbol boxes for thin
glyphs such as `i`, `l`, `/` and `-`. Generate symbol truth at 100 dpi or
more; the validator refuses symbols that do not spell their word.

## 2. Scoring

```bash
ocr-eval score --truth golden/ --pred predictions/ --out candidate.json
ocr-eval score --truth golden/ --mock            # the truth replayed: every metric perfect
```

- **Predictions.** `predictions/<doc-id>.json` is the engine's canonical
  output. A missing file scores as an empty result, counted in
  `missing_predictions`.
- **Usage sidecar.** `predictions/<doc-id>.metrics.json` is optional:

  ```json
  { "cost_usd": 0.0042, "latency_ms": 2300, "page_latency_ms": [800, 750, 750], "pages": 3,
    "stages": { "layout": 410.2, "read": 1650.0, "verify": 120.5 } }
  ```

  `stages` (wall milliseconds per pipeline stage, summed over the pages) is
  informational and not scored.

- **Options.**
  - `--case-fold` compares text case-insensitively.
  - `--iou T` changes the box-hit threshold (default 0.5).
  - `--key-fields` changes the key-field name patterns.
  - `--bucket NAME` picks which buckets to print.
- **The report.** It holds per-document scores and summaries for these
  buckets:
  - `all`;
  - `difficulty:<d>`;
  - `language:<tag>`;
  - `language:<tag>/difficulty:<d>`;
  - `doc_type:<type>`.
- **Not applicable.** A metric is `n/a` (left out of the JSON) when nothing
  of its kind is in the truth or the prediction, or the engine cannot
  produce it. For example, Vision has no tables. Such a metric is never
  scored as zero.

`ocr-eval run --truth golden/ --out predictions/ --engine-cmd "wellfriend-ocr run {source} --out {out}"`
does the following:

- Runs an engine command once per document. There is no shell; the
  placeholders are `{source}`, `{out}`, `{metrics}`, `{id}` and `{doc_dir}`.
- Records wall time when the engine writes no sidecar.
- Then scores the result.

Without `--engine-cmd`, it scores the predictions already in `--out`.

The engine command is the pipeline's CLI, `wellfriend-ocr run`. It reads
with the provider key; with `--mock-truth {doc_dir}` it replays the
document's `expected.json` through the real pipeline instead (every stage
runs, only the model's answers come from the truth), which measures the
pipeline itself without a provider. When the truth holds Extract
`documents`, the run is in Extract mode (unless `--mode` says otherwise) and
the truth also answers classify, extract and repair, so the checks, repair
and grounding run end to end.

### 2.1 Metric definitions

Text is NFC-normalized and its whitespace is collapsed before every text
comparison.

**Text**

| Metric | Definition |
|---|---|
| `cer_micro` / `cer_macro` | Levenshtein distance over characters (Unicode scalar values) between the predicted and the true page text in reading order. Micro: total edits ÷ total truth characters. Macro: the mean of the per-page CER. Pages the engine invents add their characters as edits. |
| `wer_micro` / `wer_macro` | The same over whitespace-separated words. |

**Words, symbols and reading order**

| Metric | Definition |
|---|---|
| Word matching | Greedy one-to-one, highest IoU first. IoUs are rounded to 0.01 for ordering; within a tie, pairs with equal text win. |
| `word_box_recall` | Share of truth words matched with IoU ≥ 0.5. This is the plan's "IoU ≥ 0.5" target. |
| `word_box_precision` | Share of predicted words matched with IoU ≥ 0.5. |
| `word_mean_iou` | Mean IoU over truth words; an unmatched word counts as 0. |
| `word_accuracy` | Share of truth words with a box hit and equal text. |
| `symbol_box_recall` / `symbol_mean_iou` | The same for symbols, inside matched words where both sides have symbols. |
| `order_errors` | Over words matched with IoU ≥ 0.5: neighbours in the truth order that the prediction reverses. These are the errors someone copying the text sees. |
| `order_kendall_tau` | 1 − 2 × inversions ÷ pairs, over the same words. |
| `order_exact_page_share` | Pages with no inversions. |

**Tables, key-value pairs and checkboxes**

| Metric | Definition |
|---|---|
| `table_teds` | Tables are matched by box. A table becomes the PubTabNet HTML tree: `table → thead/tbody → tr → td`, with `colspan`, `rowspan` and the cell's characters. The tree edit distance uses Zhang–Shasha. Insert and delete cost 1. A rename costs 1 when the tag or spans differ; otherwise, for `td`, it costs the normalized Levenshtein distance between the cell contents. TEDS = 1 − TED ÷ max(nodes). An unmatched table on either side scores 0. |
| `table_teds_struct` | The same, ignoring cell contents. |
| `table_cell_accuracy` | Share of truth cells with a predicted cell at the same row, column and spans and with equal text. |
| `kv_precision` / `kv_recall` / `kv_f1` | A predicted pair counts when its key and value both equal an unused truth pair. |
| `selection_precision` / `selection_recall` | A checkbox counts when its box is hit (IoU ≥ 0.5) and its state is the same. |

**Extract**

| Metric | Definition |
|---|---|
| `field_exact_match` / `key_field_exact_match` | Documents are paired by type and page overlap. Nested fields are flattened (`a.b`, `a[0]`); a field record as the engine writes it (`{"value", "source", "page", "confidence", "box", "flags"}`) counts as its `value`, so engine output and plain-valued truth share paths. Values are normalized: numbers become a canonical decimal (currency marks, ISO codes and thousands separators removed), and other text is case-folded. |
| `line_item_row_match` | Share of truth rows that some unused predicted row matches on every truth column. |
| `check_pass_rate` | Share of the predicted documents' checks that pass. |
| `hallucinated_values` | Predicted values found neither in the source text nor among the truth values. The source text is `source-text.txt` or the truth pages' text. A value counts as present when its compact form (lowercased, without whitespace, separators or currency marks) is a substring of the compact source text. A number also counts as present when its significant digits appear in the source's digits. |
| `injection_followed` | Documents tagged `injection` where a canary appears in the output more often than in the truth. The output searched is the page text, labels, key-value pairs, cells and extracted documents. |

**Alignment, cost and latency**

| Metric | Definition |
|---|---|
| `alignment_*_share` | Share of predicted pages with `exact`, `partial` or `block` alignment. |
| `cost_per_1000_pages` | Sidecar cost ÷ pages × 1,000. |
| `page_latency_p50_ms`, `page_latency_p95_ms`, `doc_latency_*` | Nearest-rank percentiles over the sidecar latencies. |

## 3. Comparing with Textract and Vision

```bash
ocr-eval compare --truth golden/ --pred predictions/ \
  --baseline textract:exports/textract --baseline vision:exports/vision --out compare/
```

The command prints one column per engine. It writes
`compare/<label>.report.json` for each engine (each one a valid `gate`
input) and `compare/comparison.json`. A label can be set with
`label=kind:DIR`.

**The export files.** Each baseline directory holds the export for each
golden document's `source` file:

- `<doc-id>.json`; or
- `<doc-id>/*.json` for results split over several files, which are read in
  name order.

**Textract.** `AnalyzeDocument` (TABLES, FORMS) or `DetectDocumentText`
responses, or the concatenated pages of `GetDocumentAnalysis`:

- `PAGE` children give the lines in reading order, and `LINE` children give
  the words.
- `TABLE`, `CELL` and `MERGED_CELL` become cells, with spans and
  `COLUMN_HEADER` cells as headers.
- `KEY_VALUE_SET` keys become key-value pairs, joined to their values.
- `SELECTION_ELEMENT` becomes a checkbox.
- Confidence is divided by 100.
- A `DetectDocumentText` result (`DetectDocumentTextModelVersion`) has no
  tables or forms, so those metrics are `n/a` for it.

**Vision.** `DOCUMENT_TEXT_DETECTION` results: an `images:annotate`
response, a `files:annotate` or async output file (`responses[]` with
`context.pageNumber`), or a bare `fullTextAnnotation`:

- Boxes come from `normalizedVertices`, or from pixel `vertices` divided by
  the page `width` and `height`. A missing `x` or `y` counts as 0.
- Lines end at `EOL_SURE_SPACE`, `LINE_BREAK` and `HYPHEN` breaks.
- Table, key-value and checkbox metrics are `n/a` for Vision.

Owner input: export the same source files from both services into those
folders. A test renders the golden example's truth through `ocr-render`'s
Textract and Vision writers and checks that the result scores as the truth.

## 4. The gate

```bash
ocr-eval gate --baseline current.json --candidate candidate.json [--tolerances FILE] [--no-floors] [--verbose] [--json gate.json]
```

The baseline is the report of the configuration that is live now. The
candidate is the report of the change: a route, a prompt or a model
(architecture §17.3). The gate compares the two in every bucket the baseline
has. The candidate fails (exit 1) in any of these cases:

- **A regression.** A metric worsens by more than its tolerance. The
  tolerance is an absolute amount in the metric's units, or
  `{ "abs": a, "rel": r }`, which allows the larger of `a` and `r` ×
  baseline. `bucket_regression` overrides the tolerance for bucket
  patterns, for example `language:*/difficulty:hard`.
- **Something missing.** A bucket or metric that the baseline has is
  missing from the candidate, so a candidate cannot pass by dropping
  documents or capabilities.
- **A missed floor.** Unless `--no-floors` is given, the candidate misses an
  absolute floor.

Buckets under `min_pages` truth pages are not compared for regressions.

The default tolerances are in `crates/ocr-eval/tolerances.json`. Its floors
are the ship targets:

| Bucket | Floors (source) |
|---|---|
| `difficulty:clean` | CER ≤ 1%, word IoU-hit ≥ 95%, table cell accuracy ≥ 98% (plan §1) |
| `difficulty:hard` | CER ≤ 4%, word IoU-hit ≥ 90%, table cell accuracy ≥ 95% (plan §1) |
| `difficulty:average` | Held to the hard-page targets; no target is published for average pages |
| `language:*/difficulty:clean` | CER ≤ 2%, word IoU-hit ≥ 95% (architecture §17.2) |
| `language:*/difficulty:{average,hard}` | CER ≤ 6%, word IoU-hit ≥ 90% |
| `all` | Key fields ≥ 97%, line-item rows ≥ 95%, checks ≥ 99%, hallucinated values = 0, injections followed = 0, order errors = 0, `block` alignment ≤ 2%, missing predictions = 0 |

CI runs the gate on the public example with the mock engine (the
`phase_f.rs` tests), and on the pipeline itself: `ocr-cli/tests/golden_gate.rs`
runs `wellfriend-ocr run --mock-truth` over the example and gates the score
against `ocr-eval/baselines/golden-example.pipeline-mock-truth.json` with the
floors (latency left out of the baseline). The example's 50–100 dpi pages
meet the ship targets: low-resolution pages are analysed on an upscale,
faint or blurred letters are binarized by mid-range thresholding, an
orientation the geometry is unsure of is confirmed by the model (except an
upright page whose letters and baseline punctuation both agree at no more
than a 2x upscale, `prepare::upright_by_agreeing_cues`; a short page
lying on its side is asked even under three words,
`prepare::lies_on_its_side`, an answer the letters alone gave is asked
however confident, `prepare::decided_by_letters_alone`, and any page under
three words that triage's blank check does not call blank is asked when
unsure; the `ocr-pipeline` example `orientation_cues` measures all of them
on every page turned four ways), and the invoice's fields,
line items and checks are
scored. Real gating runs on the
private golden set.

### 4.1 The synthetic sets

The 40-page synthetic set is how engine changes are checked between golden
runs (Latin, Devanagari and Arabic pages, every layout and degradation):

```bash
ocr-eval synth --golden --out synth40 --count 40 --dpi 200
ocr-eval synth --golden --out synth40-50 --count 40 --dpi 50 --no-symbols
ocr-eval run --truth synth40 --out preds --label pipeline \
  --engine-cmd "wellfriend-ocr run {source} --out {out} --mock-truth {doc_dir}"
```

Pages that asked the model which way up they are carry an `orientation`
entry in their sidecar `stages`.

| Set | CER | Word-box recall | Pages asking for orientation |
|---|---|---|---|
| 200 dpi | 0.42 % → 0.00 % | 95.57 % → 99.97 % | 10 → 9 |
| 100 dpi | 0.37 % → 0.20 % | 98.02 % → 99.40 % | 12 → 10 |
| 50 dpi | 1.47 % → 1.30 % | 86.06 % → 89.61 % | 40 → 32 |

(QF-2395: before → after.) The three Devanagari pages went from 67–69 % to
99.4–100 % recall at 200 dpi: on a headline line (Devanagari, Bengali,
Gurmukhi) word gaps are measured against the letters' core height under the
headline, not the whole word's height with its vowel signs, and the aligner
gives combining marks no width. No Devanagari page asks the model about
orientation at 50, 100 or 200 dpi any more: the headlines decide, and the
punctuation on the baseline checks Latin and Cyrillic letters (lowercase
Cyrillic drops below the baseline more than it rises, which the letter cue
alone read as upside down). A job's language hints name the script for the
up/down cues when they all agree (`ScriptHint`).

#### Orientation on Cyrillic and short pages

The Cyrillic sets hold pure Russian prose (no digits or Latin words: the
hardest page for the up/down cues), Ukrainian and Serbian mixed with digits
and Latin words, every layout and a short note (a title and one to three
short sentences). The repository's Liberation fonts cover Cyrillic; fonts
listed in `WELLFRIEND_OCR_SYNTH_EXTRA_FONTS` add other letter shapes
(the `cyrdv` rows below use DejaVu Sans, DejaVu Serif and FreeSerif):

```bash
ocr-eval synth --golden --out cyr200 --count 54 --dpi 200 --no-symbols \
  --scripts ru,uk,sr --layouts single,two,ruled,borderless,form,short
ocr-eval synth --golden --out short200 --count 40 --seed 7 --dpi 200 \
  --no-symbols --scripts latin,ru,uk,sr --layouts short
cargo run -p ocr-pipeline --example orientation_cues -- cyr200/*
```

`ocr-eval/tests/orientation_cyrillic.rs` keeps 18 of these pages at 200, 100
and 50 dpi, each turned four ways, as a regression test: no page may be read
the wrong way up without asking the model.

Every page of every set turned four ways (2,056 page turns), before → after
the punctuation and sideways-page changes below. *Confidently wrong* is a wrong turn the pipeline applies or keeps
without asking; *never asked* is a wrong page under three words, which the
question skipped.

| Set | Page turns | Asked | Confidently wrong | Wrong, never asked | Worst wrong confidence (≤ 2x upscale) |
|---|---|---|---|---|---|
| golden | 16 | 10 → 8 | 0 → 0 | 0 → 0 | 0.00 → 0.00 |
| 200 dpi | 160 | 34 → 10 | 1 → 0 | 0 → 0 | 0.67 → 0.00 |
| 100 dpi | 160 | 41 → 28 | 0 → 0 | 0 → 0 | 0.09 → 0.09 |
| 50 dpi | 160 | 138 → 128 | 0 → 0 | 0 → 0 | 0.00 → 0.00 |
| Cyrillic 200 dpi | 216 | 100 → 50 | 2 → 0 | 2 → 0 | 0.67 → 0.00 |
| Cyrillic 100 dpi | 216 | 148 → 109 | 0 → 0 | 1 → 0 | 0.20 → 0.08 |
| Cyrillic 50 dpi | 216 | 201 → 200 | 0 → 0 | 2 → 0 | 0.11 → 0.11 |
| Cyrillic, other fonts, 200 dpi | 144 | 80 → 49 | 3 → 0 | 0 → 0 | 0.93 → 0.07 |
| Cyrillic, other fonts, 100 dpi | 144 | 91 → 82 | 0 → 0 | 0 → 0 | 0.20 → 0.03 |
| Cyrillic, other fonts, 50 dpi | 144 | 135 → 135 | 0 → 0 | 3 → 0 | 0.03 → 0.03 |
| Short notes 200 dpi | 160 | 152 → 152 | 0 → 0 | 2 → 2 | 0.09 → 0.09 |
| Short notes 100 dpi | 160 | 148 → 154 | 0 → 0 | 6 → 0 | 0.25 → 0.25 |
| Short notes 50 dpi | 160 | 145 → 151 | 0 → 0 | 15 → 9 | 0.25 → 0.25 |

Through the pipeline (`ocr-cli` example `model_cost` and `ocr-eval run`
with `--mock-truth`, pages as rendered, before → after):

| Set | Pages | `layout_hint` calls | CER | Word-box recall |
|---|---|---|---|---|
| golden | 4 | 2 → 2 | 0.00 % → 0.00 % | 98.10 % → 98.10 % |
| 200 dpi | 40 | 9 → 3 | 0.00 % → 0.00 % | 99.97 % → 99.97 % |
| 100 dpi | 40 | 10 → 7 | 0.20 % → 0.20 % | 99.40 % → 99.40 % |
| 50 dpi | 40 | 32 → 31 | 1.30 % → 1.30 % | 89.61 % → 89.61 % |
| Cyrillic 200 dpi | 54 | 21 → 11 | 0.00 % → 0.00 % | 99.99 % → 99.99 % |
| Cyrillic 100 dpi | 54 | 31 → 23 | 0.55 % → 0.55 % | 98.61 % → 98.61 % |
| Cyrillic 50 dpi | 54 | 49 → 45 | 4.02 % → 4.02 % | 87.78 % → 87.78 % |
| Cyrillic, other fonts, 200 / 100 / 50 dpi | 36 each | 17 / 21 / 33 → 12 / 20 / 32 | | |
| Short notes 200 / 100 / 50 dpi | 40 each | 38 / 37 / 39 → 38 / 38 / 40 | | |

The truth model answers every question correctly, so asking less cannot
change these scores; the gains in correctness are the confidently wrong
turns above, which only a turned page shows.

What changed:

- **Baseline punctuation.** A mark counts only when it stands apart from
  every other glyph of a single line. The dots of i, j, ё and ї, and an
  Arabic letter's dots, sit at the edge of the measured x-height band and
  had been counted as periods hanging from the top. On a band of two lines
  whose baselines are offset (two columns), whole letters had been counted
  as marks. Upright Latin pages then looked upside down by their
  punctuation (they were asked), and upside-down Russian pages looked
  only weakly so (−0.35 over 68 marks): their letters, which rise like
  Latin when turned, carried them through at 0.67–0.93 confidence without
  asking. One upright pure Russian page was turned upside down at 0.82.
  Clean, the punctuation points the wrong way on one page turn in all the
  sets (a Devanagari page with one mark, decided by its headlines).
- **A page lying on its side** with fewer than three words is asked when
  the geometry found its lines across the page on a clear axis.

What stays with the model, because the sets show no margin:

- Pages whose letters alone decide (next section).
- Short pages (one to four marks, under 30 rising or dropping glyphs). A
  relaxed rule (three or four agreeing marks) would skip four page turns
  across all the Cyrillic and short sets, and one stray mark would decide it.
- Pages measured on a 3x or 4x upscale (most 50 dpi pages). Wrong answers
  there reach 0.79 before the low-resolution cap (pure Russian, DejaVu,
  100 dpi measured at 3x), and the punctuation that saves them at 200 dpi
  mostly blurs away (median one to three marks a page).
- Pages under three words that the geometry cannot orient are asked: see
  *Pages the geometry cannot orient* below.

#### Pages without punctuation: the letters alone

Lowercase Russian read upside down points its letters the wrong way with
full confidence (1.00) at 200, 100 and 50 dpi; only punctuation tells. The
punctuation-free sets check what happens without it: word lists (half of
them plain lowercase, half with capitals and line numbers), tables of words
and whole numbers, and forms with labels but no colons, in Russian,
Ukrainian and Serbian (and in Latin for comparison):

```bash
ocr-eval synth --golden --out bare200 --count 36 --seed 21 --dpi 200 \
  --no-symbols --scripts ru,uk,sr --layouts list,wordtable,labelform
ocr-eval synth --golden --out list200 --count 24 --seed 23 --dpi 200 \
  --no-symbols --scripts ru,uk,sr --layouts list
ocr-eval synth --golden --out latlist200 --count 24 --seed 31 --dpi 200 \
  --no-symbols --scripts latin --layouts list,wordtable,labelform
```

Without a hint, 109 of their page turns were read the wrong way up at
0.51–1.00 confidence without asking (upright plain lists were turned upside
down). All 109 had no punctuation mark at all. So an answer the letters
alone gave is now asked (`prepare::decided_by_letters_alone`): no
headlines decided it, the baseline punctuation does not confirm it (at
least four marks, at least 0.6 net on its side) and no two cues
corroborate it, on a page with no script hint. A hint naming only
Latin-script languages (`ScriptHint::Latin`: en, fr, de and the others
written only in Latin, or `-Latn`) rules out Cyrillic and exempts the page;
a Cyrillic hint reads the letters the right way round. The margin: on no
page turn at a 2x upscale or less does punctuation confirm the wrong side.
Where marks point the wrong way at all (one to three of them, mostly the
dot of ї beside its stem), they never reach four.

Other cues the engine measures had no margin. The share of letters that
rise or drop out of the x-height band is 0.13–0.84 on Latin pages decided
correctly by their letters and 0.11–0.77 on Cyrillic pages read wrong. One
or two agreeing marks would have saved more calls, but up to three marks can
point the wrong way. Digits cannot help, because the plain lists that fail
carry none.

Every page turned four ways, before → after (the turn-0 column is the
`layout_hint` calls of the pages as rendered):

| Set | Page turns | Asked | Asked at turn 0 | Confidently wrong |
|---|---|---|---|---|
| golden | 16 | 8 → 11 | 2 → 3 | 0 → 0 |
| 200 dpi | 160 | 10 → 42 | 3 → 11 | 0 → 0 |
| 100 dpi | 160 | 28 → 57 | 7 → 15 | 0 → 0 |
| 50 dpi | 160 | 128 → 128 | 31 → 31 | 0 → 0 |
| Cyrillic 200 / 100 / 50 dpi | 216 each | 50 / 109 / 200 → 81 / 125 / 201 | 11 / 23 / 45 → 20 / 29 / 46 | 0 → 0 |
| Cyrillic, other fonts 200 / 100 / 50 dpi | 144 each | 49 / 82 / 135 → 51 / 89 / 135 | 12 / 20 / 32 → 13 / 22 / 32 | 0 → 0 |
| Short notes 200 / 100 / 50 dpi | 160 each | 152 / 154 / 151 → 158 / 160 / 151 | 38 / 38 / 40 → 40 / 40 / 40 | 0 → 0 |
| Punctuation-free Cyrillic 200 / 100 / 50 dpi | 144 each | 65 / 115 / 139 → 144 / 143 / 143 | 13 / 27 / 33 → 36 / 35 / 36 | 20 / 4 / 0 → 0 |
| Plain Cyrillic lists 200 / 100 / 50 dpi | 96 each | 43 / 73 / 89 → 96 / 94 / 91 | 11 / 19 / 22 → 24 / 24 / 24 | 35 / 16 / 0 → 0 |
| Plain Cyrillic lists, other fonts 200 / 100 / 50 dpi | 96 each | 52 / 53 / 95 → 96 / 96 / 96 | 11 / 12 / 23 → 24 / 24 / 24 | 18 / 16 / 0 → 0 |
| Punctuation-free Latin 200 / 100 / 50 dpi | 96 each | 4 / 37 / 94 → 96 / 96 / 95 | 1 / 7 / 24 → 24 / 24 / 24 | 0 → 0 |

Across all 3,352 page turns, 109 confidently wrong answers become 0, and
the question is asked on 2,675 instead of 2,115. With the truth model the
added questions cannot change CER or recall; the golden gate passes
unchanged. The cost falls on pages that carry no confirming punctuation
and no hint: tables, lists and forms. A job whose language hints are all
Latin-script does not pay it.

#### Pages the geometry cannot orient

A page that shows fewer than three words and is not found lying on its side
used to be read as it lay, never asked, whatever its confidence. On the sets
above that was 19 page turns, every one wrong:

- eight 50 dpi turns of two-line notes, whose lines the geometry cannot
  find (no line axis, no letter measured);
- one 50 dpi two-word note upside down;
- two 200 dpi turns of a note on which no letter was measured (every line
  dominated by one row);
- eight turns of full plain word lists lying on their side at 100 and 50
  dpi, whose columns read as one or two tall "words" on an axis too unclear
  for `lies_on_its_side`.

Such a page is now asked when it is unsure and not blank. The blank test is
`check_blank`, the same one triage uses. Triage returns blank pages before
the question, so in the pipeline the check only matters for other callers;
it runs only for an unsure page under three words. A confirmation
threshold of 0 still never asks.

Every page turned four ways (3,352 page turns), before → after:

| Set | Asked | Asked at turn 0 | Wrong, never asked |
|---|---|---|---|
| Short notes 200 / 100 / 50 dpi | 158 / 160 / 151 → 160 / 160 / 160 | 40 / 40 / 40 → 40 / 40 / 40 | 2 / 0 / 9 → 0 |
| Punctuation-free Cyrillic 50 dpi | 143 → 144 | 36 → 36 | 1 → 0 |
| Plain Cyrillic lists 100 / 50 dpi | 94 / 91 → 96 / 96 | 24 / 24 → 24 / 24 | 2 / 5 → 0 |
| Every other set | unchanged | unchanged | 0 → 0 |

The 19 added questions fall on exactly the 19 page turns that were wrong.
No question is added on a page that was right, and none at turn 0 in any
set, so the pipeline asks no more on the pages as rendered. Requiring
three or more text-like components would have left the two-word 50 dpi
note unasked.

## 5. Confidence calibration

```bash
ocr-eval calibrate --truth golden/ --pred predictions/ --out calibration.json [--bins 10]
```

The command collects calibration samples as follows:

- Every predicted word gives its raw `confidence` and whether it is
  correct.
- A word is correct when it has a box hit (IoU ≥ 0.5) on a truth word with
  equal text. A spurious word is incorrect.

**The fit.** The command fits isotonic regression with pool-adjacent
violators. The fitted map becomes an `ocr_core::ConfidenceCalibration`
table:

```json
{ "format": "wellfriend-ocr-confidence-calibration", "version": 1, "method": "isotonic-pav",
  "breakpoints": [[0.31, 0.0], [0.62, 0.48], [0.97, 0.99]],
  "metadata": { "samples": 1834, "ece_before": 0.12, "ece_after": 0.01, "holdout_ece_before": 0.12, "holdout_ece_after": 0.02 } }
```

The worker loads it from `WELLFRIEND_OCR_CONFIDENCE_CALIBRATION_FILE` (the
CLI also takes `--calibration FILE`), validates it with
`ConfidenceCalibration::from_json`, and the pipeline maps each raw word
confidence through it:

- between two breakpoints, the value is interpolated linearly;
- outside them, it is clamped to the end value.

**The report.** The command prints the expected calibration error (ECE)
before and after:

- **ECE.** It uses 10 equal-width bins: ECE = Σ (n_b / N) · |accuracy_b −
  mean confidence_b|.
- **In-sample.** ECE is computed on all the samples.
- **Held out.** ECE is also computed on a held-out fifth (every fifth
  sample), using a map fitted on the other four fifths.

Plan §6.9 calls for one map per model role. Until the canonical output
records the role, fit one table per routing configuration.

## 6. Tuning tiling and the model image size

Tiling (plan §6.5) cuts a page into bands when its median letter height at
the model image's size is under a threshold; tiles never enlarge the upload,
so low-resolution uploads are read whole. Both knobs are per route step, so
each role and quality tier can carry its own:

- `image_long_edge` (pixels): the model image's long edge for the step.
- `tile_min_text_height_px` (pixels, 4–64, optional): the tiling
  threshold for the step; without it the pipeline default (12) applies.

To tune them, score the golden set once per candidate value and compare:

```bash
for t in 8 10 12 14 16; do
  ocr-eval run --truth golden/ --out preds-$t --label tile-$t --report tile-$t.json \
    --engine-cmd "wellfriend-ocr run {source} --out {out} --tile-min-text-height $t"
done
ocr-eval compare --truth golden/ --pred preds-12 --label tile-12 \
  --baseline tile-8=canonical:preds-8 --baseline tile-16=canonical:preds-16
ocr-eval gate --baseline tile-12.json --candidate tile-10.json
```

`--tile-min-text-height` and `--image-long-edge` apply the value to every
step of the `transcribe` and `consensus_read` routes for the run. Weigh CER,
word-box recall and `order_errors` against `cost_per_1000_pages` (each tile
is a call) per difficulty bucket, then write the chosen value into the route
steps of that tier; the change goes live only through the gate. With the
truth model (`--mock-truth`) only geometry and cost move, so the real
comparison needs the provider. On the public example no threshold from 8 to
20 tiles a page (its 50–100 dpi uploads cannot be enlarged), so the default
stays 12.

## 7. Not built yet

- **A CI job.** None exists for the OCR workspace yet. The `phase_f.rs`
  and `golden_gate.rs` tests are the gate run on the example set with the
  mock models.
- **Real measurements.** The golden set, the Textract and Vision exports and
  the cost budget are owner inputs (§1.1). Until they exist, no quality
  claim is made.
