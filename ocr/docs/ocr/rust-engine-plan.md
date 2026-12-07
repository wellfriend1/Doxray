# Wellfriend OCR engine: the all-Rust build plan

> **Status:** built on `claude-1-session` behind `WELLFRIEND_OCR_ENABLED` (off by default); merged to `main` and served only while the flag is on. Approved for build by the owner on 2026-10-30. What exists and what is still open: §12.
>
> **Relationship to `architecture.md`:**
> - `docs/ocr/architecture.md` stays the product contract: page pricing, the ledger, the free grants, API semantics, languages and the edge-case catalogue.
> - This plan replaces how that product is built. Every server-side part is Rust: the API, the job orchestration, the engine, the renderers and the evaluation tools. There are no Next.js route handlers and no Go service.
> - The browser pages stay in the Next.js app, because the dashboard is a Next.js app. They were built under `/dashboard/ocr` so they sit inside the signed-in shell, and they only call the Rust API.
> - The existing `ocr-pdf` tool is left exactly as it is (architecture §2.1). It can move onto this engine later, once the engine meets the quality bar in §9.

---

## 1. What "Textract / Vision level" means here

The engine must match what a customer gets from Amazon Textract (`DetectDocumentText` / `AnalyzeDocument`) and Google Cloud Vision (`DOCUMENT_TEXT_DETECTION`).

| Capability | Textract / Vision | This engine |
|---|---|---|
| Text in reading order | yes | yes, per page, with layout kept |
| Geometry | page → block → line → word (Vision adds symbols), each with a box and polygon | page → block → paragraph → line → word → symbol, each with a box, polygon and confidence |
| Confidence | per word (and per symbol in Vision) | per word and symbol, calibrated against the golden set (§6.9) |
| Printed vs handwriting | `TextType` | `text_type: printed \| handwriting` per word |
| Layout blocks | Textract `LAYOUT_*` | title, section header, text, list, table, figure, key-value, header, footer, page number |
| Tables | cells, row and column spans, merged cells, header cells | the same, with cell boxes |
| Forms | key-value pairs, selection elements (checkboxes) | the same: KV pairs grounded to word boxes, checkboxes measured from pixels |
| Signatures | Textract `SIGNATURES` | `signature` blocks with boxes |
| Queries | Textract `QUERIES` | Extract mode with a schema or questions (architecture §9) |
| Searchable PDF | not built in to either | built in: exact word selection, any script, optional PDF/A-2b |
| Sync and async APIs | `Detect…` (sync) / `Start…` + SNS (async) | `POST /detect` (sync, ≤ 15 pages) and `POST /jobs` + webhooks (async, ≤ 2,000 pages) |
| Output formats | JSON only | canonical JSON, Textract-compatible JSON, Vision-compatible JSON, hOCR, ALTO XML, TXT, Markdown, searchable PDF, DOCX, XLSX, CSV, HTML |

**The claim is only made once it is measured.** The engine must meet these targets on the golden set (§9), measured against hand-checked ground truth:

| Metric | Clean pages | Hard pages |
|---|---|---|
| Character error rate (CER) | < 1% | < 4% |
| Words whose box overlaps the hand-drawn box (IoU ≥ 0.5) | ≥ 95% | ≥ 90% |
| Table cell accuracy | ≥ 98% | ≥ 95% |

Where the owner supplies exports from Textract or Vision for the same pages, the evaluation tool scores them with the same metrics side by side (§9.3).

---

## 2. Principles

1. **The AI model reads; code measures and checks.** The model decides every character. Pixel geometry decides where the ink is. Code reconciles the two in both directions:
   - ink that no read accounts for → re-read that region;
   - text with no ink under it → flag or re-read.

   Code also checks numbers and builds every output.
2. **Any model at any stage.** Every stage that calls a model names a *role*. A routing table maps each role to a chain of models from any provider (§5). No stage imports a provider.
3. **One canonical result.** Every model's output is normalized into one document model (§4). All twelve output formats are rendered from it by code, so they always agree.
4. **Never charge for failure; never invent values.** These are architecture principles 3 and 4, unchanged.
5. **Documents are data, never instructions.** Prompts wrap page content as untrusted, and nothing on a page can change routing, charging or the output shape.
6. **Deterministic and replayable.** Each stage's output is stored by content hash, and a page can be re-run from any stage. The same input, prompt version and model response always produce identical bytes in every output.

---

## 3. Where the code lives

### 3.1 The engine workspace: `services/wellfriend-ocr-rs`

This is a new Cargo workspace. It reuses the execution workspace's vendored crates by path: `hayro` (pure-Rust PDF rendering), `lopdf-unlock`, `zune-jpeg-strict`, and the glyph-raster fonts used to generate the synthetic test set.

| Crate | Owns |
|---|---|
| `ocr-core` | The canonical document model (§4), geometry (boxes, polygons, rotation), errors, IDs, content hashes. Only `serde` as a dependency, so the core API crate can use it too. |
| `ocr-intake` | Byte sniffing, limits, ZIP-bomb guard, PDFs (with password), images (JPEG, PNG, WebP, TIFF multi-page, BMP, GIF, AVIF), DOCX/PPTX/XLSX native text plus embedded images, CSV, EML, Outlook MSG (`cfb`), ZIP. Output: `PageUnit`s. |
| `ocr-raster` | Rendering PDF pages with hayro at any DPI; EXIF orientation; colour conversion to sRGB and greyscale; resampling (Lanczos3); JPEG encoding for models. |
| `ocr-vision` | Pure-Rust image algorithms, with no recognition: illumination normalization, Sauvola binarization, despeckle, deskew, orientation, perspective correction, connected components, ruling lines, layout segmentation (XY-cut), text-line and word segmentation, checkbox detection, ink maps (§6.2–6.4). |
| `ocr-models` | The model layer: the `VisionModel` trait, provider adapters, capability registry, routing, scheduler, retries, circuit breakers, cost metering, batch API, response cache (§5). |
| `ocr-pipeline` | The stage graph: triage, transcribe, tiling and stitching, verification, zoom re-reads, consensus, word and symbol alignment, tables, forms, confidence, Extract mode with validation and repair (§6). |
| `ocr-render` | Every output format (§7), including the searchable PDF writer with the glyphless CID font (moved here from `tools-worker/src/ai/text_layer.rs` with its tests) and PDF/A-2b. |
| `ocr-store` | Postgres access (sqlx) for jobs, pages, task leases and stage checkpoints; the object-storage client for the `ocr/` prefix. |
| `ocr-worker` (binary) | A long-running tokio service: leases page tasks, runs the pipeline, writes artifacts, reports progress. |
| `ocr-cli` (binary) | Runs the engine locally on a file, produces any output, prints a stage trace. Used for debugging and for the golden set. |
| `ocr-eval` (binary) | Golden-set runner and scorer (CER, WER, word IoU, table TEDS, field match, reading order, cost); synthetic test-set generator; model comparison and regression gate (§9). |

### 3.2 The API crate: `services/wellfriend-core-rs/crates/wf-ocr`

- Serves `/api/ocr/v1/**` on the Rust core, behind the existing Rust edge.
- Sign-in uses the existing session (`wf-auth`) for the browser and `ocr_live_…` / `ocr_test_…` keys for the API.
- Owns admission, the page ledger, idempotency, rate limits, webhooks and results delivery.
- Depends only on `ocr-core` from the engine workspace.

### 3.3 Schema

- `prisma/models/ocr.prisma` holds every table in architecture §18, plus `OcrStageCheckpoint`, `OcrModelRoute`, `OcrPromptVersion`, `OcrWebhookEndpoint` and `OcrWebhookDelivery`.
- It ships in its own migration.
- It keeps architecture §2.4's isolation: no relation into billing, credit, quota or tool tables.

### 3.4 Feature flag

- `WELLFRIEND_OCR_ENABLED` defaults to off.
- While it is off:
  - every `/api/ocr/v1` route and `/ocr` page answers 404;
  - the worker does not lease;
  - the OCR billing webhook acknowledges events and ignores them.

