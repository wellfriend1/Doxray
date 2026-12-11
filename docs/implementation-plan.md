# Doxray architecture and qualification checkpoint

**11 December 2026 · 13 sections aligned with the original architecture**

## 01 / Product definition

**Status: The shared document engine is implemented. The scan-accuracy release gate is open.**

Doxray turns files, archives and authorized email into source-linked observations, verified records where authorized, and generated reports. Wellfriend is the first client; another application can use the same Rust core through the library, CLI, stdio, or versioned HTTP service. The caller supplies identity, workspace policy, consent and credentials. Doxray owns admission, evidence, workflow execution, review and publication.

### Done and demonstrated

- The default `document_analysis` workflow inventories sources and produces native observations. A separate extraction request selects a saved, preset or custom plan; an optional planner compiles a plain-language request. Invoice-to-PO is a selectable preset with its own rules for signed credits, authority joins and unresolved totals.
- One delivery creates one occurrence. Retrying the same delivery key returns the prior result; delivering identical bytes under a different key preserves a separate occurrence. The same key with changed bytes conflicts. The mixed-client fixture reconciled records, exceptions, evidence and artifact bytes across CLI, stdio and HTTP.
- The live Debian service was checked on `1453b47f…` at **2 vCPU / 2.5 GiB**. Rotating candidates run separately. The authorized 8-vCPU / 30-GiB machine reserves host headroom by capping full-host benchmarks at **8 vCPU / 26 GiB**.

### Still left and why

- The product promise includes mapping physical pages and regions to logical documents. Supported native cases, packet proposals and same-frame splits exist; evidence is incomplete for arbitrary scanned packets and mixed attachments. A plausible split remains provisional until its evidence and scope are resolved.
- **No release pass:** Four disjoint rounds processed 8,000 distinct scans. Round 4 finished 1,992/2,000 below three seconds, but measured 17.41%–46.79% transcript error across its three scored cohorts. None of its 30 field-labeled receipts had all required fields verified correct. See §13 for the exact failure conditions and what a proposed solution must supply.

### Operating decision

Local native readers and selectable OCR run without provider egress. Tesseract and opt-in PP-OCR are implemented; the earlier API-only implementation note predates the local OCR work. External planning, vision and inference remain workspace-, occurrence- and role-scoped. The qualification budget is $0 and the bulk benchmark uses `max_calls: 0`. The original target of a job with 12 million logical documents remains an unqualified scale objective.

## 02 / Lifecycle and results

**Status: Durable local and partitioned lifecycles are demonstrated; full OCR and provider-assisted recovery coverage remains open.**

### Done and demonstrated

- **Receive and seal.** Stream bytes to the object store, compute SHA-256, persist a receipt, and pin a cutoff, workflow and input manifest. Replacing an admitted path later leaves the original bytes and evidence intact. Rejected or incomplete inputs retain explicit outcomes.
- **Plan and execute.** Supported offline instructions, saved plans, and custom typed plans can run without a planning call. An approved provider can propose a plan. Rust validates fields, types, operations and budgets before execution. Work runs with bounded tasks and fenced claims; cancellation and retry retain committed checkpoints.
- **Review and republish.** An expected-revision review can accept, reject or correct a field with an actor and reason. Corrections are new assertions; prior source evidence and publications remain readable. Dependent workflows and exports are recomputed. Current evidence demonstrates checkpoint reuse and dependent recomputation; it does not prove minimal recomputation for every workflow shape.
- **Deliver.** Status, paginated records, exceptions, field citations and artifact streams use pinned revisions. Interrupted native work resumed without duplicate publication. A 12,001-occurrence cached replay retained the same index and byte-stable streams; range-download probes reconstructed the pinned artifact hash.

### Still left and why

- The receipt gate requires verified correctness. The current rotating run produces an extraction publication and has no review stage or automatic OCR approval path. Review is implemented as a separate revision; an OCR citation shows where a candidate came from, and the citation alone does not approve it.
- Recovery during a live provider request still needs a permitted test that exercises ambiguous settlement. A timed-out remote request may already have arrived and remains reserved rather than being blindly resent. The bulk zero-call runs cannot validate this case.
- Queue wait, cold startup, processing, review turnaround and final delivery are different clocks. The three-second benchmark begins at native processing after admission/sealing, ends at extraction/export publication, and measures export-hash checks separately. If the desired three seconds includes verification or upload-to-delivery, instrument and test that clock explicitly.

