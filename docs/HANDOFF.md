# Doxray engineering handoff

**Snapshot: 12 December 2026.** This is a transfer note for the next agent. [Implementation plan](implementation-plan.md) is the full 13-section architecture checkpoint; the [acceptance matrix](acceptance-matrix.md) is the chronological evidence ledger. The original architecture is preserved in [architecture-plan.pdf](architecture-plan.pdf), with a separate [checkpoint PDF](architecture-checkpoint.pdf).

## 1. Start here

- **Nothing has qualified for release.** Four disjoint 2,000-document rounds processed 8,000 documents, reconciled 104,000 export hashes and called no external providers. All four failed. There was no active rotating round at handoff. Round 5 is pinned, audited and unstarted.
- **Direct Meta Muse is wired and has processed real documents.** The approved 80-document hybrid development screen is stopped after four successful atlas calls covering 23 real receipts at $0. The fifth atlas stopped during local adapter preparation. It has a published OCR baseline and no provider reservation/result. Start from that retained state rather than replaying settled calls.
- **The latest passing timing subset is development evidence.** The split-layout candidate processed 48/48 disjoint development documents below 3 seconds with all transcript hashes matching control. It did not improve accuracy and its maximum rose slightly. Neither it nor the Muse screen earns Round 5.
- **The five-minute automation is active.** ID `aut_26166b445001Cw2rquAfSJswfk`. Its prompt still calls Round 3 current; that is stale. Discover the latest `round-??????/summary.json` and actual systemd units. A transfer to another conversation does not itself retarget the existing automation. Verify the target and preserve one active timer; never pause it except on verified success or explicit instruction. Report once per completed 2,000-document round; answer direct status questions.
- **Do not deploy experiments into production.** Build, install dependencies, download models or corpora, and test only on the authorized Debian VM. Do not alter `/mnt/datavol/pool`, the hardlinked curated data, or the original input/label evidence. Use isolated qualification outputs.

## 2. Working tree, private GitHub repo and operating access

| Item | Location or observed value |
| --- | --- |
| Local Windows workspace | `E:\TEST`; Git repository root `E:\TEST\Doxray` |
| Private GitHub repository | `https://github.com/wellfriend1/Doxray` (`origin`: `https://github.com/wellfriend1/Doxray.git`) |
| Local branch/base | `main`, `5ddbc9aecc856c5572381fb7ce5051c1b0b6e78c` — `Set API-only OCR and model inference policy`; local `origin/main` also points here |
| Worktree status | Many modified **and untracked** Rust, vendored PDF/OCR, Python, example and documentation files. The branch base contains an older policy; current OCR, providers, experiments and docs are not represented by the base commit alone. No commit or push of this handoff work has been made. A `git diff` or `git archive HEAD` will omit the untracked implementation. Inspect `git status --short`; do not reset or replace the tree. |
| Testing VM | `debian@51.91.166.69` |
| Windows SSH identity | `C:\Users\payme\.ssh\basab1` (verified present). Use the existing key in place. Do not paste, upload or commit it. Other machines need operator-authorized credentials. |
| Production binary | `/usr/local/bin/doxray`, SHA-256 `1453b47f1ec6de5b164f7714b73a4e668d8a7e9c55dff993ea202bb97313a72f`, freshly rechecked. Production cap: 2 vCPU / 2.5 GiB. |
| Authorized full-host test cap | Host: 8 vCPU / 30 GiB. Qualification cgroup: `CPUQuota=800%`, `MemoryMax=26G`, `MemorySwapMax=0`. Local-only experiments can use `PrivateNetwork=yes`; a live Meta test needs host loopback to reach the SOCKS listener. Do not run a build or a competing benchmark during timed qualification. |
| Debian source/build root | `/home/debian/doxray-qualification/`; shared Cargo target `/home/debian/doxray-current/target`. Build from the isolated candidate source tree, then copy the binary to a unique experiment name. |
| Latest built experiment | `/home/debian/doxray-qualification/split-layout-source.7UHmetaD/doxray-split-layout`, SHA-256 `7a740d90f962786f12b6e30e9b2619060919a50e07fb262874472beeeeb9e9aa`; engine `/home/debian/doxray-qualification/split-layout-engine.jyIhn4Iw`. Real Muse Pass B uses this build with `DOXRAY_PPOCR_HYBRID=1`, not its experimental `parallel-layout` setting. |
| Earlier source trees | `~/doxray-qualification/combined-command-source.M8W79eQr`, `ctc-beam-source.fp5ob3CN`, `line-contrast-source.xOqCUJ2L`. `pdf-crypto-prototype-path.txt` points to the original qualification source `pdf-crypto-source.980TqB`. These are snapshots, not synchronized working copies. |