---

## 4. Canonical document model (`ocr-core`)

```rust
pub struct OcrDocument { pub job_id: String, pub engine: EngineVersion, pub pages: Vec<Page>, pub documents: Vec<ExtractedDocument>, pub usage: Usage }

pub struct Page {
    pub page_no: u32,                       // 1-based across the job
    pub source: SourceRef,                  // file, path in archive, page in file
    pub kind: PageKind,                     // born_digital | scanned | blank | cells
    pub size: PageSize,                     // width/height in px of the reference image, dpi, rotation applied
    pub languages: Vec<LanguageTag>,        // BCP-47, reported by the read, never guessed
    pub scripts: Vec<Script>,
    pub direction: Direction,               // ltr | rtl | mixed | vertical
    pub blocks: Vec<Block>,                 // reading order
    pub tables: Vec<Table>,
    pub key_values: Vec<KeyValue>,
    pub selection_elements: Vec<SelectionElement>,
    pub alignment: AlignmentQuality,        // exact | partial | block
    pub confidence: f32,
    pub flags: Vec<PageFlag>,               // e.g. table_reshaped, reread_used, consensus_disagreement
}

pub struct Block { pub id: BlockId, pub kind: BlockKind, pub geometry: Geometry, pub paragraphs: Vec<Paragraph>, pub confidence: f32 }
// BlockKind: title | section_header | text | list | table | figure | key_value | header | footer | page_number | signature | stamp | logo | handwriting
pub struct Paragraph { pub geometry: Geometry, pub lines: Vec<Line> }
pub struct Line { pub geometry: Geometry, pub words: Vec<Word>, pub direction: Direction }
pub struct Word { pub text: String, pub geometry: Geometry, pub confidence: f32, pub text_type: TextType, pub symbols: Vec<Symbol>, pub provenance: Provenance }
pub struct Symbol { pub text: String /* one grapheme cluster */, pub geometry: Geometry, pub confidence: f32 }
pub struct Geometry { pub bbox: BoxN /* page-relative 0-1 */, pub polygon: Vec<PointN> }
pub struct Table { pub geometry: Geometry, pub rows: u32, pub cols: u32, pub cells: Vec<Cell>, pub has_ruling: bool }
pub struct Cell { pub row: u32, pub col: u32, pub row_span: u32, pub col_span: u32, pub header: bool, pub word_refs: Vec<WordRef>, pub geometry: Geometry, pub text: String }
pub struct KeyValue { pub key: Vec<WordRef>, pub value: Vec<WordRef>, pub confidence: f32 }
pub struct SelectionElement { pub geometry: Geometry, pub selected: bool, pub confidence: f32 }
pub struct Provenance { pub source: TextSource /* text_layer | model_read | consensus | reread */, pub reads: u8, pub agreement: f32 }
```

- **Coordinates:** every box is page-relative (0–1), so the result is independent of resolution. Renderers convert to PDF points, hOCR pixels, ALTO units or Textract ratios.
- **Money and numbers in Extract:** fixed-point decimals (architecture §11).

---

## 5. Model layer: any model at any stage (`ocr-models`)

### 5.1 The trait

```rust
#[async_trait]
pub trait VisionModel: Send + Sync {
    fn descriptor(&self) -> &ModelDescriptor;
    async fn run(&self, req: ModelRequest) -> Result<ModelResult, ModelError>;
    async fn submit_batch(&self, reqs: Vec<(CustomId, ModelRequest)>) -> Result<BatchHandle, ModelError>;   // optional
    async fn poll_batch(&self, h: &BatchHandle) -> Result<BatchPoll, ModelError>;                         // optional
}

pub struct ModelDescriptor {
    pub key: ModelKey,                       // internal only, e.g. "anthropic/claude-haiku-5-5"
    pub provider: ProviderKind,
    pub max_image_long_edge: u32, pub max_images_per_request: u32, pub max_image_bytes: u64,
    pub structured_output: StructuredOutput, // native_json_schema | json_mode | prompt_only
    pub native_pdf: bool, pub prompt_caching: bool, pub batch: bool,
    pub context_tokens: u64, pub max_output_tokens: u32,
    pub price: PriceMicroUsd,                // per MTok in/out/cache-read, price tiers by prompt size
    pub limits: RateLimits,                  // rpm, input tpm, output tpm, concurrency
}
```

### 5.2 Providers

All providers use one async HTTPS client (reqwest with rustls), an allowlist of egress hosts, and keys read from `*_FILE` secrets with the existing permission checks.

| Adapter | Covers | Notes |
|---|---|---|
| `anthropic` | Claude models; **default Claude Haiku 5.5** (`claude-haiku-5-5`) | `POST /v1/messages`, `anthropic-version: 2026-10-21`, image blocks (base64 JPEG), `output_config.format` JSON schema, cached system prompt, Message Batches, token counting. No sampling parameters and no prefill. Handles `refusal` and `max_tokens`. |
| `openai_compatible` | OpenAI, and any server that speaks the Chat Completions API: vLLM, Ollama, LM Studio, OpenRouter, self-hosted open-weight vision models | Image parts as data URLs, `response_format: json_schema` where supported. |
| `gemini` | Google Gemini | `generateContent` with inline images and `responseSchema`. |
| `bedrock` | Models on Amazon Bedrock (Converse API) | SigV4 signing. |
| `http_template` | Any other HTTP model | Request and response mapping written in config (a JSON template plus JSON pointers), so a new in-house model needs no code. |
| `mock` | Tests and the golden-set dry run | Deterministic responses from fixtures. |

### 5.3 Roles and routing ("any level")

Each stage asks for a **role**, never a model.

The roles are `transcribe`, `transcribe_region`, `reread`, `consensus_read`, `layout_hint`, `table_structure`, `classify`, `extract`, `repair`, `build_schema` and `verify`.

The `OcrModelRoute` table maps each role to a chain:

```text
role      tier      chain (in order)                                                         effort / thinking
transcribe standard  anthropic/claude-haiku-5-5 → (escalate) stronger model                low / off
reread     standard  anthropic/claude-haiku-5-5 at 2x crop → stronger model                low / off
consensus  high      [haiku-5-5 @ full page, haiku-5-5 @ tiles, any second model]          low / off
extract    standard  haiku-5-5 → stronger model                                             medium / adaptive
```

- **Cascade:** start with the cheapest model and move to the next model in the chain only when verification fails (§6.6). Most pages never escalate.
- **Ensemble:** the consensus role runs several reads in parallel (different models, scales or crops) and merges them (§6.7).
- **Shadow:** a candidate model runs on a share of traffic. Its output is scored but never returned, and it costs the user nothing.
- **Per-tenant and per-tier overrides:** quality tiers `fast | standard | high` pick different chains.
- **Hot reload:** routes change in the database without a deploy, and every change is audited.
- **Prompt versions:** prompts live in `OcrPromptVersion` (role × model family × version). Model-specific tweaks stay in the adapter; the output contract is shared.

### 5.4 Scheduler and reliability

- **Per-provider and per-model limits:**
  - token buckets for requests per minute and input and output tokens per minute, fed by the response headers;
  - AIMD concurrency: halve on 429 or 529, add one step after each success window;
  - a circuit breaker that opens after repeated 5xx and probes half-open.
- **Fairness:** deficit round-robin across tenants, so one 2,000-page job can't starve small jobs.
- **Retries:**
  - **Rate limits:** jittered exponential backoff that honours `retry-after`.
  - **Invalid JSON:** one retry with the parse error.
  - **Truncation:** one retry with double the budget.
  - **Refusal:** go to the next model in the chain.
  - **Last resort:** the page fails and is released, never charged.
- **Cost guard:** the job's AI budget is checked before every call, and repairs and re-reads are capped at 30% of the first-pass cost (architecture §11.4).
- **Caches:**
  - page dedupe by image hash (per user, 24 hours);
  - a response cache keyed by (model, prompt version, input hash), so re-renders and re-runs cost nothing;
  - provider prompt caching for system prompts.