## 03 / Reference architecture and data flow

**Status: Immutable source identity, fenced publication and lineage are demonstrated; large mixed extraction parity remains open.**

### Done and demonstrated

- **Control path.** Intake creates an occurrence and an immutable content reference. A run pins the plan, profile and policy. Local or leased workers consume bounded manifests, and publish only when they own the current fence. Workers reading remote input verify lengths and digests.
- **Evidence path.** The source digest identifies bytes; the occurrence identifies the delivery; a logical-document scope links pages, frames or regions. A field cites the occurrence, evidence block or OCR receipt, and the precise span or geometry supported by the reader. Derived outputs reference their inputs and apply checked typed operations.
- **Result path.** Shards publish committed records and exceptions before the final aggregate. Consumers can stream exceptions, a selected field or a pinned artifact without loading the corpus. Partition records carry global occurrence IDs; source citations can retain partition-local IDs and are mapped back explicitly.
- **Evidence.** The 12,001- and 4,001-occurrence accounting runs reconciled unique IDs, parent references, byte/page totals and explicit pending reasons. A quorum fixture matched 8,272 early exception rows against its committed record stream. Local and quorum field lookup agreed on signed values and revision-specific citations in a bounded fixture.

### Still left and why

- The large tests primarily prove native record and archive accounting. They do not prove every logical region is correctly assigned or every extracted field can be resolved through every client on a large mixed run.
- The missing proof is a permissioned mixed corpus with document boundaries, field answers and expected derivation lineage. Compare canonical JSON, field lookup, partition streams and final reductions. Reconcile source occurrences, logical scopes, fields and artifacts separately, including missing or ambiguous cases.
- A correct or hash-identical export can still describe an incorrect field. Preserve the distinction between integrity, evidence resolution and semantic correctness in every client.

## 04 / Format contracts and output

**Status: A broad reader and writer matrix is implemented; capability coverage varies by format, modality and workflow.**

### Done and demonstrated

- Native observation covers supported digital and mixed PDFs, UTF-8/UTF-16 text, Markdown, CSV/TSV, JSON/JSONL, HTML/XML, Office packages, common raster formats, and bounded mail and archive inputs. DOCX, XLSX and PPTX preserve native paragraph, cell or slide locations where available. ODT/ODS/ODP, legacy Office and protected formats use narrower paths; capture the reader outcome for each capability rather than claiming full fidelity.
- Package identification precedes generic archive recursion. Macro-bearing Office members were treated as inert data; the fixture returned canonical document or worksheet observations without exposing the VBA payload. Formulas, cached values and text are distinct; the reader does not recalculate legacy workbooks.
- The rotating extraction plan emits **13 artifacts per source**: JSON, JSONL, CSV, TSV, TXT, Markdown, HTML, PDF, DOCX, XLSX, Parquet, a ZIP bundle, and per-document ZIP. JSON preserves source lexemes and citations. Spreadsheet display outputs neutralize formula-like text. The PDF font configuration determines glyph coverage; fallback escaping is visible.
- The heterogeneous 17-input fixture exercised mixed and mislabeled formats, with Word and PDF readback. A 12,000-member qualification produced 47 numbered volumes of at most 256 records. Across the four rotating rounds, all 104,000 expected export hashes reconciled under the recorded plans.

### Still left and why

- Expand the capability matrix by byte identification, parsing, native text, positions, rendered output and extraction. Preserve explicit unknown or deferred results for ambiguous encodings, unsupported encryption or malformed objects, low-quality handwriting, embedded attachments and reader-specific limits. Coverage for one modality does not establish coverage for another.
- Test details and exception volume strategies at larger scale. The 47-volume fixture establishes bounded publication at its own size; it does not measure a 12-million-document export. Hash verification proves artifact integrity, while semantic round-trip and accuracy need independent checks.

## 05 / Intake and trust: authorized email

**Status: Gateway and isolated-mailbox paths are implemented. Live mail activation is deferred.**

### Done and demonstrated

- A trusted gateway can submit a signed delivery assertion and a signed cutoff for a workspace. The service reconciles delivery IDs, hashes and the final cutoff before sealing. A signed cutoff can also close an isolated IMAPS draft and queue the saved workflow under the existing authorization.
- The signed sender is matched against workspace policy and a single normalized From identity. The trusted boundary supplies sender authentication; message headers or client-side sender searches cannot grant authority equivalent to an isolated mailbox or a trusted assertion. Exact mailbox and domain rules are separate. PDF-only intake identifies attachments by bytes and records excluded parts.
- Restarts can resume the committed trigger. The isolated connector tracks UID validity, can pause when it changes, and uses read-only IMAP operations. Original message and child occurrences retain lineage. A saved workflow can request extraction, but a delivery cannot grant model access, alter budget or choose an unauthorized destination.