From Windows PowerShell:

```powershell
ssh.exe -i "$HOME/.ssh/basab1" -o BatchMode=yes debian@51.91.166.69
```

From the selected Debian candidate source tree:

```sh
CARGO_TARGET_DIR="$HOME/doxray-current/target" \
RUSTUP_TOOLCHAIN=1.95.0 CARGO_INCREMENTAL=0 \
"$HOME/.cargo/bin/cargo" build --locked --offline --all-features --release --jobs 4
```

The generic provider change was built on Debian; its 22 library tests passed at that checkpoint. Later candidates were rebuilt and screened separately. There is no current all-features release sign-off for the whole dirty tree.

## 3. What is installed or downloaded, and where

### Windows inputs and documents

- `C:\Users\payme\Downloads\doxray_hybrid_engine.zip` and extracted `C:\Users\payme\Downloads\doxray_hybrid_engine\`.
- The user-authored specification is `C:\Users\payme\Downloads\doxray_hybrid_engine\doxray_hybrid_architecture_spec.md`. The nested `doxray_hybrid_engine\` is the Rust blueprint (`Cargo.toml`, `README.md`, and `src/{pipeline,precondition,ort_batcher,xycut,spatial_binder,verify_gate,atlas_packer,vlm_client,types,lib}.rs`). The blueprint was read and adapted; it was not copied wholesale into the app.
- `E:\TEST\Doxray-Architecture-Status.pdf` and `E:\TEST\evidence-first-document-engine-spec.md` are adjacent workspace files. The repository’s current architecture/acceptance documents are the links at the top of this handoff.
- Two Windows llama.cpp/CUDA archives are present in Downloads, `llama-b9859-bin-win-cuda-13.3-x64.zip` and `cudart-llama-bin-win-cuda-13.3-x64.zip`. They are not dependencies of Debian qualification or the Muse tunnel.

### Debian data and models

| Item | Debian path and notes |
| --- | --- |
| Corpus pool | `/mnt/datavol/pool`: DocLayNet, DocVQA, RVL-CDIP, FUNSD, SROIE, CORD, DocBank, PubLayNet and invoice subsets with manifests/sidecars. Real-only rotation excludes the synthetic/mixed invoice subsets. |
| Curated sets | `/mnt/datavol/curated/high_quality_200k`, `lowest_size_200k`, their TSV manifests and `README.md`. Files are hardlinked to the pool; access read-only. These sets are not interchangeable with the pinned real-only rotation TSV. |
| Extra corpora | `/mnt/datavol/doxray-corpora-ext/doclaynet/{DocLayNet_core.zip,DocLayNet_extra.zip}`; the Extra archive contains original paired PDFs and text-cell JSON. `/mnt/datavol/doxray-corpora-ext/pubtables-1m-detection/` holds the annotations, word and image archives. DocILE credentials/access were not obtained. Source licenses vary; corpus possession is not redistribution permission. |
| Production-shaped and earlier OCR installations | `/home/debian/doxray-qualification/full-host-ppocr-engine.thfgGPg1` and `/home/debian/doxray-qualification/ppocr-tiny-geometry-engine.gKzK1c8J`. Keep their pin files for replay. |
| Current staged local OCR | `split-layout-engine.jyIhn4Iw` under `~/doxray-qualification/` links pinned `PP-DocLayoutV3.onnx`, v6 Tiny detector and recognizer, v5 mobile detector and Latin recognizer, and PP-LCNet orientation classifier. RapidOCR `3.8.1`, ONNX Runtime `1.24.4`, warm OpenVINO recognizer `2026.5.1`. |
| Tesseract | `/usr/bin/tesseract`; `/usr/share/tesseract-ocr/5/tessdata/`. The earlier Doxray catalog exposed 123 selectable packs; the current system Tesseract listing shows 161 entries. Neither count establishes measured pack coverage. `~/doxray-qualification/tessdata-best.RdiLsrDy` pins the separate `eng`, `ind`, `msa` best-pack trial. |
| Other installed evaluation models | `~/doxray-qualification/distilbert-qa.a38eqZUs` (INT8 ONNX/tokenizer), `layoutlm-qa-wd4r6u9h` (INT8 LayoutLM/tokenizer), `ppocr-compact-head.5cyjNLCB` (pruned CTC head), `int8-layout-assets.XdPaWwqx/calibrated` (quantized layout and calibration provenance). These are experiments; none is the release reader. |
| Qualification data | `/mnt/datavol/doxray-qualification/` for all large evidence; source/model staging under `~/doxray-qualification/`. Estimated free space at handoff: about 190 GiB on `/mnt/datavol`, 89 GiB on the VM root volume. Recheck before expanding archives or copying large builds. |

## 4. Architecture and code map

```text
Trusted intake → immutable bytes + delivery occurrence → sealed manifest / revision
  → native Rust readers → positioned blocks or explicit gaps
  → typed extraction plan → flagged-page local OCR / limited crop rereads
  → scoped Muse vision assistance when approved → provisional patches + usage ledger
  → Rust verifies evidence identity + typed values → authorized review if required
  → immutable publication + 13 exports + outbox / replay
