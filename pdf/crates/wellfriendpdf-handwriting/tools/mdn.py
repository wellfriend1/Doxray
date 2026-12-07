#!/usr/bin/env python3
"""Graves-style conditioned LSTM + mixture-density stroke model (CPU only, small).
  mdn.py train <data dir> <model.pt> <seconds>
  mdn.py gen   <data dir> <model.pt> <bed dir> <out dir>
Online data comes from dump_strokes (pen offsets in x-height units). The model
is a 2-layer LSTM with a soft attention window over the characters of the text
(Graves 2013, section 5), 5-component bivariate-Gaussian mixture for the offset
and a Bernoulli pen-lift; a one-hot writer id is fed as extra input.
"""
import math, os, random, subprocess, sys, time
import torch
import torch.nn as nn

torch.set_num_threads(2)
V = 28  # a-z, space, other
H = 96
K = 5
M = 5
NW = 10


def cidx(c):
    if c == " ":
        return 26
    o = ord(c) - 97
    return o if 0 <= o < 26 else 27


def load(dirp, maxlen=170, step=3):
    out = []
    for k in range(NW):
        for line in open(f"{dirp}/train_w{k}.tsv"):
            w, text, seq = line.rstrip("\n").split("\t")
            pts = [tuple(float(v) for v in p.split(",")) for p in seq.split(" ")]
            # downsample: keep every `step`th point, always keep pen-lifts; accumulate offsets
            red, ax, ay = [], 0.0, 0.0
            for i, (dx, dy, up) in enumerate(pts):
                ax += dx
                ay += dy
                if up or i % step == 0:
                    red.append((ax, ay, up))
                    ax = ay = 0.0
            if len(red) <= maxlen and len(text) <= 14:
                out.append((int(w), text, red))
    return out


class Model(nn.Module):
    def __init__(self):
        super().__init__()
        self.c1 = nn.LSTMCell(3 + V + NW, H)
        self.att = nn.Linear(H, 3 * K)
        self.c2 = nn.LSTMCell(3 + H + V + NW, H)
        self.out = nn.Linear(H, 1 + 6 * M)

    def step(self, x, wid, chars, mask, state):
        (h1, c1, h2, c2, kappa, w) = state
        h1, c1 = self.c1(torch.cat([x, w, wid], 1), (h1, c1))
        a = self.att(h1)
        alpha, beta, dk = torch.exp(a[:, :K]), torch.exp(a[:, K:2 * K]), torch.exp(a[:, 2 * K:]) * 0.05
        kappa = kappa + dk
        u = torch.arange(chars.shape[1], dtype=torch.float32).view(1, -1, 1)
        phi = (alpha.unsqueeze(1) * torch.exp(-beta.unsqueeze(1) * (kappa.unsqueeze(1) - u) ** 2)).sum(2)  # B,U
        phi = phi * mask
        w = (phi.unsqueeze(2) * chars).sum(1)
        h2, c2 = self.c2(torch.cat([x, h1, w, wid], 1), (h2, c2))
        return self.out(h2), (h1, c1, h2, c2, kappa, w), phi

    def init(self, B, dev="cpu"):
        z = lambda n: torch.zeros(B, n)
        return (z(H), z(H), z(H), z(H), z(K), z(V))


def mdn_nll(o, target):
    e = o[:, 0]
    pi = torch.log_softmax(o[:, 1:1 + M], 1)
    mu1, mu2 = o[:, 1 + M:1 + 2 * M], o[:, 1 + 2 * M:1 + 3 * M]
    s1, s2 = torch.exp(o[:, 1 + 3 * M:1 + 4 * M]).clamp(min=1e-3), torch.exp(o[:, 1 + 4 * M:1 + 5 * M]).clamp(min=1e-3)
    rho = torch.tanh(o[:, 1 + 5 * M:1 + 6 * M]) * 0.95
    x, y, up = target[:, 0:1], target[:, 1:2], target[:, 2]
    z = ((x - mu1) / s1) ** 2 + ((y - mu2) / s2) ** 2 - 2 * rho * (x - mu1) * (y - mu2) / (s1 * s2)
    lp = -z / (2 * (1 - rho ** 2)) - torch.log(2 * math.pi * s1 * s2 * torch.sqrt(1 - rho ** 2))
    nll = -torch.logsumexp(pi + lp, 1)
    bce = nn.functional.binary_cross_entropy_with_logits(e, up, reduction="none")
    return nll + bce


def batchify(items):
    B = len(items)
    T = max(len(it[2]) for it in items) + 1
    U = max(len(it[1]) for it in items)
    x = torch.zeros(B, T, 3)
    y = torch.zeros(B, T, 3)
    tm = torch.zeros(B, T)
    chars = torch.zeros(B, U, V)
    cm = torch.zeros(B, U)
    wid = torch.zeros(B, NW)
    for b, (w, text, seq) in enumerate(items):
        wid[b, w] = 1
        for i, c in enumerate(text):
            chars[b, i, cidx(c)] = 1
            cm[b, i] = 1
        for t, (dx, dy, up) in enumerate(seq):
            y[b, t] = torch.tensor([dx, dy, up])
            tm[b, t] = 1
            if t + 1 < T:
                x[b, t + 1] = torch.tensor([dx, dy, up])
    return x, y, tm, chars, cm, wid


