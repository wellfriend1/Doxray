#!/usr/bin/env python3
"""3x2,000-page disjoint real-document qualification loop for Doxray + Meta Muse Ember 1.1.

Tests across 3 completely disjoint 2,000-page sets (6,000 distinct real documents total):
  - Intake: 50% raw direct files (PNG, JPG, TIFF, PDF) + 50% ZIP archives (2 files/ZIP)
  - Output: All 13 export formats SHA-256 reconciled per batch
  - Telemetry: Exact Peak RAM (GiB), Total CPU-seconds, Avg vCPUs, Wall time, s/page, Muse API requests
  - Quality: Pass A (local PP-OCRv6 Tiny) vs Pass B (Doxray JPEG vision_atlas v3 + Muse) vs Dual-Engine Verified
"""
import argparse, collections, concurrent.futures, csv, hashlib, json, os, pathlib, random, re, shutil, subprocess, sys, tempfile, threading, time, unicodedata, zipfile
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

def start_ocr_pool(engine_home, count=8, threads=1, out_dir=None):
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
        env["DOXRAY_PPOCR_FAST_TINY"] = "1"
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

class ResourceMonitor:
    """Measures real host/cgroup CPU-seconds and Peak RSS/Memory across the run."""
    def __init__(self):
        self.stop_evt = threading.Event()
        self.peak_rss_bytes = 0
        self.peak_cgroup_mem = 0
        self.cpu_start_us = self._read_cgroup_cpu()
        self.sys_cpu_start = self._read_proc_stat()
        self.cgroup_path = self._find_cgroup()
        self.thread = threading.Thread(target=self._loop, daemon=True)

    def _find_cgroup(self):
        try:
            for line in pathlib.Path("/proc/self/cgroup").read_text().splitlines():
                if line.startswith("0::"):
                    p = pathlib.Path("/sys/fs/cgroup" + line[3:])
                    if (p / "cpu.stat").exists():
                        return p
        except Exception:
            pass
        return None

    def _read_cgroup_cpu(self):
        cg = self._find_cgroup()
        if not cg: return None
        try:
            for line in (cg / "cpu.stat").read_text().splitlines():
                if line.startswith("usage_usec "):
                    return int(line.split()[1])
        except Exception:
            pass
        return None

    def _read_proc_stat(self):
        try:
            parts = list(map(int, pathlib.Path("/proc/stat").read_text().splitlines()[0].split()[1:]))
            idle = parts[3] + (parts[4] if len(parts) > 4 else 0)
            return sum(parts) - idle, sum(parts)
        except Exception:
            return (0, 1)

    def _sample_mem(self):
        # Sum RSS of all processes owned by current uid (captures python + 8 OCR workers + rust binaries)
        uid = os.getuid()
        total_rss = 0
        for pid in os.listdir("/proc"):
            if not pid.isdigit(): continue
            try:
                st = os.stat(f"/proc/{pid}")
                if st.st_uid != uid: continue
                with open(f"/proc/{pid}/statm") as f:
                    rss_pages = int(f.read().split()[1])
                total_rss += rss_pages * 4096
            except Exception:
                continue
        if total_rss > self.peak_rss_bytes:
            self.peak_rss_bytes = total_rss
        if self.cgroup_path:
            for fname in ("memory.peak", "memory.current"):
                fp = self.cgroup_path / fname
                if fp.exists():
                    try:
                        v = int(fp.read_text().strip())
                        if v > self.peak_cgroup_mem:
                            self.peak_cgroup_mem = v
                    except Exception:
                        pass

    def _loop(self):
        while not self.stop_evt.is_set():
            self._sample_mem()
            self.stop_evt.wait(0.5)

    def start(self):
        self.t0 = time.monotonic()
        self.thread.start()

    def stop(self):
        self.stop_evt.set()
        self.thread.join(timeout=3)
        self._sample_mem()
        wall = max(0.001, time.monotonic() - self.t0)
        cpu_end = self._read_cgroup_cpu()
        cg_cpu_s = (cpu_end - self.cpu_start_us) / 1e6 if (cpu_end is not None and self.cpu_start_us is not None) else None
        b1, t1 = self._read_proc_stat()
        b0, t0 = self.sys_cpu_start
        host_busy_frac = (b1 - b0) / max(1, t1 - t0)
        host_cores_used = host_busy_frac * (os.cpu_count() or 8)
        return {
            "wall_seconds": round(wall, 2),
            "cgroup_cpu_seconds": round(cg_cpu_s, 2) if cg_cpu_s is not None else None,
            "host_avg_vcpus": round(host_cores_used, 2),
            "host_cpu_seconds_est": round(host_cores_used * wall, 2),
            "peak_user_rss_gib": round(self.peak_rss_bytes / (1024**3), 3),
            "peak_cgroup_mem_gib": round(self.peak_cgroup_mem / (1024**3), 3) if self.peak_cgroup_mem else None,
        }

