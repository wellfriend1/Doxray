# Doxray

Doxray is an enterprise document intelligence engine in Rust, designed for mixed-format inputs and arbitrary document types. It preserves original bytes and source-linked evidence, runs versioned workflows, and publishes reviewable results. It supports local OCR and can use approved external endpoints for planning, vision and inference.

The [13-section architecture checkpoint](docs/implementation-plan.md) ([PDF](docs/architecture-checkpoint.pdf)) tracks implementation, evidence and open gates against the [original design](docs/architecture-plan.pdf). The [acceptance matrix](docs/acceptance-matrix.md) retains detailed benchmark and integration evidence.

## Analyze a mixed workspace

With the Doxray binary on your path:

```sh
doxray workflows
doxray workspace ./analysis admit design-1 docs/architecture-plan.pdf
doxray workspace ./analysis admit notes-1 README.md
doxray workspace ./analysis start batch-1
doxray workspace ./analysis work
doxray workspace ./analysis records 1
doxray workspace ./analysis evidence-blocks 1 2
```

The default `document_analysis` workflow collects native text, cells, and reader observations with source locators. Inputs requiring recognition, unavailable readers, or incomplete discovery receive explicit findings. The coordinator supports restart, immutable revision history, and JSON/JSONL, Word, and PDF output. See the [M2/M3 guide](docs/m2-m3.md) for format coverage, service requests, and authorized API assistance.

`inspect <file>...` is the provider-free preflight command. It emits one JSONL result per submitted path in order, with limits of 50 MiB per input and 64 page units. Exit code `1` indicates an input failure and `2` indicates incorrect CLI usage. It does not certify page coverage.

## Ask for fields or choose a prefilled template

`doxray extraction-templates` lists editable presets, including **Employee details** (name, date, amount, qualification), and the available writers. After analyzing a mixed workspace, `workspace … extract <key> <request.json>` runs a preset, a custom field schema, a saved template, or a plain-language goal. A bounded offline planner handles supported phrases; other goals use the configured decision route. Metered API vision handles eligible pages and images. Typed verification, joins and signed arithmetic run in Rust on source-linked fields. JSON, JSONL, Markdown, TXT, CSV, TSV, PDF, DOCX, XLSX, HTML, Parquet and ZIP are available as local exports.

AI extraction uses the `providers` feature and requires a workspace-scoped provider policy. With the HTTP feature, the [review console](docs/m2-m3.md#managed-jobs-and-review-console) can upload and run a batch, save templates, revise fields, fill Word and PDF forms, and download exports. See the [request and export examples](docs/m2-m3.md#ai-planning-extraction-and-exports).

The [partitioned batch guide](docs/m2-m3.md#partitioned-and-quorum-backed-native-batches) covers local partitions, the optional quorum-backed native mode, and disk-backed reductions of extraction shards. It also records which paths still require implementation or qualification.

## Saved workflows

Invoice-to-PO is a selectable financial verification preset. Select `invoice-po` at `workspace … start`, or use the `invoice-po` shortcut. It verifies signed invoice and credit amounts against a supplied PO snapshot. See the [preset profile and worked example](docs/native-invoice-po.md).

## Project code

| Path | Source snapshot | Start here |
| --- | --- | --- |
| [`pdf/`](pdf) | [`wellfriend1/wellfriendpdf` @ `f29eee6`](https://github.com/wellfriend1/wellfriendpdf/commit/f29eee6f2c26433e65a473e618e3594ec7d15358) | [Rust engine](pdf/crates/engine), [CLI](pdf/crates/cli), [HTTP server](pdf/crates/server), and [SDK docs](pdf/docs/wellfriendpdf_sdk.md). |
| [`ocr/`](ocr) | [`wellfriend1/wellfriend-ocr` @ `6046ab0`](https://github.com/wellfriend1/wellfriend-ocr/commit/6046ab06ec022c24952789a16281112951a86328) | [Intake, recognition, verification, writers, CLI and worker](ocr/services/wellfriend-ocr-rs), [OCR API and queue](ocr/services/wellfriend-core-rs/crates/wf-ocr), [output contracts](ocr/docs/ocr/outputs.md), and [quality harness](ocr/docs/ocr/quality.md). |
| [`ocr/services/wellfriend-execution-rs/`](ocr/services/wellfriend-execution-rs), [`ocr/services/wellfriend-core-rs/`](ocr/services/wellfriend-core-rs), and [`ocr/shared/`](ocr/shared) | Additional build files from [`wellfriend1/wellfriend` @ `b79f195`](https://github.com/wellfriend1/wellfriend/commit/b79f1959de56a7adc0b52ef7650a9e06097d5c3e) | OCR's raster and glyph crates, patched PDF and image libraries, service foundation, and shared contracts. The OCR component's [export metadata](ocr/.component/state.json) identifies the matching monorepo revision. |

## Build and qualification on the VPS

Doxray uses Rust 1.95 or later, local path dependencies, and a root lockfile. The copied workspaces retain their own lockfiles. From the repository root on the qualification host:

```sh
cargo build --locked --all-features
cargo test --locked --all-features

cargo check --manifest-path pdf/Cargo.toml --locked \
  -p wellfriendpdf-engine --no-default-features \
  --features parse,extract,render,create,ocr --jobs 2

cargo test --manifest-path ocr/services/wellfriend-ocr-rs/crates/ocr-core/Cargo.toml \
  --locked --lib --jobs 2
cargo test --manifest-path ocr/services/wellfriend-ocr-rs/Cargo.toml --locked \
  -p ocr-intake -p ocr-pipeline -p ocr-render --lib --jobs 2
```

The tests above need no provider key. Doxray can use local Tesseract or the optional PP-OCR worker; remote planning, vision and inference require scoped approval. Build the separate service-enabled Wellfriend OCR worker and API on Linux: their shared storage and key-service code uses Unix file permissions and Unix sockets. Running those services also needs the database and storage configuration documented by the component. The full Wellfriend website is not a build dependency of these Rust workspaces.

## Upstream provenance

For updates, review the diff from the recorded upstream commit and merge it into `pdf/` or `ocr/`. Update the corresponding source pins and test the combined build before publishing. When updating OCR, also review in-house dependencies against the new export's `.component/state.json`.
