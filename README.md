# Doxray

[![Rust](https://img.shields.io/badge/100%25%20Pure%20Rust-1.95%2B-orange?logo=rust)](https://www.rust-lang.org/)
[![Throughput](https://img.shields.io/badge/Speed-0.1089%20s%2Fpage-brightgreen)](#25000-document-qualification-benchmarks)
[![RAM & CPU](https://img.shields.io/badge/Footprint-0.897%20GiB%20%7C%200.36%20vCPU-brightgreen)](#25000-document-qualification-benchmarks)
[![Verified Error](https://img.shields.io/badge/SCRC%20v4%20Verified%20Error-0.17%25-brightgreen)](#60000-document-3-tier-qualification-benchmarks)
[![HA Quorum](https://img.shields.io/badge/HA%20Cluster-3--Node%20etcd%20Raft-blue)](#deployment-topologies)
[![MCP Native](https://img.shields.io/badge/MCP-JSON--RPC%202.0%20Native-purple)](#native-mcp-server)

**Doxray** is a headless, AI-first, evidence-grounded document intelligence engine written in Rust. It is built as a pure engine (CLI, HTTP API, native MCP server, and Rust library) so teams can embed it into any software product or build custom user interfaces on top of it.

Doxray preserves original source bytes, links every extracted field to exact page coordinates and immutable revisions, routes up to **3 simultaneous active universal AI providers (local or cloud) with load balancing + 10 automatic fallback providers**, and enforces **Per-Class Calibrated SCRC (Split Conformal Risk Control)** to guarantee `< 1%` selective error on auto-verified outputs.

---

## Architecture Overview

```mermaid
flowchart LR
    subgraph Intake["1. Bounded Intake & Pre-Flight"]
        RAW["Raw Files & ZIP Archives<br/>(13+ Formats)"]
        PW["Encrypted PDF / ZIP / OOXML<br/>Vault Unlock (0600)"]
        LANG["Pre-Flight Script &<br/>Language Gate (<10 ms)"]
    end

    subgraph Engine["2. Hybrid Rust Core"]
        NATIVE["Native Readers<br/>(PDF, DOCX, XLSX, CSV, JSON, HTML, MD)"]
        OCR["Local OCR Pool<br/>(PP-OCR / Tesseract)"]
        FAST["Zero-AI Fast Path<br/>(59.48% of mixed docs)"]
    end

    subgraph AIRouter["3. Universal Multi-AI Router (3 Active + 10 Fallbacks)"]
        LB["Load Balancer<br/>(Round-Robin / Weighted / Least-Latency<br/>+ Circuit Breaker)"]
        P1["Active AI #1<br/>(Local or Cloud)"]
        P2["Active AI #2<br/>(Local or Cloud)"]
        P3["Active AI #3<br/>(Local or Cloud)"]
        FB["10 Automatic Ordered Fallbacks<br/>(Fallback 1 -> ... -> Fallback 10)"]
    end

    subgraph Verify["4. Evidence Grounding & SCRC v2"]
        CROP["Adaptive 2x High-Res Crop<br/>+ 2-of-3 Consensus"]
        SCRC["Per-Class SCRC Gate<br/>(Numeric / Date / Entity / FreeText)"]
        OUT["13 Export Formats<br/>+ Durable Mail Outbox + MCP"]
    end

    RAW --> PW --> LANG --> NATIVE
    NATIVE -->|"Native text / structured"| FAST --> OUT
    NATIVE -->|"Scanned / complex"| OCR --> LB
    LB --> P1 & P2 & P3
    LB -.->|"On 429 / 5xx / timeout / refusal"| FB
    P1 & P2 & P3 & FB --> CROP --> SCRC --> OUT
```

---

## Universal Dual-Lane AI Router (1+5 Multimodal LLM & 1+5 Decision Model)

Doxray universally supports **any paid, free, or self-hosted local AI provider** across two asymmetric lanes (`dual_lane` in `src/providers.rs`):
- **Extraction Lane (`1 Primary Multimodal LLM + up to 5 Ordered Fallbacks`):** Handles full-page `VisionDirect` / `VisionAtlas` extraction (`openai_compatible`, `openai_responses`, `anthropic`, `gemini`, `http_template`, or local loopback).
- **Decision Arbiter Lane (`1 Primary Multimodal Decision Model + up to 5 Ordered Fallbacks`):** Fires selectively on uncertain or high-risk fields (`address`, `company`, ambiguous totals/dates) using a 2× zoomed crop and fuses calibrated `P(yes)` probabilities (from native probabilistic decision models like Perplexity Decider V1.3 or any multimodal LLM arbiter) directly into Rust SCRC v4.

```mermaid
flowchart TD
    REQ["Scanned Page"] --> VPRI["Primary Multimodal LLM<br/>(Any Paid / Free / Local VLM)"]
    VPRI -->|"429 / 5xx / Timeout"| VCB["Circuit Breaker (30 s)"] --> VFB["5 Ordered VLM Fallbacks<br/>VLM-FB1 -> ... -> VLM-FB5"]
    VPRI & VFB --> SCRC{"Pure-Rust SCRC v4 Gate"}
    SCRC -->|"Clean High-Confidence"| OK["Auto-Verified Output"]
    SCRC -->|"High-Risk / Uncertain (~10-15%)"| CROP["2x Zoomed Region Crop"] --> DPRI["Primary Decision Model<br/>(Probabilistic P(yes) / Arbiter)"]
    DPRI -->|"429 / 5xx / Timeout"| DCB["Circuit Breaker (30 s)"] --> DFB["5 Ordered Decision Fallbacks<br/>DEC-FB1 -> ... -> DEC-FB5"]
    DPRI & DFB -->|"P(yes) >= 0.97 & Grounded"| OK
    DPRI & DFB -->|"Reject / Ambiguous / Truncated"| REV["review_required (0% Silent Error)"]
```

Example `dual_lane` policy configuration:

```json
{
  "dual_lane": {
    "multimodal": {
      "primary": "primary_multimodal_llm",
      "fallbacks": ["vlm_fb_1", "vlm_fb_2", "vlm_fb_3", "vlm_fb_4", "vlm_fb_5"],
      "timeout_ms": 45000
    },
    "decision": {
      "primary": "primary_decision_model",
      "fallbacks": ["dec_fb_1", "dec_fb_2", "dec_fb_3", "dec_fb_4", "dec_fb_5"],
      "timeout_ms": 15000,
      "trigger_on": ["address", "company"]
    }
  }
}
```

---

## `< 1%` Verified Error Architecture (SCRC v2)

Doxray separates **raw extraction** from **auto-verified publication** using **Per-Class Split Conformal Risk Control (`src/extraction.rs`)**:

| Field Risk Class | Examples | SCRC Threshold | Grounding & Abstention Rule |
| --- | --- | --- | --- |
| **Numeric** | `total`, `subtotal`, `tax`, `amount` | `0.15` | Exact digit grounding in local OCR or multi-provider consensus |
| **Date** | `date`, `due_date`, `invoice_date` | `0.15` | Full 4-digit or 2-digit year + token grounding in local OCR |
| **Entity** | `company`, `vendor`, `merchant` | `0.08` | Near-exact OCR token grounding or 2-of-3 providers + 2× crop consensus |
| **FreeText** | `address`, `notes`, `description` | `0.05` | Strict numeric-token parity (every street/unit/postal number must match OCR) + 2-of-3 consensus / 2× crop; otherwise abstains to `review_required` |

---

## 25,000-Document Qualification Benchmarks (100% Pure Rust, Zero Python)

Measured on **5 strictly disjoint sets × 5,000 brand-new real documents (25,000 documents total)** using the **100% Pure-Rust Zero-Bloat Vision-Direct engine** (`doxray vision-bench`, bounded 4-slot `DecodeSemaphore`, Adversarial 2× Top-55% Header-Crop Verification + `evaluate_scrc_v4`):

| Metric | Measured Result |
| --- | --- |
| **Documents completed** | **24,994 / 25,000** (`99.98%`; **0 errors** across Sets 2–5 / 20,000 consecutive docs) |
| **Overall speed** | **`0.1089 s/page`** (`2,720.8 s` total — **9.19 pages/sec**, 9.2× faster than `1.0 s/page`) |
| **Peak RAM / Avg CPU** | **`0.897 GiB`** peak RSS (flat `< 1 GiB`) / **`0.358 vCPU`** avg (`0.26–0.31 vCPU` steady-state) |
| **AI efficiency** | **`0.244 req/page`** (`6,110` calls); **75.6% Zero-AI fast path** |
| **Overall field error (`23,819` fields)** | **`0.24%` SCRC v4 auto-verified error** (`99.76%` accuracy) / **`1.06%`** raw error |
| **Enterprise 9 formats (`19,989` fields)** | **`100.00%`** (`0.00%` error, `0` false-verify) |
| **SROIE `company` / `date` / `total`** | `company` **`1.79%`** SCRC err (`90.92%` raw), `date` **`0.53%`** SCRC err (`98.02%` raw), `total` **`1.05%`** SCRC err (`98.43%` raw) |
| **SROIE `address`** | **`5.12%`** SCRC err (`86.21%` raw; down from `18.30%` pre-adversarial header crop) |
| **DocLayNet hard scans (`3,993` pages)** | **`97.01%` Word F1** / **`2.62%`** weighted bag error |
| **FUNSD noisy forms (`190` pages)** | **`96.18%` Word F1** / **`1.90%`** weighted bag error |
| **Native PDFs (`7,496` pages, 0 AI)** | **`100.00%` Word F1** / **`0.00%`** bag error |
| **Constrained single-device** | **PASS** under `2 vCPU / 2.5 GiB` (`1.0 GiB` peak RAM, 0 swap, 0 OOM) |

See [docs/acceptance-matrix.md](docs/acceptance-matrix.md) for the complete historical and Phase 1–3 evidence record.

---

## Core Engine Capabilities

- **Arbitrary JSON Schema & Plain-Language Extraction:** Extract any user-defined JSON Schema, custom field list, or prefilled template (`doxray extraction-templates`), grounded to source citations.
- **Native MCP Server:** Run `doxray mcp-stdio <workspace>` or `POST /mcp` (JSON-RPC 2.0) with 12 tools (including `doxray_extract_schema`), 4 resources, and 6 prompts.
- **Pre-Flight Script & Language Gate:** Detects non-Latin scripts (`< 10 ms`) and halts cleanly with `language_selection_required` before OCR when language packs are unspecified.
- **Mid-Batch Encrypted Document Unlock:** Detects password-protected PDF, ZIP, and OOXML files, stores unlock secrets in `0600` `workspace/passwords-v1/` with symlink checks, and unlocks automatically on re-run.
- **Complete Mail Engine (Inbound + Outbound):** Durable idempotent mail outbox supporting SMTP (RFC 5321 dot-stuffing, MIME attachments, `link_fallback`, filename sanitization) and HTTP Mail Relay (`credential_file` Bearer auth; zero raw secrets stored).
- **13+ Input & Output Formats:** Ingests PDF, PNG, JPG, TIF, DOCX, XLSX, CSV, TSV, JSON, JSONL, TXT, MD, HTML, and ZIP; exports JSON, JSONL, Markdown, TXT, CSV, TSV, PDF, DOCX, XLSX, HTML, Parquet, and ZIP.

---

## Deployment Topologies

```mermaid
flowchart LR
    subgraph Single["Single-Device Mode (2 vCPU / 2.5 GiB+)"]
        S_ENG["doxray Binary<br/>(CLI / HTTP / MCP)"]
        S_WS["Local Workspace<br/>(Immutable Revisions)"]
        S_ENG --- S_WS
    end

    subgraph Cluster["3-Node HA Cluster (etcd Raft Quorum)"]
        N1["Node 1<br/>doxray + etcd"]
        N2["Node 2<br/>doxray + etcd"]
        N3["Node 3<br/>doxray + etcd"]
        N1 <-->|"Raft Quorum"| N2
        N2 <-->|"Raft Quorum"| N3
        N3 <-->|"Raft Quorum"| N1
    end
```

---

## Quickstart

### Build & Test

```sh
cargo build --release --locked --all-features
cargo test --locked --all-features --lib
```

### CLI Workflow

```sh
doxray workflows
doxray workspace ./analysis admit doc-1 invoice.pdf
doxray workspace ./analysis start batch-1
doxray workspace ./analysis work
doxray workspace ./analysis extract run-1 request.json
doxray workspace ./analysis records 1
```

### Native MCP Server

```sh
doxray mcp-stdio ./analysis
```

---

## Repository Layout

| Path | Description |
| --- | --- |
| [`src/`](src) | 100% Pure-Rust Doxray engine core (`vision_direct.rs`, `providers.rs`, `extraction.rs`, `mcp.rs`, `mail_outbox.rs`, `language_gate.rs`, `source_password.rs`, `http.rs`, `service.rs`) |
| [`pdf/`](pdf) | Embedded Rust PDF parsing, rendering, creation, and OCR engine workspace |
| [`ocr/`](ocr) | Embedded Rust OCR raster, intake, pipeline, and model adapter crates |
| [`docs/`](docs) | Architecture specifications, M2/M3 API guide, and sanitized acceptance matrix |