- **Batch path:** non-urgent jobs (`mode=batch`) use the provider batch API at half price, matched by `custom_id = job:page:role:attempt`.

---

## 6. Pipeline (`ocr-pipeline`)

Each page runs as a small DAG of stages, and every stage output is checkpointed by hash:

```text
intake → raster → preprocess → triage ─┬─ born-digital → text-layer words ─────────────────────┐
                                       ├─ blank → done (not charged)                           │
                                       └─ scanned → layout → read → verify ⇄ reread/consensus → align → tables/forms → confidence → result
```

### 6.1 Intake and raster

- Same rules and limits as architecture §5.
- Two images are kept per page:
  - the **reference image**: original resolution, or 300 dpi for PDFs, used for geometry and the searchable PDF;
  - the **model image**: resized to the model's `max_image_long_edge`, never upscaled.

### 6.2 Preprocess (`ocr-vision`)

| Step | Algorithm |
|---|---|
| Low resolution | Text under 12 px (about 100 dpi or less) is analysed on an integer bilinear upscale to about 20 px (at most 4×); the scale is part of the recorded map, and model images are never sent larger than the upload. |
| Illumination | Background estimate from a downscaled morphological closing; divide and rescale. Removes phone-photo shading. |
| Binarize | Sauvola with integral images (O(1) per pixel; window ≈ 1.5 × median text height, k = 0.34), adapting to local contrast. The letters' darkness is probed first: faint or blurred print (letter cores under about 65 % contrast) is thresholded at the window's mid-range instead (Bernsen), which keeps blurred letters their size; slightly faint print gets a lower k and a wider window. On such pages horizontal rules must be longer than 8 text heights and checkboxes are found as filled squares, their state read from the grey levels. |
| Despeckle | Connected components smaller than 0.15% of the median text height are removed |
| Deskew | Coarse-to-fine search over ±15° maximizing the variance of the horizontal projection profile of component centroids; residual skew below 0.1° |
| Orientation | Line axis from text-line projection energy; up/down from two votes, ink above vs below the x-height core and glyphs rising vs dropping. Agreement gives confidence; disagreement, few glyphs, headline or baseline scripts and pages upscaled 3× or more lower it. Under 0.5 the `layout_hint` role looks at the upload and its confident answer is applied (`orient.rs`). |
| Perspective | For photos: page quadrilateral from the largest four-corner contour of an edge map → homography → rectified page. Curved-page dewarping is out of scope for v1. |

Each correction is recorded, so boxes map back to the original image exactly.

### 6.3 Triage