def process_pair(idx, group, use_zip, args, sock, base_env, work_root, limiter, zf_lock, zf):
    folder = work_root / f"pair-{idx:04d}"
    folder.mkdir(parents=True, exist_ok=True)
    workspace = folder / "workspace"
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
        # Resolve actual files (supports raw raster or extracted DocLayNet PDF!)
        file_infos = []
        for k, row in enumerate(group):
            if row.get("_pdf_member"):
                pdf_path = folder / f"doc-{k}.pdf"
                with zf_lock:
                    pdf_bytes = zf.read(row["_pdf_member"])
                pdf_path.write_bytes(pdf_bytes)
                digest = hashlib.sha256(pdf_bytes).hexdigest()
                file_infos.append((row, pdf_path, digest, "pdf"))
            else:
                p = resolve_under(args.volume / "curated", row["curated_path"])
                digest = sha256(p)
                ext = p.suffix.lower().lstrip(".") or "bin"
                file_infos.append((row, p, digest, ext))

        if use_zip:
            zp = folder / "intake.zip"
            with zipfile.ZipFile(zp, "w", zipfile.ZIP_STORED) as zout:
                for k, (row, p, _, ext) in enumerate(file_infos):
                    zout.write(p, arcname=f"member_{k}_{p.name}")
            service(args.binary, workspace, local_env, "attach", key=f"zip-{idx}", path=str(zp))
            intake_mode = "zip"
        else:
            for k, (row, p, _, _) in enumerate(file_infos):
                service(args.binary, workspace, local_env, "attach", key=f"raw-{idx}-{k}-{row['sha1']}", path=str(p))
            intake_mode = "raw"

        service(args.binary, workspace, local_env, "start", key="native")
        if service(args.binary, workspace, local_env, "work")["phase"] != "published":
            raise RuntimeError("native work incomplete")

        req = request_for(group[0]["source"])
        req["selection"]["plan"]["receipt_layout"] = True
        pub = service(args.binary, workspace, local_env, "extract", key="ocr", request=req)
        t_pass_a = time.monotonic() - t_start

        bundle = workspace / "extractions" / pub["id"] / "published"
        hashes = {a["name"]: a["sha256"] for a in pub["artifacts"]}
        if set(hashes) != EXPORT_NAMES or any(sha256(bundle / n) != h for n, h in hashes.items()):
            raise RuntimeError("export hash mismatch")

        sources_list = json.loads((bundle / "records.json").read_bytes())["sources"]
        by_sha = {}
        for s in sources_list:
            fmt = s.get("source", {}).get("format")
            if fmt != "zip":
                by_sha[s["source"]["sha256"]] = s

        # Separate OCR-needing pages vs born-digital native PDF pages
        valid_ocr_pairs = []
        native_pdf_pages = []
        for row, p, digest, ext in file_infos:
            src = by_sha.get(digest)
            if not src:
                continue
            occ = src["occurrence"]
            recs = [pg for pg in src.get("local_ocr", []) if pg["crop"] == [0, 0, *pg["size"]]]
            if recs:
                valid_ocr_pairs.append((row, occ, src, recs[0], ext))
            elif ext == "pdf":
                native_pdf_pages.append((row, occ, src, ext))

        patches = {}
        t_muse = 0.0
        muse_calls = 0
        if valid_ocr_pairs:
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
                "allowed": {"vision_atlas": [occ for _, occ, _, _, _ in valid_ocr_pairs]},
            }
            policy_path.write_text(json.dumps(policy))
            muse_env = local_env | {"DOXRAY_PROVIDER_CONFIG": str(policy_path)}
            pages_req = [{"occurrence": occ, "page": 1} for _, occ, _, _, _ in valid_ocr_pairs]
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
        # Score native PDF pages (zero Muse call needed!)
        for row, occ, src, ext in native_pdf_pages:
            with zf_lock:
                fields, target, _ = gold(args.volume, row, zf)
            target_n = normalized(target)
            # Extract native text from source blocks/lines if present
            nat_txt = normalized(" ".join(
                b.get("text", "") for b in src.get("native_blocks", []) if b.get("text")
            ))
            out_pages.append({
                "id": row["id"], "cohort": row["source"], "ext": ext, "intake": intake_mode,
                "native_pdf": True, "got_muse": False,
                "ref_chars": len(target_n),
                "pass_a_edits": distance(target_n, nat_txt) if (target_n and nat_txt) else (len(target_n) if target_n else 0),
                "pass_b_edits": distance(target_n, nat_txt) if (target_n and nat_txt) else (len(target_n) if target_n else 0),
                "pass_a_f1": word_f1(target_n, nat_txt) if target_n else None,
                "pass_b_f1": word_f1(target_n, nat_txt) if target_n else None,
                "pass_a_bag_err": char_bag_err(target_n, nat_txt) if target_n else None,
                "pass_b_bag_err": char_bag_err(target_n, nat_txt) if target_n else None,
                "pass_a_fields": {}, "pass_b_strict": {}, "pass_b_punct": {},
                "verified_strict": {}, "verified_punct": {},
            })

        # Score OCR + Muse pages
        for slot, (row, occ, src, receipt, ext) in enumerate(valid_ocr_pairs, 1):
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
                "id": row["id"], "cohort": row["source"], "ext": ext, "intake": intake_mode,
                "native_pdf": False, "got_muse": slot in patches,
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
            })
        return {"idx": idx, "count": len(group), "intake": intake_mode, "pass_a_s": t_pass_a, "muse_s": t_muse,
                "total_s": t_total, "exports": len(hashes), "muse_calls": muse_calls,
                "pages": out_pages, "error": None}
    except Exception as exc:
        return {"idx": idx, "count": len(group), "intake": "zip" if use_zip else "raw",
                "pass_a_s": 0.0, "muse_s": 0.0, "total_s": 0.0, "exports": 0, "muse_calls": 0,
                "pages": [], "error": str(exc)}
    finally:
        shutil.rmtree(folder, ignore_errors=True)

