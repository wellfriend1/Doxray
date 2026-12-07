// Runs the built WASM in Node (V8, same engine as Chrome): learn a writer from the
// test bed, then time synthesis and edits, and run the signature gate.
//   node wasm_bench.mjs <wasm> <bed dir>
import { readFileSync } from "node:fs";

const [wasmPath, bed] = process.argv.slice(2);
const { instance } = await WebAssembly.instantiate(readFileSync(wasmPath), {});
const x = instance.exports;
const enc = new TextEncoder();
const dec = new TextDecoder();

function pgm(path) {
  const b = readFileSync(path);
  let p = 0;
  const tok = () => {
    while (b[p] <= 32) p++;
    let s = "";
    while (b[p] > 32) s += String.fromCharCode(b[p++]);
    return s;
  };
  tok();
  const w = +tok(), h = +tok();
  tok();
  p++;
  return { width: w, height: h, data: new Uint8Array(b.subarray(p, p + w * h)) };
}
const u32 = (v) => new Uint8Array([v & 255, (v >>> 8) & 255, (v >>> 16) & 255, (v >>> 24) & 255]);
const cat = (parts) => {
  const o = new Uint8Array(parts.reduce((s, a) => s + a.length, 0));
  let p = 0;
  for (const a of parts) { o.set(a, p); p += a.length; }
  return o;
};
const put = (bytes) => { const p = x.hw_alloc(bytes.length); new Uint8Array(x.memory.buffer, p, bytes.length).set(bytes); return p; };
const result = () => new Uint8Array(x.memory.buffer, x.hw_result_ptr(), x.hw_result_len()).slice();

const k = process.env.WRITER ?? "0";
const train = pgm(`${bed}/w${k}/train.pgm`);
const parts = [];
const rows = readFileSync(`${bed}/w${k}/train.txt`, "utf8").trim().split("\n");
parts.push(u32(rows.length));
for (const r of rows) {
  const [x0, y0, x1, y1, ...t] = r.split(" ");
  const [a, b, c, d] = [+x0, Math.max(0, +y0 - 4), +x1, +y1 + 8];
  const w = Math.min(c, train.width) - a, h = Math.min(d, train.height) - b;
  const px = new Uint8Array(w * h);
  for (let yy = 0; yy < h; yy++) for (let xx = 0; xx < w; xx++) px[yy * w + xx] = train.data[(b + yy) * train.width + a + xx];
  const text = enc.encode(t.join(" "));
  parts.push(u32(w), u32(h), u32(text.length), text, px);
}
const buf = cat(parts);
let t0 = performance.now();
let p = put(buf);
const h = x.hw_learn(p, buf.length);
const learnMs = performance.now() - t0;
if (h <= 0) throw new Error(dec.decode(result()));

const text = enc.encode("the nurse will bring your medicine soon");
const tp = put(text);
const times = [];
let w = 0, hh = 0;
for (let i = 0; i < 200; i++) {
  t0 = performance.now();
  x.hw_synth(h, tp, text.length, i + 1, 100, 100, 100, 70);
  times.push(performance.now() - t0);
}
const out = result();
const dv = new DataView(out.buffer, out.byteOffset, out.byteLength);
w = dv.getUint32(0, true); hh = dv.getUint32(4, true);
times.sort((a, b) => a - b);
const q = (f) => times[Math.floor(f * (times.length - 1))];

// Edit timing on the training page.
const page = pgm(`${bed}/w${k}/train.pgm`);
const pagebuf = cat([u32(page.width), u32(page.height), page.data]);
const pp = put(pagebuf);
const word = enc.encode("green");
const wp = put(word);
const etimes = [];
for (let i = 0; i < 20; i++) {
  t0 = performance.now();
  const r = x.hw_edit(h, pp, pagebuf.length, 330, 150, 480, 200, 0, 0, wp, word.length, 5, 0, 70);
  etimes.push(performance.now() - t0);
  if (r < 0) throw new Error(dec.decode(result()));
}
etimes.sort((a, b) => a - b);

// Signature gate.
const ctx = (s) => { const b = enc.encode(s); const pt = put(b); return x.hw_check_context(pt, b.length); };
const gate = { sigField: ctx("Sig\0\0\0"), sigLabel: ctx("\0\0\0Patient signature:"), notes: ctx("Tx\0Widget\0note\0Initial diagnosis"), ink: ctx("\0Ink\0\0") };

console.log(JSON.stringify({
  wasmBytes: readFileSync(wasmPath).length,
  learnMsFor4Lines: +learnMs.toFixed(1),
  synthLine: { chars: text.length, px: `${w}x${hh}`, medianMs: +q(0.5).toFixed(2), p95Ms: +q(0.95).toFixed(2), maxMs: +times[times.length - 1].toFixed(2) },
  editWordOnPage: { pagePx: `${page.width}x${page.height}`, medianMs: +etimes[Math.floor(etimes.length / 2)].toFixed(1), maxMs: +etimes[etimes.length - 1].toFixed(1) },
  signatureGate: gate,
  nodeVersion: process.version,
}, null, 1));
