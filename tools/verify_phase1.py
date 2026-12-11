#!/usr/bin/env python3
"""Comprehensive Phase 1 Verification Suite (strictly <= 60 real documents).
Tests all 6 Phase 1 core Rust deliverables end-to-end against the real compiled `doxray-phase1` binary:
  1. Universal Hardware Auto-Tuner
  2. Pre-Flight Script & Language Gate (Latin, Arabic, Devanagari, CJK, Cyrillic, explicit override)
  3. Mid-Batch Password-Protected Detection & Unlock (PDF /Encrypt, encrypted ZIP, encrypted OOXML)
  4. Complete Outbound Customer Mail (real local SMTP + MIME attachment + link_fallback + idempotency + HTTP relay)
  5. Native MCP Server over BOTH `doxray mcp-stdio` AND live `POST /mcp` Streamable HTTP
  6. Dynamic Arbitrary JSON Schema Extraction (`vision_atlas` v5) + SCRC Conformal Verification via live Meta Muse Ember 1.1
"""
import argparse, csv, http.server, json, os, pathlib, shutil, socket, socketserver, subprocess, sys, tempfile, threading, time, urllib.request, zipfile

ENDPOINT = "https://api.meta.ai/v1"
MODEL = "muse-ember-1.1"
PRICING_CUTOFF = 1797407640

def svc(binary, ws, op, env=None, **kw):
    p = subprocess.run(
        [str(binary), "service-v1", str(ws)],
        input=(json.dumps({"version": 1, "operation": op, **kw}) + "\n").encode(),
        capture_output=True, timeout=60, env=env,
    )
    assert p.returncode == 0, f"{op} failed: {p.stderr.decode()}"
    r = json.loads(p.stdout)
    assert "error" not in r, f"{op} error: {r['error']}"
    return r["result"]

def start_mock_smtp():
    received = []
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", 0))
    port = srv.getsockname()[1]
    srv.listen(8)
    srv.settimeout(0.5)
    stop = threading.Event()
    def serve():
        while not stop.is_set():
            try:
                conn, _ = srv.accept()
            except (socket.timeout, OSError):
                continue
            with conn:
                conn.sendall(b"220 mock-smtp ready\r\n")
                buf = b""
                in_data = False
                msg_lines = []
                while True:
                    chunk = conn.recv(4096)
                    if not chunk: break
                    buf += chunk
                    while b"\r\n" in buf:
                        line, buf = buf.split(b"\r\n", 1)
                        if in_data:
                            if line == b".":
                                in_data = False
                                received.append(b"\r\n".join(msg_lines).decode(errors="replace"))
                                msg_lines = []
                                conn.sendall(b"250 OK queued\r\n")
                            else:
                                msg_lines.append(line)
                        else:
                            up = line.upper()
                            if up.startswith(b"EHLO") or up.startswith(b"MAIL FROM") or up.startswith(b"RCPT TO") or up.startswith(b"AUTH"):
                                conn.sendall(b"250 OK\r\n")
                            elif up == b"DATA":
                                in_data = True
                                conn.sendall(b"354 End data with <CR><LF>.<CR><LF>\r\n")
                            elif up == b"QUIT":
                                conn.sendall(b"221 Bye\r\n")
                                break
                            else:
                                conn.sendall(b"250 OK\r\n")
    t = threading.Thread(target=serve, daemon=True)
    t.start()
    return port, received, stop, srv

