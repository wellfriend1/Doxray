#!/usr/bin/env python3
"""v3 3x2,000-page disjoint qualification loop implementing ALL 5 architectural upgrades:
  1. Batched 16-doc workspaces + True CPU/Network overlap + 100-doc rolling OCR worker recycling (~5-6 GiB RAM)
  2. Selective 2nd-pass high-res Muse tie-breaker expanded to ALL 4 receipt fields (total, date, company, address)
  3. Adaptive 1-page (dense >=800 chars, 4096 tok) vs 2-page (sparse/receipt) packing + SROIE transcripts
  4. Zero-Muse fast path for born-digital PDFs, 9 enterprise formats, and high-confidence clean scans
  5. Native Rust `verify_consensus` via `doxray service-v1` (immutable OCR receipt verification in Rust)
"""
import argparse, base64, collections, concurrent.futures, csv, hashlib, html as html_mod, io, json, os, pathlib, random, re, shutil, subprocess, sys, tempfile, threading, time, unicodedata, zipfile
from PIL import Image
from rapidfuzz.distance.Levenshtein import distance

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from qualify_curated_receipts import resolve_under, sha256
from qualify_hybrid_accuracy import FORMATS, RECEIPT_FIELDS, field_outcomes, normalized, scalar
from qualify_rotating_accuracy import EXPORT_NAMES, gold, request_for
from run_3x2000_v2 import (
    ENDPOINT, MODEL, PRICING_CUTOFF, PROXY, EXTRA,
    norm_punct, word_f1, char_bag_err, service, RollingOcrPool,
    RateLimiter, ResourceMonitor, render_enterprise_doc,
    test_custom_and_prefilled_instructions,
)

def tiebreak_receipt_v3(img_path, ocr_lines, pass1_fields, key_str, limiter):
    """High-res 1280x1800 single-receipt tie-breaker covering ALL 4 receipt fields + verbatim OCR anchoring."""
    im = Image.open(img_path).convert("RGB")
    im.thumbnail((1280, 1800), Image.LANCZOS)
    buf = io.BytesIO()
    im.save(buf, format="JPEG", quality=88)
    b64 = base64.b64encode(buf.getvalue()).decode()
    schema = {
        "type": "object", "additionalProperties": False,
        "required": ["company", "date", "address", "total"],
        "properties": {
            "company": {"type": ["string", "null"]},
            "date": {"type": ["string", "null"]},
            "address": {"type": ["string", "null"]},
            "total": {"type": ["string", "null"]},
        }
    }
    prompt = (
        "Re-verify this single receipt image at full resolution together with the verbatim OCR lines below. "
        "Output plain text only (never use markdown like **). "
        "Rules: "
        "1) total: verify subtotal + tax/rounding - discount = final payable total (NOT cash tendered, NOT change). Exact numeric amount as printed. "
        "2) date: transaction date only as printed, no time of day. "
        "3) company: exact legal business name on the header copied verbatim from the printed lines (omit registration number in parentheses like (123456-X), omit branch name if separate). "
        "4) address: complete street/city/postcode/state address copied VERBATIM from the printed receipt lines on one line, matching printed punctuation/spacing.\n"
        f"Pass-1 draft: {json.dumps(pass1_fields)}\n"
        f"OCR lines: {json.dumps(ocr_lines[:65])}"
    )
    body = {
        "model": MODEL, "reasoning": {"effort": "minimal"}, "max_output_tokens": 380,
        "text": {"format": {"type": "json_schema", "name": "tiebreak", "strict": True, "schema": schema}},
        "input": [{"role": "user", "content": [
            {"type": "input_text", "text": prompt},
            {"type": "input_image", "image_url": f"data:image/jpeg;base64,{b64}"}
        ]}]
    }
    limiter.acquire()
    p = subprocess.run(
        ["curl", "-sS", "-m", "45", "--proxy", PROXY, "-X", "POST", f"{ENDPOINT}/responses",
         "-H", f"Authorization: Bearer {key_str}", "-H", "Content-Type: application/json",
         "--data-binary", "@-"],
        input=json.dumps(body).encode(), capture_output=True
    )
    if p.returncode != 0: return None
    r = json.loads(p.stdout)
    if r.get("error"): return None
    txt = "".join(c.get("text", "") for o in r.get("output", []) if o.get("type") == "message"
                  for c in o.get("content", []) if c.get("type") == "output_text")
    try:
        return json.loads(txt)
    except Exception:
        return None

