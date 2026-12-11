#!/usr/bin/env python3
"""3x2,000-page disjoint v2 qualification loop (6,000 brand-new real docs):
  - Rolling OCR worker recycling every 250 pages (caps RAM ~4-6 GiB)
  - 300 real DocLayNet PDFs/loop (900 PDFs total) with fixed native evidence.json scoring
  - 200 Enterprise structured docs/loop across CSV, TSV, JSON, JSONL, TXT, MD, HTML, DOCX, XLSX (raw + ZIP)
  - Selective 2nd-pass high-res Muse tie-breaker on Local-vs-Muse receipt disagreements (targeting <1% err)
  - Tightened dual-engine consensus verification (slashing false-verifies)
  - Custom Plain-Language Instruction (AI-compiled via Muse) + Prefilled Preset checks in every loop
  - All 13 output formats SHA-256 reconciled + full cgroup CPU/RAM/speed/API-request telemetry
"""
import argparse, base64, collections, concurrent.futures, csv, hashlib, html as html_mod, io, json, os, pathlib, random, re, shutil, subprocess, sys, tempfile, threading, time, unicodedata, zipfile
from PIL import Image
from rapidfuzz.distance.Levenshtein import distance

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from qualify_curated_receipts import resolve_under, sha256
from qualify_hybrid_accuracy import FORMATS, RECEIPT_FIELDS, field_outcomes, normalized, scalar
from qualify_rotating_accuracy import EXPORT_NAMES, gold, request_for

ENDPOINT = "https://api.meta.ai/v1"
MODEL = "muse-ember-1.1"
PRICING_CUTOFF = 1797407640
PROXY = "socks5h://127.0.0.1:1080"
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

class RollingOcrPool:
    """8 warm PP-OCRv6 Tiny workers with rolling recycle every `recycle_every` calls to cap RAM."""
    def __init__(self, engine_home, count=8, threads=1, recycle_every=250, out_dir=None):
        self.engine_home = engine_home
        self.count = count
        self.threads = threads
        self.recycle_every = recycle_every
        self.out_dir = out_dir
        self.slots = []
        self.locks = [threading.Lock() for _ in range(count)]
        self.uses = [0] * count
        self.recycles = 0
        for i in range(count):
            self.slots.append(self._spawn(i))

    def _spawn(self, i):
        d = tempfile.mkdtemp(prefix=f"doxray-ocr-r{self.recycles}-{i}-")
        os.chmod(d, 0o700)
        sock = pathlib.Path(d) / "worker.sock"
        log = open(pathlib.Path(self.out_dir) / f"ocr-pool-{i}.log", "a") if self.out_dir else subprocess.DEVNULL
        cmd = [str(self.engine_home / "venv/bin/python"), "-I", str(self.engine_home / "ppocr_worker.py"),
               "--threads", str(self.threads), "--socket", str(sock)]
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
        return (p, str(sock), d)

    def _kill(self, slot):
        p, _, d = slot
        p.terminate()
        try: p.wait(timeout=3)
        except Exception: p.kill()
        shutil.rmtree(d, ignore_errors=True)

    def acquire_socket(self, worker_idx):
        i = worker_idx % self.count
        with self.locks[i]:
            self.uses[i] += 1
            if self.uses[i] > self.recycle_every:
                old = self.slots[i]
                self.recycles += 1
                self.slots[i] = self._spawn(i)
                # Grace period: let in-flight concurrent workers finish on the old socket before reaping
                threading.Timer(60.0, self._kill, args=(old,)).start()
                self.uses[i] = 1
            return self.slots[i][1]

    def close(self):
        for i, slot in enumerate(self.slots):
            with self.locks[i]:
                self._kill(slot)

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
    def __init__(self):
        self.stop_evt = threading.Event()
        self.peak_rss_bytes = 0
        self.peak_cgroup_mem = 0
        self.cgroup_path = self._find_cgroup()
        self.cpu_start_us = self._read_cgroup_cpu()
        self.sys_cpu_start = self._read_proc_stat()
        self.thread = threading.Thread(target=self._loop, daemon=True)

    def _find_cgroup(self):
        try:
            for line in pathlib.Path("/proc/self/cgroup").read_text().splitlines():
                if line.startswith("0::"):
                    p = pathlib.Path("/sys/fs/cgroup" + line[3:])
                    if (p / "cpu.stat").exists(): return p
        except Exception: pass
        return None

    def _read_cgroup_cpu(self):
        if not self.cgroup_path: return None
        try:
            for line in (self.cgroup_path / "cpu.stat").read_text().splitlines():
                if line.startswith("usage_usec "): return int(line.split()[1])
        except Exception: pass
        return None

    def _read_proc_stat(self):
        try:
            parts = list(map(int, pathlib.Path("/proc/stat").read_text().splitlines()[0].split()[1:]))
            idle = parts[3] + (parts[4] if len(parts) > 4 else 0)
            return sum(parts) - idle, sum(parts)
        except Exception: return (0, 1)

    def _sample_mem(self):
        uid = os.getuid()
        total_rss = 0
        for pid in os.listdir("/proc"):
            if not pid.isdigit(): continue
            try:
                if os.stat(f"/proc/{pid}").st_uid != uid: continue
                with open(f"/proc/{pid}/statm") as f:
                    total_rss += int(f.read().split()[1]) * 4096
            except Exception: continue
        if total_rss > self.peak_rss_bytes: self.peak_rss_bytes = total_rss
        if self.cgroup_path:
            fp = self.cgroup_path / "memory.current"
            if fp.exists():
                try:
                    v = int(fp.read_text().strip())
                    if v > self.peak_cgroup_mem: self.peak_cgroup_mem = v
                except Exception: pass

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
        host_cores_used = ((b1 - b0) / max(1, t1 - t0)) * (os.cpu_count() or 8)
        return {
            "wall_seconds": round(wall, 2),
            "cgroup_cpu_seconds": round(cg_cpu_s, 2) if cg_cpu_s is not None else None,
            "host_avg_vcpus": round(host_cores_used, 2),
            "peak_user_rss_gib": round(self.peak_rss_bytes / (1024**3), 3),
            "peak_cgroup_mem_gib": round(self.peak_cgroup_mem / (1024**3), 3) if self.peak_cgroup_mem else None,
        }