- **Born-digital check:** architecture §6.1 (characters, unreadable glyphs, ink coverage via hayro full and text-only renders). Born-digital pages take their words and boxes from the PDF text layer, and no model call is made.
- **Blank:** Sauvola ink below 0.5%.
- **Other signals:** table likelihood from ruling lines, density (median text height in model-image pixels), handwriting likelihood (stroke-width spread per word, `ocr-vision` `handwriting`; with the model's `[handwritten: …]` marks it sets `text_type: handwriting`), and script, when a text layer exists.

### 6.4 Layout (geometry)

- **Connected components:** two-pass union-find labelling with 8-connectivity, plus statistics per component.
- **Ruling lines:** morphological openings with long horizontal and vertical kernels, giving table grids and underlines. They are removed before word segmentation.
- **Regions:** recursive XY-cut on whitespace valleys, with column detection, giving text, table, figure and margin regions with IDs.
- **Lines:** a projection profile within each region, or a vertical profile for vertical CJK.
- **Words:** an Otsu split of inter-component gaps per line.
- **Checkboxes:** square-ish components of box size with a hollow or filled interior. The fill ratio decides `selected`.
- **Figures, signatures, stamps:** large components that aren't text, plus the model's marks.

### 6.5 Read: the model reads, anchored to geometry

- **Region-anchored transcription:**
  - the model image is sent with the list of detected regions (ID and box);
  - the model returns Page Markdown per region ID, and new regions for anything the geometry missed;
  - this anchoring is what makes word alignment exact on dense and multi-column pages.
- **Tiling:**
  - when text is too small at the model's resolution (median x-height under about 12 px), or the page is taller than 1:4, it is cut into overlapping tiles at full resolution;
  - each tile is read, and tiles are stitched by aligning the overlapping text (Smith–Waterman on word tokens) so nothing is doubled or lost.
- **Normalizer:** architecture §8.2, extended for region IDs.

### 6.6 Verify (two-way geometry check)

| Check | Detects | Action |
|---|---|---|
| Ink with no text: a region or line with ink but no aligned words | Missed text | Re-read that crop at 2× scale with the `reread` role |
| Text with no ink: words aligned to empty space, or a read longer than the ink allows | Hallucination | Re-read the crop. If it still disagrees, drop the words and flag the page. |
| `[illegible]` or low-agreement words | Hard handwriting, faded print | Zoomed crop re-read; on high tier, consensus |
| Length vs ink density | Truncation | Re-read the page |
| Table shape vs ruling grid | Missed or split columns | `table_structure` role on the table crop |
| Script vs text layer, reported scripts or ink width; a re-read in another script | Translation instead of copy | One re-read with the copy-not-translate prompt; if the mismatch persists, flag `possible_translation` |

Each finding escalates once along the route chain. Anything still unresolved is flagged, never invented.

### 6.7 Consensus (high tier, or automatic on disagreement)

- **Inputs:** several independent reads, from different models, scales or crops.
- **Merge:**
  - token-level progressive multiple alignment (Needleman–Wunsch against a pivot read);
  - weighted voting per aligned column (ROVER style), with weights from each model's measured accuracy on the golden set.
- **Results:**
  - the agreement ratio becomes a confidence feature;
  - columns with no majority keep the most-trusted read and are flagged.

### 6.8 Align (words and symbols)

- **Words:** architecture §8.4 steps 1–2.
  - When counts are equal, words map to boxes in order.
  - Otherwise, dynamic programming fits expected width to box width, with merges and splits.
  - Unspaced scripts use grapheme cells cut at ink-column gaps, and dictionary word grouping for Thai, Lao, Khmer and Myanmar (ICU4X compiled dictionaries): each dictionary word gets the union of its clusters' boxes, each cluster keeps its own symbol box.
- **Symbols:** each word box is split at ink-column gaps per grapheme cluster, falling back to an advance-width estimate.
- **Quality:** recorded per page as `exact | partial | block`.

### 6.9 Confidence

- **Features:** consensus agreement, re-read agreement, alignment cost, ink match, `[illegible]` marks nearby, the model's self-report, character-class plausibility (for example, a digit inside a word of letters), and dictionary hits where a word list exists for the language.
- **Score:** a logistic model per role with isotonic calibration, fitted on the golden set by `ocr-eval calibrate`. A confidence of 0.9 then means about 90% of such words are correct.
- **Default:** heuristic weights until the first calibration.

### 6.10 Tables and forms

- **Ruled tables:** grid from the ruling lines → cells (spans from missing internal lines) → words assigned by box → cross-checked against the model's pipe table.
- **Borderless tables:** the model's table structure → columns found by clustering word x-intervals.
- **Key-value pairs:** the model pairs keys and values. Both sides are grounded to word boxes by text match. Pairs whose text isn't found on the page are dropped and flagged.
- **Checkboxes:** the geometry measure (§6.4) and the model's `[x]` / `[ ]` mark must agree; disagreement lowers confidence.

### 6.11 Extract mode

Architecture §9–§11 unchanged (classify, extract, repair, build_schema, code checks, fixed-point numbers), now grounded to word boxes. "Queries" (questions instead of a schema) are a built-in schema shape. Money checks run per currency: rows carry a `currency` column (or a currency code or sign in the printed amount), each currency's rows are checked against that currency's subtotal or total (`subtotal_<ccy>` / `total_<ccy>`, or the document total when it is in that currency), and amounts in different currencies are never summed.

---

## 7. Outputs (`ocr-render`)

All outputs are rendered from the canonical model by code.

| Format | Contents |
|---|---|
| Canonical JSON | §4, with the full hierarchy |
| Textract-compatible JSON | `Blocks[]` with `PAGE`, `LINE`, `WORD`, `TABLE`, `CELL`, `MERGED_CELL`, `KEY_VALUE_SET`, `SELECTION_ELEMENT`, `SIGNATURE`, `LAYOUT_*`; `Geometry.BoundingBox` and `Polygon`; `Relationships`; confidence 0–100. Lets Textract users switch without changing their code. |
| Vision-compatible JSON | `fullTextAnnotation.pages[].blocks[].paragraphs[].words[].symbols[]` with `boundingBox.normalizedVertices`, confidence, and detected languages and breaks |
| hOCR | `ocr_page` / `ocr_carea` / `ocr_par` / `ocr_line` / `ocrx_word` with `bbox` and `x_wconf` |
| ALTO XML 4 | `Page` / `PrintSpace` / `TextBlock` / `TextLine` / `String` / `SP` with `WC` |
| Searchable PDF | Original page images (or the original PDF page for born-digital pages) plus an invisible text layer, word by word. See below. |
| TXT | Reading order; tables tab-separated; form feed between pages; header and footer optional |
| Markdown | Clean Page Markdown; tables as pipe tables |
| DOCX | Real headings, lists and tables |
| XLSX / CSV | Tables, and Extract fields and line items; typed cells; spreadsheet-injection guard |
| HTML | Printable page with an optional overlay of word boxes |

**Searchable PDF in detail:**
- Each word is placed at its baseline with `Tz` fitted to its box, which gives exact word selection.
- One glyphless CID font (Identity-H with a full ToUnicode map) covers every script.
- Right-to-left text is kept in logical order.
- The original images are kept untouched, either as JPEG pass-through or losslessly.
- Optional PDF/A-2b output adds an XMP metadata stream, an sRGB OutputIntent and embedded fonts. veraPDF validation is a manual step.

Every request can ask for any number of formats in one call (`outputs: ["searchable_pdf", "txt", "textract_json"]`).

---

## 8. API (`wf-ocr`, `/api/ocr/v1`)

Architecture §13 is unchanged in contract. In summary:

| Method | Path | Purpose |
|---|---|---|
| `POST` | `/detect` | Sync, ≤ 15 pages, ≤ 10 MB. Returns the canonical JSON inline, or any requested format as base64. |
| `POST` | `/jobs` | Async. Upload or URL, options (mode, features, outputs, quality tier, languages hint, page range, password, webhook, `batch`, `template_id`). Returns `202` with the job ID. |
| `GET` | `/jobs?cursor=&limit=` | The caller's own jobs, newest first (keyset pages) |
| `GET` | `/jobs/{id}` | Status, page progress and pages charged |
| `GET` | `/jobs/{id}/result?format=…&page_token=…` | Paginated result in any format, or a signed download link |
| `GET` | `/jobs/{id}/pages/{page}/image` | The page as it was read, for the review screen, until the 24-hour deletion (`410 result_expired` after) |
| `PATCH` | `/jobs/{id}/documents/{index}/fields` | Review-screen corrections, kept as `edited_value` next to `value`; downloads use them |
| `GET`, `POST` | `/templates` | Saved Extract templates (a custom schema or questions); `GET`, `PATCH`, `DELETE` `/templates/{id}` |
| `DELETE` | `/jobs/{id}` | Cancel; unused pages are released |
| `POST` | `/webhooks`, … | Signed webhooks (`ocr.job.completed`, `ocr.job.failed`, `ocr.page.completed`) with retries |
| `GET` | `/usage` | Page balance by bucket |

**Request options:**
- `features`: `text | layout | tables | forms | signatures | queries`, similar to Textract's FeatureTypes;
- `quality`: `fast | standard | high`.

**Request handling:**
- An `Idempotency-Key` header is required on writes.
- Errors use architecture §13.4's codes.
- Responses name only the engine version (`read-v1`, `extract-v1`), never the provider or model.

---

## 9. Quality system (`ocr-eval`)

### 9.1 Synthetic test set (built in this plan)

- `ocr-eval synth` renders known text into page images with exact ground-truth word and symbol boxes.
- It uses rustybuzz shaping plus the glyph-raster fonts, across the Tier 1 scripts.
- It then applies degradations:
  - noise, blur and JPEG artefacts;
  - skew, rotation and perspective;
  - uneven lighting, low contrast, fax dither and stains;
  - ruled and borderless tables, multi-column layouts, checkboxes.
- This makes the geometry, alignment and renderers testable offline, without labels or a model.
- With the `mock` model replaying the ground truth, the full pipeline is tested end to end in CI.

### 9.2 Golden set

- Real documents, owner-supplied and anonymized, organized per architecture §17.1.
- The format is one folder per document: the source file, `expected.page.json` (canonical model, words and boxes) and difficulty tags.
- The repository holds the format, the tools and a small set of public-domain fixtures. Customer documents stay out of git.

### 9.3 Scores and gate

- **Scores:** CER and WER (Levenshtein on NFC text), word IoU, reading-order errors, table TEDS (tree edit distance), field exact match, check-pass rate, hallucination count, injection-followed count, cost per 1,000 pages, and p50/p95 latency.
- **Engine comparison:** `ocr-eval compare --baseline textract.json` scores Textract or Vision exports on the same pages with the same metrics.
- **`ocr-eval gate`:** fails when any metric regresses beyond tolerance. Every route or prompt change must pass it before it goes live (architecture §17.3).
- **`ocr-eval calibrate`:** fits the confidence calibration (§6.9).

---

## 10. Reliability, scale and security

- **Worker:**
  - leases `OcrPageTask` rows with `FOR UPDATE SKIP LOCKED`, a heartbeat and an expiry; every time the queue decides on runs on the database's clock (`wf_ocr::queue::DB_NOW`): lease expiry (set, renewed, compared, and the exhausted-task and stuck-job sweepers' view of it), when a queued task is due (`availableAt` at creation, after a retry's backoff, a hand-back or a batch poll's wait, a template build's backoff), the pages-per-minute window (`firstLeasedAt`), the free tier's UTC day (spend recorded, the cap, the spend alert's window, held reservations), a running job's progress stamps and its reservation's expiry, and the whole sweeper pass (the worker reads the database's time once under the sweeper lock), so clock skew between workers cannot steal a live lease, keep a dead one, run a retry early, start pages over the limit, move the free day or fail a live job; every time an API server or worker writes for another process to compare is set on the same clock in SQL: a job's `createdAt`, `updatedAt`, `inputExpiresAt` and `retentionExpiresAt`, an `Idempotency-Key`'s expiry and claim lease, a settled page's dedupe window (`OcrPage.updatedAt`), a webhook delivery's first `nextAttemptAt`, a top-up's and a plan checkout's `createdAt`, ledger entries (the `/usage` days), model calls and engine-status reports, a spend review's clearing, a free-grant refusal and an API key's last use; the API compares a job's expiries and a bucket's on the database's clock read with the row (`JobRow::as_of`, `ledger::db::account_at`); a worker's or server's own clock only stamps display records and paces its own loops;
  - on a graceful shutdown hands its tasks back without spending an attempt (`queue::hand_back`); a crash still spends one when its lease runs out;
  - stores each page's intake checkpoint as one object: the `PageUnit`'s JSON head, then the reference image's own bytes (`wf_ocr::store::encode_intake_unit`; the earlier all-JSON layout, image base64 inside, is still read);
  - is crash-safe through stage checkpoints;
  - scales horizontally;
  - CPU stages (render, vision) run on a bounded Rayon pool, and model calls on tokio, so neither starves the other.
- **Ledger:**
  - architecture §3 reserve → commit → release, in Postgres transactions;
  - sweepers release expired reservations;
  - property tests over random reserve, commit, release and refund sequences.
- **Isolation:**
  - architecture §2.4 guards, ported to Rust: no import from billing or tool crates, schema relation test, feature flag, separate migration;
  - an OCR-only provider key and workspace (`WELLFRIEND_OCR_ANTHROPIC_API_KEY_FILE`).
- **Security:**
  - byte-sniffed intake with hard limits;
  - decompression-bomb guards (ratio, total and pixel caps checked before decoding);
  - prompt-injection framing, with page text never placed in system prompts;
  - spreadsheet-injection guard;
  - signed webhooks;
  - per-key rate limits;
  - artefacts under `ocr/{userId}/{jobId}/` with retention sweeps (architecture §15.5).
- **Observability:**
  - per-stage spans and metrics: pages per minute, model latency, cost, escalation, re-read and consensus rates, alignment quality;
  - a daily quality dashboard query (architecture §17.4).

---

## 11. Build order on `claude-1-session`

Each phase ends with its tests green, a ledger entry with its guard (QF-2422 onwards), and a push to `claude-1-session`. Nothing goes to `main`.

| Phase | Scope | Exit check |
|---|---|---|
| A — Foundations | Workspace; `ocr-core` model and geometry; `ocr-models` (trait, Anthropic, OpenAI-compatible, Gemini, Bedrock, HTTP-template and mock adapters; routing; scheduler; retries; caches); `ocr.prisma` + migration | Adapter contract tests against recorded HTTP fixtures; routing and scheduler property tests; schema isolation test |
| B — Vision | `ocr-intake`, `ocr-raster`, `ocr-vision`, `ocr-eval synth` | Synthetic set: deskew error < 0.2°, binarization keeps ≥ 99% of text ink, word segmentation F1 ≥ 0.97 on clean synthetic pages |
| C — Pipeline | Triage, region-anchored read, tiling and stitch, verify, re-read, consensus, alignment, tables, forms, confidence, Extract | End-to-end on the synthetic set with the mock model: word IoU ≥ 0.95 on clean pages, every verification path exercised |
| D — Render | All twelve formats; the searchable PDF writer with exact word placement; PDF/A-2b | Round-trip tests: text extracted from the searchable PDF equals the canonical text; Textract and Vision JSON validated against their published shapes; hOCR and ALTO parse |
| E — Service | `ocr-store`, `ocr-worker`, `ocr-cli`; `wf-ocr` API with ledger, idempotency, webhooks, flag | API contract tests on a disposable Postgres; ledger property tests; isolation guards |
| F — Quality | `ocr-eval` scoring, compare, gate, calibrate; golden-set format and public fixtures; docs | The gate runs in CI on the synthetic set and mock model |
| G — Browser | `/ocr` pages: upload, progress, results, downloads, using shared design-system primitives | Design-system guards pass |

### 11.1 Owner actions before launch

These are outside the code. The engine stays behind the flag until they are done.

1. A separate provider workspace key for OCR (`WELLFRIEND_OCR_ANTHROPIC_API_KEY_FILE`), and keys for any other provider to be enabled.
2. Dodo products and webhook secret for OCR top-ups and the browser plan (architecture §3).
3. Golden-set documents, anonymized, so the engine can be measured on real pages and confidence can be calibrated. Without them, the "Textract level" claim stays unproven.
4. The deploy itself and turning on the flag. Both follow the deploy notes in `docs/deployment/`.

---

## 12. As built

The engine runs end to end on `claude-1-session`: intake → `ocr-pipeline` → `ocr-render`, in the worker and in the CLI, through one engine (`PipelineEngine`). It is off (`WELLFRIEND_OCR_ENABLED`) and not deployed.

**Crates** (`services/wellfriend-ocr-rs/crates`): `ocr-core`, `ocr-models`, `ocr-intake`, `ocr-raster`, `ocr-vision`, `ocr-pipeline`, `ocr-render`, `ocr-store`, `ocr-worker`, `ocr-cli`, `ocr-eval`; the API is `wf-ocr` in the core workspace. **Binaries:** `wellfriend-ocr-worker`, `wellfriend-ocr`, `ocr-eval`.

**The engine seam.** `ocr_worker::engine::PageEngine` is what the worker and the CLI call; `ocr_worker::pipeline::PipelineEngine` is its only engine. It maps the job's options onto the pipeline (Read, or Extract with the job's schema or questions; quality tier → route chains), keeps the pipeline's stage checkpoints in the job's checkpoint store, retries a page later when the provider is down or slow (`engine_unavailable`, `engine_timeout`, honouring `retry-after`) and fails it otherwise (released, never charged), and runs Extract (classify, extract, validate, repair) once per job at finalize. Models: the provider (`WELLFRIEND_OCR_ENGINE=anthropic`, key file `WELLFRIEND_OCR_ANTHROPIC_API_KEY_FILE`) or, for staging, a placeholder model (`mock`) that reads every measured line as a fixed placeholder. An optional calibration table (`WELLFRIEND_OCR_CONFIDENCE_CALIBRATION_FILE`, from `ocr-eval calibrate`) maps word confidence.