### Still left and why

- No permissioned live delivery, forwarding, reconnect or mailbox recovery qualification is recorded for this work. Bounded gateway/replay fixtures establish the protocol paths only. Mail remains out of scope for the rotating scan gate.
- Activation would need an explicitly authorized dedicated mailbox or gateway, recipient and sender policy, upstream forwarding/authentication behavior and test messages. Then qualify delayed/duplicate messages, changed UID validity, invalid assertions, part exclusions, cutoff races and restart reconciliation against retained delivery receipts.
- A Google or ordinary IMAP reader token with broad access does not satisfy the sender-only disclosure design. If mail is revisited, specify the trusted delivery path and the allowed data before opening access.

## 06 / Admission and bounded storage

**Status: Bounded file, archive and PDF paths are tested. Extreme render and recognition cases remain narrower than the admission envelope.**

### Done and demonstrated

- Inventory counts physical entries, declared and observed members, wire bytes, expanded bytes, and unresolved roots. Logical-document counts are separate. ZIP/ZIP64 verifies directory structure, member offsets and decoded sizes/CRC where applicable. Selection and replay use immutable parent identities and stable member keys.
- Bounded TAR and eligible 7z work use shared expansion budgets with disk spooling on the supported batch path. The ordinary 50 MiB limit and archive or file-backed exceptions are distinct. A 100,000-member ZIP64 exercise was synthetic capacity evidence; a separate real mixed archive proved member-accounting behavior.
- Evidence includes ten allocated 1 GB PDFs for native intake, a TAR.GZ decoded to 1 GiB within the archive envelope, and over-budget TAR.GZ/7z and oversized-member deferrals. A file-backed PDF path processes page windows; a 4,097-page probe kept page 4,097 explicitly pending beyond the 4,096-page native allowance.
- Bounded raster admission handled a 57.76-million-pixel candidate and refused oversize declared raster headers. Nineteen damaged or difficult PDFs exercised bounded page planning with explicit outcomes. These are named probes, not a universal decoder guarantee.

### Still left and why

- A giant PDF can be admitted even if an individual page needs an irreducibly large image, font or decoded object. An admitted image can exceed a later rendering or provider envelope. Keep these resource deferrals separate from invalid files and recognition errors.
- Extend real near-limit tests for nested/protected members, shared PDF objects, rotated and oversized later frames, and the transition from admitted raster to OCR-ready frame. Record memory, decoded bytes, disk/spool peak and the precise coverage lost. New provider-side raster tests require separate authorization.

## 07 / Processing functions: extraction, evidence and AI

**Status: Native extraction, OCR evidence, native verification and reviewed publication are implemented. Broad automatic OCR verification is a release blocker.**

### Done and demonstrated

- Native PDF and structured readers emit positioned evidence or exact cell/row spans. Typed plans retain raw values and resolve evidence before checked decimals, signed amounts, date handling, comparisons, joins or aggregations. The bounded invoice preset preserved a `-10.00 USD` credit and excluded unresolved totals. Missing currency or ambiguous authority stays unresolved.
- Tesseract is available for flagged pages and frames. Installed language packs are selectable; the optional PP-OCR worker serves positioned text using pinned models and a private, profile-checked socket on warm candidates. Full-page and crop observations retain source/frame references. A bounded integration demonstrated direct/ZIP parity and immutable review; that fixture is not a broad accuracy result.
- OpenAI-compatible, Anthropic-compatible and native Gemini adapters exist. Each endpoint/model/capability requires its own validation and authorization. A scoped $0 Muse check exercised a real receipt; the extracted fields were candidates with citations. The offline plan and local OCR ran without providers in bulk. No external approval carries over to additional sources or roles.

### Still left and why

