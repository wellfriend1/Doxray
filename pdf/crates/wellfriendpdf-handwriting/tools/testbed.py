#!/usr/bin/env python3
"""Synthetic writer test bed for the handwriting module (standard library +
ImageMagick). Ten 'writers': each is a real font file with its own slant,
weight, size, jitter, spacing and degradation. Per writer it renders
  train.pgm (+ train.txt: 'x0 y0 x1 y1 text' per line),
  extra_{i}.pgm / held_{i}.pgm single-line images (+ .txt) of other text.
No handwriting data is used: only fonts on the host, jittered per glyph.
"""
import json, os, random, subprocess, sys

OUT = sys.argv[1] if len(sys.argv) > 1 else "/srv/wf-work/hw/bed"
FONTS = [
    "/usr/share/fonts/opentype/urw-base35/Z003-MediumItalic.otf",
    "/usr/share/fonts/opentype/urw-base35/P052-Italic.otf",
    "/usr/share/fonts/opentype/urw-base35/C059-Italic.otf",
    "/usr/share/fonts/opentype/urw-base35/URWBookman-LightItalic.otf",
    "/usr/share/fonts/opentype/urw-base35/URWBookman-DemiItalic.otf",
    "/usr/share/fonts/opentype/urw-base35/NimbusSans-Oblique.otf",
    "/usr/share/fonts/opentype/urw-base35/NimbusRoman-Italic.otf",
    "/usr/share/fonts/opentype/urw-base35/URWGothic-BookOblique.otf",
    "/usr/share/fonts/opentype/urw-base35/NimbusSansNarrow-Oblique.otf",
    "/usr/share/fonts/opentype/urw-base35/NimbusMonoPS-Italic.otf",
]
TRAIN = ("Pack my box with five dozen liquor jugs. The quick brown fox jumps over "
         "the lazy dog, then sleeps. Sphinx of black quartz, judge my vow.")
EXTRA = [  # other real text of the same hand, used only to train the writer-ID classifier
    "patient reports mild fever and a dry cough",
    "take two tablets after meals for five days",
    "follow up in two weeks if pain persists",
    "blood pressure stable, no allergies noted",
    "rest well and drink plenty of warm water",
    "review test results with the doctor on friday",
]
HELD = [  # held-out sentences: the real hand writes them, and so does the clone
    "the nurse will bring your medicine soon",
    "please avoid heavy lifting for a few weeks",
    "keep the wound clean and dry at night",
    "return to the clinic if the swelling grows",
    "drink water before every morning walk",
    "we will call you when the results arrive",
]
ADV = {}


