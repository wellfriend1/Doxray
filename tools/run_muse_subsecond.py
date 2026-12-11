#!/usr/bin/env python3
"""End-to-end sub-second Doxray + Meta Muse Ember 1.1 overlapped parallel qualification runner.

Uses the real compiled Doxray binary (`doxray-muse-jpeg`) for:
  1. Admission (`attach`), native analysis (`start`/`work`), fast PP-OCRv6 Tiny (`extract` + 13 exports)
  2. High-res JPEG `vision_atlas` v3 (`assist`) via Meta Muse Ember 1.1 (16 parallel workers, 2 pages/atlas)
  3. Dual-Engine Consensus Verification (Local OCR + Muse independent agreement -> verified)
  4. Full export SHA-256 reconciliation and per-cohort timing + accuracy scorecard.
"""
import argparse, collections, concurrent.futures, csv, hashlib, json, os, pathlib, re, shutil, subprocess, sys, tempfile, threading, time, unicodedata, zipfile
from rapidfuzz.distance.Levenshtein import distance

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from qualify_curated_receipts import resolve_under, sha256
from qualify_hybrid_accuracy import FORMATS, RECEIPT_FIELDS, field_outcomes, normalized, scalar
from qualify_rotating_accuracy import EXPORT_NAMES, gold, request_for

ENDPOINT = "https://api.meta.ai/v1"
MODEL = "muse-ember-1.1"
PRICING_CUTOFF = 1797407640
EXTRA = "doxray-corpora-ext/doclaynet/DocLayNet_extra.zip"

def norm_punct(s):
    s = normalized(str(s or ""))
    s = re.sub(r"\*+", "", s)
    s = re.sub(r"\s*([,.;:])\s*", r"\1 ", s)
    s = re.sub(r"[.\s]+$", "", s)
    return " ".join(s.split())

def word_f1(ref, hyp):
    rc, hc = collections.Counter(ref.split()), collections.Counter(hyp.split())
    inter = sum((rc & hc).values())
    rt, ht = sum(rc.values()), sum(hc.values())
    if not rt or not ht: return 0.0
    p, r = inter / ht, inter / rt
    return 2 * p * r / (p + r) if (p + r) else 0.0

def char_bag_err(ref, hyp):
    rc, hc = collections.Counter(ref.replace(" ", "")), collections.Counter(hyp.replace(" ", ""))
    inter = sum((rc & hc).values())
    tot = max(sum(rc.values()), sum(hc.values()))
    return 1.0 - (inter / tot) if tot else 0.0

def service(binary, workspace, env, operation, **params):
    req = {"version": 1, "operation": operation, **params}
    p = subprocess.run(
        [str(binary), "service-v1", str(workspace)],
        capture_output=True, timeout=180, env=env,
        input=(json.dumps(req) + "\n").encode(),
    )
    if p.returncode != 0:
        raise RuntimeError(f"{operation} rc={p.returncode}: {p.stderr.decode(errors='replace')[-400:]}")
    reply = json.loads(p.stdout)
    if "error" in reply:
        raise RuntimeError(f"{operation}: {reply['error']}")
    return reply["result"]

def start_ocr_pool(engine_home, count=8, threads=1, out_dir=None, fast_tiny=True):
    procs, socks, tmpdirs = [], [], []
    for i in range(count):
        d = tempfile.mkdtemp(prefix=f"doxray-ocr-pool-{i}-")
        os.chmod(d, 0o700)
        sock = pathlib.Path(d) / "worker.sock"
        log = open(pathlib.Path(out_dir) / f"ocr-pool-{i}.log", "a") if out_dir else subprocess.DEVNULL
        cmd = [str(engine_home / "venv/bin/python"), "-I", str(engine_home / "ppocr_worker.py"),
               "--threads", str(threads), "--socket", str(sock)]
        env = os.environ.copy()
        env["DOXRAY_PPOCR_REGION_GEOMETRY"] = "0"
        env["DOXRAY_PPOCR_TINY_LAYOUT"] = "0"
        env["DOXRAY_PPOCR_FAST_TINY"] = "1" if fast_tiny else "0"
        env["DOXRAY_PPOCR_HYBRID"] = "0"
        p = subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=log, stderr=log, env=env)
        t0 = time.monotonic()
        while not sock.exists():
            if p.poll() is not None or time.monotonic() - t0 > 30:
                raise RuntimeError(f"OCR worker {i} failed to start")
            time.sleep(0.05)
        procs.append(p); socks.append(str(sock)); tmpdirs.append(d)
    return procs, socks, tmpdirs