- **Reading:** a correct result needs the printed characters. Missing lines, misread characters and geometry cause errors. A visual-region holdout put Tiny's fixed-character-count error floor at 4.63% even if the existing characters could be reordered perfectly. Reordering alone cannot reach 1% on that holdout.
- **Binding:** the printed text must belong to the correct role, record and logical document. On a 48-receipt development set, exact company text was present in 39 reads and exact address text in 27; binding was wrong, missing or ambiguous in nine and 12 of those cases, respectively. Another reader can agree on text from the wrong issuer. Character recognition and field identity need separate evidence.
- **Verification:** `refresh_required_data` accepts an authorized field review or a qualifying native citation in an eligible, resolved scope. A local OCR citation is checked for integrity but has no corresponding auto-accept rule. A proposed automatic path must prove field role and source scope, be independently validated, and abstain on conflicts. If human verification is part of acceptance, use authorized decisions recorded separately from benchmark references.

## 08 / Algorithms A, B and C

**Status: All three have implemented paths and experiments. Their proposed corpus-level benefits are still unqualified.**

### A · Allocate recognition work to required evidence

- **Done:** Whole-page reservations protect coverage. The local-first path can rank page and crop work and propose a bounded reread of a field region before an eligible remote step. Plans pin the profile and report missed or unavailable attempts.
- **Open:** Cost and gain estimates need calibration; prior examples show feasibility on specific crops, not a reliable net gain. Compare native-only, whole-page recognition and adaptive routing on identical held-out supplier clusters. Report verified precision, coverage, review load, CPU, elapsed time and API usage. Savings that skip hard pages do not count.

### B · Compose packet boundaries across chunks

- **Done:** A chunked max-plus scorer composes continuation and split choices. Native and scanned paths supply identifiers, recurring labels and folio cues. Single-frame splits and cross-page row stitches can remain reviewable. Serial/chunk equivalence was exercised on WooIR graphs up to 5,187 pages.
- **Open:** Solver agreement is not segmentation accuracy. In the 37-stream image pilot the experimental visual cue scored **0.432 boundary F1**, with 43 false splits and 28 false merges. Measure exact segmentation, false splits/merges and cross-page row loss on permissioned real packets. Unread pages and values cut mid-cell remain explicit exceptions.

### C · Reuse approved layouts with fresh values

- **Done:** The engine checks an approved versioned recipe against layout landmarks, extracts fresh cited values, and can invalidate template-derived approvals after drift or retirement. A signed native fixture exercised this through the workflow. Reviewed scope and field authority remain necessary for downstream calculations.
- **Open:** The tests do not establish trusted template identity or low silent error on unseen supplier revisions. Compare structural retrieval with exact content-cache and per-document baselines on held-out layouts, and publish false-match, false-acceptance and abstention rates. The original MinHash/structural-search proposal should be judged by the measured implementation, not credited as a proven optimization.

## 09 / Single-node execution

**Status: Bounded native dispatch demonstrated at the production shape. OCR latency and memory are not qualified there.**

### Done and demonstrated

- The production shape is two vCPUs with a 2.5 GiB process-group cap. Native work uses bounded partitions, checkpoints, capacity deferrals and one-heavy-or-two-light scheduling. Queue and operator output expose backlog, oldest work, resource limits and per-run counters.
- Ten prepared native invoices published at 68 ms p95 in isolation and 98 ms p95 with two concurrent native verification workers in the historical fixture. A separate 64-partition drain measured 2.9 claims/s. Prepared native invoice latency cannot stand in for scan or upload-to-publication latency.
- Warm recognition under the 2.5 GiB cap repeatedly hit OOM in Round 2 after eight observations. Fresh subprocesses completed the run, with only 13 documents under three seconds. The full-host Tiny/geometry candidate reached 1,992/2,000 under three seconds at 3.37 GiB peak, exceeding the original production memory cap even though it fit comfortably within the full-host benchmark allocation.

### Still left and why

- On the 8-vCPU host, diagnose the actual tail. Round 4's worst DocVQA input took **3.467 s**, including **0.839 s in native work** and **1.290 s in recorded local OCR**; another took **3.275 s** with **0.209 s native** and **2.319 s OCR**. The unallocated balance includes extraction/publication and measurement overhead; those totals do not isolate a single slow component.
- Instrument decode, detection, recognition, layout, extraction, rendering and commit on representative inputs with comparable worker state. Keep per-document maxima, resource peaks and startup separate. A p99 of 2.74 seconds cannot satisfy an every-document gate.
- Qualifying the small host requires a fresh production-shaped test under concurrent native and OCR-heavy demand. More workers may raise throughput while making individual latency and memory worse. Evaluate both targets separately before deployment.

## 10 / Distributed execution and scale