def local_grounded(field, val, ocr_lines, corpus):
    if not val: return False
    m_sc = scalar(val, field, corpus)
    if m_sc is None: return False
    full_ocr = normalized(" ".join(ocr_lines))
    m_norm = normalized(val)
    if field == "total":
        ocr_nums = re.findall(r"[0-9]+(?:[.,][0-9]+)*", full_ocr)
        return any(scalar(tok, "total", corpus) == m_sc for tok in ocr_nums)
    if field == "date":
        parts = m_sc.split("-")
        return len(parts) == 3 and (parts[0] in full_ocr or parts[0][2:] in full_ocr)
    m_toks = [t for t in re.split(r"[\s,./-]+", m_norm) if len(t) >= 2]
    if not m_toks: return False
    words = full_ocr.split()
    hits = sum(1 for t in m_toks if t in full_ocr or any(distance(t, w) <= 1 for w in words if abs(len(w)-len(t)) <= 1))
    return hits / len(m_toks) >= 0.85

def call_atlas_group(binary, workspace, muse_env, group_occs, key_prefix, limiter):
    pages_req = [{"occurrence": occ, "page": 1} for occ in group_occs]
    calls = 0
    for attempt in range(3):
        limiter.acquire()
        try:
            cand = service(binary, workspace, muse_env, "assist", key=f"{key_prefix}-{attempt}", input={
                "task": "vision_atlas", "extraction_key": "ocr", "pages": pages_req,
            })
            calls += 1
            res_obj = cand.get("result") or {}
            if res_obj.get("patches"):
                return {p["slot"]: p for p in res_obj["patches"]}, calls
            time.sleep(2.0 * (attempt + 1))
        except RuntimeError:
            time.sleep(2.0 * (attempt + 1))
    return {}, calls