def build_3_disjoint_sets(inv, volume):
    """Build 3 strictly disjoint 2,000-page real sets (6,000 distinct docs) across all cohorts & formats."""
    rng = random.Random(20261212)
    by_src = collections.defaultdict(list)
    for r in inv:
        by_src[r["source"]].append(r)
    for k in by_src:
        rng.shuffle(by_src[k])

    # Check available PDF members in DocLayNet_extra.zip
    pdf_map = {}
    with zipfile.ZipFile(volume / EXTRA) as zf:
        for name in zf.namelist():
            if name.startswith("PDF/") and name.endswith(".pdf"):
                stem = name[4:-4]
                pdf_map[f"doclaynet__{stem}"] = name

    # Split each cohort into 3 disjoint slices (each loop = 2,000 pages):
    # Per loop: 200 SROIE + 200 CORD + 50 FUNSD + 600 DocLayNet (incl. 100 real PDFs) + 650 RVL-CDIP (TIFF) + 300 DocVQA (JPG/PNG) = 2,000!
    sets = []
    used_sha1 = set()
    offsets = collections.Counter()
    for loop_idx in range(3):
        def take(src, n, need_pdf=False):
            out = []
            pool = by_src[src]
            while offsets[src] < len(pool) and len(out) < n:
                r = pool[offsets[src]]
                offsets[src] += 1
                if r["sha1"] in used_sha1: continue
                if need_pdf and r["id"] not in pdf_map: continue
                used_sha1.add(r["sha1"])
                item = dict(r)
                if need_pdf:
                    item["_pdf_member"] = pdf_map[r["id"]]
                out.append(item)
            return out

        sroie = take("sroie", 200)
        cord = take("cord", 200)
        funsd = take("funsd", 50)
        dl_pdf = take("doclaynet", 100, need_pdf=True)
        dl_png = take("doclaynet", 500, need_pdf=False)
        rvl = take("rvl_cdip", 650)
        docvqa = take("docvqa", 300)

        # Pair same-cohort docs (1,000 pairs = 2,000 pages), alternating 50% raw / 50% ZIP!
        pairs = []
        for bucket in (sroie, cord, funsd, dl_pdf, dl_png, rvl, docvqa):
            for i in range(0, len(bucket) - 1, 2):
                use_zip = (len(pairs) % 2 == 1)
                pairs.append((bucket[i:i+2], use_zip))
        sets.append(pairs)
    assert len(used_sha1) == sum(len(g) for s in sets for g, _ in s), "Disjointness violated!"
    return sets