**Status: Partitioning, fenced quorum and distributed reduction work in bounded fixtures. Cross-host redundancy and target capacity remain unmeasured.**

### Done and demonstrated

- Local and quorum execution expose bounded shards, stable global occurrence ranges, immutable packs, fenced work leases, verified replica copies and a final manifest. Large PDFs support separately committed page windows. Root summaries can be read without relaying the full index.
- The implemented quorum path uses etcd and pre-mounted replicas. New writes require quorum and the expected verified copies. A single Debian VM exercised three voters, protected PDF assembly, one-voter loss, refusal without quorum, backup and replacement repair. Two partitions produced the same signed reduction as the local reducer.
- The spill path checkpoints keyed joins and aggregations. It preserves unmatched and ambiguous joins, exact signed arithmetic and lineage. Capacity fixtures deferred shards for memory or scratch and published after capacity returned.

### Still left and why

- Multiple voters on one VM share its failure domain. The next independent deployment would need at least three voting machines, separate replica failure domains, private scratch, trusted networking and consistent releases. Measure recovery under actual host loss, slow storage, skew and interrupted repair.
- The historical 100,000-input DocLayNet run establishes a real intake/native accounting result on its pinned binary. It does not establish 100K fully verified mixed logical documents, multi-host efficiency, or any latency guarantee for the rotating OCR candidate.
- One million and 12 million logical documents remain outside the current test scope. Keep storage, CPU, serial coordination and provider quota estimates as assumptions until measured. Cross-host scaling can improve aggregate throughput without reducing the time of a single OCR page.

## 11 / Implementation choices, cost and distribution

**Status: Locked builds and internal operation are demonstrated. External distribution remains a separate approval and audit.**

### Done and demonstrated

- The owned engine, evidence checks, arithmetic, orchestration and output are Rust. Doxray reuses the pinned Wellfriend PDF/OCR components; local recognition can call Tesseract or a Python/OpenVINO/ONNX Runtime worker. Those optional runtime paths are not an all-Rust recognition claim.
- Debian built the locked release offline; separate provider-free and feature combinations were exercised in the historical implementation fixtures. The dependency audit recorded advisories, source and license checks, including the narrow fuzzing-only `libfuzzer-sys` exception.
- The production binary and candidate artifacts are separate. Round 4 is pinned to `0d1e409f…`, not the deployed hash. Model files, selected language packs, recognition profile and warm protocol are pinned for replay. A candidate's results are attributed to its exact build and resource budget.
- Native and local OCR paths have no mandatory paid API dependency. $0 refers to budgeted provider charges; CPU time, RAM, disk, storage and operator time still have costs. Provider policy reserves and settles usage per scoped task and has no automatic paid fallback.

### Still left and why

- The distributable unit needs its own versions-and-notices inventory for private path dependencies, linked native code, executables, language packs, model weights, fonts and runtime packages. Code, weights and fonts can carry different terms; historical `cargo-deny` results do not make every external artifact redistributable.
- Distribution approval must come from the rights holder/operator. A release that includes a new OCR runtime or model must show reproducibility offline, compatible licenses, operational limits and matching evidence/checkpoint behavior.

## 12 / Enterprise operations and failure handling

**Status: Workspace controls, local lifecycle operations and audit fixtures are demonstrated. Copies outside the workspace remain an operator responsibility.**

### Done and demonstrated

- Scoped user/worker/mail identities, policy and occurrence-specific egress checks govern access. Audit fixtures verify actor/role, method, status and digests without tokens or raw document bodies. Provider usage, uncertain charges and blocked reservations are separate from processing totals.
- Immutable revisions, explicit pending/excluded reasons, stable outbox IDs, acknowledgment and replay provide a reconciliation trail. Snapshot restore reproduced receipts, evidence and artifact bytes in a bounded real fixture. Registered replica and backup copies can be checked and repaired under fences.
- Local erasure has legal-hold refusal, a tombstone and idempotent retry. It records managed and external copies separately and leaves unrelated operator files alone. Redacted views mask selected fields, citations and affected derived outputs while leaving the source revision addressable under its own access policy.
- Operator summaries and queue metrics expose counts by outcome, oldest work, pinned artifacts, stage rates, resource pressure, and spool accounting. Publication success and required-data status remain separate.

### Still left and why