```

1. **Product and control plane.** Wellfriend is the first client. The same Rust core exposes library, CLI, versioned stdio and HTTP. The normal workflow is `document_analysis`; custom/preset/saved typed plans run separately. Invoice-to-PO is a selectable preset for exact signed values, authority joins and unresolved exceptions. Consume the app’s declared path rather than implementing a second extraction engine in a script.
2. **Intake and storage.** Files, ZIP/ZIP64 and bounded TAR/7z can enter with explicit expansion budgets and disk spooling. Physical members, delivery occurrences and logical documents are different identities. A repeat delivery key is idempotent; same bytes under a new key still represent a separate occurrence. `.pdf` input can use native page/window and evidence readers before OCR. Unreadable, oversized or unsupported items yield explicit outcomes rather than false empty successes.
3. **Formats and output.** Digital/mixed PDFs, plain text, Office, tabular data, common rasters and bounded mail/archive paths exist with format-specific limitations. Native positions/lexemes preserve signed decimal semantics. Exports: JSON, JSONL, Markdown, TXT, CSV, TSV, PDF, DOCX, XLSX, HTML, Parquet, per-document ZIP and bundle ZIP. Published byte hashes prove integrity, not semantic correctness.
4. **Recognition.** Flagged pages can use Tesseract with selected packs or optional PP-OCR; Tiny plus learned regions and visual rows was the fastest measured full-host OCR route. A private Unix socket admits bounded RGB PPM using a model/profile fingerprint. Rust stores exact coordinates and byte spans against an immutable OCR receipt. Opt-in methods include contrast/skew cleanup with coordinate remapping, XY-cut, receipt arithmetic, bounded line/character alternatives, split OCR/layout and experimental export scheduling; measured outcomes are in the acceptance matrix.
5. **AI planning and egress.** An eligible model can propose a typed plan or patch visual evidence; Rust validates schemas, request scopes, citations, result formats and spend. `max_calls: 0` blocks models but allows local OCR. Responses, Chat Completions, Anthropic, Gemini and templated JSON POST are supported. Paid/free model support is independent of approval, budget, pricing validity and credentials. Old explicit `free_only` policies remain supported; it is not a global product restriction.
6. **Review and verification.** `refresh_required_data` requires a qualifying native citation in a resolved scope or a proper review. Local OCR/Muse outputs are provisional. Consensus, confidence, character alternatives and arithmetic can suggest a candidate; they do not establish that the field belongs to the right issuer or logical record. Review uses expected revision, actor, reason and durable republishing while preserving originals. Gold answers never become approvals. The blueprint’s proposed `auto_verify_ocr_field` and full production top-3 CTC repair are not deployed.
7. **Algorithms A/B/C.** A: allocate native, full-page, crop and remote work to needed evidence. B: chunk-composable packet boundaries and reviewed logical splits/row stitches. C: retrieve/reuse approved layouts and extract fresh values, with drift invalidation. Protocol and bounded fixtures exist; measured corpus-wide gains and independent validation remain incomplete.
8. **Single-node/cluster.** Fenced work, capacity deferral, idempotent claims, atomic publication, stable global occurrence ranges, signed reductions, bounded packs and etcd quorum/replicas exist. Multi-voter tests ran on one VM; they do not prove separate fault domains. A real historical 100,000-input DocLayNet intake/accounting run is recorded, with pending recognition cases. It does not establish quality or 1M/12M capacity.
9. **Operations.** Signed-gateway/isolated IMAPS interfaces, mailbox rules and source lineage were implemented but no live activation was authorized. Operator metrics, audit, snapshot/replay, outboxes, field lookup, redaction and bounded erasure are separate capabilities with fixture evidence. Provider retention and independent-host scale are still open.

| Entry point / file | Use |
| --- | --- |
| `src/main.rs`, `src/service.rs`, `src/http.rs`, `src/runtime.rs`, `src/partitioned.rs` | Normal CLI, stdio/HTTP, fenced native orchestration, `batch work`/`extract`, opt-in combined path and partition routing |
| `src/store.rs`, `src/archive.rs`, `src/containers.rs`, `src/checkpoints.rs` | Admission, archive/format dispatch and immutable source/replay |
| `src/extract_ai.rs`, `src/extraction.rs`, `src/extraction_layout.rs`, `src/extraction_jobs.rs`, `src/extraction_review.rs` | Extraction, typed plans/fields, evidence validation, review revisions and export publication |
| `src/local_ocr.rs`, `src/local_ocr/ppocr.rs`, `src/local_ocr/reading_order.rs`, `tools/ppocr_worker.py` | OCR language/profile selection, worker, layout and source-coordinate citations |
| `src/providers.rs`, `src/providers/vision_atlas.rs`, `ocr/services/wellfriend-ocr-rs/crates/ocr-models/src/adapters/` | Policy/routing, reservation/replay, PNG atlas, Responses and HTTP-template protocols |
| `tools/qualify_rotating_accuracy.py`, `tools/screen_hybrid_blueprint.py`, `tools/screen_muse_pass_b.py` | Production-path qualification and paired development screens; keep runtime inputs separate from references |

## 5. Meta Muse: endpoint, tunnel and permissions

**Working route:** Doxray on Debian → `socks5h://127.0.0.1:1080` → laptop’s outbound network → `POST https://api.meta.ai/v1/responses`, model **`muse-ember-1.1`**. Use endpoint `api: openai_responses`, base `https://api.meta.ai/v1`, `loopback_socks_port: 1080`, `reasoning_effort: minimal`, and `response_format: json_schema` for the successful tested route. The direct Meta model is different from the OpenRouter free route `meta/muse-ember-1.1:free`.