def run(args):
    subprocess.run(args, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def advance(font, ch):
    key = (font, ch)
    if key not in ADV:
        def w(s):
            r = subprocess.run(["convert", "-font", font, "-pointsize", "100", "label:" + s, "-format", "%w", "info:"],
                               capture_output=True, text=True)
            return int(r.stdout.strip() or 0)
        ADV[key] = max(0.08, (w(ch + ch) - w(ch)) / 100.0)
    return ADV[key]


def writer_params(k):
    r = random.Random(7000 + k)
    doctor = k in (2, 5, 8)  # three 'doctor-scribble' writers: heavy jitter, tight spacing
    return {
        "font": FONTS[k],
        "xh": r.uniform(22, 34),
        "skew": r.uniform(-4, 14),
        "weight": r.choice([0.0, 0.5, 0.9, 1.4]),
        "rot": r.uniform(2.5, 5.0) if not doctor else r.uniform(5.5, 8.0),
        "size_jit": r.uniform(0.03, 0.06) if not doctor else r.uniform(0.09, 0.14),
        "wobble": r.uniform(0.6, 1.4) if not doctor else r.uniform(2.0, 3.2),
        "space": r.uniform(-0.02, 0.10) if not doctor else r.uniform(-0.12, -0.05),
        "join": 0.0 if k % 3 else 0.7,  # a third of the writers join their letters
        "noise": r.uniform(0.02, 0.10),
        "ink": r.uniform(0.05, 0.28),
        "paper": r.uniform(0.92, 0.985),
        "doctor": doctor,
    }


def draw_line(p, text, rng, x0, base, ops):
    pt = p["xh"] / 0.47
    x = x0
    prev_end = None
    for ch in text:
        if ch == " ":
            x += pt * 0.30 * (1.0 + p["space"])
            prev_end = None
            continue
        if ch in "\"'\\":
            continue
        adv = advance(p["font"], ch) * pt * (1.0 + p["space"])
        sz = pt * (1.0 + p["size_jit"] * rng.gauss(0, 1))
        rot = p["rot"] * rng.gauss(0, 1) * 0.5
        dy = p["wobble"] * rng.gauss(0, 1)
        sk = p["skew"] + 1.5 * rng.gauss(0, 1)
        ops.append(
            "-pointsize %.1f -draw \"translate %.1f,%.1f rotate %.2f skewX %.2f text 0,0 '%s'\"" % (sz, x, base + dy, rot, -sk, ch))
        if p["join"] > 0 and ch.isalpha() and rng.random() < p["join"]:
            if prev_end is not None:
                px, py = prev_end
                ops.append("-draw \"stroke-width %.2f line %.1f,%.1f %.1f,%.1f\"" % (max(1.0, p["weight"] + 1.0), px, py, x + 1, base + dy - 0.2 * p["xh"]))
            prev_end = (x + adv * 0.9, base + dy - 0.15 * p["xh"])
        else:
            prev_end = None
        x += adv
    return x


def render(path, p, lines, seed, width=None):
    rng = random.Random(seed)
    pt = p["xh"] / 0.47
    pitch = int(pt * 1.9)
    est = max(sum(advance(p["font"], c) * pt * 1.1 for c in l) for l in lines)
    w = width or int(est + 4 * pt)
    h = int(pitch * len(lines) + pt * 1.2)
    ops = []
    xs = []
    for i, l in enumerate(lines):
        base = pt * 1.15 + i * pitch
        xe = draw_line(p, l, rng, pt * 0.8, base, ops)
        xs.append((0, int(base - pt * 1.0), int(xe + pt * 0.5), int(base + pt * 0.55)))
    args = ["convert", "-size", "%dx%d" % (w, h), "xc:white", "-font", p["font"], "-fill", "black", "-stroke", "black",
            "-strokewidth", "%.2f" % p["weight"]]
    # draw in chunks to keep the command line short
    cmd = " ".join(ops)
    script = ' '.join(args) + " " + cmd
    # ImageMagick tint/ink/paper and scan degradation
    tail = ("-colorspace Gray -level 0,100%%,%.3f -fill gray%d -blur 0x0.7 -attenuate %.3f +noise Gaussian -blur 0x0.4 "
            "-depth 8 %s") % (1.0, 0, p["noise"], path)
    full = script + " " + tail
    with open(path + ".sh", "w") as f:
        f.write(full)
    subprocess.run(["bash", path + ".sh"], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    os.remove(path + ".sh")
    return xs, (w, h)


def wrap(text, n):
    out, cur = [], ""
    for w in text.split(" "):
        if cur and len(cur) + 1 + len(w) > n:
            out.append(cur)
            cur = w
        else:
            cur = (cur + " " + w).strip()
    if cur:
        out.append(cur)
    return out


def main():
    os.makedirs(OUT, exist_ok=True)
    for k in range(10):
        d = os.path.join(OUT, "w%d" % k)
        os.makedirs(d, exist_ok=True)
        p = writer_params(k)
        json.dump(p, open(os.path.join(d, "params.json"), "w"))
        lines = wrap(TRAIN, 34)
        boxes, (w, h) = render(os.path.join(d, "train.pgm"), p, lines, 100 + k)
        with open(os.path.join(d, "train.txt"), "w") as f:
            for (b, l) in zip(boxes, lines):
                f.write("%d %d %d %d %s\n" % (b[0], b[1], b[2], b[3], l))
        for tag, texts, base_seed in (("extra", EXTRA, 200), ("held", HELD, 300)):
            for i, t in enumerate(texts):
                path = os.path.join(d, "%s_%d.pgm" % (tag, i))
                boxes, (w, h) = render(path, p, [t], base_seed + 10 * k + i)
                with open(os.path.join(d, "%s_%d.txt" % (tag, i)), "w") as f:
                    f.write("%s\n" % t)
        print("writer", k, os.path.basename(p["font"]), "xh=%.1f" % p["xh"], "doctor" if p["doctor"] else "")


main()