- Provider-side retention, operator snapshots, host backups and export bundles outside managed paths cannot be erased by deleting the workspace. Real retention acceptance needs a copy inventory, administrative controls at those destinations, proof of deletion or a documented hold, and restore evidence across the deployment's actual failure domains.
- Qualification is still needed for concurrency under live OCR, live provider interruption, and managed mail if authorized. Keep redaction, deletion and delivery evidence separate from OCR quality. A broad content-quality benchmark cannot by itself qualify these enterprise controls.

## 13 / Qualification and current release blockers

**Status: Four of 100 disjoint rounds completed on the pinned real-input cycle. All four failed. Round 5 has not started as of this checkpoint.**

| Round | CPU / RAM cap | Under 3 s | Max | Verified-complete receipts |
| --- | --- | ---: | ---: | ---: |
| 1 | 2 vCPU / 2.5 GiB | 13/2,000 | 18.28 s | 0/19 |
| 2 | 2 vCPU / 2.5 GiB | 13/2,000 | 19.50 s | 0/12 |
| 3 | 8 vCPU / 26 GiB | 1,934/2,000 | 4.33 s | 0/19 |
| 4 | 8 vCPU / 26 GiB | 1,992/2,000 | 3.47 s | 0/30 |

The active gate requires every document below **3.000 s** and error strictly below **1%** for every measured field and transcript cohort. Wrong, missing, ambiguous and review-required fields fail. The runner also requires field coverage on every document and a scored transcript cohort for every included cohort. Small strata with 13 or 17 field labels require zero field errors to pass. Candidate accuracy, exact transcripts, character error rate (CER), and verified fields are separate measures. The historical threshold of 1,000 documents without verified required data is separate from this gate.

### Why Round 4 failed

- **Timing:** all 2,000 were single-page raster documents. Eight missed: five DocVQA, two DocLayNet, one RVL-CDIP. P50/p95/p99 were 1.70/2.37/2.74 s. The round completed in 65 min 29 s, at 4.20 CPU-hours and 3.37 GiB peak. Its 26,000 export hashes reconciled with zero processing errors and zero provider calls.
- **Transcript:** DocLayNet **17.41% CER** (850 references), SROIE **22.08%** (17), FUNSD **46.79%** (2); six of 869 exact matches. CER counts insertions, deletions and substitutions over reference characters, so text order also matters. The latest independent FAST Tiny/PARSeq screen scored 17.73% versus Tiny's 17.74% on 36 separate pages and took 6.63 s mean versus 1.09 s. It did not justify another full run.
- **Candidate fields:** of 81 labels, **48 correct, 15 missing, 11 wrong, seven ambiguous**. Only **10/30** receipts had all required candidates correct. Correct by field: CORD total 7/13; SROIE company 11/17, address 6/17, date 16/17, total 8/17.
- **Verified fields:** all 48 correct candidates still failed verified scoring. The runner currently requires source-level `required_data=verified` to count a correct candidate as verified. There was no review revision in the run. If field-level approval is introduced to the measurement, validate individual outcomes against retained decisions and keep document completeness separate.
- **Reference coverage:** only 30/2,000 had field gold and 869/2,000 had transcripts. The rest cannot demonstrate field accuracy, even with a perfect reader. RVL-CDIP class labels and DocVQA question-answer labels are not the plan's title/receipt labels; CORD has a scored total but no full transcript in this runner. Installed support for 123 OCR packs supplies no evidence for untested pack/language strata.

### What would unblock a credible solution

1. **Better positioned reading and field binding:** show a material paired gain on independent real documents, including difficult pages and receipt fields, with stage timings and reproducible citations.
2. **Independent references:** use authorized, source-pinned field answers and transcripts aligned to the plan, with ambiguous/unreadable cases adjudicated. Keep answers outside runtime inputs and production approval.
3. **Authorized verification:** record independent reviewer decisions, or validate an automatic evidence-and-identity path without gold leakage. If verification belongs inside three seconds, demonstrate the automatic path within the measured endpoint.
4. **Release proof:** run the next disjoint 2,000 only after a meaningful screen. Preserve the $0 boundary, production and curated source pool. Record per-document results, resources and all export hashes. The five-minute timer checks for material changes and completed rounds; it does not replace a passing result.

Evidence: [acceptance matrix](acceptance-matrix.md), [M2/M3 operating guide](m2-m3.md), [invoice preset](native-invoice-po.md), [original design](architecture-plan.pdf). On Debian: `/mnt/datavol/doxray-qualification/rotating-200k-real-v2/`.
