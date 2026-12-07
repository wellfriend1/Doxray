# Doxray

Standalone Rust document intelligence engine. The [original 13-page architecture](docs/architecture-plan.pdf) governs the design alongside the [binding API-only OCR and inference decision](docs/implementation-plan.md#binding-decision-api-only-ocr-and-inference). The [implementation plan](docs/implementation-plan.md) maps those requirements to existing code, integration work, and acceptance gates.

## Run the first slice

With Rust 1.95 or later, from the repo root:

```sh
cargo run --locked -- inspect docs/architecture-plan.pdf
cargo test --locked
```

`inspect` takes one or more local files. It hashes and copies each input to a temporary file before reading it, then emits one JSONL result per submitted path, in order. Top-level PDFs use the PDF SDK's file-backed reader and positioned words; other supported files use OCR intake. Repeated bytes keep distinct occurrence numbers. Failures are reported and later files are still inspected. Exit code `1` means at least one file failed; `2` means incorrect CLI usage. Inspect does not use a network or model provider.

This is a preflight slice: inspection reports candidates, reader rejections, and image-only pages that need recognition. It does not certify mixed-page coverage. The working limits are 50 MiB per input and 64 page units, with the OCR reader's archive and image limits. A temporary input copy is not the durable source store in the proposal.

## Project code

| Path | Source snapshot | Start here |
| --- | --- | --- |
| [`pdf/`](pdf) | [`wellfriend1/wellfriendpdf` @ `f29eee6`](https://github.com/wellfriend1/wellfriendpdf/commit/f29eee6f2c26433e65a473e618e3594ec7d15358) | [Rust engine](pdf/crates/engine), [CLI](pdf/crates/cli), [HTTP server](pdf/crates/server), and [SDK docs](pdf/docs/wellfriendpdf_sdk.md). |
| [`ocr/`](ocr) | [`wellfriend1/wellfriend-ocr` @ `6046ab0`](https://github.com/wellfriend1/wellfriend-ocr/commit/6046ab06ec022c24952789a16281112951a86328) | [Intake, recognition, verification, writers, CLI and worker](ocr/services/wellfriend-ocr-rs), [OCR API and queue](ocr/services/wellfriend-core-rs/crates/wf-ocr), [output contracts](ocr/docs/ocr/outputs.md), and [quality harness](ocr/docs/ocr/quality.md). |
| [`ocr/services/wellfriend-execution-rs/`](ocr/services/wellfriend-execution-rs), [`ocr/services/wellfriend-core-rs/`](ocr/services/wellfriend-core-rs), and [`ocr/shared/`](ocr/shared) | Additional build files from [`wellfriend1/wellfriend` @ `b79f195`](https://github.com/wellfriend1/wellfriend/commit/b79f1959de56a7adc0b52ef7650a9e06097d5c3e) | OCR's raster and glyph crates, patched PDF and image libraries, service foundation, and shared contracts. The OCR component's [export metadata](ocr/.component/state.json) identifies the matching monorepo revision. |

## Build and test from this checkout

The borrowed workspaces retain their own lockfiles so their original entry points can be tested independently. Doxray uses local path dependencies and a root lockfile for the combined build. The following component commands run from the repo root:

```sh
cargo check --manifest-path pdf/Cargo.toml --locked \
  -p wellfriendpdf-engine --no-default-features \
  --features parse,extract,render,create,ocr --jobs 2

cargo test --manifest-path ocr/services/wellfriend-ocr-rs/crates/ocr-core/Cargo.toml \
  --locked --lib --jobs 2
cargo test --manifest-path ocr/services/wellfriend-ocr-rs/Cargo.toml --locked \
  -p ocr-intake -p ocr-pipeline -p ocr-render --lib --jobs 2
```

The tests above need no provider key. OCR, vision, inference and model-assisted decisions use approved remote APIs through the existing multi-model pipeline, with no local or self-hosted models in Doxray. Build the service-enabled OCR worker and API on Linux: their shared storage and key-service code uses Unix file permissions and Unix sockets. Running them also needs the database and storage configuration documented by the component. The borrowed website files remain available as integration source; the full Wellfriend website is not a build dependency of these Rust workspaces.

## Upstream provenance

For updates, review the diff from the recorded upstream commit and merge it into `pdf/` or `ocr/`. Update the corresponding source pins and test the combined build before publishing. When updating OCR, also review in-house dependencies against the new export's `.component/state.json`.