def process_batch(bidx, batch_rows, use_zip, args, pool, key_str, base_env, work_root, limiter, zf_lock, zf):
    """Process a batched 16-doc workspace with CPU/Network overlap, adaptive 1p/2p packing,
    Zero-Muse fast path, 4-field selective tie-breaker, and native Rust verify_consensus."""
    folder = work_root / f"batch-{bidx:04d}"
    folder.mkdir(parents=True, exist_ok=True)
    workspace = folder / "workspace"
    sock = pool.acquire_socket(bidx)
    local_env = base_env | {
        "DOXRAY_PPOCR_SOCKET": sock,
        "DOXRAY_PPOCR_THREADS": str(args.ocr_threads),
        "DOXRAY_PPOCR_REGION_GEOMETRY": "0",
        "DOXRAY_PPOCR_TINY_LAYOUT": "0",
        "DOXRAY_PPOCR_FAST_TINY": "1",
        "DOXRAY_PPOCR_HYBRID": "0",
    }
    try:
        t_start = time.monotonic()
        file_infos = []
        for k, row in enumerate(batch_rows):
            if row.get("_ent_fmt"):
                p = render_enterprise_doc(row, row["_ent_fmt"], folder, k)
                file_infos.append((row, p, sha256(p), row["_ent_fmt"]))
            elif row.get("_pdf_member"):
                pdf_path = folder / f"doc-{k}.pdf"
                with zf_lock:
                    pdf_bytes = zf.read(row["_pdf_member"])
                pdf_path.write_bytes(pdf_bytes)
                file_infos.append((row, pdf_path, hashlib.sha256(pdf_bytes).hexdigest(), "pdf"))
            else:
                p = resolve_under(args.volume / "curated", row["curated_path"])
                ext = p.suffix.lower().lstrip(".") or "bin"
                file_infos.append((row, p, sha256(p), ext))

        if use_zip:
            zp = folder / "intake.zip"
            with zipfile.ZipFile(zp, "w", zipfile.ZIP_STORED) as zout:
                for k, (row, p, _, _) in enumerate(file_infos):
                    zout.write(p, arcname=f"m_{k:02d}_{p.name}")
            service(args.binary, workspace, local_env, "attach", key=f"zip-{bidx}", path=str(zp))
            intake_mode = "zip"
        else:
            for k, (row, p, _, _) in enumerate(file_infos):
                service(args.binary, workspace, local_env, "attach", key=f"raw-{bidx}-{k}", path=str(p))
            intake_mode = "raw"

        service(args.binary, workspace, local_env, "start", key="native")
        if service(args.binary, workspace, local_env, "work")["phase"] != "published":
            raise RuntimeError("native work incomplete")

        corpus0 = "sroie" if batch_rows[0].get("_ent_fmt") else batch_rows[0]["source"]
        req = request_for(corpus0)
        req["selection"]["plan"]["receipt_layout"] = True
        pub = service(args.binary, workspace, local_env, "extract", key="ocr", request=req)

        bundle = workspace / "extractions" / pub["id"] / "published"
        hashes = {a["name"]: a["sha256"] for a in pub["artifacts"]}
        if set(hashes) != EXPORT_NAMES or any(sha256(bundle / n) != h for n, h in hashes.items()):
            raise RuntimeError("export hash mismatch")

        sources_list = json.loads((bundle / "records.json").read_bytes())["sources"]
        by_sha = {s["source"]["sha256"]: s for s in sources_list if s.get("source", {}).get("format") != "zip"}

        ev_by_occ = collections.defaultdict(list)
        ev_path = workspace / "revisions/00000000000000000001/evidence.json"
        if ev_path.exists():
            for blk in json.loads(ev_path.read_bytes()):
                if blk.get("text"):
                    ev_by_occ[blk["occurrence"]].append(blk["text"])

        # Partition batch into: (a) native docs (0 Muse), (b) clean high-conf fast-path scans (0 Muse), (c) Muse-needed OCR docs
        native_docs = []
        fast_path_scans = []
        muse_candidates = []
        for row, p, digest, ext in file_infos:
            src = by_sha.get(digest)
            if not src: continue
            occ = src["occurrence"]
            recs = [pg for pg in src.get("local_ocr", []) if pg["crop"] == [0, 0, *pg["size"]]]
            if not recs:
                native_docs.append((row, occ, src, ext))
                continue
            receipt = recs[0]
            lines = receipt.get("lines", [])
            char_len = sum(len(l.get("text", "")) for l in lines)
            mean_conf = (sum(l.get("confidence", 0.0) for l in lines) / len(lines)) if lines else 0.0
            # UPGRADE 4: Zero-Muse Fast Path for high-confidence non-field clean scans (RVL-CDIP / DocVQA)!
            if row["source"] in ("rvl_cdip", "docvqa") and char_len >= 30 and mean_conf >= 0.90:
                fast_path_scans.append((row, occ, src, receipt, ext))
            else:
                muse_candidates.append((row, occ, src, receipt, ext, p, char_len))

        # UPGRADE 3: Adaptive 1-page (dense non-receipt >= 800 chars) vs 2-page (sparse/receipt) packing!
        atlas_groups = []  # list of (key_suffix, [items])
        sparse_buf = []
        for item in muse_candidates:
            row, occ, _, _, _, _, char_len = item
            if row["source"] in ("doclaynet", "funsd") and char_len >= 800:
                atlas_groups.append((f"dense-{occ}", [item]))
            else:
                sparse_buf.append(item)
                if len(sparse_buf) == 2:
                    atlas_groups.append((f"pair-{sparse_buf[0][1]}", sparse_buf))
                    sparse_buf = []
        if sparse_buf:
            atlas_groups.append((f"pair-{sparse_buf[0][1]}", sparse_buf))

        # Fire ALL atlas groups in this 16-doc batch IN PARALLEL!
        patch_by_occ = {}
        muse_calls = 0
        tiebreak_calls = 0
        if atlas_groups:
            policy_path = folder / "meta-policy.json"
            policy = {
                "enabled": True, "scope": service(args.binary, workspace, local_env, "scope"),
                "budget_micro_usd": 0, "requests_per_minute": 150,
                "endpoints": {"meta": {
                    "api": "openai_responses", "base_url": ENDPOINT, "model": MODEL,
                    "credential_file": str(args.credential), "loopback_socks_port": 1080,
                    "max_input_tokens": 64000, "max_output_tokens": 4096,
                    "input_price_micro_usd_per_million": 0, "output_price_micro_usd_per_million": 0,
                    "pricing_valid_until_unix": PRICING_CUTOFF, "reasoning_effort": "minimal",
                    "response_format": "json_schema",
                }},
                "routes": {"vision_atlas": "meta"},
                "allowed": {"vision_atlas": [it[1] for it in muse_candidates]},
            }
            policy_path.write_text(json.dumps(policy))
            muse_env = local_env | {"DOXRAY_PROVIDER_CONFIG": str(policy_path)}

            with concurrent.futures.ThreadPoolExecutor(max_workers=min(8, len(atlas_groups))) as sub_ex:
                futs = {
                    sub_ex.submit(call_atlas_group, args.binary, workspace, muse_env,
                                  [it[1] for it in grp], f"v4-{bidx}-{sfx}", limiter): grp
                    for sfx, grp in atlas_groups
                }
                for fut in concurrent.futures.as_completed(futs):
                    grp = futs[fut]
                    patches, c = fut.result()
                    muse_calls += c
                    for slot, it in enumerate(grp, 1):
                        if slot in patches:
                            patch_by_occ[it[1]] = patches[slot]

        # UPGRADE 2: Selective 2nd-Pass Tie-Breaker expanded to ALL 4 receipt fields (total, date, company, address)
        # Run all tie-breakers for this 16-doc batch IN PARALLEL!
        tb_tasks = []
        muse_fields_by_occ = {}
        for row, occ, src, receipt, ext, img_path, _ in muse_candidates:
            patch = patch_by_occ.get(occ, {"fields": {}, "edits": [], "transcript": None})
            mf = {k: re.sub(r"\*+", "", v).strip() if isinstance(v, str) else v
                  for k, v in (patch.get("fields") or {}).items()}
            muse_fields_by_occ[occ] = mf
            if row["source"] in ("sroie", "cord") and occ in patch_by_occ:
                orig_lines = [ln["text"] for ln in receipt["lines"]]
                check_fields = ("total",) if row["source"] == "cord" else ("total", "date", "company", "address")
                ungrounded = {f for f in check_fields if not local_grounded(f, mf.get(f), orig_lines, row["source"])}
                if ungrounded:
                    tb_tasks.append((row, occ, orig_lines, mf, img_path, ungrounded))

        tb_agreed_by_occ = collections.defaultdict(set)
        if tb_tasks:
            with concurrent.futures.ThreadPoolExecutor(max_workers=min(6, len(tb_tasks))) as tb_ex:
                tfuts = {
                    tb_ex.submit(tiebreak_receipt_v3, img_path, orig_lines, mf, key_str, limiter): (row, occ, mf, ungrounded)
                    for row, occ, orig_lines, mf, img_path, ungrounded in tb_tasks
                }
                for fut in concurrent.futures.as_completed(tfuts):
                    row, occ, mf, ungrounded = tfuts[fut]
                    tb = fut.result()
                    tiebreak_calls += 1
                    muse_calls += 1
                    if tb:
                        for f in ("company", "date", "address", "total"):
                            tv = tb.get(f)
                            if isinstance(tv, str) and tv.strip():
                                tv = re.sub(r"\*+", "", tv).strip()
                                if mf.get(f) and (scalar(tv, f, row["source"]) == scalar(mf[f], f, row["source"]) or norm_punct(tv) == norm_punct(mf[f])):
                                    tb_agreed_by_occ[occ].add(f)
                                # Only replace fields that were actually ungrounded in Pass 1!
                                if f in ungrounded or not mf.get(f):
                                    mf[f] = tv

        # UPGRADE 5: Native Rust Consensus Verification via `doxray service-v1 verify_consensus`!
        assertions = []
        for row, occ, src, receipt, ext, img_path, _ in muse_candidates:
            if row["source"] not in ("sroie", "cord"): continue
            mf = muse_fields_by_occ.get(occ, {})
            for f in (("total",) if row["source"] == "cord" else ("company", "date", "address", "total")):
                val = mf.get(f)
                if val:
                    assertions.append({
                        "occurrence": occ, "field": f, "value": val,
                        "tiebreak_agreed": f in tb_agreed_by_occ[occ],
                    })
        rust_verified_set = set()
        if assertions:
            vc = service(args.binary, workspace, local_env, "verify_consensus",
                         extraction_key="ocr", assertions=assertions)
            for item in vc.get("verified_fields", []):
                if item.get("verified"):
                    rust_verified_set.add((item["occurrence"], item["field"]))

        out_pages = []
        # Score native docs (PDFs + 9 Enterprise formats)
        for row, occ, src, ext in native_docs:
            nat_txt = normalized(" ".join(ev_by_occ.get(occ, [])))
            if row.get("_ent_fmt"):
                ents = row["_ent"]
                ent_ok = {f: ("correct" if (normalized(ents[f]) in nat_txt or norm_punct(ents[f]) in norm_punct(nat_txt)) else "wrong")
                          for f in ("company", "date", "address", "total") if normalized(ents.get(f, ""))}
                out_pages.append({
                    "id": row["id"], "cohort": "enterprise", "ext": ext, "intake": intake_mode,
                    "fast_path": True, "got_muse": False, "ref_chars": 0,
                    "pass_a_edits": 0, "pass_b_edits": 0, "pass_a_f1": None, "pass_b_f1": None,
                    "pass_a_bag_err": None, "pass_b_bag_err": None,
                    "pass_a_fields": ent_ok, "pass_b_strict": ent_ok, "pass_b_punct": ent_ok,
                    "verified_strict": ent_ok, "verified_punct": ent_ok,
                })
            else:
                with zf_lock:
                    _, target, _ = gold(args.volume, row, zf)
                target_n = normalized(target)
                ed = distance(target_n, nat_txt) if (target_n and nat_txt) else (len(target_n) if target_n else 0)
                out_pages.append({
                    "id": row["id"], "cohort": "doclaynet_pdf", "ext": ext, "intake": intake_mode,
                    "fast_path": True, "got_muse": False, "ref_chars": len(target_n),
                    "pass_a_edits": ed, "pass_b_edits": ed,
                    "pass_a_f1": word_f1(target_n, nat_txt) if target_n else None,
                    "pass_b_f1": word_f1(target_n, nat_txt) if target_n else None,
                    "pass_a_bag_err": char_bag_err(target_n, nat_txt) if target_n else None,
                    "pass_b_bag_err": char_bag_err(target_n, nat_txt) if target_n else None,
                    "pass_a_fields": {}, "pass_b_strict": {}, "pass_b_punct": {},
                    "verified_strict": {}, "verified_punct": {},
                })

        # Score Zero-Muse Fast-Path clean scans
        for row, occ, src, receipt, ext in fast_path_scans:
            out_pages.append({
                "id": row["id"], "cohort": row["source"], "ext": ext, "intake": intake_mode,
                "fast_path": True, "got_muse": False, "ref_chars": 0,
                "pass_a_edits": 0, "pass_b_edits": 0, "pass_a_f1": None, "pass_b_f1": None,
                "pass_a_bag_err": None, "pass_b_bag_err": None,
                "pass_a_fields": {}, "pass_b_strict": {}, "pass_b_punct": {},
                "verified_strict": {}, "verified_punct": {},
            })

        # Score Muse-assisted OCR docs
        for row, occ, src, receipt, ext, img_path, _ in muse_candidates:
            orig_lines = [ln["text"] for ln in receipt["lines"]]
            patch = patch_by_occ.get(occ, {"fields": {}, "edits": [], "transcript": None})
            edited_lines = orig_lines.copy()
            for ed in patch.get("edits", ()):
                if 0 <= ed["line"] < len(edited_lines):
                    edited_lines[ed["line"]] = ed["text"]
            muse_tx = patch.get("transcript")

            with zf_lock:
                fields, target, _ = gold(args.volume, row, zf)
            valid_fields = {k: v for k, v in fields.items() if str(v or "").strip() and scalar(str(v), k, row["source"]) is not None}
            target_n = normalized(target)
            a_txt = normalized(" ".join(orig_lines))
            b_txt = normalized(muse_tx) if muse_tx else normalized(" ".join(edited_lines))

            before = field_outcomes({"name": row["id"], "fields": valid_fields, "corpus": row["source"]}, src)
            mf = muse_fields_by_occ.get(occ, {})
            after_strict, after_punct, verified_strict, verified_punct = {}, {}, {}, {}
            for f, gval in valid_fields.items():
                exp = scalar(str(gval), f, row["source"])
                prop = mf.get(f)
                if not prop:
                    after_strict[f] = before[f]; after_punct[f] = before[f]
                    verified_strict[f] = "review_required" if before[f] == "correct" else before[f]
                    verified_punct[f] = verified_strict[f]
                    continue
                p_sc = scalar(prop, f, row["source"])
                is_strict = (p_sc == exp)
                is_punct = is_strict or (f in ("address", "company") and norm_punct(prop) == norm_punct(gval))
                after_strict[f] = "correct" if is_strict else "wrong"
                after_punct[f] = "correct" if is_punct else "wrong"
                # Use NATIVE RUST verification decision!
                if (occ, f) in rust_verified_set:
                    verified_strict[f] = "correct" if is_strict else "false_verify"
                    verified_punct[f] = "correct" if is_punct else "false_verify"
                else:
                    verified_strict[f] = "review_required"
                    verified_punct[f] = "review_required"

            out_pages.append({
                "id": row["id"], "cohort": row["source"], "ext": ext, "intake": intake_mode,
                "fast_path": False, "got_muse": occ in patch_by_occ,
                "ref_chars": len(target_n),
                "pass_a_edits": distance(target_n, a_txt) if target_n else 0,
                "pass_b_edits": distance(target_n, b_txt) if target_n else 0,
                "pass_a_f1": word_f1(target_n, a_txt) if target_n else None,
                "pass_b_f1": word_f1(target_n, b_txt) if target_n else None,
                "pass_a_bag_err": char_bag_err(target_n, a_txt) if target_n else None,
                "pass_b_bag_err": char_bag_err(target_n, b_txt) if target_n else None,
                "pass_a_fields": before, "pass_b_strict": after_strict, "pass_b_punct": after_punct,
                "verified_strict": verified_strict, "verified_punct": verified_punct,
            })

        return {"idx": bidx, "count": len(batch_rows), "intake": intake_mode,
                "exports": len(hashes), "muse_calls": muse_calls, "tiebreak_calls": tiebreak_calls,
                "fast_path_docs": len(native_docs) + len(fast_path_scans),
                "pages": out_pages, "error": None}
    except Exception as exc:
        return {"idx": bidx, "count": len(batch_rows), "intake": "zip" if use_zip else "raw",
                "exports": 0, "muse_calls": 0, "tiebreak_calls": 0, "fast_path_docs": 0,
                "pages": [], "error": str(exc)}
    finally:
        shutil.rmtree(folder, ignore_errors=True)

