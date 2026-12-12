# Doxray

[![Rust](https://img.shields.io/badge/Rust-1.95%2B-orange?logo=rust)](https://www.rust-lang.org/)
[![Throughput](https://img.shields.io/badge/Speed-0.2445%20s%2Fpage-brightgreen)](#25000-document-qualification-benchmarks)
[![Enterprise Accuracy](https://img.shields.io/badge/Enterprise%209--Format%20Accuracy-100.00%25-brightgreen)](#25000-document-qualification-benchmarks)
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

## Universal Multi-AI Load Balancer (3 Simultaneous Active + 10 Fallbacks)

Doxray natively supports **any mix of local and cloud AI endpoints** simultaneously through a unified protocol layer (`openai_compatible`, `openai_responses`, `anthropic`, `gemini`, `http_template`, `openrouter_decisions`, plus local loopback servers such as Ollama or vLLM).

```mermaid
flowchart TD
    REQ["Incoming Extraction / VisionAtlas Request"] --> BAL{"Load Balancer<br/>(RoundRobin / Weighted / LeastLatency)"}
    BAL --> A1["Active Provider 1<br/>e.g. Cloud VLM A"]
    BAL --> A2["Active Provider 2<br/>e.g. Cloud VLM B"]
    BAL --> A3["Active Provider 3<br/>e.g. Local vLLM / Ollama"]
    A1 & A2 & A3 -->|"Success + Valid Schema"| OK["Record EWMA Latency & Settle"]
    A1 & A2 & A3 -->|"Error / 429 / Timeout / Refusal"| CB["Circuit Breaker<br/>(3 failures -> 30 s cooldown)"]
    CB --> REM["Remaining Healthy Active Primaries"]
    REM -->|"Still failing"| F1["Fallback #1 -> #2 -> ... -> #10"]
    F1 -->|"Success"| OK
```

Example `route_pools` configuration inside a workspace provider policy:

```json
{
  "route_pools": {
    "vision_atlas": {
      "active": ["cloud_primary_a", "cloud_primary_b", "local_vllm_c"],
      "weights": [3, 2, 1],
      "strategy": "weighted",
      "consensus_quorum": 2,
      "fallbacks": [
        "fallback_01", "fallback_02", "fallback_03", "fallback_04", "fallback_05",
        "fallback_06", "fallback_07", "fallback_08", "fallback_09", "fallback_10"
      ]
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

## 25,000-Document Qualification Benchmarks

Measured on **5 strictly disjoint sets × 5,000 real documents (25,000 documents total)** across 13 input formats (50% raw / 50% ZIP), all 13 output formats, and a live 3-node etcd Raft quorum:

| Metric | Measured Result |
| --- | --- |
| **Documents completed** | **24,976 / 25,000** (`99.90%`) |
| **Overall speed** | **`0.2445 s/page`** (`6,105.49 s` total — 4.09× faster than `1.0 s/page`) |
| **AI efficiency** | **`0.3864 req/page`** (`9,651` calls); **59.48% Zero-AI fast path** |
| **Enterprise 9-format accuracy** | **`100.00%`** (`9,533 / 9,533` fields, `0.00%` error, `0` false-verify) |
| **Receipt totals & dates** | `sroie:total` **`98.44%`**, `sroie:date` **`98.23%`**, `cord:total` **`98.05%`** |
| **Native PDF transcripts (0 AI)** | **`96.14%` Word F1**, **`1.25%` order-free char error** (`2,230` pages) |
| **Scanned DocLayNet transcripts** | **`88.27%` Word F1**, CER reduced `35.77% -> 13.20%` (`7,644` pages) |
| **Export integrity** | **`40,586 / 40,586`** SHA-256 hashes verified across all 13 formats |
| **Engine stability** | **0 Rust engine errors**, **0 OOMs**, **193** rolling worker recycles (`11.6 GiB` peak RSS) |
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
| [`src/`](src) | Doxray Rust engine core (`providers.rs`, `extraction.rs`, `mcp.rs`, `mail_outbox.rs`, `language_gate.rs`, `source_password.rs`, `http.rs`, `service.rs`) |
| [`tools/ppocr_worker.py`](tools/ppocr_worker.py) | Optional local PP-OCR sidecar worker used by `src/local_ocr/ppocr.rs` |
| [`pdf/`](pdf) | Embedded Rust PDF parsing, rendering, creation, and OCR engine workspace |
| [`ocr/`](ocr) | Embedded Rust OCR raster, intake, pipeline, and model adapter crates |
| [`docs/`](docs) | Architecture specifications, M2/M3 API guide, and sanitized acceptance matrix |
