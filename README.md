<div align="center">

# Doxray

**Ultra-Fast, 100% Pure-Rust, AI-First Document Intelligence Engine**

[![Pure Rust](https://img.shields.io/badge/100%25%20Pure%20Rust-Zero%20Python-orange?logo=rust)](https://www.rust-lang.org/)
[![Speed](https://img.shields.io/badge/Speed-0.0996%20s%2Fpage-brightgreen)](#benchmarks)
[![Verified Error](https://img.shields.io/badge/Auto--Verified%20Error-0.016%25-brightgreen)](#benchmarks)
[![Footprint](https://img.shields.io/badge/Footprint-0.949%20GiB%20RAM%20%7C%200.59%20vCPU-brightgreen)](#benchmarks)
[![Scale](https://img.shields.io/badge/Verified%20Scale-266%2C000%2B%20Docs-blue)](#benchmarks)
[![MCP Native](https://img.shields.io/badge/MCP-JSON--RPC%202.0%20Native-purple)](#native-mcp-server)
[![License](https://img.shields.io/badge/License-Dual%20%28No%20Modification%29-red)](LICENSE)

*Headless CLI, HTTP API, Native MCP Server, and Rust Library — built to extract structured JSON schemas, tables, and grounded evidence from any document format at sub-second speed with sub-1 GB memory.*

[Architecture](#architecture) • [Benchmarks](#benchmarks) • [Dual-Lane AI](#universal-dual-lane-ai-router) • [Capabilities](#core-capabilities) • [Quickstart](#quickstart) • [License](#licensing)

</div>

---

## Why Doxray?

**Doxray** is a production-grade, headless document processing engine written **100% in Rust** (zero Python runtime, zero bloated frameworks). Designed as a pure engine so teams can embed it directly into their own products, workflows, or custom UIs:

- **Sub-100ms Per Page, Sub-1 GiB RAM:** Native structured/PDF fast paths combined with high-concurrency vision pipelines run comfortably on a single lightweight machine or scale horizontally across a fault-tolerant Raft cluster.
- **Zero-Silent-Error Verification:** Every extracted value is linked to exact page coordinates and immutable revisions, gated by calibrated risk-controlled verification so ambiguous fields abstain cleanly for review rather than silently corrupting downstream systems.
- **Universal AI Support (Bring Any Model):** Works seamlessly with **any paid, free, or self-hosted local AI provider** — pairing **1 Primary + 5 Fallback Multimodal LLMs** with **1 Primary + 5 Fallback Decision Models**.
- **Plain-Language & Schema-First Extraction:** Pass a custom JSON Schema, a plain-language instruction, or a prefilled extraction template — Doxray handles invoices, receipts, forms, contracts, spreadsheets, archives, and arbitrary custom documents alike.

---

## Benchmarks

Validated across **266,000+ real-world documents** spanning native PDFs, noisy scans, complex forms, receipts, enterprise office files, and nested ZIP archives (all 13 input and 13 output formats, SHA-256 export integrity verified):

| Documents Verified | Throughput | Auto-Verified Error | Peak RAM | Avg CPU | Supported Formats |
| :---: | :---: | :---: | :---: | :---: | :---: |
| **266,000+ Real Docs** | **`0.0996 s / page`** (`10.04 p/s`) | **`0.016%`** (`99.984%` accuracy) | **`0.949 GiB`** | **`0.59 vCPU`** | **13 Input / 13 Output** |

### Detailed Verification Summary

| Metric | Result |
| --- | --- |
| **Auto-Verified Field Error (Dual-Lane Mixed Workload)** | **`0.016%`** (`2` false-verifies out of `12,425` verified fields) |
| **Enterprise Formats (`PDF`, `DOCX`, `XLSX`, `CSV`, `TSV`, `JSON`, `JSONL`, `HTML`, `MD`, `TXT`)** | **`0.000%` error** (`100.00%` accuracy, zero AI calls required) |
| **Hard-Scan Key Fields (`Date`, `Total`, `Address`)** | **`0.000%`** auto-verified error (`0` silent errors) |
| **Native PDF Transcript Fidelity** | **`100.00%` Word F1** (`0.00%` error) |
| **Noisy Form & Hard-Scan Transcript Fidelity** | **`94.97% – 97.01%` Word F1** |
| **Complex Plain-Language & Prefilled Instructions** | **`100%` Live Pass** (multi-constraint schema transforms, currency/tax audits, form KV + handwriting detection) |
| **Raw & ZIP Archive Intake Parity** | **50% Raw / 50% ZIP** — `100%` SHA-256 export hash verification |
| **Runtime Dependencies** | **100% Pure Rust** — single static-ready binary, **0 Python** |

---

## Architecture

> **Tip:** Click or use the pan/zoom controls on any diagram below to inspect the pipeline interactively on GitHub.

### End-to-End Document Intelligence Pipeline

```mermaid
flowchart LR
    classDef intake fill:#1e293b,stroke:#38bdf8,stroke-width:2px,color:#f8fafc
    classDef engine fill:#0f172a,stroke:#a855f7,stroke-width:2px,color:#f8fafc
    classDef ai fill:#1e1b4b,stroke:#f59e0b,stroke-width:2px,color:#f8fafc
    classDef verify fill:#052e16,stroke:#22c55e,stroke-width:2px,color:#f8fafc

    subgraph S1["1. Bounded Intake & Pre-Flight"]
        direction TB
        IN["Raw Files & Nested ZIPs<br/>(13+ Input Formats)"]:::intake
        UNLOCK["Encrypted PDF / ZIP / Office<br/>Vault Unlock (0600)"]:::intake
        LANG["Pre-Flight Script &<br/>Language Gate (< 10 ms)"]:::intake
        IN --> UNLOCK --> LANG
    end

    subgraph S2["2. Pure-Rust Core Engine"]
        direction TB
        NATIVE["Native Structured & PDF<br/>Fast Path (Zero AI)"]:::engine
        VISION["Bounded Streaming Vision<br/>& High-Res Crop Pipeline"]:::engine
    end

    subgraph S3["3. Universal Dual-Lane AI"]
        direction TB
        L1["Extraction Lane<br/>1 Primary + 5 Fallback VLMs"]:::ai
        L2["Decision Arbiter Lane<br/>1 Primary + 5 Fallback Deciders"]:::ai
        L1 --> L2
    end

    subgraph S4["4. Grounded Verification & Delivery"]
        direction TB
        GATE["Calibrated Zero-Silent-Error Gate<br/>(Verify or Abstain to Review)"]:::verify
        OUT["13 Export Formats + SHA-256<br/>MCP Server + Durable Mail Outbox"]:::verify
        GATE --> OUT
    end

    LANG -->|"Native text / structured"| NATIVE --> GATE
    LANG -->|"Scanned / complex visual"| VISION --> L1
    L2 --> GATE
```

---

## Universal Dual-Lane AI Router

Doxray is **100% model-agnostic** — bring any commercial API, free tier, or self-hosted local model (`OpenAI-compatible`, `Anthropic`, `Gemini`, `OpenRouter Decisions`, `HTTP Template`, or local loopback):

- **Lane 1 — Multimodal Extraction (`1 Primary + up to 5 Ordered Fallbacks`):** Reads full pages and extracts arbitrary JSON schemas, plain-language custom fields, or prefilled templates.
- **Lane 2 — Probabilistic Decision Arbiter (`1 Primary + up to 5 Ordered Fallbacks`):** Fires selectively on high-risk or uncertain fields using compact zoomed crops and returns calibrated verification probabilities (`P(yes)`), preventing silent hallucinations without slowing down clean pages.

```mermaid
flowchart TD
    classDef start fill:#1e293b,stroke:#38bdf8,stroke-width:2px,color:#f8fafc
    classDef primary fill:#1e1b4b,stroke:#818cf8,stroke-width:2px,color:#f8fafc
    classDef fallback fill:#451a03,stroke:#f59e0b,stroke-width:2px,color:#fef3c7
    classDef pass fill:#052e16,stroke:#22c55e,stroke-width:2px,color:#dcfce7
    classDef review fill:#450a0a,stroke:#ef4444,stroke-width:2px,color:#fee2e2

    PAGE["Incoming Scanned Page"]:::start --> VPRI["Primary Multimodal LLM<br/>(Paid / Free / Local)"]:::primary
    VPRI -->|"429 / 5xx / Timeout"| VCB["Circuit Breaker"]:::fallback --> VFB["Up to 5 Ordered LLM Fallbacks"]:::fallback
    VPRI & VFB --> CHECK{"Calibrated Confidence Gate"}:::start

    CHECK -->|"High-Confidence Grounded"| PASS["Auto-Verified Output<br/>(0.016% Error)"]:::pass
    CHECK -->|"High-Risk / Uncertain Field"| CROP["Zoomed Region Crop"]:::start --> DPRI["Primary Decision Model<br/>(Probabilistic Arbiter)"]:::primary
    DPRI -->|"429 / 5xx / Timeout"| DCB["Circuit Breaker"]:::fallback --> DFB["Up to 5 Ordered Decision Fallbacks"]:::fallback
    DPRI & DFB -->|"Calibrated P(yes) Verified"| PASS
    DPRI & DFB -->|"Uncertain / Ambiguous"| REV["Abstain -> review_required<br/>(Zero Silent Corruption)"]:::review
```

<details>
<summary><strong>Example Universal Dual-Lane Configuration (JSON)</strong></summary>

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

</details>

---

## Core Capabilities

- **Arbitrary JSON Schema & Plain-Language Extraction:** Extract any custom JSON Schema, plain-language instruction, or prefilled template (`employee_details`, `invoice_to_po`, `receipt_ledger`, `compliance_audit`) with immutable source citations.
- **Native MCP Server (JSON-RPC 2.0):** Connect Doxray directly to AI agents via `doxray mcp-stdio <workspace>` or `POST /mcp` — exposes 12 tools (including `doxray_extract_schema`), 4 resources, and 6 prompts.
- **13 Input & 13 Output Formats:**
  - **Intake:** `PDF`, `PNG`, `JPG`, `TIF`, `DOCX`, `XLSX`, `CSV`, `TSV`, `JSON`, `JSONL`, `TXT`, `MD`, `HTML`, and `ZIP` archives.
  - **Export:** `JSON`, `JSONL`, `CSV`, `TSV`, `Markdown`, `TXT`, `HTML`, `PDF`, `DOCX`, `XLSX`, `Parquet`, `Summary`, and `ZIP` bundles — every export SHA-256 verified.
- **Encrypted Document Mid-Batch Unlock:** Detects password-protected PDFs, ZIPs, and Office files cleanly, securely manages `0600` unlock credentials with symlink protection, and resumes automatically.
- **Pre-Flight Script & Language Gate:** Detects non-Latin scripts in `< 10 ms` before processing and prompts for explicit language selection when required.
- **Complete Mail Engine (Inbound + Outbound):** Built-in IMAP intake and durable idempotent outbound delivery via SMTP (RFC 5321 dot-stuffing, MIME attachments, safe fallback links) or HTTP Mail Relay.

---

## Deployment Topologies

```mermaid
flowchart LR
    classDef single fill:#0f172a,stroke:#38bdf8,stroke-width:2px,color:#f8fafc
    classDef cluster fill:#1e1b4b,stroke:#22c55e,stroke-width:2px,color:#f8fafc

    subgraph Single["Single-Device Mode (1+ vCPU / 1 GiB+ RAM)"]
        S_ENG["doxray Binary<br/>(CLI / HTTP / MCP)"]:::single
        S_WS["Immutable Local Workspace"]:::single
        S_ENG --- S_WS
    end

    subgraph Cluster["High-Availability Cluster (etcd Raft Quorum)"]
        N1["Node A<br/>doxray + etcd"]:::cluster
        N2["Node B<br/>doxray + etcd"]:::cluster
        N3["Node C<br/>doxray + etcd"]:::cluster
        N1 <-->|"Raft Quorum"| N2
        N2 <-->|"Raft Quorum"| N3
        N3 <-->|"Raft Quorum"| N1
    end
```

---

## Quickstart

### Build & Verify

```sh
cargo build --release --locked --all-features
cargo test --locked --all-features --lib
```

### CLI Workflow

```sh
doxray workflows
doxray workspace ./workspace admit doc-1 invoice.pdf
doxray workspace ./workspace start batch-1
doxray workspace ./workspace work
doxray workspace ./workspace extract run-1 request.json
doxray workspace ./workspace records 1
```

### Native MCP Server

```sh
doxray mcp-stdio ./workspace
```

---

## Licensing

**Doxray is Dual-Licensed (No Modification Allowed):**

1. **Non-Commercial / Evaluation License (Unmodified Only):** You may view, compile, and run Doxray **strictly in unmodified form** for personal, educational, or internal non-commercial evaluation. **No modifications, derivative works, patches, redistribution of modified copies, or commercial use are permitted.** See [`LICENSE`](LICENSE).
2. **Commercial License:** Required for commercial production use, hosted SaaS/API services, OEM/white-label embedding, or any authorized customization. See [`LICENSE-COMMERCIAL.md`](LICENSE-COMMERCIAL.md).

For commercial licensing or any inquiries, contact **[contact@wellfriend.dev](mailto:contact@wellfriend.dev)**.