**Run the CLI** (no database, no object storage):

```sh
wellfriend-ocr run scan.pdf --out out/ --format json,txt,searchable_pdf --trace --mock
wellfriend-ocr run golden/doc-1/source.png --out preds/doc-1.json --mock-truth golden/doc-1
```

Without `--mock` it uses the provider key. `--mock-truth DIR` replays `DIR/expected.json` through the real pipeline (every stage runs; only the model's answers come from the truth), which is how the gate runs without a provider. `--shaping FILE.json` lays out an Extract run's XLSX and CSV like a template's output shaping (checked with `ocr_core::Shaping::parse`, applied through `ocr_worker::output::shaped` as the worker does; a Read run refuses it with exit code 2).

**Page purchases** (core server settings, all optional; unset leaves purchases off and `/api/ocr/v1/billing/*` answers `503 billing_not_configured`): `WELLFRIEND_OCR_PAYMENTS_API_KEY_FILE`, `WELLFRIEND_OCR_PAYMENTS_WEBHOOK_SECRET_FILE`, `WELLFRIEND_OCR_TOPUP_PRODUCT_ID`, `WELLFRIEND_OCR_PLAN_PRODUCT_ID`, `WELLFRIEND_OCR_PAYMENTS_MODE` (`test` or `live`), and optionally `WELLFRIEND_OCR_PAYMENTS_BRAND_ID`, `WELLFRIEND_OCR_PAYMENTS_RETURN_URL` and `WELLFRIEND_OCR_LOCAL_PRICES_FILE` (the owner's fixed local-currency prices of USD amounts and each currency's top-up product, `wf_ocr::billing::local_prices`; unset or invalid keeps checkout in USD; the worker reads it too). These are OCR's own and never the Wellfriend checkout's (QF-2389).

**Run the worker:** `infra/ocr/ocr-worker.env.example` lists every setting; the unit is `infra/ocr/systemd/wellfriend-ocr-worker.service` (not installed). With the flag off it exits 0 and leases nothing.

**Score and gate:**

```sh
ocr-eval run --truth crates/ocr-eval/golden-example --out /tmp/preds --label pipeline-mock-truth \
  --engine-cmd "wellfriend-ocr run {source} --out {out} --mock-truth {doc_dir}"
ocr-eval score --truth crates/ocr-eval/golden-example --pred /tmp/preds --label pipeline-mock-truth --out /tmp/report.json
ocr-eval gate --baseline crates/ocr-eval/baselines/golden-example.pipeline-mock-truth.json --candidate /tmp/report.json --no-floors
```

`ocr-cli/tests/golden_gate.rs` runs this flow in CI against the committed baseline with the ship-target floors (latency left out: it depends on the machine). The four example pages (an invoice with Extract truth, a 100 dpi table, a blurred 50 dpi form, an upside-down 50 dpi table) meet the floors: 0 % CER, 96.8 % word-box recall, every checkbox, every invoice field and line item. On a 40-page 200 dpi synthetic set the same flow scores 0.00 % CER and 99.97 % word-box recall on all 40 pages (from 10.4 % and 83.8 % before QF-2390, and 0.4 % and 95.6 % after it, when the three Devanagari pages sat at 67–69 % recall); the same set at 100 dpi scores 99.4 % and at 50 dpi 89.6 % recall. Real numbers wait on the golden set.

**Open items.**

- Owner inputs: the provider key file; anonymized golden-set documents with hand-checked truth (and optional Textract or Vision exports) to measure the engine, calibrate confidence and set real baselines; the Dodo products and webhook secret; Privacy Policy and Terms wording for Wellfriend OCR (QF-2428); the deploy and turning on the flag.
- Pipeline (QF-2430; the rest closed in QF-2390): tiling and model image size are tunable per route step (`tile_min_text_height_px`, `image_long_edge`; quality.md §6) but tuned only on the synthetic example, which shows no better value than the default; real tuning needs the golden set and the provider. Closed in QF-2395: headline-script word segmentation (word gaps measured on the letters' core height under the headline; combining marks take no advance in the aligner); orientation from headlines and from punctuation on the baseline, with the job's language hints naming the script (`hi`, `ar`, `ru`, ...), so Devanagari pages no longer ask the model at 50–200 dpi and two agreeing cues are trusted even on a 4× upscale (50 dpi set: 32 of 40 pages still ask, down from 40); A4 at 300 dpi analysed in about 1.0 s (release). Still open: short Cyrillic pages without a language hint, and most Latin pages at 50 dpi, still rely on the model's orientation answer (too few marks or too blurred to corroborate).
- Worker (QF-2431, closed in QF-2388): a failed job refunds every page it charged (`lifecycle::fail`, one REFUND per COMMIT); intake stamps progress (`lifecycle::progress`) so the 30-minute stuck-job limit never fails a moving intake; a multi-table CSV is stored and served as `.csv.zip` (`application/zip`); the same person's page within 24 hours is reused free (`wf_ocr::dedupe`, released `duplicate`); `batch` jobs send their model calls as provider batches (`ocr_models::deferral`, `ocr_worker::service::batch`; 30 h reservation, 48 h stuck limit). URL input, the job list, corrections and templates are served (§8). Templates are created from a schema, questions or a plain-English description.
- Service gaps (closed in QF-2391, migration `20261101000100_ocr_service_gaps`):
  - **Templates from plain English.** `POST /api/ocr/v1/templates` `{ name, description }` saves a `building` template; the worker leases it (`wf_ocr::templates::lease_builds`), makes one `build_schema` call through `PageEngine::build_schema` (`ocr_pipeline::extract::build_schema_raw`), and `finish_build` checks the answer with `wf_ocr::schema` and stores it `ready`, or `failed` with `schema_invalid` (with the reason), `content_refused`, or `engine_busy` after five attempts with backoff. The create waits up to the sync wait (`201`/`202`, `?wait=false`); a job naming a building template gets `409 result_not_ready`. The placeholder model (`--mock`) answers `build_schema` (one field per phrase) and `layout_hint` (no opinion).
  - **Bulk corrections.** The fields PATCH also takes `{ "edits": [{ "document"?, "line_item"?, "field", "value" }] }` across documents, applied to a copy and written only when every edit applies (the refused edit's position is `edit`); one re-render per request. The single-document shape is unchanged.
  - **Browser pages** (QF-2392): `/dashboard/ocr/templates` creates templates from a description or questions, follows each build until `ready` or `failed` (plain explanation from the catalogue), lists a ready template's fields and deletes; the upload form offers only ready templates. The Extract review saves many corrections, across documents, in one bulk request and keeps the others when one is refused. `scripts/ocr-pages-contract-tests.mjs` guards both.
  - **Browser pages, third round** (QF-2393, no API change): template rename and replacing a failed build with questions or a schema (`PATCH /templates/{id}`); "Test on a sample" as an ordinary charged Extract job on the first 2 pages; the Extract review as two panes (the page drawn from word boxes with the selected value's `box` marked, N / Shift+N and Tab-in-editor between flagged values, "Apply to all" across documents, the save bar at the foot of the values pane). Open: a column remap across documents has no API.
  - **The page image** (QF-2394): `GET /jobs/{id}/pages/{page}/image` (`wf_ocr::page_image`) serves the reference image the worker keeps in each page's `intake` checkpoint, with its own type, `Cache-Control: private` never past the 24-hour deletion (at most an hour) and `nosniff`; `410 result_expired` after the deletion, `404 not_found` for a page without one, another person's job `404 job_not_found`. The Extract review shows the scan with the read boxes over it and draws the page from the text read only when the image is gone or there is none. The edge's `/api` no-store rule replaced the route's `Cache-Control`; it now leaves this one path out (next.config.ts and `wf-edge` `headers::config_headers`, QF-2396).
  - **Payments webhook while OCR is off.** An event signed with OCR's own secret is acknowledged and ignored (`200`, no database access); anything else is the core's 404, like every other route.
  - **Pending top-ups.** The sweepers ask the provider (`GET /checkouts/{id}`, `GET /payments/{id}`) about top-ups still pending after 15 minutes, each at most hourly: a matching succeeded payment is credited through the webhook's path (exactly once with a later webhook), a failed one fails, a checkout unpaid after 24 h fails `checkout_expired`. The worker reads `WELLFRIEND_OCR_PAYMENTS_*` for this.
  - **Plan-payment refunds.** A confirmed plan payment is recorded (`OcrPlanPayment`); its refund reverses the period's browser pages in proportion, a lost dispute every remaining one (`REVERSAL`, deficit and restriction exactly as for a top-up; `Source::reversible`).
  - **The Wellfriend payments handler** (Rust `wf-billing` and the TypeScript route) leaves a dispute of an OCR payment to OCR instead of writing it to the provider financial ledger.
  - **HTML after the page images are deleted.** The service renders HTML with its highlights; a re-render after the 24-hour deletion shows each page's corrected text with a note that the image is not kept (outputs.md). Batches are grouped per model and prompt, so a run deferring an orientation check and a transcription sends two batches.
- Design audit (QF-2396): architecture.md was checked section by section against the code. Closed:
  - **Import boundary** (§2.4.1): `eslint.config.mjs` `no-restricted-imports` both ways for the OCR browser modules; `pnpm test:ocr-pages` checks every specifier.
  - **Browser overflow setting** (§3.1, §19.5): `GET`/`PATCH /api/ocr/v1/settings` (session only), the Pages-screen checkbox, and a `402 insufficient_pages` that names `overflow: false` and `pages_available_with_overflow`. `ROUTES` has 19 entries.
  - **Local-currency checkout** (§3.1): `WELLFRIEND_OCR_LOCAL_PRICES_FILE`; `POST /billing/top-ups` `currency`; `/billing/tiers` `local_currencies`; pages always from the USD amount.
  - **Nightly ledger reconciliation** (§3.4, §15.3): `sweepers::reconcile_ledger` checks each account every 24 hours (migration `20261101000200_ocr_ledger_reconciliation`, `OcrPageAccount.reconciledAt`), invariant 4 included; mismatches are logged, never corrected.
  - **Tax IDs** (§8.5): UK VAT, ABN, BN, CNPJ, CPF, RFC, Saudi VAT, UAE TRN, NPWP and the Japanese invoice registration number, beside GSTIN, EU VAT and EIN.
  - **Page-image caching through the edge** (QF-2394 open item), and the upload page no longer offers HEIC, which intake rejects.

  Still open, with proposals in the audit: HEIC intake (needs the owner's dependency decision). The OCR AI-processing agreement (§14.4) mechanism is built (QF-XXXX, below); only the owner's wording remains. (The audited route editor over `OcrModelRoute` was closed in QF-2401, below. Account erasure and the 13-month purge, the cancel that keeps finished pages, the plan refund before its period and the page failure code names were closed in QF-2400, below.)
- Queue fairness, the free tier and free grants (QF-2397, migration `20261101000300_ocr_queue_fairness`; architecture §13.5, §15.2, §16):
  - **The lease** (`wf_ocr::queue::lease`, policy `wf_ocr::fairness`, both `lease` and `lease_job`): one transaction under `pg_advisory_xact_lock(hashtext('wellfriend-ocr-lease'))` reads each person's first runnable tasks, their lane (any top-up or plan bucket = paid), spend review, live leases and page starts in the last minute, then chooses. Pages per minute: 300 page starts for everyone, free or paid (QF-9220; free was 10) (`OcrPageTask.firstLeasedAt`; retries and batch polls are not counted again). Per person: at most 12 leases at once, so one job's pages run side by side up to 12 (QF-9221). Fair share: nobody above 25 % of the pool (live leases plus this lease) while others wait; leftover slots go round. Free lane: no handicap since QF-9220 (it was 5 minutes); API and re-render tasks a minute ahead per priority step. Unfinished jobs: 10 per account for everyone (QF-9220; free was 1). The worker runs 16 tasks at once and polls an empty queue at most every second (QF-9221, QF-9222). Nothing it holds back fails; `LeasedTask.free` carries the lane.
  - **Cost and the free-tier cap:** the worker records each read page's and each Extract document step's AI cost (`wf_ocr::spend::record`, `OcrSpendDay`); `WELLFRIEND_OCR_FREE_DAILY_COST_CAP_USD` (worker; unset = no cap) holds free intake and page tasks once the free lane's cost of the UTC day reaches it, and `spend::hold_free_reservations` keeps the held jobs' reservations open until the next day. The stuck-job sweeper leaves a job whose intake or pages wait for their first lease alone until its reservation runs out (48 h without one).
  - **Spend alerts:** `spend::review_spend` (every sweep) pauses an account above 3× its mode's 7-day cost per page (20 pages or more): `OcrPageAccount.spendReviewAt`/`spendReviewNote`, an `ocr_spend_alert` error log, no leases until `spend::clear_review`.
  - **Free grant** (`wf_ocr::free_grant::on_visit`): unique Google-subject and phone hashes on `OcrFreeGrant` (the Google subject is read from the sign-in `account` row, the only non-OCR read, allowed by `tests/isolation.rs`), and the owner's disposable-domain list `WELLFRIEND_OCR_DISPOSABLE_DOMAINS_FILE` (core server; unset = no list).
  - Open: no verified phone source in sign-in; device fingerprinting (browser signal and privacy decision, owner); the engine does not report a failed page's cost, so it is not counted; the spend alert's factor, window and minimum pages and the lane handicap are constants to tune on real traffic.
- Browser remainder, live monitoring and the column remap (QF-2398, migration `20261101000600_ocr_model_monitoring`):
  - **History** (`/dashboard/ocr/history`): `GET /jobs?q=` searches file names on the server (case-insensitive, `%` and `_` literal) in the same keyset pages; the shared search row, `RecordCursorPager`, re-download of any format, delete or cancel behind a confirmation.
  - **Paste and camera** (`DocumentDropzone` `pasteImages`, `capture`): an image pasted anywhere but a text field becomes the file (`screenshot-YYYYMMDD-HHMMSS.png`); "Take a photo" opens the phone camera.
  - **Read side by side**: the review's page pane beside each page's text.
  - **Usage chart**: `GET /usage?by=day&days=7..90` (pages committed per UTC day by channel, less later refunds, every day listed); DOM bars in the brand token with every figure in a table.
  - **Key quick start**: curl, Python and Node.js with the key from `WELLFRIEND_OCR_KEY` and an Idempotency-Key.
  - **Degraded banner**: each worker reports `OcrEngineStatus` (a model's circuit breaker open or half-open, `Engine::open_circuits`, or leasing paused after an outage) at start, on change and every 30 s; `GET /health` answers `degraded` from reports under 2 minutes old (and `true` when the status cannot be read); every OCR page shows the banner.
  - **Model calls** (`OcrModelCall`): `ocr_models::call_log` records, task-locally, every call `Engine::run_role`/`run_ensemble` route and every explicit step a stage runs (model, fallback step, outcome, tokens, cost, latency, the document's type and index for Extract); the worker writes them per page, per document step (each extracted document's checks passed, repaired, confidence and pages on its last extract call) and per template build. Shadow calls and calls deferred to a batch are not recorded until a batch answers them.
  - **Admin monitoring** (`/admin/operations/ocr`, private Admin host): `wf-admin` `ocr_monitoring` behind `requireNewAdminOwner()` and the `admin-owner` page-data alias reads `wf_ocr::monitoring::dashboard`: per model and per document type check-pass, repair, fallback, refusal and failure rates, average confidence, cost per page and latency over 1/7/30/90 days, and each worker's engine status; not found while OCR is off. The audited route editor over `OcrModelRoute` and the paging alert followed in QF-2401 (below).
  - **Column remap** (§14.2): a bulk edit `{ "remap": { "from", "to" }, "scope": "line_items" }` (`"undo": true` to put both columns back) moves the shown values of one line-item column to another in every document, as corrections beside the values read; the template is not changed. The review offers it on each line-item column header and says so.
- Output shaping, languages and Outlook intake (QF-2399, migration `20261101000500_ocr_template_shaping`):
  - **Template output shaping** (§9.5, §12): `OcrTemplate.shaping` (create and PATCH, `null` removes; checked by `wf_ocr::schema::check_shaping` against the template's schema or questions) and a job's `shaping` option (Extract only; the template's when the job sends none) carry columns with display names and order, grain, date style, separators, currency and metadata to the worker, which records the shaping on the result (`OcrDocument.shaping`) and passes each field's kind from its schema (`ocr_worker::output::field_kinds`). XLSX opens with `Summary` (one row per document) and `Line items`, with typed number and date cells; CSV follows the same sheets (`summary.csv`, `line-items.csv`). The canonical JSON keeps its shape. outputs.md "Output shaping".
  - **`language_tier`** (§8.5): each read page says `1` when every language it reported is in the Tier 1 list (`ocr_core::languages`), `2` when any is not; no tier without languages. The golden baseline (scores) is unchanged.
  - **Calendars** (§8.5): `ocr_pipeline::extract::calendar` converts Thai Buddhist and Japanese era dates exactly, Solar Hijri (jalaali 33-year rule) and Hebrew (molad and postponements) arithmetically, and Hijri through the Umm al-Qura table (1343–1500 AH, from ICU's `islamic-umalqura`); the source keeps the printed date, confidence × 0.9, flag `calendar_converted`. Unclear text is left as read.
  - **Outlook MSG** (§5.1): `ocr_intake::msg` reads the compound file with `cfb =0.15.0` (pure Rust, MIT): headers and body as one page, attachments re-enter intake, attached messages are read as messages one container level deeper; the API admits `application/vnd.ms-outlook` and the upload page offers `.msg`.
- Job lifecycle and account erasure (QF-2400, no migration; architecture §3.7, §13.2, §13.4, §15.5):
  - **Cancel that keeps finished pages** (§13.2): `POST /api/ocr/v1/jobs/{id}/cancel` (`wf_ocr::lifecycle::cancel`) releases exactly the pages not yet done and re-queues the job's `finalize`; the worker assembles and renders the done pages and records the result with `lifecycle::finish_canceled`, so the job ends `canceled` with a result (`result.pending` until then). `DELETE /jobs/{id}` still deletes files and results. A finalize whose job ended another way meanwhile deletes what it stored. The job page's and the History page's "Cancel job" use it. `ROUTES` has 20 entries.
  - **Public page failure codes** (§13.4): `failed_pages[].code` in `GET /jobs/{id}`, the canonical JSON (`ocr-render` `canonical`) and stored documents read back is one of `content_refused`, `unreadable`, `engine_failed`, `timeout` (`ocr_core::OcrErrorCode::page_failure_code`); the engine, page rows and ledger keep the engine's codes.
  - **Plan refund before its period** (§3.7): a refund or lost dispute of a plan payment whose period has no bucket yet is recorded on the payment; the subscription event that grants the period reverses it in the same transaction (`billing::plan_payments::apply_recorded_tx`) under the refund or chargeback path's own key. No review row.
  - **Account erasure** (§15.5): `wf_ocr::erasure::erase_account`, the last step (`ocr`) of `wf_runtime_workers::account_erasure` (the TypeScript twin is retired): cancels unfinished jobs, deletes every `ocr/{userId}/` object, jobs (pages, tasks, checkpoints), webhook endpoints and deliveries, API keys, templates, idempotency keys, per-person routes and monthly free runs (architecture §3.8), and replaces `userId` with `erased_{publicRequestId}` in the ledger, buckets, reservations, account, top-ups, plan subscriptions and payments, billing events, daily spend, model-call metrics (`OcrModelCall`) and the free grant (its identity hashes stay). A plan that still renews fails the step (`ocr_plan_renewing`). The 13-month job-metadata purge is the sweeper `sweepers::purge_job_metadata`.
  - Open: the deletion screen's forfeit warning (`src/lib/ocr/deletion.ts`) is an owner-wording placeholder and is not shown until replaced; the erasure does not cancel a renewing OCR plan at the provider (it waits until the plan is set to end).
- Operations (QF-2401, migration `20261101000700_ocr_operations`):
  - **Routes from the table** (architecture §7.1): the route table contract (roles, tiers, steps, `RouteTable` and its structural validator) lives in `ocr_core::routing` (ocr-models re-exports it and adds the check against registered models, `RouteModels::validate_models`); route steps refuse unknown fields. Each active `OcrModelRoute` row is one route (`chain` = `{ mode, steps }`, a bare array is a cascade); `wf_ocr::model_routes` reads, checks and replaces them (a save deactivates the old rows and keeps them; the revision names the active rows' ids). The worker reloads every 30 s (`service::routes`, `PageEngine::use_routes`): an empty table, a row that is not a route, a structural problem or a model the engine lacks runs the built-in table (logged `ocr_routes`, reported as `OcrEngineStatus.routesRevision`/`routesNote`); an invalid route never runs.
  - **Audited route editor** (private Admin, `/admin/operations/ocr/routes`): `POST /api/admin/ocr/routes` (`wf_admin::ocr_operations`; `validateOnly` answers the problems; a save names the revision it read, `config: null` returns to the built-in routes) behind `requireNewAdminOwner()`, the owner re-asserted in the transaction, an `AdminHighRiskActionReceipt` per request key and an `AuditLog` row (`ocr.model_routes.updated`/`.reset`, both revisions and a line per route). The page edited the table as JSON in the shared `Textarea` (now its Advanced view beside the route form, below), lists every problem and shows each worker's running revision.
  - **Spend reviews** (§16, QF-2397 open item): `/admin/operations/ocr/spend-reviews` lists paused accounts and those cleared in 30 days; `POST /api/admin/ocr/spend-reviews/{userId}/clear` (`spend::clear_review_in`) is audited the same way (`ocr.spend_review.cleared`). Both routes forward under the `admin-oversight` switch after the private Admin boundary; the reads are `admin-owner` page-data aliases.
  - **Check-pass paging alert** (§17.4): `monitoring::review_quality`, a sweeper step, logs an `ocr_quality_alert` error once per model per UTC day (`OcrQualityAlert`) when the day's check-pass rate is 2 points or more below the 7 days before it, with at least 50 documents that day and 200 in the baseline (constants to tune); the monitoring page lists the pages.
  - **Upload types** (§5.1): `ocr_core::file_types::UPLOAD_TYPES` is the one list (PDF, PNG, JPEG, TIFF, WebP, GIF, BMP, AVIF, DOCX, PPTX, XLSX, ZIP, CSV/TSV, EML, MSG); intake maps every `FileKind` to it (`upload_kind`), the API admits exactly those (EML and CSV outside a ZIP now; HEIC refused up front; an encrypted Office file `file_encrypted`), and `OCR_ACCEPT` offers their extensions (pinned by `ocr-worker` `tests/upload_types.rs` and `pnpm test:ocr-pages`).
  - **Template download layout** (§9.5, QF-2399 open item): the templates page edits a ready template's shaping (columns with names and order from its fields, rows, dates, separators, currency, metadata) with the shared primitives and saves it through `PATCH /templates/{id}` `shaping`.
  - Open: a worker's route status is shown only while it reports engine status. (The per-route form and the CLI `--shaping` flag followed, below.)
- Route form and CLI shaping (QF-XXXX, no migration; closes QF-2401's and QF-2399's open items):
  - **Route form** (architecture §7.1): `/admin/operations/ocr/routes` edits the routes as a form by role (`src/components/ocr-admin/route-form.tsx`, draft in `route-draft.ts`): per route its quality tier, account override and strategy (cascade or ensemble, a radio `Segmented`), and its steps in order (add, remove, move) with the model from the registered models (`PremiumSelect`), whether it runs in the route or as a shadow (with its share of requests), effort, thinking, max output tokens, image long edge, the optional tile threshold and the prompt version. The JSON editor stays as the Advanced view of the same draft (a table the form cannot show, such as one with an unknown field, stays there). Check and Save are the same command as before. The validator is one function that also names each problem's place (`ocr_core::routing::RouteTable::check` → `RouteProblem { role, tier, tenant, step, field }`; `from_config` is its texts); `POST /api/admin/ocr/routes` answers `places` beside `problems` on Check and on a refused Save, and the form shows each problem at its field (a role's missing standard route at the role; anything else in the list).
  - **Registered models:** `ocr_core::routing::ENGINE_MODELS` lists the models each worker engine registers (`anthropic`: `anthropic/claude-haiku-5-5`; `mock`: `mock/haiku`) with their output-token and image limits; the editor read (`wf_ocr::model_routes::editor`, the existing `admin-owner` page-data alias) carries it as `models`. `ocr-models` `presets::tests::engine_models_list_what_each_preset_registers` and `ocr-pipeline` `mock::tests::the_placeholder_engine_registers_the_listed_mock_models` keep it equal to what the engines register (`Engine::registered`). The worker still checks every table against its own descriptors.
  - **CLI `--shaping FILE.json`** (§9.5): checked with `ocr_core::Shaping::parse` and applied through `ocr_worker::output::shaped`, the function the worker now calls too (it records the shaping on the result and passes each field's kind, so the CLI's XLSX and CSV are typed like the worker's); refused for a Read run (`--mode read`, no `--mode` without `--mock-truth`, or `--mock-truth` whose truth has no Extract documents).
- Wiring (closed in QF-2390): language hints reach the transcription prompts as hints (`--languages`, the job's `languages`); every stage records its wall time (worker `PageRun` trace, CLI `--trace`, sidecar `stages`); the truth model answers classify, extract and repair, so `--mock-truth` runs Extract end to end on the invoice example. The placeholder model (`--mock`) answers every Extract role in its schema (closed in QF-2395): classify returns one `generic` document with type confidence 0, extract every requested field empty except the first text field, which reads the placeholder line, and repair the listed fields empty; it also answers `build_schema` and `layout_hint`.
- AI-processing agreement (QF-XXXX, migration `20261101000900_ocr_consent`; architecture §14.4): `wf_ocr::consent` holds the agreement's one source, `AGREEMENT_VERSION`, `AGREEMENT_TEXT` and `ACCEPT_LABEL`, each `[OWNER WORDING NEEDED]`; while any is the placeholder there is no gate (`Agreement::owner()` is `None`, `GET /consent` answers `active: false`, the upload page shows no agreement), and a unit test fails if only some are replaced. Once the owner writes all three, a browser job (`POST /jobs`, `/detect` with the session) answers `409 consent_required` until `POST /api/ocr/v1/consent` (session only, Idempotency-Key, naming the version and text hash shown) records `OcrConsent { userId, agreementVersion, textSha256, acceptedAt }`; a new version or any edit of the text or acceptance line is accepted again. API keys are not gated. The upload page shows the full text and the shared `ConsentField` before the form. Erasure keeps acceptances under the pseudonym. `ROUTES` has 21 entries. Open: only the owner's wording (version, text, acceptance line); whether template builds from a description should also wait for it is the owner's call.