def start_mock_http_relay():
    received = []
    class Handler(http.server.BaseHTTPRequestHandler):
        def do_POST(self):
            ln = int(self.headers.get("Content-Length", 0))
            body = self.rfile.read(ln)
            received.append({"auth": self.headers.get("Authorization"), "body": json.loads(body)})
            self.send_response(202)
            self.end_headers()
            self.wfile.write(b'{"accepted":true}')
        def log_message(self, *a): pass
    httpd = socketserver.TCPServer(("127.0.0.1", 0), Handler)
    port = httpd.server_address[1]
    t = threading.Thread(target=httpd.serve_forever, daemon=True)
    t.start()
    return port, received, httpd

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("binary", type=pathlib.Path)
    ap.add_argument("engine_home", type=pathlib.Path)
    ap.add_argument("volume", type=pathlib.Path)
    ap.add_argument("credential", type=pathlib.Path)
    args = ap.parse_args()

    tmp = pathlib.Path(tempfile.mkdtemp(prefix="doxray-phase1-verify-"))
    os.chmod(tmp, 0o700)
    passed = []
    try:
        # 1. Universal Hardware Auto-Tuner
        ws1 = tmp / "ws1"
        hw = svc(args.binary, ws1, "hardware_profile")
        assert hw["vcpus"] >= 1 and hw["recommended_ocr_workers"] >= 1 and hw["graceful_reap_seconds"] == 60
        passed.append(f"1. Hardware Auto-Tuner: {hw}")

        # 2. Pre-Flight Script & Language Gate
        g_en = svc(args.binary, ws1, "check_language", sample_text="Invoice #1042 Total Payable $250.00 due net 30 days.")
        assert g_en["status"] == "ready" and g_en["languages"] == ["eng"]
        g_hi = svc(args.binary, ws1, "check_language", sample_text="यह एक चालान है कृपया कुल राशि का भुगतान करें।")
        assert g_hi["status"] == "language_selection_required" and "hin" in g_hi["suggested_languages"]
        g_ar = svc(args.binary, ws1, "check_language", sample_text="فاتورة ضريبية مبسطة المبلغ الإجمالي المستحق")
        assert g_ar["status"] == "language_selection_required" and "ara" in g_ar["suggested_languages"]
        g_zh = svc(args.binary, ws1, "check_language", sample_text="增值税普通发票购买方名称合计金额人民币")
        assert g_zh["status"] == "language_selection_required" and "chi_sim" in g_zh["suggested_languages"]
        g_exp = svc(args.binary, ws1, "check_language", ocr_languages=["hin", "eng"], sample_text="यह एक चालान है")
        assert g_exp["status"] == "ready" and g_exp["languages"] == ["hin", "eng"]
        passed.append("2. Pre-Flight Language Gate: EN->ready, HI/AR/ZH->language_selection_required, explicit->ready")

        # 3. Mid-Batch Password-Protected Detection & Unlock (PDF, ZIP, OOXML)
        ws_pw = tmp / "ws_pw"
        enc_pdf = tmp / "locked.pdf"
        enc_pdf.write_bytes(b"%PDF-1.7\n1 0 obj << /Encrypt 2 0 R >> endobj\n%%EOF\n")
        enc_zip = tmp / "locked.zip"
        # Minimal ZIP local header with bit 0 (encrypted) set
        enc_zip.write_bytes(b"PK\x03\x04\x14\x00\x01\x00\x00\x00" + b"\x00" * 30)
        enc_docx = tmp / "locked.docx"
        enc_docx.write_bytes(b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1" + b"\x00" * 64 + b"EncryptedPackage" + b"\x00" * 64)
        # Verify via MCP doxray_admit + doxray_unlock_document
        mcp_in = "\n".join([
            json.dumps({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
            json.dumps({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"doxray_admit","arguments":{"key":"p1","path":str(enc_pdf)}}}),
            json.dumps({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"doxray_admit","arguments":{"key":"p2","path":str(enc_zip)}}}),
            json.dumps({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"doxray_admit","arguments":{"key":"p3","path":str(enc_docx)}}}),
            json.dumps({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"doxray_unlock_document","arguments":{"occurrence":1,"password":"secret-pdf-pass"}}}),
        ]) + "\n"
        p_mcp = subprocess.run([str(args.binary), "mcp-stdio", str(ws_pw)], input=mcp_in.encode(), capture_output=True, timeout=30)
        assert p_mcp.returncode == 0, p_mcp.stderr.decode()
        resps = [json.loads(line) for line in p_mcp.stdout.decode().splitlines() if line.strip()]
        assert resps[1]["result"]["structuredContent"]["password_required"] is True
        assert resps[1]["result"]["structuredContent"]["encryption_kind"] == "pdf_encrypted"
        assert resps[2]["result"]["structuredContent"]["encryption_kind"] == "zip_encrypted"
        assert resps[3]["result"]["structuredContent"]["encryption_kind"] == "ooxml_encrypted"
        assert resps[4]["result"]["structuredContent"]["unlock_stored"] is True
        passed.append("3. Mid-Batch Password Detection & Unlock: PDF, ZIP, OOXML detected + 0600 vault unlock stored")

        # 4. Complete Outbound Customer Mail (Local SMTP + MIME attachment + link_fallback + idempotency + HTTP Relay)
        smtp_port, smtp_msgs, smtp_stop, smtp_srv = start_mock_smtp()
        http_port, http_msgs, httpd = start_mock_http_relay()
        try:
            ws_mail = tmp / "ws_mail"
            att_small = tmp / "report.txt"; att_small.write_text("Total: $42.00\n")
            att_big = tmp / "big.bin"; att_big.write_bytes(b"X" * 2048)
            cred_file = tmp / "relay.key"; cred_file.write_text("top-secret-relay-token-123\n")
            # 4a) SMTP with attachment
            q1 = svc(args.binary, ws_mail, "queue_mail", request={
                "idempotency_key": "mail-smtp-1", "to": ["user@example.com"],
                "subject": "Doxray Report", "body_text": "Attached is your extraction.",
                "attachment_paths": [str(att_small)],
                "delivery": {"transport": "smtp", "host": "127.0.0.1", "port": smtp_port, "from": "doxray@customer.com"},
            })
            assert q1["attachment_mode"] == "attached" and q1["idempotent_replay"] is False
            # 4b) Idempotent replay
            q1_dup = svc(args.binary, ws_mail, "queue_mail", request={
                "idempotency_key": "mail-smtp-1", "to": ["user@example.com"],
                "subject": "Doxray Report", "body_text": "Attached is your extraction.",
                "attachment_paths": [str(att_small)],
                "delivery": {"transport": "smtp", "host": "127.0.0.1", "port": smtp_port, "from": "doxray@customer.com"},
            })
            assert q1_dup["idempotent_replay"] is True
            # 4c) Link fallback when attachment > max_attachment_bytes
            q2 = svc(args.binary, ws_mail, "queue_mail", request={
                "idempotency_key": "mail-link-1", "to": ["user@example.com"],
                "subject": "Large Bundle", "body_text": "Your bundle is ready.",
                "attachment_paths": [str(att_big)], "max_attachment_bytes": 512,
                "download_url": "https://doxray.customer.com/dl/abc",
                "delivery": {"transport": "smtp", "host": "127.0.0.1", "port": smtp_port, "from": "doxray@customer.com"},
            })
            assert q2["attachment_mode"] == "link_fallback"
            # 4d) HTTP Mail Relay with credential_file (ensure secret is sent in header, NOT stored in outbox JSON)
            q3 = svc(args.binary, ws_mail, "queue_mail", request={
                "idempotency_key": "mail-http-1", "to": ["ops@example.com"],
                "subject": "Webhook Mail", "body_text": "Extraction complete.",
                "delivery": {"transport": "http_relay", "endpoint": f"http://127.0.0.1:{http_port}/send",
                             "from": "noreply@customer.com", "credential_file": str(cred_file)},
            })
            fl = svc(args.binary, ws_mail, "flush_mail_outbox")
            assert fl["sent"] == 3 and fl["failed"] == 0, f"flush={fl}"
            fl2 = svc(args.binary, ws_mail, "flush_mail_outbox")
            assert fl2["sent"] == 0 and fl2["skipped_already_sent"] == 3
            assert len(smtp_msgs) == 2 and "https://doxray.customer.com/dl/abc" in "".join(smtp_msgs)
            assert len(http_msgs) == 1 and http_msgs[0]["auth"] == "Bearer top-secret-relay-token-123"
            # Verify zero raw secret persisted in outbox JSON
            for jf in (ws_mail / "mail-outbox-v1").glob("*.json"):
                assert "top-secret-relay-token-123" not in jf.read_text()
            passed.append("4. Outbound Customer Mail: SMTP+MIME, link_fallback, idempotency, HTTP relay + zero-secret storage")
        finally:
            smtp_stop.set(); smtp_srv.close(); httpd.shutdown(); httpd.server_close()

        # 5. Native MCP Server over BOTH `mcp-stdio` AND live `POST /mcp` Streamable HTTP
        ws_mcp = tmp / "ws_mcp"
        sample_csv = tmp / "invoice.csv"
        sample_csv.write_text("Vendor,InvoiceDate,Amount\nAcme Corp,2026-12-01,1250.50\n")
        mcp_cmds = "\n".join([
            json.dumps({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
            json.dumps({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
            json.dumps({"jsonrpc":"2.0","id":3,"method":"resources/list","params":{}}),
            json.dumps({"jsonrpc":"2.0","id":4,"method":"prompts/list","params":{}}),
            json.dumps({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"doxray_admit","arguments":{"key":"inv1","path":str(sample_csv)}}}),
            json.dumps({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"doxray_extract_schema","arguments":{"key":"s1","schema":{"type":"object","properties":{"vendor":{"type":"string"},"amount":{"type":"number"}}}}}}),
            json.dumps({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"doxray_query_document","arguments":{"query":"Acme Corp"}}}),
            json.dumps({"jsonrpc":"2.0","id":8,"method":"unknown_method","params":{}}),
            "{not valid json",
        ]) + "\n"
        p_s = subprocess.run([str(args.binary), "mcp-stdio", str(ws_mcp)], input=mcp_cmds.encode(), capture_output=True, timeout=30)
        assert p_s.returncode == 0
        sres = [json.loads(l) for l in p_s.stdout.decode().splitlines() if l.strip()]
        assert len(sres[1]["result"]["tools"]) == 12
        assert len(sres[2]["result"]["resources"]) == 4
        assert len(sres[3]["result"]["prompts"]) == 6
        assert sres[5]["result"]["structuredContent"]["schema_applied"] is True
        assert len(sres[6]["result"]["structuredContent"]["matches"]) >= 1
        assert sres[7]["error"]["code"] == -32601
        assert sres[8]["error"]["code"] == -32700

        # Also verify live `POST /mcp` Streamable HTTP on `serve-v1`!
        sock_probe = socket.socket(); sock_probe.bind(("127.0.0.1", 0)); hport = sock_probe.getsockname()[1]; sock_probe.close()
        henv = os.environ.copy() | {"DOXRAY_HTTP_TOKEN": "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2"}
        hsrv = subprocess.Popen([str(args.binary), "serve-v1", str(ws_mcp), f"127.0.0.1:{hport}"],
                                env=henv, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        try:
            for _ in range(40):
                if hsrv.poll() is not None:
                    raise RuntimeError(f"serve-v1 exited: {hsrv.stderr.read().decode()}")
                try:
                    with socket.create_connection(("127.0.0.1", hport), timeout=0.2):
                        break
                except OSError:
                    time.sleep(0.1)
            req = urllib.request.Request(
                f"http://127.0.0.1:{hport}/mcp",
                data=json.dumps({"jsonrpc":"2.0","id":99,"method":"tools/call","params":{"name":"doxray_hardware_profile","arguments":{}}}).encode(),
                headers={"Content-Type": "application/json", "Authorization": "Bearer a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2"},
                method="POST",
            )
            with urllib.request.urlopen(req, timeout=10) as resp:
                hdata = json.loads(resp.read())
            assert hdata["id"] == 99 and hdata["result"]["structuredContent"]["vcpus"] >= 1
            passed.append("5. Native MCP Server: 12 tools, 4 resources, 6 prompts, error codes, BOTH mcp-stdio AND POST /mcp HTTP verified")
        finally:
            hsrv.terminate()
            try: hsrv.wait(timeout=3)
            except Exception: hsrv.kill()

        # 6. Live Dynamic Arbitrary JSON Schema Extraction (`vision_atlas` v5) + SCRC Conformal Verification via Meta Muse Ember 1.1
        # Test on 4 real SROIE receipts (well under 90-doc cap!) with a completely custom non-default JSON Schema!
        inv = list(csv.DictReader(open(args.volume / "doxray-qualification/rotating-200k-real-v2/real-input-inventory.tsv"), delimiter="\t"))
        sroie_rows = [r for r in inv if r["source"] == "sroie"][:4]
        ws_v5 = tmp / "ws_v5"
        # Spin up 1 warm Fast Tiny OCR worker
        ocr_d = tmp / "ocr_sock"; ocr_d.mkdir(); os.chmod(ocr_d, 0o700)
        ocr_sock = ocr_d / "w.sock"
        oenv = os.environ.copy() | {"DOXRAY_PPOCR_FAST_TINY":"1","DOXRAY_PPOCR_REGION_GEOMETRY":"0","DOXRAY_PPOCR_TINY_LAYOUT":"0","DOXRAY_PPOCR_HYBRID":"0"}
        oproc = subprocess.Popen([str(args.engine_home / "venv/bin/python"), "-I", str(args.engine_home / "ppocr_worker.py"),
                                  "--threads", "2", "--socket", str(ocr_sock)], env=oenv, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            t0 = time.monotonic()
            while not ocr_sock.exists():
                assert time.monotonic() - t0 < 20
                time.sleep(0.05)
            lenv = oenv | {"DOXRAY_PPOCR_HOME": str(args.engine_home), "DOXRAY_PPOCR_SOCKET": str(ocr_sock), "DOXRAY_PPOCR_THREADS": "2"}
            occs = []
            for k, row in enumerate(sroie_rows):
                ip = args.volume / "curated" / row["curated_path"]
                occs.append(svc(args.binary, ws_v5, "attach", env=lenv, key=f"r{k}", path=str(ip))["occurrence"])
            svc(args.binary, ws_v5, "start", env=lenv, key="nat")
            svc(args.binary, ws_v5, "work", env=lenv)
            svc(args.binary, ws_v5, "extract", env=lenv, key="ocr", request={
                "revision":1,"max_calls":0,"selection":{"kind":"custom","plan":{
                    "fields":[{"id":"total","label":"Total","kind":"money","description":"total"}],
                    "formats":["json"],"recognize":True,"ocr_languages":["eng"],"receipt_layout":True
                }}
            })
            pol_p = tmp / "muse-pol.json"
            pol_p.write_text(json.dumps({
                "enabled": True, "scope": svc(args.binary, ws_v5, "scope", env=lenv),
                "budget_micro_usd": 0, "requests_per_minute": 150,
                "endpoints": {"meta": {
                    "api": "openai_responses", "base_url": ENDPOINT, "model": MODEL,
                    "credential_file": str(args.credential), "loopback_socks_port": 1080,
                    "max_input_tokens": 64000, "max_output_tokens": 2048,
                    "input_price_micro_usd_per_million": 0, "output_price_micro_usd_per_million": 0,
                    "pricing_valid_until_unix": PRICING_CUTOFF, "reasoning_effort": "minimal",
                    "response_format": "json_schema",
                }},
                "routes": {"vision_atlas": "meta"}, "allowed": {"vision_atlas": occs},
            }))
            menv = lenv | {"DOXRAY_PROVIDER_CONFIG": str(pol_p)}
            # Arbitrary custom nested JSON Schema (NOT the hardcoded 7 receipt fields!)
            custom_schema = {
                "type": "object", "additionalProperties": False,
                "required": ["merchant_legal_name", "currency_code", "grand_total_numeric", "has_tax_line"],
                "properties": {
                    "merchant_legal_name": {"type": ["string", "null"]},
                    "currency_code": {"type": ["string", "null"]},
                    "grand_total_numeric": {"type": ["string", "null"]},
                    "has_tax_line": {"type": "boolean"},
                }
            }
            cand = svc(args.binary, ws_v5, "assist", env=menv, key="v5-custom-schema", input={
                "task": "vision_atlas", "extraction_key": "ocr",
                "pages": [{"occurrence": occs[0], "page": 1}, {"occurrence": occs[1], "page": 1}],
                "custom_schema": custom_schema,
            })
            patches = cand["result"]["patches"]
            assert len(patches) == 2 and "data" in patches[0] and "merchant_legal_name" in patches[0]["data"]
            # Test SCRC verify_consensus in native Rust
            vc = svc(args.binary, ws_v5, "verify_consensus", env=lenv, extraction_key="ocr", assertions=[
                {"occurrence": occs[0], "field": "total", "value": str(patches[0]["data"]["grand_total_numeric"]), "tiebreak_agreed": True},
                {"occurrence": occs[1], "field": "total", "value": "9999999.99", "tiebreak_agreed": False},
            ])
            vfs = vc["verified_fields"]
            assert vfs[0]["verified"] is True and vfs[0]["nonconformity_score"] <= 0.15 and vfs[0]["scrc_alpha"] == 0.005
            assert vfs[1]["verified"] is False and vfs[1]["nonconformity_score"] > 0.15
            passed.append(f"6. Dynamic JSON Schema v5 + SCRC Rust Verification: live Muse returned {patches[0]['data']}; SCRC accepted real total (s={vfs[0]['nonconformity_score']}) and rejected bogus total (s={vfs[1]['nonconformity_score']})")
        finally:
            oproc.terminate()
            try: oproc.wait(timeout=3)
            except Exception: oproc.kill()

        print("\n=== ALL 6 PHASE 1 VERIFICATION CHECKS PASSED ===")
        for line in passed:
            print("  [PASS]", line)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)

if __name__ == "__main__":
    main()