def run_one_loop(loop_num, pairs, args, procs, socks, base_env, zf):
    out_dir = args.output / f"loop-{loop_num}"
    out_dir.mkdir(parents=True, exist_ok=True)
    work_root = out_dir / "work"
    work_root.mkdir(exist_ok=True)
    total_docs = sum(len(g) for g, _ in pairs)
    limiter = RateLimiter(args.rpm)
    zf_lock = threading.Lock()

    mon = ResourceMonitor()
    mon.start()
    t0 = time.monotonic()
    results = []
    done_docs = 0
    with concurrent.futures.ThreadPoolExecutor(max_workers=args.workers) as ex:
        futs = [ex.submit(process_pair, i, g, uz, args, socks[i % len(socks)], base_env, work_root, limiter, zf_lock, zf)
                for i, (g, uz) in enumerate(pairs)]
        for fut in concurrent.futures.as_completed(futs):
            r = fut.result()
            results.append(r)
            done_docs += r["count"]
            if done_docs % 200 == 0 or done_docs == total_docs:
                el = time.monotonic() - t0
                errs = sum(1 for x in results if x["error"])
                calls = sum(x["muse_calls"] for x in results)
                print(f"  [Loop {loop_num} | {done_docs}/{total_docs}] {el:.1f}s ({el/done_docs:.3f} s/page) | calls={calls} | pair_errs={errs}")
    res_stats = mon.stop()
    wall = time.monotonic() - t0

    all_pages = [pg for r in results for pg in r["pages"]]
    n_docs = len(all_pages)
    exports = sum(r["exports"] for r in results)
    total_calls = sum(r["muse_calls"] for r in results)
    pair_errs = [r["error"] for r in results if r["error"]]
    muse_ok = sum(1 for pg in all_pages if pg["got_muse"])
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

    report = {
        "loop": loop_num, "total_docs": total_docs, "completed_docs": n_docs,
        "muse_patches": muse_ok, "muse_api_requests": total_calls, "pair_errors": len(pair_errs),
        "sample_errors": pair_errs[:5],
        "wall_s": round(wall, 2), "s_per_page": round(wall / max(1, n_docs), 4),
        "exports_reconciled": exports,
        "intake_counts": dict(intake_counts), "format_counts": dict(ext_counts),
        "resources": res_stats,
        "fields": summary_metrics, "transcripts": tx_summary,
    }
    (out_dir / "summary.json").write_text(json.dumps(report, indent=2))
    print(f"\n=== LOOP {loop_num} DONE: {n_docs}/{total_docs} docs | {wall:.1f}s ({wall/max(1,n_docs):.3f} s/page) | calls={total_calls} | exports={exports} | RAM={res_stats['peak_user_rss_gib']}GiB | vCPU={res_stats['host_avg_vcpus']} ===")
    print(f"  Intake: {dict(intake_counts)} | Formats: {dict(ext_counts)}")
    print(f"  Fields punct: {summary_metrics['pass_b_punct']['correct']}/{summary_metrics['pass_b_punct']['total']} ({100*summary_metrics['pass_b_punct']['rate']:.2f}%) | Verified: {summary_metrics['verified_punct']['correct']}/{summary_metrics['verified_punct']['total']} ({100*summary_metrics['verified_punct']['rate']:.2f}%, fv={summary_metrics['verified_punct']['false_verify']})")
    for coh, t in tx_summary.items():
        print(f"  TX {coh:10s} ({t['pages']}p): PassA CER={100*t['pass_a_cer']:.2f}% -> PassB CER={100*t['pass_b_cer']:.2f}% (bag={100*t['pass_b_bag_err']:.2f}% F1={100*t['pass_b_f1']:.2f}%)")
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
    ap.add_argument("--rpm", type=int, default=138)
    args = ap.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    os.chmod(args.output, 0o700)

    inv = list(csv.DictReader(open(args.volume / "doxray-qualification/rotating-200k-real-v2/real-input-inventory.tsv"), delimiter="\t"))
    sets = build_3_disjoint_sets(inv, args.volume)
    print(f"Built 3 strictly disjoint sets: {[sum(len(g) for g,_ in s) for s in sets]} pages (total {sum(len(g) for s in sets for g,_ in s)} distinct docs).")

    procs, socks, tmpdirs = start_ocr_pool(args.engine_home, args.ocr_pool, args.ocr_threads, args.output)
    base_env = os.environ.copy() | {"DOXRAY_PPOCR_HOME": str(args.engine_home)}
    reports = []
    try:
        with zipfile.ZipFile(args.volume / EXTRA) as zf:
            for idx, pairs in enumerate(sets, 1):
                print(f"\n>>> STARTING LOOP {idx}/3 ({sum(len(g) for g,_ in pairs)} pages, 50% raw / 50% ZIP)...")
                reports.append(run_one_loop(idx, pairs, args, procs, socks, base_env, zf))
    finally:
        for p in procs:
            p.terminate()
            try: p.wait(timeout=3)
            except Exception: p.kill()
        for d in tmpdirs:
            shutil.rmtree(d, ignore_errors=True)

    (args.output / "all-3-loops-summary.json").write_text(json.dumps({"loops": reports}, indent=2))
    print("\nALL 3 DISJOINT 2,000-PAGE LOOPS COMPLETE!")

if __name__ == "__main__":
    main()