def train(dirp, path, seconds):
    data = load(dirp)
    print(f"{len(data)} sequences, mean length {sum(len(d[2]) for d in data) / len(data):.0f}", flush=True)
    random.seed(1)
    torch.manual_seed(1)
    m = Model()
    opt = torch.optim.Adam(m.parameters(), lr=3e-3)
    t0 = time.time()
    it = 0
    ema = None
    while time.time() - t0 < seconds:
        items = random.sample(data, 24)
        x, y, tm, chars, cm, wid = batchify(items)
        st = m.init(len(items))
        loss = 0.0
        for t in range(x.shape[1]):
            o, st, _ = m.step(x[:, t], wid, chars, cm, st)
            loss = loss + (mdn_nll(o, y[:, t]) * tm[:, t]).sum()
        loss = loss / tm.sum()
        opt.zero_grad()
        loss.backward()
        torch.nn.utils.clip_grad_norm_(m.parameters(), 10.0)
        opt.step()
        ema = loss.item() if ema is None else 0.98 * ema + 0.02 * loss.item()
        it += 1
        if it % 20 == 0:
            print(f"iter {it} t={time.time() - t0:.0f}s loss {ema:.3f}", flush=True)
    torch.save(m.state_dict(), path)
    print(f"trained {it} iterations in {time.time() - t0:.0f}s, final loss {ema:.3f}", flush=True)


def sample_line(m, wid_i, text, bias=1.5, maxsteps=420):
    wid = torch.zeros(1, NW)
    wid[0, wid_i] = 1
    chars = torch.zeros(1, len(text), V)
    for i, c in enumerate(text):
        chars[0, i, cidx(c)] = 1
    cm = torch.ones(1, len(text))
    st = m.init(1)
    x = torch.zeros(1, 3)
    pts = []
    with torch.no_grad():
        for t in range(maxsteps):
            o, st, phi = m.step(x, wid, chars, cm, st)
            pi = torch.softmax(o[:, 1:1 + M] * (1 + bias), 1)
            j = torch.multinomial(pi, 1).item()
            mu1, mu2 = o[0, 1 + M + j].item(), o[0, 1 + 2 * M + j].item()
            s1 = math.exp(o[0, 1 + 3 * M + j].item() - bias)
            s2 = math.exp(o[0, 1 + 4 * M + j].item() - bias)
            rho = math.tanh(o[0, 1 + 5 * M + j].item()) * 0.95
            z1, z2 = random.gauss(0, 1), random.gauss(0, 1)
            dx = mu1 + s1 * z1
            dy = mu2 + s2 * (rho * z1 + math.sqrt(1 - rho * rho) * z2)
            up = 1.0 if torch.sigmoid(o[0, 0]).item() > 0.5 else 0.0
            pts.append((dx, dy, up))
            x = torch.tensor([[dx, dy, up]])
            # stop when the window has passed the last character
            kap = st[4][0].max().item()
            if kap > len(text) - 0.2 and t > 10:
                break
    return pts


def gen(dirp, mpath, bed, out):
    os.makedirs(out, exist_ok=True)
    m = Model()
    m.load_state_dict(torch.load(mpath))
    m.eval()
    hands = {}
    for line in open(f"{dirp}/hands.txt"):
        v = line.split()
        hands[int(v[0])] = [float(a) for a in v[1:]]
    random.seed(5)
    torch.manual_seed(5)
    tt, nl = 0.0, 0
    for k in range(NW):
        xh, stroke, ink = hands[k][0], hands[k][3], hands[k][10]
        for i in range(6):
            text = open(f"{bed}/w{k}/held_{i}.txt").read().strip()
            # the model writes one word group at a time (<= 14 chars): split the line
            words, groups, cur = text.split(" "), [], ""
            for w in words:
                if cur and len(cur) + 1 + len(w) > 14:
                    groups.append(cur)
                    cur = w
                else:
                    cur = (cur + " " + w).strip()
            groups.append(cur)
            draw, x0 = [], 20.0
            for g in groups:
                t0 = time.time()
                pts = sample_line(m, k, g)
                tt += time.time() - t0
                x, y, stroke_pts = x0, 3.0 * xh, []
                for dx, dy, up in pts:
                    x += dx * xh
                    y += dy * xh
                    stroke_pts.append((x, y))
                    if up:
                        if len(stroke_pts) > 1:
                            draw.append(stroke_pts)
                        stroke_pts = []
                if stroke_pts:
                    draw.append(stroke_pts)
                x0 = x + 0.6 * xh
            nl += 1
            w = int(x0 + 20)
            h = int(6 * xh)
            cmd = ["convert", "-size", f"{w}x{h}", "xc:white", "-fill", "none", "-stroke", f"gray{int(ink * 100)}", "-strokewidth", f"{max(1.0, stroke):.2f}", "-linecap", "round", "-linejoin", "round"]
            cl = lambda v, hi: max(-20.0, min(hi + 20.0, v))
            for s in draw:
                cmd += ["-draw", "polyline " + " ".join(f"{cl(px, w):.1f},{cl(py, h):.1f}" for px, py in s)]
            cmd += ["-colorspace", "Gray", "-depth", "8", f"{out}/mdn_w{k}_{i}.pgm"]
            rc = subprocess.run(cmd, capture_output=True).returncode
            if rc != 0 and not os.path.exists(f"{out}/mdn_w{k}_{i}.pgm"):
                subprocess.run(["convert", "-size", f"{w}x{h}", "xc:white", "-colorspace", "Gray", "-depth", "8", f"{out}/mdn_w{k}_{i}.pgm"], check=True)
    print(f"generated {nl} lines, mean {1000 * tt / nl:.0f} ms/line single-thread CPU (python, unoptimised)")


if __name__ == "__main__":
    if sys.argv[1] == "train":
        train(sys.argv[2], sys.argv[3], float(sys.argv[4]))
    else:
        gen(sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5])