- Key is stored on Debian at `/home/debian/.config/doxray/qualification-secrets/meta-ember-1.1.key`. It uses the underscore-form Meta credential. Use `credential_file` in the policy, never the raw value in command arguments, code, logs or handoff. The Windows `basab1` key authenticates SSH only; it does not authenticate to Meta.
- The working laptop SSH session creates a **remote dynamic SOCKS forward**. Recreate from the laptop only if the existing listener is gone:

  ```powershell
  ssh.exe -i "$HOME/.ssh/basab1" -o ExitOnForwardFailure=yes `
    -o ServerAliveInterval=30 -o ServerAliveCountMax=3 `
    -NT -R 127.0.0.1:1080 debian@51.91.166.69
  ```

  Keep that window running. From a second SSH session on Debian, use `ss -ltn 'sport = :1080'`. Loopback port 1080 was listening at handoff. A listening socket does not confirm provider access or a completed inference.
- `/home/debian/.local/bin/muse` is the user’s Debian helper and recognizes the loopback `socks5h` route. Treat the helper’s direct fallback separately: Doxray’s explicit SOCKS adapter fails closed if the tunnel is gone. Keep that behavior; do not silently route approved traffic differently.
- Debit/account policy is independent from network reachability. Set `DOXRAY_PROVIDER_CONFIG` to the private per-workspace policy. `scope` is the **digest returned by `service-v1` operation `scope`**, not the workspace pathname. For Pass B, the sole route is `vision_atlas → meta` and `allowed.vision_atlas` contains only the exact occurrence IDs of that group. Local extraction runs with no provider config and `max_calls: 0`. The later `assist` request pins the extraction key and `(occurrence, page)` entries. A new/replacement occurrence or a different workspace, endpoint, task or paid budget does not inherit authorization.
- Meta publicly lists 150 requests/minute and 3M tokens/minute per team during the December 15 promotion; this is submission capacity, not completion latency. The test policy is $0, uses zero rates and `pricing_valid_until_unix: 1797407640`, the conservative cutoff before paid pricing. Published ordinary rates are $0.07/M input, $0.35/M output. Do not extend the free validity or allow paid fallback. Operator-supplied paid endpoints remain a supported product feature when separately configured and approved.
- `api.llama.com` was the wrong host. On `api.meta.ai`, the same key from Debian direct received `404 model_not_found`; catalog size switched between zero and 11 entries. User’s laptop and the reverse tunnel worked. No confirmed explanation for the provider-side difference or connection to the GST banner. Prior direct 404 request ID `43d371a4-26b4-4b65-8c4a-d6de0d19ad0d`; empty catalog ID `0f18fc47-bb0b-4b69-a27e-29ac41a6b70a`. Don’t diagnose success from past live toolbar output or a naked `curl` against the wrong route.
- Earlier limited real OpenRouter tests authorized `meta/muse-ember-1.1:free` for `/mnt/datavol/doxray-qualification/ai-plan-v2/workspace` and `/mnt/datavol/doxray-qualification/live-ocr-v4/workspace`. They did not authorize direct Meta egress. Official references: [models](https://dev.meta.ai/docs/models), [Responses](https://dev.meta.ai/docs/protocols/responses), [pricing and limits](https://dev.meta.ai/docs/pricing-rate-limits).

### What Muse has actually done

- Tunneled text classification took 4.50 s; a typed-plan check took 7.05 s and was validated by Doxray. A subsequent text reachability check returned `READY` in 3.187 s.
- The direct Doxray synthetic six-panel test returned 6/6 correct printed totals, **6.37 s** wall / **5.79 s** provider, **$0**, zero real documents. Evidence: `/mnt/datavol/doxray-qualification/doxray-atlas-wire-rve1j775/meta-synthetic-summary.json`.
- The operator subsequently approved **the blueprint’s specific Round 4 failure-set Pass B with direct Meta at $0**: 30 failed receipts (17 SROIE, 13 CORD) plus 50 highest-CER pages (all DocLayNet). No FUNSD is inherent in that selection; the prior two-form FUNSD screen was CPU-only. This approval does not cover Round 5, the 200,000-page corpus, production, other models or paid usage.
- `vision_atlas` accepts one to six distinct single pages, supplies a PNG plus bounded OCR draft, and returns a schema-checked set of fields and line edits keyed by slot. Slot metadata pins occurrence, frame, source digest and OCR receipt ID. Patches are provisional and never overwrite the published OCR. All panels wait for the whole response.

### Latest real Pass B result and exact resume point

Evidence root: `/mnt/datavol/doxray-qualification/muse-real-pass-b-round4.fL9bzUrP/`. Read `pass-b-scope.json`, `summary.json`, and each `atlas-NN/{pass-a.json,pass-b.json,scored.json}` where present. These workspaces and logs hold real document material; keep them on Debian. The unit `doxray-muse-real-pass-b-fL9bzUrP.service` exited after atlas 05.

| Measured item | Observed |
| --- | --- |
| Accepted calls and submitted documents | 4 calls, 23/80 documents (17 SROIE and six CORD), 23 returned patches, $0 ledger total |
| Fields on those documents | Local 45/74 correct, 11 wrong, seven ambiguous, 11 missing. Muse-assisted 51/74 correct candidates, 23 wrong, **0 verified**. |
| SROIE transcript | Local 2,342 edits → Muse-assisted 2,326 edits over 10,883 chars (about 21.52% → 21.37%). No CORD whole-page transcript gold. No DocLayNet atlas has been sent. |
| Elapsed | Calls 1–4: 19.23, 11.46, 13.06, 10.81 s per atlas. The recorded native/publication plus atlas stage sums range 13.81–26.35 s; those sums are not exact individual document clocks. The atlas waits alone exceed three seconds for every panel. |
| Publication | 52 local group export hashes verified for four scored groups; this is not 13 per document or a rotating result. Atlas 05’s local export publication is already retained. |
| Stop | `atlas-05/pass-a.json` exists; there is **no** `*.reserve.json` or `*.result.json` for it. `assist` returned `invalid_request: configured provider or request does not satisfy the adapter contract`. The failure happened locally before ledger reservation/egress; it is not a Meta response, timeout, charge or authentication failure. |

For the next operator: inspect `src/providers.rs::{adapter,invalid_model}` and `ocr-models/src/model.rs` offline. `invalid_model` hides the detailed `ModelError`; check image size (default inline limit is 5 MiB), dimensions, budget/context and schema. Image size is a candidate cause, **not confirmed**. Reproduce preparation without a live network call, expose only safe typed diagnostics, and verify any packing change preserves usable resolution and exact source/slot provenance. Atlas 05 already has a saved policy; preserve it as evidence. If repacking changes the number of panels or grouping, create a versioned continuation manifest that records the remaining approved occurrences and keeps settled groups immutable. Resume under the same approved endpoint and zero-price window only. Never resend groups 01–04: the provider ledger replays completed keys; an unsettled reservation is intentionally blocked from automatic retry. The latest local runner is `tools/screen_muse_pass_b.py`; Debian’s staged copy is the one that launched the stopped run.

## 6. Qualification: rules, results and evidence

**Hard gate:** Every document strictly under **3.000 s**, and strictly less than **1% error** in every measured field and transcript cohort. A wrong, missing, ambiguous or review-required field fails. The current runner also demands full field-reference coverage and a scored transcript cohort for every included cohort in its overall `PASS` decision; see `score()` and the plan. Do not quietly change that behavior during handoff. Report observed eligibility and coverage, and reconcile scope explicitly before interpreting any future metric pass.

- Inventory root: `/mnt/datavol/doxray-qualification/rotating-200k-real-v2/`; TSV SHA-256 `7edd8d0b72bbd65fb964bd6b0a17b6a6e39f6b904b43c0ccfaafb452f0fdb5d7`. It replaces 2,739 disqualified synthetic/mixed entries with distinct real RVL-CDIP scans and keeps the earlier run as diagnostic evidence. Cycle = 100 disjoint rounds × 2,000; reshuffle across cycles with zero consecutive overlap. The current inventory has 2,168 `human_fields` rows in total.
- Qualification clock runs from native processing start after admission/sealing through extraction and export publication. Hash checks are separate. For a slow multipage item, a document clock alone cannot prove per-page bounds. Record CPU/RAM resource scope, full-page engine and actual packs, OCR receipt/phase timing, all 13 distinct export names and hashes, exact transcript counts, CER, candidate outcomes and verified outcomes.
- `qualify_rotating_accuracy.py` retains `configuration.json`, `sample.jsonl`, `pages.jsonl` and atomic `summary.json`; `qualification.lock` prevents duplicate runs. Resume incomplete evidence with the same candidate/config and sample, not as a new sample. `io.stat` is optional; a historical Round 1 summary failure was rebuilt from retained rows. Round 2 warm attempts OOM-killed and were retained; its subsequent fresh-worker run completed. Old systemd units show `failed` because benchmark gate failure returns nonzero; existing terminal summaries distinguish that from a technical failure.
- Round 3 and 4 used 8 vCPU / 26 GiB (production is smaller). Round 4 binary/engine/runner pointers: `~/doxray-qualification/{tiny-geometry-candidate-path.txt,tiny-geometry-engine-path.txt,tiny-geometry-round-runner-path.txt}`. One warm worker, recycled every 32 documents. Latest runner also supports `--document-resources` for serial runs and records actual reader/pack labels from receipts. These later instrumentation additions did not run retrospectively on all historical rounds.

| Round | Cap | Strictly under 3 s | Max | CER: DocLayNet / SROIE / FUNSD | Verified-complete receipts |
| --- | --- | ---: | ---: | --- | ---: |
| 1 | 2 vCPU / 2.5 GiB | 13/2,000 | 18.28 s | 18.43% / 19.36% / 43.27% | 0/19 |
| 2 | 2 vCPU / 2.5 GiB | 13/2,000 | 19.50 s | 17.08% / 31.97% / 33.88% | 0/12 |
| 3 | 8 vCPU / 26 GiB | 1,934/2,000 | 4.33 s | 18.61% / 20.46% / 46.12% | 0/19 |
| 4 | 8 vCPU / 26 GiB | 1,992/2,000 | 3.47 s | 17.41% / 22.08% / 46.79% | 0/30 |

Round 4: 1.70/2.37/2.74 s p50/p95/p99, 65m29s wall, 4.20 CPU-hours and 3.37 GiB peak. 850 DocLayNet, 17 SROIE and two FUNSD transcript references; six exact matches, two empty reads. On 81 labeled fields, 48 correct candidates, 15 missing, 11 wrong, seven ambiguous; 10/30 complete correct candidates and 0/30 verified. Eight timing misses: five DocVQA, two DocLayNet, one RVL-CDIP. All four rounds reconciled 26,000 hashes each and recorded zero processing errors and provider calls.

**Round 5 is reserved:** `round-000005-reference-coverage.json` records 2,000 distinct inputs with no overlap with rounds 1–4; only 19 field-labeled inputs (14 CORD and five SROIE) and 803 transcript-labeled (795 DocLayNet, five SROIE, three FUNSD). RVL-CDIP and DocVQA have no matching field or whole-page transcript gold in the rotating contract. DocVQA questions are a separate useful diagnostic; coverage does not mean arbitrary questions were answered. Do not consume Round 5 for a synthetic or speed-only result.

### Where prior approaches landed

- The frozen historical 1,000 scans (profile 19, `6b0350f9…`) returned 19.54% CER, 127/453 complete correct receipt candidates and 0/453 verified. A separate PDF-native-plus-fallback control reached 14.43% overall, with Poppler content order at 3.12% on a different PDF control. Do not substitute PDF results for the same page raster, or CORD region-only scores for whole-page transcript scores. The earlier 1,000-page missing-verified-data threshold is a separate metric.
- Native-first geometry and Tiny helped the time tail, not the quality gate. CPU blueprint/ablation: crop/image cleanup recovered a few fields with weak or conflicting changes elsewhere; reference-area and spatial audits explained part of the CER but did not alter scoring. Best-pack Tesseract, compact Tesseract, issuer graph, residual ink, weak-line rereads, one-digit CTC repair, general CTC beam, compact CTC head, FAST/PARSeq, heavier Paddle/LMM readers and INT8 layout were tested. None reached both gates.
- The major independent accuracy issues remain **missing/corrupt characters**, **binding to the correct semantic field**, **permitted verification**, and **incomplete/nonvisual reference coverage**. Diagnoses: on the 12 worst DocLayNet rasters, 8,183 of 9,198 recognized non-space characters fell outside reference cell boxes and 6,566 of those overlapped embedded images in the originals. This is evidence of a reference gap, not proof that every outside word is legitimate. FUNSD/SROIE visual-sorting diagnostics reduced edit distance only when reference ordering was also changed for analysis; official scores stayed fixed.
- DocVQA internal screen: printed-label plans 1/104 correct, text-only DistilBERT 15/104, typed reader 11/104; layout-aware INT8 LayoutLM 14/24 on the same validation questions where DistilBERT had three. None verified; six-document layout timing still breached three seconds when measured stages were added. Avoid assuming the validation split proves model-training independence.
- Export staging and combined CLI path preserved scores but did not establish a better worst-case time. Spatial anchors improved only two of 36 held-out DocLayNet pages; CER remained 14.66%. Latest parallel OCR/layout retained every text hash for 48 documents and p95 improved 2.08→1.91 s, maximum 2.29→2.33 s; all 48 passed timing in both arms, accuracy unchanged. Evidence: `/mnt/datavol/doxray-qualification/split-layout-development.xc0zXSRR/summary.json`.

## 7. Practical continuation checklist

1. Confirm current automation, Debian units, production hash and benchmark storage. Prefer the acceptance matrix and exact evidence over stale prompt wording. Do not open a parallel timed unit if qualification is active.
2. Fix or precisely diagnose the **unsent** fifth Muse atlas using offline request preparation. Reuse Pass A’s retained published OCR, local artifacts and source hashes. Preserve prior results and the explicit $0/occurrence scope. Check the promotional cutoff and tunnel before any live continuation.
3. Complete the scoped development comparison if technically possible at $0. Publish aggregate coverage, actual $0 charges/unknown charges, field misses, model-latency and total-clock limits. The existing real calls already exceed 3 s; more atlases cannot make those panels a timing pass.
4. Independently improve OCR and semantic binding on real development samples and arrange independent field/transcript/reference coverage and trusted review evidence. Design a valid mechanism for verified results; never have the scorer approve correct candidates. A useful engineering direction may publish native/local provisional results quickly with later reviewed Muse enrichment, but that is a different latency contract if verified data are required inside three seconds.
5. Advance only a materially improved candidate into the next disjoint full round. Report its terminal reconciliation exactly once and sync `docs/acceptance-matrix.md` to the candidate’s Debian source. Production stays on the pinned installed binary until an explicit deployment decision.