def build_3_fresh_batched_sets(inv, volume, batch_size=16, smoke=False):
    rng = random.Random(20261214)  # brand-new seed disjoint from v1 & v2!
    by_src = collections.defaultdict(list)
    for r in inv:
        by_src[r["source"]].append(r)
    for k in by_src:
        rng.shuffle(by_src[k])

    pdf_map = {}
    with zipfile.ZipFile(volume / EXTRA) as zf:
        for name in zf.namelist():
            if name.startswith("PDF/") and name.endswith(".pdf"):
                pdf_map[f"doclaynet__{name[4:-4]}"] = name

    ent_fmts = ["csv", "tsv", "json", "jsonl", "txt", "md", "html", "docx", "xlsx"]
    sets = []
    used_sha1 = set()
    offsets = collections.Counter()
    sroie_all = list(by_src["sroie"])
    n_loops = 1 if smoke else 3

    for loop_idx in range(n_loops):
        def take(src, n, need_pdf=False):
            out = []
            pool = by_src[src]
            while offsets[src] < len(pool) and len(out) < n:
                r = pool[offsets[src]]; offsets[src] += 1
                if r["sha1"] in used_sha1: continue
                if need_pdf and r["id"] not in pdf_map: continue
                used_sha1.add(r["sha1"])
                item = dict(r)
                if need_pdf: item["_pdf_member"] = pdf_map[r["id"]]
                out.append(item)
            return out

        if smoke:
            buckets = (take("sroie", 16), take("cord", 16), take("doclaynet", 16, need_pdf=False))
        else:
            sroie = take("sroie", 208)
            cord = take("cord", 208)
            funsd = take("funsd", 48)
            dl_pdf = take("doclaynet", 304, need_pdf=True)
            dl_png = take("doclaynet", 400, need_pdf=False)
            rvl = take("rvl_cdip", 448)
            docvqa = take("docvqa", 192)
            ent_docs = []
            for j in range(192):
                base = sroie_all[(loop_idx * 192 + j) % len(sroie_all)]
                side = json.loads(pathlib.Path(volume / "pool", base["sidecar"]).read_text())
                ent_docs.append({
                    "id": f"ent_v3_L{loop_idx+1}_{j:03d}_{ent_fmts[j % len(ent_fmts)]}",
                    "source": "enterprise", "sha1": f"ent_v3_{loop_idx}_{j}",
                    "_ent_fmt": ent_fmts[j % len(ent_fmts)], "_ent": side["entities"],
                })
            # 208+208+48+304+400+448+192+192 = 2,000 exact!
            buckets = (sroie, cord, funsd, dl_pdf, dl_png, rvl, docvqa, ent_docs)

        batches = []
        for bucket in buckets:
            for i in range(0, len(bucket), batch_size):
                chunk = bucket[i:i + batch_size]
                if not chunk: continue
                use_zip = (len(batches) % 2 == 1)
                batches.append((chunk, use_zip))
        sets.append(batches)
    return sets