def consensus_verify(field, muse_val, ocr_lines, corpus):
    if not muse_val:
        return False
    m_sc = scalar(muse_val, field, corpus)
    if m_sc is None:
        return False
    full_ocr = normalized(" ".join(ocr_lines))
    m_norm = normalized(muse_val)
    if field == "total":
        ocr_nums = re.findall(r"[0-9]+(?:[.,][0-9]+)*", full_ocr)
        return any(scalar(tok, "total", corpus) == m_sc for tok in ocr_nums)
    if field == "date":
        parts = m_sc.split("-")
        return len(parts) == 3 and (parts[0] in full_ocr or parts[0][2:] in full_ocr)
    m_toks = [t for t in re.split(r"[\s,./-]+", m_norm) if len(t) >= 2]
    if not m_toks:
        return False
    words = full_ocr.split()
    hits = sum(1 for t in m_toks if t in full_ocr or any(distance(t, w) <= 1 for w in words if abs(len(w)-len(t)) <= 1))
    return hits / len(m_toks) >= 0.65

class RateLimiter:
    """Thread-safe token bucket to stay cleanly inside Meta's 150 req/min limit."""
    def __init__(self, rpm=138):
        self.interval = 60.0 / rpm
        self.lock = threading.Lock()
        self.next_slot = time.monotonic()
    def acquire(self):
        with self.lock:
            now = time.monotonic()
            wait = max(0.0, self.next_slot - now)
            self.next_slot = max(now, self.next_slot) + self.interval
        if wait > 0:
            time.sleep(wait)

