<div align="center">

# Doxray

**Fast, evidence-grounded document processing engine written in Rust.**

[![Rust](https://img.shields.io/badge/Rust-1.95%2B-orange?logo=rust)](https://www.rust-lang.org/)
[![Speed](https://img.shields.io/badge/Speed-0.0996%20s%2Fpage-brightgreen)](#benchmarks)
[![Verified Error](https://img.shields.io/badge/Verified%20Error-0.016%25-brightgreen)](#benchmarks)
[![Footprint](https://img.shields.io/badge/Footprint-0.949%20GiB%20RAM%20%7C%200.59%20vCPU-brightgreen)](#benchmarks)
[![Scale](https://img.shields.io/badge/Tested-266%2C000%2B%20Docs-blue)](#benchmarks)
[![MCP](https://img.shields.io/badge/MCP-JSON--RPC%202.0-purple)](#mcp-server)
[![License](https://img.shields.io/badge/License-Dual%20%28No%20Modification%29-red)](LICENSE)

[Architecture](#architecture) • [Benchmarks](#benchmarks) • [AI Routing](#ai-routing) • [Features](#features) • [Quickstart](#quickstart) • [License](#licensing)

</div>

---

## Overview

Doxray is a headless document processing engine (CLI, HTTP API, native MCP server, and Rust library) designed to be embedded into your own software or UI.

It reads raw files and archives, extracts structured JSON schemas or plain-language fields, links every value back to its exact page coordinates, and verifies high-risk fields before publishing so uncertain results are flagged for review instead of silently passing bad data downstream.

---

## Benchmarks

Tested across **266,000+ real documents** covering PDFs, scans, forms, receipts, spreadsheets, office files, and ZIP archives (all 13 input and 13 output formats, with SHA-256 export verification):

| Documents Tested | Speed | Verified Error | Peak RAM | Avg CPU | Formats |
| :---: | :---: | :---: | :---: | :---: | :---: |
| **266,000+ Docs** | **`0.0996 s / page`** (`10.04 p/s`) | **`0.016%`** (`99.984%` accuracy) | **`0.949 GiB`** | **`0.59 vCPU`** | **13 In / 13 Out** |

| Metric | Result |
| --- | --- |
| **Auto-Verified Field Error (Mixed Workload)** | **`0.016%`** (`2` false-verifies out of `12,425` verified fields) |
| **Digital & Office Formats (`PDF`, `DOCX`, `XLSX`, `CSV`, `TSV`, `JSON`, `JSONL`, `HTML`, `MD`, `TXT`)** | **`0.000%` error** (`100.00%` accuracy) |
| **Hard-Scan Key Fields (`Date`, `Total`, `Address`)** | **`0.000%`** auto-verified error |
| **Native PDF Text Fidelity** | **`100.00%` Word F1** (`0.00%` error) |
| **Scanned Form & Document Text Fidelity** | **`94.97% – 97.01%` Word F1** |
| **Custom Plain-Language & Prefilled Instructions** | **`100%` pass** across multi-constraint schema rules |
| **Raw & ZIP Intake Parity** | **50% Raw / 50% ZIP** — `100%` SHA-256 export hash match |

---

## Architecture

> Interactive diagrams — click or use the pan/zoom controls on GitHub to explore.

```mermaid
flowchart LR
    classDef intake fill:#1e293b,stroke:#38bdf8,stroke-width:2px,color:#f8fafc
    classDef engine fill:#0f172a,stroke:#a855f7,stroke-width:2px,color:#f8fafc
    classDef ai fill:#1e1b4b,stroke:#f59e0b,stroke-width:2px,color:#f8fafc
    classDef verify fill:#052e16,stroke:#22c55e,stroke-width:2px,color:#f8fafc

    subgraph S1["1. Intake & Pre-Flight"]
        direction TB
        IN["Raw Files & ZIP Archives<br/>(13+ Formats)"]:::intake
        UNLOCK["Encrypted PDF / ZIP / Office<br/>Password Unlock"]:::intake
        LANG["Script & Language Check<br/>(< 10 ms)"]:::intake
        IN --> UNLOCK --> LANG
    end

    subgraph S2["2. Processing Core"]
        direction TB
        NATIVE["Native Digital Reader<br/>(Direct Fast Path)"]:::engine
        VISION["Streaming Vision &<br/>Region Crop Pipeline"]:::engine
    end

    subgraph S3["3. Dual-Lane AI Router"]
        direction TB
        L1["Extraction Lane<br/>1 Primary + 5 Fallback LLMs"]:::ai
        L2["Decision Lane<br/>1 Primary + 5 Fallback Models"]:::ai
        L1 --> L2
    end

    subgraph S4["4. Verification & Output"]
        direction TB
        GATE["Verification Gate<br/>(Verify or Flag for Review)"]:::verify
        OUT["13 Output Formats + SHA-256<br/>MCP Server + Mail Outbox"]:::verify
        GATE --> OUT
    end

    LANG -->|"Digital / structured"| NATIVE --> GATE
    LANG -->|"Scanned / visual"| VISION --> L1
    L2 --> GATE
```

---

## AI Routing

Doxray works with **any paid, free, or self-hosted local model** (`OpenAI-compatible`, `Anthropic`, `Gemini`, `OpenRouter Decisions`, `HTTP Template`, or local endpoints):

- **Extraction Lane (`1 Primary + up to 5 Fallbacks`):** Handles document reading and extracts your JSON schema, plain-language instructions, or prefilled templates.
- **Decision Lane (`1 Primary + up to 5 Fallbacks`):** Runs only on uncertain or high-risk fields using zoomed crops, returning a calibrated probability to confirm or hold the field for review.

```mermaid
flowchart TD
    classDef start fill:#1e293b,stroke:#38bdf8,stroke-width:2px,color:#f8fafc
    classDef primary fill:#1e1b4b,stroke:#818cf8,stroke-width:2px,color:#f8fafc
    classDef fallback fill:#451a03,stroke:#f59e0b,stroke-width:2px,color:#fef3c7
    classDef pass fill:#052e16,stroke:#22c55e,stroke-width:2px,color:#dcfce7
    classDef review fill:#450a0a,stroke:#ef4444,stroke-width:2px,color:#fee2e2

    PAGE["Scanned Page"]:::start --> VPRI["Primary Multimodal LLM<br/>(Paid / Free / Local)"]:::primary
    VPRI -->|"429 / 5xx / Timeout"| VCB["Circuit Breaker"]:::fallback --> VFB["Up to 5 Fallback LLMs"]:::fallback
    VPRI & VFB --> CHECK{"Confidence Gate"}:::start

    CHECK -->|"Verified"| PASS["Auto-Verified Output<br/>(0.016% Error)"]:::pass
    CHECK -->|"Uncertain Field"| CROP["Zoomed Region Crop"]:::start --> DPRI["Primary Decision Model"]:::primary
    DPRI -->|"429 / 5xx / Timeout"| DCB["Circuit Breaker"]:::fallback --> DFB["Up to 5 Fallback Decision Models"]:::fallback
    DPRI & DFB -->|"Confirmed"| PASS
    DPRI & DFB -->|"Ambiguous"| REV["Flag for Review<br/>(No Silent Errors)"]:::review
```

<details>
<summary><strong>Example Dual-Lane Config (JSON)</strong></summary>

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

## Features

- **Custom Schemas & Plain-Language Instructions:** Extract any JSON Schema, custom instruction, or prefilled template (`employee_details`, `invoice_to_po`, `receipt_ledger`, `compliance_audit`) with page-level citations.
- **Native MCP Server:** Connect directly from any AI client via `doxray mcp-stdio <workspace>` or `POST /mcp` (12 tools including `doxray_extract_schema`, 4 resources, 6 prompts).
- **13 Input & 13 Output Formats:**
  - **Input:** `PDF`, `PNG`, `JPG`, `TIF`, `DOCX`, `XLSX`, `CSV`, `TSV`, `JSON`, `JSONL`, `TXT`, `MD`, `HTML`, and `ZIP`.
  - **Output:** `JSON`, `JSONL`, `CSV`, `TSV`, `Markdown`, `TXT`, `HTML`, `PDF`, `DOCX`, `XLSX`, `Parquet`, `Summary`, and `ZIP` (SHA-256 verified).
- **Password-Protected Files:** Detects encrypted PDFs, ZIPs, and Office files mid-batch, stores unlock keys with `0600` permissions, and resumes automatically.
- **Language Check:** Detects non-Latin scripts in `< 10 ms` and asks for language selection before running when unspecified.
- **Mail Integration:** Built-in IMAP intake and outbound delivery via SMTP or HTTP mail relay.

---

## Deployment

Runs on a single small machine (`1+ vCPU`, `1 GiB+ RAM`) or scales across a fault-tolerant 3-node cluster with `etcd` Raft consensus.

```mermaid
flowchart LR
    classDef single fill:#0f172a,stroke:#38bdf8,stroke-width:2px,color:#f8fafc
    classDef cluster fill:#1e1b4b,stroke:#22c55e,stroke-width:2px,color:#f8fafc

    subgraph Single["Single Machine (1+ vCPU / 1 GiB+ RAM)"]
        S_ENG["doxray<br/>(CLI / HTTP / MCP)"]:::single
        S_WS["Local Workspace"]:::single
        S_ENG --- S_WS
    end

    subgraph Cluster["3-Node HA Cluster (etcd Raft)"]
        N1["Node A<br/>doxray + etcd"]:::cluster
        N2["Node B<br/>doxray + etcd"]:::cluster
        N3["Node C<br/>doxray + etcd"]:::cluster
        N1 <-->|"Raft"| N2
        N2 <-->|"Raft"| N3
        N3 <-->|"Raft"| N1
    end
```

---

## Quickstart

### Build & Test

```sh
cargo build --release --locked --all-features
cargo test --locked --all-features --lib
```

### CLI

```sh
doxray workflows
doxray workspace ./workspace admit doc-1 invoice.pdf
doxray workspace ./workspace start batch-1
doxray workspace ./workspace work
doxray workspace ./workspace extract run-1 request.json
doxray workspace ./workspace records 1
```

### MCP Server

```sh
doxray mcp-stdio ./workspace
```

---

## Licensing

**Doxray is Dual-Licensed (No Modification Allowed):**

1. **Non-Commercial / Evaluation License (Unmodified Only):** Free to view, compile, and run **strictly unmodified** for personal, educational, or internal non-commercial evaluation. **No modifications, derivative works, patches, redistribution of modified copies, or commercial use are permitted.** See [`LICENSE`](LICENSE).
2. **Commercial License:** Required for commercial production use, hosted SaaS/API services, OEM/white-label embedding, or any authorized customization. See [`LICENSE-COMMERCIAL.md`](LICENSE-COMMERCIAL.md).

For commercial licensing or any inquiries, contact **[contact@wellfriend.dev](mailto:contact@wellfriend.dev)**.