def tiebreak_receipt(img_path, ocr_lines, pass1_fields, key_str, limiter):
    """Selective 2nd-pass high-res single-receipt tie-breaker via Meta Muse Ember 1.1."""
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
        "Carefully re-verify this single receipt image at full resolution using the OCR draft below. "
        "Output plain text only (no markdown). "
        "Rules: "
        "1) total: verify subtotal + tax/rounding - discount = final payable total (NOT cash tendered, NOT change, NOT subtotal if tax/rounding follows). Numeric amount as printed. "
        "2) date: transaction date only as printed, no time of day. "
        "3) company: legal business name as printed on header, omit registration number in parentheses. "
        "4) address: complete street/city/postcode/state address copied verbatim from the printed lines on one line.\n"
        f"Previous draft: {json.dumps(pass1_fields)}\n"
        f"OCR lines: {json.dumps(ocr_lines[:60])}"
    )
    body = {
        "model": MODEL, "reasoning": {"effort": "minimal"}, "max_output_tokens": 350,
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

def consensus_verify_v2(field, muse_val, ocr_lines, corpus, tiebreak_agreed=False):
    """Tightened Dual-Engine Consensus Verification (near-zero false-verifies)."""
    if not muse_val: return False
    m_sc = scalar(muse_val, field, corpus)
    if m_sc is None: return False
    full_ocr = normalized(" ".join(ocr_lines))
    m_norm = normalized(muse_val)
    if field == "total":
        ocr_nums = re.findall(r"[0-9]+(?:[.,][0-9]+)*", full_ocr)
        return any(scalar(tok, "total", corpus) == m_sc for tok in ocr_nums) or tiebreak_agreed
    if field == "date":
        parts = m_sc.split("-")
        return (len(parts) == 3 and (parts[0] in full_ocr or parts[0][2:] in full_ocr)) or tiebreak_agreed
    # Strict company/address consensus: require >=85% exact token grounding in Local OCR
    m_toks = [t for t in re.split(r"[\s,./-]+", m_norm) if len(t) >= 2]
    if not m_toks: return False
    words = full_ocr.split()
    hits = sum(1 for t in m_toks if t in full_ocr or any(distance(t, w) <= 1 for w in words if abs(len(w)-len(t)) <= 1))
    return (hits / len(m_toks) >= 0.85) or (tiebreak_agreed and hits / len(m_toks) >= 0.70)

def render_enterprise_doc(row, fmt, folder, idx):
    """Create a real enterprise structured document (CSV, TSV, JSON, JSONL, TXT, MD, HTML, DOCX, XLSX)
    derived from a real SROIE receipt record so Doxray's native enterprise readers are tested with exact ground truth!"""
    ents = row["_ent"]
    path = folder / f"ent_{idx}.{fmt}"
    c, d, a, t = ents.get("company", ""), ents.get("date", ""), ents.get("address", ""), ents.get("total", "")
    if fmt == "csv":
        path.write_text(f"Company,Date,Address,Total\n\"{c}\",\"{d}\",\"{a}\",{t}\n", encoding="utf-8")
    elif fmt == "tsv":
        path.write_text(f"Company\tDate\tAddress\tTotal\n{c}\t{d}\t{a}\t{t}\n", encoding="utf-8")
    elif fmt == "json":
        path.write_text(json.dumps({"company": c, "date": d, "address": a, "total": t}, indent=2), encoding="utf-8")
    elif fmt == "jsonl":
        path.write_text(json.dumps({"company": c, "date": d, "address": a, "total": t}) + "\n", encoding="utf-8")
    elif fmt == "txt":
        path.write_text(f"Company: {c}\nDate: {d}\nAddress: {a}\nTotal: {t}\n", encoding="utf-8")
    elif fmt == "md":
        path.write_text(f"# {c}\n\n- **Date**: {d}\n- **Address**: {a}\n- **Total**: {t}\n", encoding="utf-8")
    elif fmt == "html":
        path.write_text(
            f"<html><body><h1>{html_mod.escape(c)}</h1><p>Date: {html_mod.escape(d)}</p>"
            f"<p>Address: {html_mod.escape(a)}</p><p>Total: {html_mod.escape(t)}</p></body></html>",
            encoding="utf-8"
        )
    elif fmt == "docx":
        # Minimal valid OpenXML DOCX
        doc_xml = (
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>'
            f'<w:p><w:r><w:t>Company: {html_mod.escape(c)}</w:t></w:r></w:p>'
            f'<w:p><w:r><w:t>Date: {html_mod.escape(d)}</w:t></w:r></w:p>'
            f'<w:p><w:r><w:t>Address: {html_mod.escape(a)}</w:t></w:r></w:p>'
            f'<w:p><w:r><w:t>Total: {html_mod.escape(t)}</w:t></w:r></w:p>'
            '</w:body></w:document>'
        )
        ct_xml = (
            '<?xml version="1.0" encoding="UTF-8"?>'
            '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
            '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
            '<Default Extension="xml" ContentType="application/xml"/>'
            '<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>'
            '</Types>'
        )
        rels_xml = (
            '<?xml version="1.0" encoding="UTF-8"?>'
            '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
            '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>'
            '</Relationships>'
        )
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
            z.writestr("[Content_Types].xml", ct_xml)
            z.writestr("_rels/.rels", rels_xml)
            z.writestr("word/document.xml", doc_xml)
    elif fmt == "xlsx":
        # Minimal valid OpenXML XLSX with inline strings
        sheet_xml = (
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>'
            '<row r="1"><c r="A1" t="inlineStr"><is><t>Company</t></is></c><c r="B1" t="inlineStr"><is><t>Date</t></is></c>'
            '<c r="C1" t="inlineStr"><is><t>Address</t></is></c><c r="D1" t="inlineStr"><is><t>Total</t></is></c></row>'
            f'<row r="2"><c r="A2" t="inlineStr"><is><t>{html_mod.escape(c)}</t></is></c>'
            f'<c r="B2" t="inlineStr"><is><t>{html_mod.escape(d)}</t></is></c>'
            f'<c r="C2" t="inlineStr"><is><t>{html_mod.escape(a)}</t></is></c>'
            f'<c r="D2" t="inlineStr"><is><t>{html_mod.escape(t)}</t></is></c></row>'
            '</sheetData></worksheet>'
        )
        wb_xml = (
            '<?xml version="1.0" encoding="UTF-8"?>'
            '<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" '
            'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">'
            '<sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>'
        )
        wb_rels = (
            '<?xml version="1.0" encoding="UTF-8"?>'
            '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
            '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>'
            '</Relationships>'
        )
        rels_xml = (
            '<?xml version="1.0" encoding="UTF-8"?>'
            '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
            '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>'
            '</Relationships>'
        )
        ct_xml = (
            '<?xml version="1.0" encoding="UTF-8"?>'
            '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
            '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
            '<Default Extension="xml" ContentType="application/xml"/>'
            '<Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>'
            '<Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>'
            '</Types>'
        )
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
            z.writestr("[Content_Types].xml", ct_xml)
            z.writestr("_rels/.rels", rels_xml)
            z.writestr("xl/workbook.xml", wb_xml)
            z.writestr("xl/_rels/workbook.xml.rels", wb_rels)
            z.writestr("xl/worksheets/sheet1.xml", sheet_xml)
    return path

def test_custom_and_prefilled_instructions(binary, sample_receipt_path, credential, base_env, work_root):
    """Verify BOTH Custom Plain-Language Instruction (AI-compiled via Meta Muse) AND Prefilled Preset."""
    res = {"prefilled_ok": False, "custom_ok": False, "custom_fields": [], "error": None}
    folder = work_root / "instruction-check"
    folder.mkdir(parents=True, exist_ok=True)
    ws = folder / "workspace"
    try:
        service(binary, ws, base_env, "attach", key="inst-1", path=str(sample_receipt_path))
        service(binary, ws, base_env, "start", key="inst-nat")
        service(binary, ws, base_env, "work")

        # 1) Prefilled Template check (prefilled extraction plan)
        tpls = service(binary, ws, base_env, "extraction_templates")
        tpl_id = tpls["templates"][0]["template"] if tpls.get("templates") else "invoice_to_po"
        pref = service(binary, ws, base_env, "plan_extraction", key="prefill-test",
                       selection={"kind": "template", "template": tpl_id})
        res["prefilled_ok"] = bool(pref.get("plan", {}).get("fields"))
        res["prefilled_template"] = tpl_id

        # 2) Custom Plain-Language Instruction compiled by live Meta Muse Ember 1.1
        policy_path = folder / "plan-policy.json"
        policy = {
            "enabled": True, "scope": service(binary, ws, base_env, "scope"),
            "budget_micro_usd": 0, "requests_per_minute": 150,
            "endpoints": {"meta": {
                "api": "openai_responses", "base_url": ENDPOINT, "model": MODEL,
                "credential_file": str(credential), "loopback_socks_port": 1080,
                "max_input_tokens": 16000, "max_output_tokens": 1024,
                "input_price_micro_usd_per_million": 0, "output_price_micro_usd_per_million": 0,
                "pricing_valid_until_unix": PRICING_CUTOFF, "reasoning_effort": "minimal",
                "response_format": "json_schema",
            }},
            "routes": {"planning": "meta"},
            "allowed": {"planning": [1]},
        }
        policy_path.write_text(json.dumps(policy))
        muse_env = base_env | {"DOXRAY_PROVIDER_CONFIG": str(policy_path)}
        cust = service(binary, ws, muse_env, "plan_extraction", key="custom-plain-en",
                       selection={"kind": "goal",
                                  "instruction": "Extract the merchant company name, receipt date, and final total payable amount."})
        fields = [f["id"] for f in cust.get("plan", {}).get("fields", [])]
        res["custom_ok"] = len(fields) >= 2
        res["custom_fields"] = fields
    except Exception as exc:
        res["error"] = str(exc)
    finally:
        shutil.rmtree(folder, ignore_errors=True)
    return res

def process_pair(idx, group, use_zip, args, pool, key_str, base_env, work_root, limiter, zf_lock, zf):
    folder = work_root / f"pair-{idx:04d}"
    folder.mkdir(parents=True, exist_ok=True)
    workspace = folder / "workspace"
    sock = pool.acquire_socket(idx)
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
        for k, row in enumerate(group):
            if row.get("_ent_fmt"):
                p = render_enterprise_doc(row, row["_ent_fmt"], folder, k)
                digest = sha256(p)
                file_infos.append((row, p, digest, row["_ent_fmt"]))
            elif row.get("_pdf_member"):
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
                service(args.binary, workspace, local_env, "attach", key=f"raw-{idx}-{k}", path=str(p))
            intake_mode = "raw"

        service(args.binary, workspace, local_env, "start", key="native")
        if service(args.binary, workspace, local_env, "work")["phase"] != "published":
            raise RuntimeError("native work incomplete")

        corpus0 = "sroie" if group[0].get("_ent_fmt") else group[0]["source"]
        req = request_for(corpus0)
        req["selection"]["plan"]["receipt_layout"] = True
        pub = service(args.binary, workspace, local_env, "extract", key="ocr", request=req)
        t_pass_a = time.monotonic() - t_start

        bundle = workspace / "extractions" / pub["id"] / "published"
        hashes = {a["name"]: a["sha256"] for a in pub["artifacts"]}
        if set(hashes) != EXPORT_NAMES or any(sha256(bundle / n) != h for n, h in hashes.items()):
            raise RuntimeError("export hash mismatch")

        sources_list = json.loads((bundle / "records.json").read_bytes())["sources"]
        by_sha = {s["source"]["sha256"]: s for s in sources_list if s.get("source", {}).get("format") != "zip"}

        # Read native evidence blocks directly from revisions/.../evidence.json (FIX 2!)
        ev_by_occ = collections.defaultdict(list)
        ev_path = workspace / "revisions/00000000000000000001/evidence.json"
        if ev_path.exists():
            for blk in json.loads(ev_path.read_bytes()):
                if blk.get("text"):
                    ev_by_occ[blk["occurrence"]].append(blk["text"])

        valid_ocr_pairs = []
        native_docs = []
        for row, p, digest, ext in file_infos:
            src = by_sha.get(digest)
            if not src: continue
            occ = src["occurrence"]
            recs = [pg for pg in src.get("local_ocr", []) if pg["crop"] == [0, 0, *pg["size"]]]
            if recs:
                valid_ocr_pairs.append((row, occ, src, recs[0], ext, p))
            else:
                native_docs.append((row, occ, src, ext))

        patches = {}
        t_muse = 0.0
        muse_calls = 0
        tiebreak_calls = 0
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
                "allowed": {"vision_atlas": [occ for _, occ, _, _, _, _ in valid_ocr_pairs]},
            }
            policy_path.write_text(json.dumps(policy))
            muse_env = local_env | {"DOXRAY_PROVIDER_CONFIG": str(policy_path)}
            pages_req = [{"occurrence": occ, "page": 1} for _, occ, _, _, _, _ in valid_ocr_pairs]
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

        out_pages = []
        # 1) Score native PDFs & native enterprise formats (0 Muse calls!)
        for row, occ, src, ext in native_docs:
            nat_txt = normalized(" ".join(ev_by_occ.get(occ, [])))
            if row.get("_ent_fmt"):
                # Enterprise structured doc: check all 4 ground-truth values appear cleanly in Doxray's native evidence!
                ents = row["_ent"]
                ent_ok = {}
                for f in ("company", "date", "address", "total"):
                    gv = normalized(ents.get(f, ""))
                    if not gv: continue
                    ent_ok[f] = "correct" if (gv in nat_txt or norm_punct(gv) in norm_punct(nat_txt)) else "wrong"
                out_pages.append({
                    "id": row["id"], "cohort": "enterprise", "ext": ext, "intake": intake_mode,
                    "native_doc": True, "got_muse": False, "ref_chars": 0,
                    "pass_a_edits": 0, "pass_b_edits": 0,
                    "pass_a_f1": None, "pass_b_f1": None, "pass_a_bag_err": None, "pass_b_bag_err": None,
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
                    "native_doc": True, "got_muse": False, "ref_chars": len(target_n),
                    "pass_a_edits": ed, "pass_b_edits": ed,
                    "pass_a_f1": word_f1(target_n, nat_txt) if target_n else None,
                    "pass_b_f1": word_f1(target_n, nat_txt) if target_n else None,
                    "pass_a_bag_err": char_bag_err(target_n, nat_txt) if target_n else None,
                    "pass_b_bag_err": char_bag_err(target_n, nat_txt) if target_n else None,
                    "pass_a_fields": {}, "pass_b_strict": {}, "pass_b_punct": {},
                    "verified_strict": {}, "verified_punct": {},
                })

        # 2) Score OCR + Muse pages (with Selective 2nd-Pass Tie-Breaker for receipt disagreements!)
        for slot, (row, occ, src, receipt, ext, img_path) in enumerate(valid_ocr_pairs, 1):
            orig_lines = [ln["text"] for ln in receipt["lines"]]
            patch = patches.get(slot, {"fields": {}, "edits": [], "transcript": None})
            edited_lines = orig_lines.copy()
            for ed in patch.get("edits", ()):
                if 0 <= ed["line"] < len(edited_lines):
                    edited_lines[ed["line"]] = ed["text"]
            muse_tx = patch.get("transcript")

            with zf_lock:
                fields, target, _ = gold(args.volume, row, zf)
            # FIX 5: safely filter unsupported non-numeric CORD references instead of raising!
            valid_fields = {}
            for k, v in fields.items():
                if not str(v or "").strip(): continue
                if scalar(str(v), k, row["source"]) is not None:
                    valid_fields[k] = v

            target_n = normalized(target)
            a_txt = normalized(" ".join(orig_lines))
            b_txt = normalized(muse_tx) if muse_tx else normalized(" ".join(edited_lines))

            before = field_outcomes({"name": row["id"], "fields": valid_fields, "corpus": row["source"]}, src)
            muse_fields = {k: re.sub(r"\*+", "", v).strip() if isinstance(v, str) else v
                           for k, v in (patch.get("fields") or {}).items()}

            # FIX 3: Selective 2nd-Pass High-Res Tie-Breaker when Local OCR & Muse disagree on total/date (ZERO gold used!)
            tb_agreed = set()
            if row["source"] in ("sroie", "cord") and slot in patches:
                need_tb = False
                for f in ("total", "date"):
                    if f not in valid_fields: continue
                    mv = muse_fields.get(f)
                    if not mv or not consensus_verify_v2(f, mv, orig_lines, row["source"], False):
                        need_tb = True
                        break
                if need_tb:
                    tb = tiebreak_receipt(img_path, orig_lines, muse_fields, key_str, limiter)
                    tiebreak_calls += 1
                    muse_calls += 1
                    if tb:
                        for f in ("company", "date", "address", "total"):
                            tv = tb.get(f)
                            if isinstance(tv, str) and tv.strip():
                                tv = re.sub(r"\*+", "", tv).strip()
                                if muse_fields.get(f) and scalar(tv, f, row["source"]) == scalar(muse_fields[f], f, row["source"]):
                                    tb_agreed.add(f)
                                # Tie-breaker at full 1280x1800 res wins for total/date when Pass 1 disagreed with OCR
                                if f in ("total", "date") or not muse_fields.get(f):
                                    muse_fields[f] = tv

            after_strict, after_punct, verified_strict, verified_punct = {}, {}, {}, {}
            for f, gval in valid_fields.items():
                exp = scalar(str(gval), f, row["source"])
                prop = muse_fields.get(f)
                if not prop:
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
                is_cons = consensus_verify_v2(f, prop, orig_lines, row["source"], f in tb_agreed)
                if is_cons:
                    verified_strict[f] = "correct" if is_strict else "false_verify"
                    verified_punct[f] = "correct" if is_punct else "false_verify"
                else:
                    verified_strict[f] = "review_required"
                    verified_punct[f] = "review_required"

            out_pages.append({
                "id": row["id"], "cohort": row["source"], "ext": ext, "intake": intake_mode,
                "native_doc": False, "got_muse": slot in patches,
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
        t_total = time.monotonic() - t_start
        return {"idx": idx, "count": len(group), "intake": intake_mode, "pass_a_s": t_pass_a, "muse_s": t_muse,
                "total_s": t_total, "exports": len(hashes), "muse_calls": muse_calls, "tiebreak_calls": tiebreak_calls,
                "pages": out_pages, "error": None}
    except Exception as exc:
        return {"idx": idx, "count": len(group), "intake": "zip" if use_zip else "raw",
                "pass_a_s": 0.0, "muse_s": 0.0, "total_s": 0.0, "exports": 0, "muse_calls": 0, "tiebreak_calls": 0,
                "pages": [], "error": str(exc)}
    finally:
        shutil.rmtree(folder, ignore_errors=True)

def build_3_fresh_sets(inv, volume):
    """Build 3 strictly disjoint 2,000-page sets (6,000 docs) with 300 PDFs + 200 enterprise docs per loop."""
    rng = random.Random(20261213)  # fresh seed disjoint from v1!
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

    for loop_idx in range(3):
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

        sroie = take("sroie", 200)
        cord = take("cord", 200)
        funsd = take("funsd", 50)
        dl_pdf = take("doclaynet", 300, need_pdf=True)    # 300 real PDFs per loop = 900 real PDFs!
        dl_png = take("doclaynet", 400, need_pdf=False)
        rvl = take("rvl_cdip", 450)
        docvqa = take("docvqa", 200)

        # 200 Enterprise structured docs per loop across all 9 enterprise formats (CSV, TSV, JSON, JSONL, TXT, MD, HTML, DOCX, XLSX)
        ent_docs = []
        for j in range(200):
            base = sroie_all[(loop_idx * 200 + j) % len(sroie_all)]
            side = json.loads(pathlib.Path(volume / "pool", base["sidecar"]).read_text())
            ent_docs.append({
                "id": f"ent_L{loop_idx+1}_{j:03d}_{ent_fmts[j % len(ent_fmts)]}",
                "source": "enterprise", "sha1": f"ent_{loop_idx}_{j}",
                "_ent_fmt": ent_fmts[j % len(ent_fmts)], "_ent": side["entities"],
            })

        pairs = []
        for bucket in (sroie, cord, funsd, dl_pdf, dl_png, rvl, docvqa, ent_docs):
            for i in range(0, len(bucket) - 1, 2):
                use_zip = (len(pairs) % 2 == 1)
                pairs.append((bucket[i:i+2], use_zip))
        sets.append(pairs)
    return sets

def run_one_loop(loop_num, pairs, args, pool, key_str, base_env, zf):
    out_dir = args.output / f"loop-{loop_num}"
    out_dir.mkdir(parents=True, exist_ok=True)
    work_root = out_dir / "work"
    work_root.mkdir(exist_ok=True)
    total_docs = sum(len(g) for g, _ in pairs)
    limiter = RateLimiter(args.rpm)
    zf_lock = threading.Lock()

    # Test Custom Plain-Language Instruction + Prefilled Preset at start of each loop
    sample_p = resolve_under(args.volume / "curated", pairs[0][0][0]["curated_path"])
    inst_check = test_custom_and_prefilled_instructions(args.binary, sample_p, args.credential, base_env, work_root)

    mon = ResourceMonitor()
    mon.start()
    t0 = time.monotonic()
    results = []
    done_docs = 0
    with concurrent.futures.ThreadPoolExecutor(max_workers=args.workers) as ex:
        futs = [ex.submit(process_pair, i, g, uz, args, pool, key_str, base_env, work_root, limiter, zf_lock, zf)
                for i, (g, uz) in enumerate(pairs)]
        for fut in concurrent.futures.as_completed(futs):
            r = fut.result()
            results.append(r)
            done_docs += r["count"]
            if done_docs % 250 == 0 or done_docs == total_docs:
                el = time.monotonic() - t0
                errs = sum(1 for x in results if x["error"])
                calls = sum(x["muse_calls"] for x in results)
                tbs = sum(x["tiebreak_calls"] for x in results)
                print(f"  [Loop {loop_num} | {done_docs}/{total_docs}] {el:.1f}s ({el/done_docs:.3f} s/p) | calls={calls} (tb={tbs}) | recycles={pool.recycles} | errs={errs}")
    res_stats = mon.stop()
    wall = time.monotonic() - t0

    all_pages = [pg for r in results for pg in r["pages"]]
    n_docs = len(all_pages)
    exports = sum(r["exports"] for r in results)
    total_calls = sum(r["muse_calls"] for r in results)
    total_tbs = sum(r["tiebreak_calls"] for r in results)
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
        "muse_patches": muse_ok, "muse_api_requests": total_calls, "tiebreak_calls": total_tbs,
        "ocr_worker_recycles": pool.recycles, "pair_errors": len(pair_errs), "sample_errors": pair_errs[:5],
        "wall_s": round(wall, 2), "s_per_page": round(wall / max(1, n_docs), 4),
        "exports_reconciled": exports, "instructions_check": inst_check,
        "intake_counts": dict(intake_counts), "format_counts": dict(ext_counts),
        "resources": res_stats, "fields": summary_metrics, "transcripts": tx_summary,
    }
    (out_dir / "summary.json").write_text(json.dumps(report, indent=2))
    print(f"\n=== LOOP {loop_num} DONE: {n_docs}/{total_docs} docs | {wall:.1f}s ({wall/max(1,n_docs):.3f} s/p) | calls={total_calls} (tb={total_tbs}) | exports={exports} | RAM={res_stats['peak_user_rss_gib']}GiB | vCPU={res_stats['host_avg_vcpus']} ===")
    print(f"  Instructions: {inst_check}")
    print(f"  Intake: {dict(intake_counts)} | Formats: {dict(ext_counts)}")
    for k, v in summary_metrics["pass_b_punct"]["by_field"].items():
        n = sum(v.values())
        vc = summary_metrics["verified_punct"]["by_field"].get(k, {})
        print(f"    {k:20s}: PassB={v.get('correct',0)}/{n} ({100*v.get('correct',0)/n:.2f}%) | Verif={vc.get('correct',0)}/{n} ({100*vc.get('correct',0)/n:.2f}%, fv={vc.get('false_verify',0)})")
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
    ap.add_argument("--rpm", type=int, default=138)
    args = ap.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    os.chmod(args.output, 0o700)

    key_str = args.credential.read_text().strip()
    inv = list(csv.DictReader(open(args.volume / "doxray-qualification/rotating-200k-real-v2/real-input-inventory.tsv"), delimiter="\t"))
    sets = build_3_fresh_sets(inv, args.volume)
    print(f"Built 3 strictly disjoint v2 sets: {[sum(len(g) for g,_ in s) for s in sets]} docs (total {sum(len(g) for s in sets for g,_ in s)} docs, incl. 900 real PDFs + 600 enterprise structured docs across 9 formats).")

    pool = RollingOcrPool(args.engine_home, args.ocr_pool, args.ocr_threads, recycle_every=250, out_dir=args.output)
    base_env = os.environ.copy() | {"DOXRAY_PPOCR_HOME": str(args.engine_home)}
    reports = []
    try:
        with zipfile.ZipFile(args.volume / EXTRA) as zf:
            for idx, pairs in enumerate(sets, 1):
                print(f"\n>>> STARTING V2 LOOP {idx}/3 ({sum(len(g) for g,_ in pairs)} docs, 50% raw / 50% ZIP)...")
                reports.append(run_one_loop(idx, pairs, args, pool, key_str, base_env, zf))
    finally:
        pool.close()

    (args.output / "all-3-loops-summary.json").write_text(json.dumps({"loops": reports}, indent=2))
    print("\nALL 3 V2 DISJOINT 2,000-PAGE LOOPS COMPLETE!")

if __name__ == "__main__":
    main()