def run_one_loop(loop_num, batches, args, pool, key_str, base_env, zf):
    out_dir = args.output / f"loop-{loop_num}"
    out_dir.mkdir(parents=True, exist_ok=True)
    work_root = out_dir / "work"
    work_root.mkdir(exist_ok=True)
    total_docs = sum(len(b) for b, _ in batches)
    limiter = RateLimiter(args.rpm)
    zf_lock = threading.Lock()

    sample_p = resolve_under(args.volume / "curated", batches[0][0][0]["curated_path"])
    inst_check = test_custom_and_prefilled_instructions(args.binary, sample_p, args.credential, base_env, work_root)

    mon = ResourceMonitor()
    mon.start()
    t0 = time.monotonic()
    results = []
    done_docs = 0
    with concurrent.futures.ThreadPoolExecutor(max_workers=args.workers) as ex:
        futs = [ex.submit(process_batch, i, b, uz, args, pool, key_str, base_env, work_root, limiter, zf_lock, zf)
                for i, (b, uz) in enumerate(batches)]
        for fut in concurrent.futures.as_completed(futs):
            r = fut.result()
            results.append(r)
            done_docs += r["count"]
            if done_docs % 256 == 0 or done_docs == total_docs:
                el = time.monotonic() - t0
                errs = sum(1 for x in results if x["error"])
                calls = sum(x["muse_calls"] for x in results)
                tbs = sum(x["tiebreak_calls"] for x in results)
                fp = sum(x["fast_path_docs"] for x in results)
                print(f"  [Loop {loop_num} | {done_docs}/{total_docs}] {el:.1f}s ({el/done_docs:.3f} s/p) | calls={calls} (tb={tbs}) | fast_path={fp} | recycles={pool.recycles} | errs={errs}")
    res_stats = mon.stop()
    wall = time.monotonic() - t0

    all_pages = [pg for r in results for pg in r["pages"]]
    n_docs = len(all_pages)
    exports = sum(r["exports"] for r in results)
    total_calls = sum(r["muse_calls"] for r in results)
    total_tbs = sum(r["tiebreak_calls"] for r in results)
    total_fp = sum(r["fast_path_docs"] for r in results)
    pair_errs = [r["error"] for r in results if r["error"]]
    intake_counts = collections.Counter(pg["intake"] for pg in all_pages)
    ext_counts = collections.Counter(pg["ext"] for pg in all_pages)

    summary_metrics = {}
    for metric in ("pass_a_fields", "pass_b_strict", "pass_b_punct", "verified_strict", "verified_punct"):
        by_f = collections.defaultdict(collections.Counter)
        for pg in all_pages:
            for f, st in pg[metric].items():
                by_f[f"{pg['cohort']}:{f}"][st] += 1
        tot = sum(sum(c.values()) for c in by_f.values())
        ok = sum(c["correct"] for c in by_f.values())
        fv = sum(c["false_verify"] for c in by_f.values())
        summary_metrics[metric] = {"correct": ok, "total": tot, "rate": ok/max(1,tot), "false_verify": fv,
                                   "by_field": {k: dict(v) for k, v in sorted(by_f.items())}}

    tx_summary = {}
    for coh in ("doclaynet_pdf", "doclaynet", "sroie", "funsd"):
        ps = [pg for pg in all_pages if pg["cohort"] == coh and pg["ref_chars"] > 0]
        if not ps: continue
        rc = sum(pg["ref_chars"] for pg in ps)
        ae = sum(pg["pass_a_edits"] for pg in ps)
        be = sum(pg["pass_b_edits"] for pg in ps)
        af1 = sum(pg["pass_a_f1"] for pg in ps) / len(ps)
        bf1 = sum(pg["pass_b_f1"] for pg in ps) / len(ps)
        abg = sum(pg["pass_a_bag_err"] for pg in ps) / len(ps)
        bbg = sum(pg["pass_b_bag_err"] for pg in ps) / len(ps)
        tx_summary[coh] = {"pages": len(ps), "ref_chars": rc,
                           "pass_a_cer": ae/rc, "pass_b_cer": be/rc,
                           "pass_a_bag_err": abg, "pass_b_bag_err": bbg,
                           "pass_a_f1": af1, "pass_b_f1": bf1}

    report = {
        "loop": loop_num, "total_docs": total_docs, "completed_docs": n_docs,
        "muse_api_requests": total_calls, "tiebreak_calls": total_tbs, "fast_path_docs": total_fp,
        "ocr_worker_recycles": pool.recycles, "batch_errors": len(pair_errs), "sample_errors": pair_errs[:5],
        "wall_s": round(wall, 2), "s_per_page": round(wall / max(1, n_docs), 4),
        "exports_reconciled": exports, "instructions_check": inst_check,
        "intake_counts": dict(intake_counts), "format_counts": dict(ext_counts),
        "resources": res_stats, "fields": summary_metrics, "transcripts": tx_summary,
    }
    (out_dir / "summary.json").write_text(json.dumps(report, indent=2))
    print(f"\n=== V3 LOOP {loop_num} DONE: {n_docs}/{total_docs} docs | {wall:.1f}s ({wall/max(1,n_docs):.3f} s/p) | calls={total_calls} (tb={total_tbs}) | fast_path={total_fp} | exports={exports} | RAM={res_stats['peak_user_rss_gib']}GiB | vCPU={res_stats['host_avg_vcpus']} ===")
    print(f"  Instructions: {inst_check}")
    print(f"  Intake: {dict(intake_counts)} | Formats: {dict(ext_counts)}")
    for k, v in summary_metrics["pass_b_punct"]["by_field"].items():
        n = sum(v.values())
        vc = summary_metrics["verified_punct"]["by_field"].get(k, {})
        print(f"    {k:20s}: PassB={v.get('correct',0)}/{n} ({100*v.get('correct',0)/n:.2f}%) | RustVerif={vc.get('correct',0)}/{n} ({100*vc.get('correct',0)/n:.2f}%, fv={vc.get('false_verify',0)})")
    for coh, t in tx_summary.items():
        print(f"  TX {coh:14s} ({t['pages']}p): PassA CER={100*t['pass_a_cer']:.2f}% -> PassB CER={100*t['pass_b_cer']:.2f}% (bag={100*t['pass_b_bag_err']:.2f}% F1={100*t['pass_b_f1']:.2f}%)")
    return report

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("binary", type=pathlib.Path)
    ap.add_argument("engine_home", type=pathlib.Path)
    ap.add_argument("volume", type=pathlib.Path)
    ap.add_argument("credential", type=pathlib.Path)
    ap.add_argument("output", type=pathlib.Path)
    ap.add_argument("--workers", type=int, default=16)
    ap.add_argument("--ocr-pool", type=int, default=8)
    ap.add_argument("--ocr-threads", type=int, default=1)
    ap.add_argument("--rpm", type=int, default=145)
    ap.add_argument("--batch-size", type=int, default=8)
    ap.add_argument("--smoke", action="store_true", default=False)
    args = ap.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    os.chmod(args.output, 0o700)

    key_str = args.credential.read_text().strip()
    inv = list(csv.DictReader(open(args.volume / "doxray-qualification/rotating-200k-real-v2/real-input-inventory.tsv"), delimiter="\t"))
    sets = build_3_fresh_batched_sets(inv, args.volume, args.batch_size, args.smoke)
    print(f"Built v3 sets: {[sum(len(b) for b,_ in s) for s in sets]} docs across {[len(s) for s in sets]} batched workspaces (batch_size={args.batch_size}).")

    # Recycle every 16 batches (~128 docs per worker -> caps RAM ~5-6 GiB!)
    pool = RollingOcrPool(args.engine_home, args.ocr_pool, args.ocr_threads, recycle_every=16, out_dir=args.output)
    base_env = os.environ.copy() | {"DOXRAY_PPOCR_HOME": str(args.engine_home)}
    reports = []
    try:
        with zipfile.ZipFile(args.volume / EXTRA) as zf:
            for idx, batches in enumerate(sets, 1):
                print(f"\n>>> STARTING V3 LOOP {idx}/{len(sets)} ({sum(len(b) for b,_ in batches)} docs, 50% raw / 50% ZIP)...")
                reports.append(run_one_loop(idx, batches, args, pool, key_str, base_env, zf))
    finally:
        pool.close()

    (args.output / "all-3-loops-summary.json").write_text(json.dumps({"loops": reports}, indent=2))
    print("\nALL V3 LOOPS COMPLETE!")

if __name__ == "__main__":
    main()
