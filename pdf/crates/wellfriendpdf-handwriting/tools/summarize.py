#!/usr/bin/env python3
"""Aggregates final/*.txt into the numbers the docs quote."""
import json, re, sys

def style(path):
    sl = xh = st = gp = 0.0
    n = 0
    rows = []
    for l in open(path):
        m = re.match(r"w(\d) learn (\d+)ms samples (\d+) conf ([\d.]+) \| slant ([-\d.]+)/([-\d.]+) \| xh ([\d.]+)/([\d.]+) \| stroke/xh ([\d.]+)/([\d.]+) \| gap/xh ([\d.]+)/([\d.]+)", l)
        if m:
            k, lm, ns, cf, s1, s2, x1, x2, t1, t2, g1, g2 = m.groups()
            s1, s2, x1, x2, t1, t2, g1, g2 = map(float, (s1, s2, x1, x2, t1, t2, g1, g2))
            sl += abs(s1 - s2); xh += abs(x1 - x2) / x1; st += abs(t1 - t2) / t1; gp += abs(g1 - g2) / max(g1, 1e-3)
            n += 1
            rows.append((int(k), s1, s2, x1, x2, t1, t2, g1, g2))
    return dict(writers=n, slant_abs_err_deg=round(sl / n, 2), xheight_rel_err_pct=round(100 * xh / n, 1), stroke_rel_err_pct=round(100 * st / n, 1), gap_rel_err_pct=round(100 * gp / n, 1),
                worst_slant_err=round(max(abs(r[1] - r[2]) for r in rows), 1), worst_xh_err_pct=round(100 * max(abs(r[3] - r[4]) / r[3] for r in rows), 1),
                worst_stroke_err_pct=round(100 * max(abs(r[5] - r[6]) / r[5] for r in rows), 1))

for name in sys.argv[1:]:
    t = open(name).read()
    out = {"file": name}
    if "learn" in t:
        out.update(style(name))
    for l in t.splitlines():
        if l.startswith("writer-id") or l.startswith("synth native") or l.startswith("letters from") or "word accuracy" in l or "edit OCR" in l or l.startswith("TOTAL"):
            out.setdefault("lines", []).append(l)
    print(json.dumps(out, indent=1))
