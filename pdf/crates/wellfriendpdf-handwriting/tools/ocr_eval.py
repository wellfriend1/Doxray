#!/usr/bin/env python3
"""OCR legibility gate. Usage:
  ocr_eval.py <engine: tess|haiku> <bed dir> <img dir> <prefix> [--real]
Reads <img dir>/<prefix>_w{k}_{i}.pgm (synthesised) or, with --real, the
held-out real lines <bed>/w{k}/held_{i}.pgm; reference text from
<bed>/w{k}/held_{i}.txt. Prints word accuracy per writer and overall.
Haiku calls: 12 lines per page image, so 60 lines = 5 calls. The key is read
from the host's OCR provider key file and never printed.
"""
import base64, difflib, json, os, re, subprocess, sys, tempfile, urllib.request

engine, bed, imgdir, prefix = sys.argv[1:5]
real = "--real" in sys.argv
NW, NL = 10, 6
KEYFILE = "/etc/wellfriend-ocr/provider-key"
MODEL = "claude-haiku-5-5"
WSFILE = "/etc/wellfriend-ocr/provider-workspace.id"


def hdrs(key):
    h = {"x-api-key": key, "anthropic-version": "2023-06-01", "content-type": "application/json"}
    if os.path.exists(WSFILE):
        h["anthropic-workspace-id"] = open(WSFILE).read().strip()
    return h



def words(s):
    return re.findall(r"[a-z0-9]+", s.lower())


def refs():
    out = {}
    for k in range(NW):
        for i in range(NL):
            out[(k, i)] = open(f"{bed}/w{k}/held_{i}.txt").read().strip()
    return out


def path(k, i):
    return f"{bed}/w{k}/held_{i}.pgm" if real else f"{imgdir}/{prefix}_w{k}_{i}.pgm"


def tess(k, i, tmp):
    png = os.path.join(tmp, "l.png")
    subprocess.run(["convert", path(k, i), "-bordercolor", "white", "-border", "24", "-resize", "x80", png], check=True)
    r = subprocess.run(["tesseract", png, "stdout", "--psm", "7"], capture_output=True, text=True)
    return r.stdout.strip()


def haiku_page(items, tmp):
    key = open(KEYFILE).read().strip()
    page = os.path.join(tmp, "p.png")
    cmd = ["convert", "-background", "white", "-gravity", "West"]
    for (k, i) in items:
        cmd += ["(", path(k, i), "-bordercolor", "white", "-border", "14", "-resize", "x90", ")"]
    cmd += ["-append", "-resize", "1500x", page]
    subprocess.run(cmd, check=True)
    b64 = base64.b64encode(open(page, "rb").read()).decode()
    body = {
        "model": MODEL, "max_tokens": 900,
        "messages": [{"role": "user", "content": [
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": b64}},
            {"type": "text", "text": f"This image has {len(items)} lines of handwriting stacked top to bottom. Transcribe each line exactly as written, one per output line, no numbering and no commentary. Output exactly {len(items)} lines."}]}]}
    req = urllib.request.Request("https://api.anthropic.com/v1/messages", data=json.dumps(body).encode(),
                                 headers=hdrs(key))
    with urllib.request.urlopen(req, timeout=120) as r:
        resp = json.load(r)
    txt = "".join(c.get("text", "") for c in resp["content"])
    lines = [l for l in txt.split("\n") if l.strip()]
    return lines


R = refs()
hyp = {}
with tempfile.TemporaryDirectory() as tmp:
    keys = [(k, i) for k in range(NW) for i in range(NL)]
    if engine == "tess":
        for (k, i) in keys:
            hyp[(k, i)] = tess(k, i, tmp)
    else:
        for s in range(0, len(keys), 12):
            chunk = keys[s:s + 12]
            lines = haiku_page(chunk, tmp)
            for j, key in enumerate(chunk):
                hyp[key] = lines[j] if j < len(lines) else ""
            sys.stderr.write(f"haiku call {s // 12 + 1} ok ({len(lines)} lines)\n")

per = []
tot_ok = tot_n = 0
for k in range(NW):
    ok = n = 0
    for i in range(NL):
        rw, hw = words(R[(k, i)]), words(hyp[(k, i)])
        sm = difflib.SequenceMatcher(None, rw, hw)
        ok += sum(b.size for b in sm.get_matching_blocks())
        n += len(rw)
    per.append(ok / n)
    tot_ok += ok
    tot_n += n
print(f"{engine} {'real' if real else prefix}: word accuracy {100 * tot_ok / tot_n:.1f}%  per-writer " + " ".join(f"{100 * p:.0f}" for p in per))
json.dump({f"{k}_{i}": hyp[(k, i)] for (k, i) in hyp}, open(f"{imgdir}/ocr_{engine}_{'real' if real else prefix}.json", "w"))