def process_pair(idx, group, args, sock, base_env, work_root, limiter, zf_lock, zf):
    folder = work_root / f"pair-{idx:04d}"
    folder.mkdir(parents=True, exist_ok=True)
    workspace = folder / "workspace"
    local_env = base_env | {
        "DOXRAY_PPOCR_SOCKET": sock,
        "DOXRAY_PPOCR_THREADS": str(args.ocr_threads),
        "DOXRAY_PPOCR_REGION_GEOMETRY": "0",
        "DOXRAY_PPOCR_TINY_LAYOUT": "0",
        "DOXRAY_PPOCR_FAST_TINY": "1" if args.fast_tiny else "0",
        "DOXRAY_PPOCR_HYBRID": "0",
    }
    try:
        t_start = time.monotonic()
        occs = []
        for row in group:
            p = resolve_under(args.volume / "curated", row["curated_path"])
            rec = service(args.binary, workspace, local_env, "attach", key=row["sha1"], path=str(p))
            occs.append(rec["occurrence"])
        service(args.binary, workspace, local_env, "start", key="native")
        if service(args.binary, workspace, local_env, "work")["phase"] != "published":
            raise RuntimeError("native work incomplete")
        req = request_for(group[0]["source"])
        req["selection"]["plan"]["receipt_layout"] = True
        pub = service(args.binary, workspace, local_env, "extract", key="ocr",
                      request=req | {"occurrences": occs})
        t_pass_a = time.monotonic() - t_start

        bundle = workspace / "extractions" / pub["id"] / "published"
        hashes = {a["name"]: a["sha256"] for a in pub["artifacts"]}
        if set(hashes) != EXPORT_NAMES or any(sha256(bundle / n) != h for n, h in hashes.items()):
            raise RuntimeError("export hash mismatch")
        source_rows = {r["occurrence"]: r for r in json.loads((bundle / "records.json").read_bytes())["sources"]}

        valid_pairs = []
        for row, occ in zip(group, occs):
            src = source_rows[occ]
            recs = [pg for pg in src.get("local_ocr", []) if pg["crop"] == [0, 0, *pg["size"]]]
            if recs:
                valid_pairs.append((row, occ, src, recs[0]))

        patches = {}
        t_muse = 0.0
        muse_calls = 0
        if valid_pairs:
            policy_path = folder / "meta-policy.json"
            policy = {
                "enabled": True, "scope": service(args.binary, workspace, local_env, "scope"),
                "budget_micro_usd": 0, "requests_per_minute": 150,
                "endpoints": {"meta": {
                    "api": "openai_responses", "base_url": ENDPOINT, "model": MODEL,
                    "credential_file": str(args.credential), "loopback_socks_port": 1080,
                    "max_input_tokens": 64000, "max_output_tokens": 2500,
                    "input_price_micro_usd_per_million": 0, "output_price_micro_usd_per_million": 0,
                    "pricing_valid_until_unix": PRICING_CUTOFF, "reasoning_effort": "minimal",
                    "response_format": "json_schema",
                }},
                "routes": {"vision_atlas": "meta"},
                "allowed": {"vision_atlas": [occ for _, occ, _, _ in valid_pairs]},
            }
            policy_path.write_text(json.dumps(policy))
            muse_env = local_env | {"DOXRAY_PROVIDER_CONFIG": str(policy_path)}
            pages_req = [{"occurrence": occ, "page": 1} for _, occ, _, _ in valid_pairs]
            for attempt in range(3):
                limiter.acquire()
                t_m0 = time.monotonic()
                try:
                    cand = service(args.binary, workspace, muse_env, "assist", key=f"muse-v3-{attempt}", input={
                        "task": "vision_atlas", "extraction_key": "ocr", "pages": pages_req,
                    })
                    t_muse += time.monotonic() - t_m0
                    muse_calls += 1
                    res_obj = cand.get("result") or {}
                    if res_obj.get("patches"):
                        patches = {p["slot"]: p for p in res_obj["patches"]}
                        break
                    time.sleep(2.0 * (attempt + 1))
                except RuntimeError:
                    time.sleep(2.0 * (attempt + 1))

        t_total = time.monotonic() - t_start
        out_pages = []
        for slot, (row, occ, src, receipt) in enumerate(valid_pairs, 1):
            orig_lines = [ln["text"] for ln in receipt["lines"]]
            patch = patches.get(slot, {"fields": {}, "edits": [], "transcript": None})
            edited_lines = orig_lines.copy()
            for ed in patch.get("edits", ()):
                if 0 <= ed["line"] < len(edited_lines):
                    edited_lines[ed["line"]] = ed["text"]
            muse_tx = patch.get("transcript")

            with zf_lock:
                fields, target, _ = gold(args.volume, row, zf)
            fields = {k: v for k, v in fields.items() if str(v or "").strip()}
            target_n = normalized(target)
            a_txt = normalized(" ".join(orig_lines))
            b_txt = normalized(muse_tx) if muse_tx else normalized(" ".join(edited_lines))

            before = field_outcomes({"name": row["id"], "fields": fields, "corpus": row["source"]}, src)
            after_strict, after_punct, verified_strict, verified_punct = {}, {}, {}, {}
            for f, gval in fields.items():
                exp = scalar(str(gval), f, row["source"])
                prop = patch.get("fields", {}).get(f)
                if prop:
                    prop = re.sub(r"\*+", "", prop).strip()
                if not prop or exp is None:
                    after_strict[f] = before[f]
                    after_punct[f] = before[f]
                    verified_strict[f] = "review_required" if before[f] == "correct" else before[f]
                    verified_punct[f] = verified_strict[f]
                    continue
                p_sc = scalar(prop, f, row["source"])
                is_strict = (p_sc == exp)
                is_punct = is_strict or (f in ("address", "company") and norm_punct(prop) == norm_punct(gval))
                after_strict[f] = "correct" if is_strict else "wrong"
                after_punct[f] = "correct" if is_punct else "wrong"
                is_cons = consensus_verify(f, prop, orig_lines, row["source"])
                if is_cons:
                    verified_strict[f] = "correct" if is_strict else "false_verify"
                    verified_punct[f] = "correct" if is_punct else "false_verify"
                else:
                    verified_strict[f] = "review_required"
                    verified_punct[f] = "review_required"

            out_pages.append({
                "id": row["id"], "cohort": row["source"],
                "ref_chars": len(target_n),
                "pass_a_edits": distance(target_n, a_txt) if target_n else 0,
                "pass_b_edits": distance(target_n, b_txt) if target_n else 0,
                "pass_a_f1": word_f1(target_n, a_txt) if target_n else None,
                "pass_b_f1": word_f1(target_n, b_txt) if target_n else None,
                "pass_a_bag_err": char_bag_err(target_n, a_txt) if target_n else None,
                "pass_b_bag_err": char_bag_err(target_n, b_txt) if target_n else None,
                "pass_a_fields": before,
                "pass_b_strict": after_strict,
                "pass_b_punct": after_punct,
                "verified_strict": verified_strict,
                "verified_punct": verified_punct,
                "got_muse": slot in patches,
            })
        return {"idx": idx, "count": len(group), "pass_a_s": t_pass_a, "muse_s": t_muse,
                "total_s": t_total, "exports": len(hashes), "muse_calls": muse_calls,
                "pages": out_pages, "error": None}
    except Exception as exc:
        return {"idx": idx, "count": len(group), "pass_a_s": 0.0, "muse_s": 0.0,
                "total_s": 0.0, "exports": 0, "muse_calls": 0, "pages": [], "error": str(exc)}
    finally:
        if not args.keep_work:
            shutil.rmtree(folder, ignore_errors=True)

