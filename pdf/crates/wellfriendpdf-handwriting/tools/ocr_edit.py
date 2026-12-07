#!/usr/bin/env python3
"""Edit gate, OCR part: after replacing a word, the edited line must read with the
new word and without the old one. Usage: ocr_edit.py <tess|haiku> <edit dir>
Reads <dir>/edit_w{k}_{e}.pgm and .txt (expected line, old word, new word)."""
import base64, difflib, json, os, re, subprocess, sys, tempfile, urllib.request

engine, d = sys.argv[1:3]
KEYFILE = "/etc/wellfriend-ocr/provider-key"
MODEL = "claude-haiku-5-5"
WSFILE = "/etc/wellfriend-ocr/provider-workspace.id"


def hdrs(key):
    h = {"x-api-key": key, "anthropic-version": "2023-06-01", "content-type": "application/json"}
    if os.path.exists(WSFILE):
        h["anthropic-workspace-id"] = open(WSFILE).read().strip()
    return h

keys = [(k, e) for k in range(10) for e in range(2)]


def words(s):
    return re.findall(r"[a-z0-9]+", s.lower())


def tess(k, e, tmp):
    png = os.path.join(tmp, "l.png")
    subprocess.run(["convert", f"{d}/edit_w{k}_{e}.pgm", "-bordercolor", "white", "-border", "24", "-resize", "x80", png], check=True)
    return subprocess.run(["tesseract", png, "stdout", "--psm", "7"], capture_output=True, text=True).stdout.strip()


def haiku(chunk, tmp):
    key = open(KEYFILE).read().strip()
    page = os.path.join(tmp, "p.png")
    cmd = ["convert", "-background", "white", "-gravity", "West"]
    for (k, e) in chunk:
        cmd += ["(", f"{d}/edit_w{k}_{e}.pgm", "-bordercolor", "white", "-border", "14", "-resize", "x90", ")"]
    cmd += ["-append", "-resize", "1500x", page]
    subprocess.run(cmd, check=True)
    b64 = base64.b64encode(open(page, "rb").read()).decode()
    body = {"model": MODEL, "max_tokens": 900, "messages": [{"role": "user", "content": [
        {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": b64}},
        {"type": "text", "text": f"This image has {len(chunk)} lines of handwriting stacked top to bottom. Transcribe each line exactly as written, one per output line, no numbering and no commentary. Output exactly {len(chunk)} lines."}]}]}
    req = urllib.request.Request("https://api.anthropic.com/v1/messages", data=json.dumps(body).encode(),
                                 headers=hdrs(key))
    with urllib.request.urlopen(req, timeout=120) as r:
        txt = "".join(c.get("text", "") for c in json.load(r)["content"])
    return [l for l in txt.split("\n") if l.strip()]


hyp = {}
with tempfile.TemporaryDirectory() as tmp:
    if engine == "tess":
        for key in keys:
            hyp[key] = tess(*key, tmp)
    else:
        for s in range(0, len(keys), 10):
            chunk = keys[s:s + 10]
            lines = haiku(chunk, tmp)
            for j, key in enumerate(chunk):
                hyp[key] = lines[j] if j < len(lines) else ""
            sys.stderr.write(f"haiku call {s // 10 + 1} ok\n")

new_ok = old_gone = 0
acc_ok = acc_n = 0
for (k, e) in keys:
    exp, old, new = open(f"{d}/edit_w{k}_{e}.txt").read().split("\n")[:3]
    hw = words(hyp[(k, e)])
    near = lambda w: any(difflib.SequenceMatcher(None, w, x).ratio() >= 0.8 for x in hw)
    new_ok += near(new)
    old_gone += not near(old)
    sm = difflib.SequenceMatcher(None, words(exp), hw)
    acc_ok += sum(b.size for b in sm.get_matching_blocks())
    acc_n += len(words(exp))
n = len(keys)
print(f"{engine} edit OCR over {n} edits: new word read {new_ok}/{n}, old word absent {old_gone}/{n}, line word accuracy {100 * acc_ok / acc_n:.1f}%")
json.dump({f"{k}_{e}": v for (k, e), v in hyp.items()}, open(f"{d}/ocr_edit_{engine}.json", "w"))