def build_dataset(inv, volume, total_pages):
    """Build a fresh held-out dataset disjoint from earlier v1/v2/v3 slices."""
    if total_pages == 1000:
        sroie = [r for r in inv if r["source"] == "sroie"][120:320]
        cord = [r for r in inv if r["source"] == "cord"][40:140]
        funsd = [r for r in inv if r["source"] == "funsd"][20:70]
        rvl = [r for r in inv if r["source"] == "rvl_cdip"][500:650]
        docvqa = [r for r in inv if r["source"] == "docvqa"][200:300]
        doclay = []
        with zipfile.ZipFile(volume / EXTRA) as zf:
            seen = 0
            for r in inv:
                if r["source"] != "doclaynet": continue
                m = f"JSON/{r['id'].removeprefix('doclaynet__')}.json"
                try: cells = json.loads(zf.read(m))["cells"]
                except KeyError: continue
                ref = " ".join(c["text"] for c in cells if c.get("text"))
                if 200 <= len(ref) <= 2500:
                    seen += 1
                    if seen > 60:
                        doclay.append(r)
                if len(doclay) == 400: break
        buckets = (sroie, cord, doclay, funsd, rvl, docvqa)
    else:
        sroie = [r for r in inv if r["source"] == "sroie"][320:344]
        cord = [r for r in inv if r["source"] == "cord"][140:152]
        doclay = [r for r in inv if r["source"] == "doclaynet"][1000:1012]
        buckets = (sroie, cord, doclay)
    groups = []
    for rows in buckets:
        for i in range(0, len(rows), 2):
            groups.append(rows[i:i+2])
    return groups

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("binary", type=pathlib.Path)
    ap.add_argument("engine_home", type=pathlib.Path)
    ap.add_argument("volume", type=pathlib.Path)
    ap.add_argument("credential", type=pathlib.Path)
    ap.add_argument("output", type=pathlib.Path)
    ap.add_argument("--pages", type=int, default=1000, choices=(48, 1000))
    ap.add_argument("--workers", type=int, default=16)
    ap.add_argument("--ocr-pool", type=int, default=8)
    ap.add_argument("--ocr-threads", type=int, default=1)
    ap.add_argument("--rpm", type=int, default=138)
    ap.add_argument("--fast-tiny", action="store_true", default=True)
    ap.add_argument("--keep-work", action="store_true", default=False)
    args = ap.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    os.chmod(args.output, 0o700)

    inv = list(csv.DictReader(open(args.volume / "doxray-qualification/rotating-200k-real-v2/real-input-inventory.tsv"), delimiter="\t"))
    groups = build_dataset(inv, args.volume, args.pages)
    total_docs = sum(len(g) for g in groups)
    print(f"Prepared {total_docs} fresh held-out pages in {len(groups)} high-res pairs.")

    print(f"Starting {args.ocr_pool} warm PP-OCRv6 Tiny workers ({args.ocr_threads} thread each)...")
    procs, socks, tmpdirs = start_ocr_pool(args.engine_home, args.ocr_pool, args.ocr_threads, args.output, args.fast_tiny)
    base_env = os.environ.copy() | {"DOXRAY_PPOCR_HOME": str(args.engine_home)}
    work_root = args.output / "work"
    work_root.mkdir(exist_ok=True)
    limiter = RateLimiter(args.rpm)
    zf_lock = threading.Lock()

    t0 = time.monotonic()
    results = []
    done_docs = 0
    try:
        with zipfile.ZipFile(args.volume / EXTRA) as zf, \
             concurrent.futures.ThreadPoolExecutor(max_workers=args.workers) as ex:
            futs = [ex.submit(process_pair, i, g, args, socks[i % len(socks)], base_env, work_root, limiter, zf_lock, zf)
                    for i, g in enumerate(groups)]
            for fut in concurrent.futures.as_completed(futs):
                r = fut.result()
                results.append(r)
                done_docs += r["count"]
                if done_docs % 100 == 0 or done_docs == total_docs:
                    el = time.monotonic() - t0
                    errs = sum(1 for x in results if x["error"])
                    print(f"  [{done_docs}/{total_docs}] {el:.1f}s ({el/done_docs:.3f} s/page) | pair_errors={errs}")
    finally:
        for p in procs:
            p.terminate()
            try: p.wait(timeout=3)
            except Exception: p.kill()
        for d in tmpdirs:
            shutil.rmtree(d, ignore_errors=True)
    wall = time.monotonic() - t0

    all_pages = [pg for r in results for pg in r["pages"]]
    n_docs = len(all_pages)
    exports = sum(r["exports"] for r in results)
    pair_errs = [r["error"] for r in results if r["error"]]
    muse_ok = sum(1 for pg in all_pages if pg["got_muse"])

    print(f"\n============================================================")
    print(f"END-TO-END REAL DOXRAY + META MUSE EMBER 1.1 ({total_docs} PAGES)")
    print(f"============================================================")
    print(f"Completed pages: {n_docs}/{total_docs} | Muse patches: {muse_ok}/{n_docs} | Pair errors: {len(pair_errs)}")
    print(f"Total wall: {wall:.2f}s -> {wall/max(1,n_docs):.3f} s/page!")
    print(f"Export hashes reconciled: {exports} | Avg pair pass_a={sum(r['pass_a_s'] for r in results)/max(1,len(results)):.2f}s muse={sum(r['muse_s'] for r in results)/max(1,len(results)):.2f}s")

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
        print(f"  {metric:16s}: {ok}/{tot} ({100*ok/max(1,tot):.2f}%) | false_verify={fv}")
        for k, c in sorted(by_f.items()):
            n = sum(c.values())
            print(f"    {k:16s}: {dict(c)} ({100*c['correct']/n:.1f}%)")

    tx_summary = {}
    for coh in ("sroie", "doclaynet", "funsd"):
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
        print(f"  Transcript {coh:10s} ({len(ps)} pages): PassA CER={100*ae/rc:.2f}% (bag={100*abg:.2f}% F1={100*af1:.2f}%) -> PassB CER={100*be/rc:.2f}% (bag={100*bbg:.2f}% F1={100*bf1:.2f}%)")

    (args.output / "summary.json").write_text(json.dumps({
        "total_docs": total_docs, "completed_docs": n_docs, "muse_patches": muse_ok,
        "pair_errors": len(pair_errs), "wall_s": wall, "s_per_page": wall/max(1, n_docs),
        "exports_reconciled": exports, "fields": summary_metrics, "transcripts": tx_summary,
    }, indent=2))

if __name__ == "__main__":
    main()
