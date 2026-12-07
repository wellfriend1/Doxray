/**
 * TypeScript binding for the wellfriendpdf-handwriting WASM module (plain C
 * ABI, no wasm-bindgen). Copy of this file lives in the Studio as
 * `pdf-studio/handwriting/handwriting-engine.ts`; keep the two identical.
 *
 *   const engine = await HandwritingEngine.load("/wasm/wellfriendpdf_handwriting.wasm");
 *   const writer = engine.learn([{ image: { width, height, data }, text: "the quick brown fox" }]);
 *   const line = writer.synthesize("Hello doctor", { seed: 3 });   // alpha image, composite it yourself
 *   const page2 = writer.edit(page, { x0, y0, x1, y1, shear, pivotY }, "new word");
 *   engine.checkContext({ fieldType: "Sig" });                     // refusal for signatures/initials
 */

export type GrayImage = { width: number; height: number; /** 0 = black, 255 = white, row-major */ data: Uint8Array };
export type LearnLine = { image: GrayImage; text: string };
export type WriterInfo = {
  /** x-height in source pixels */ xh: number;
  /** degrees, positive = leaning right */ slant: number;
  stroke: number;
  /** gray level 0..1 of the ink and the paper */ ink: number;
  paper: number;
  samples: number;
  alignConfidence: number;
  /** real samples per character */ coverage: Record<string, number>;
};
/** `minQualityPct` (default 70): samples cut less cleanly than this are replaced by the generative pen. Higher = more legible, lower = more of the writer's own shapes. */
export type SynthOptions = { seed?: number; sizePct?: number; spacingPct?: number; jitterPct?: number; minQualityPct?: number };
export type SynthResult = {
  width: number;
  height: number;
  /** row of the baseline and the column of the first letter's origin */ baseline: number;
  originX: number;
  xh: number;
  /** characters drawn by the generative pen font (the writer has no sample of them) */ generated: string;
  /** characters that could not be drawn at all */ unsupported: string;
  /** ink coverage 0..255 */ alpha: Uint8Array;
};
/** Rows y0..y1; columns x0..x1 measured on row `pivotY` and sheared by `shear` (tan of the slant) elsewhere. */
export type EditRegion = { x0: number; y0: number; x1: number; y1: number; shear?: number; pivotY?: number };
export type EditResult = {
  width: number;
  height: number;
  targetXh: number;
  /** the new text was shrunk to fit the region */ shrunk: boolean;
  /** new ink reached the region edge and was cut there */ clipped: boolean;
  generated: string;
  unsupported: string;
  pixels: Uint8Array;
};
export type VectorInk = { width: number; baseline: number; penWidth: number; xh: number; /** SVG path data, y down, baseline at `baseline` */ path: string };
export type RegionContext = { fieldType?: string; annotSubtype?: string; purpose?: string; label?: string };
export type Refusal = { code: string; message: string };

export class HandwritingError extends Error {}

type Exports = {
  memory: WebAssembly.Memory;
  hw_alloc(n: number): number;
  hw_free(p: number, n: number): void;
  hw_result_ptr(): number;
  hw_result_len(): number;
  hw_learn(p: number, n: number): number;
  hw_load(p: number, n: number): number;
  hw_save(h: number): number;
  hw_release(h: number): void;
  hw_info(h: number): number;
  hw_low_coverage(h: number, tp: number, tn: number): number;
  hw_synth(h: number, tp: number, tn: number, seed: number, size: number, spacing: number, jitter: number, minq: number): number;
  hw_vector(h: number, tp: number, tn: number, seed: number): number;
  hw_edit(h: number, pp: number, pn: number, x0: number, y0: number, x1: number, y1: number, shear: number, pivot: number, tp: number, tn: number, seed: number, xh: number, minq: number): number;
  hw_check_context(p: number, n: number): number;
};

const enc = new TextEncoder();
const dec = new TextDecoder();

export class HandwritingEngine {
  private constructor(private readonly x: Exports) {}

  static async load(source: string | URL | ArrayBuffer | Uint8Array | Response): Promise<HandwritingEngine> {
    let instance: WebAssembly.Instance;
    if (source instanceof ArrayBuffer || source instanceof Uint8Array) {
      instance = (await WebAssembly.instantiate(source as BufferSource, {})).instance;
    } else {
      const response = source instanceof Response ? source : await fetch(source);
      if (!response.ok) throw new HandwritingError(`The handwriting module could not be loaded (${response.status}).`);
      if (typeof WebAssembly.instantiateStreaming === "function" && response.headers.get("content-type")?.includes("application/wasm")) {
        instance = (await WebAssembly.instantiateStreaming(response, {})).instance;
      } else {
        instance = (await WebAssembly.instantiate(await response.arrayBuffer(), {})).instance;
      }
    }
    return new HandwritingEngine(instance.exports as unknown as Exports);
  }

  private put(bytes: Uint8Array): { p: number; n: number } {
    const p = this.x.hw_alloc(bytes.length);
    new Uint8Array(this.x.memory.buffer, p, bytes.length).set(bytes);
    return { p, n: bytes.length };
  }

  private result(): Uint8Array {
    const p = this.x.hw_result_ptr();
    const n = this.x.hw_result_len();
    return new Uint8Array(this.x.memory.buffer, p, n).slice();
  }

  private call(bytes: Uint8Array[], run: (ptrs: { p: number; n: number }[]) => number): { code: number; out: Uint8Array } {
    const ptrs = bytes.map((b) => this.put(b));
    try {
      const code = run(ptrs);
      return { code, out: this.result() };
    } finally {
      for (const q of ptrs) this.x.hw_free(q.p, q.n);
    }
  }

  private fail(out: Uint8Array): never {
    throw new HandwritingError(dec.decode(out) || "The handwriting module failed.");
  }

  /** Learns a writer from lines of their handwriting and what they say. */
  learn(lines: LearnLine[]): Writer {
    const u32 = (v: number) => new Uint8Array([v & 255, (v >>> 8) & 255, (v >>> 16) & 255, (v >>> 24) & 255]);
    const all: Uint8Array[] = [u32(lines.length)];
    for (const l of lines) {
      const t = enc.encode(l.text);
      all.push(u32(l.image.width), u32(l.image.height), u32(t.length), t, l.image.data);
    }
    const total = all.reduce((s, a) => s + a.length, 0);
    const buf = new Uint8Array(total);
    let o = 0;
    for (const a of all) {
      buf.set(a, o);
      o += a.length;
    }
    const { code, out } = this.call([buf], ([a]) => this.x.hw_learn(a.p, a.n));
    if (code <= 0) this.fail(out);
    return new Writer(this, this.x, code);
  }

  /** Re-opens a writer saved with `Writer.save()`. */
  load(bytes: Uint8Array): Writer {
    const { code, out } = this.call([bytes], ([a]) => this.x.hw_load(a.p, a.n));
    if (code <= 0) this.fail(out);
    return new Writer(this, this.x, code);
  }

  /** Null when handwriting may be created here; a refusal for signatures and initials. */
  checkContext(ctx: RegionContext): Refusal | null {
    const s = [ctx.fieldType, ctx.annotSubtype, ctx.purpose, ctx.label].map((v) => v ?? "").join("\0");
    const { code, out } = this.call([enc.encode(s)], ([a]) => this.x.hw_check_context(a.p, a.n));
    if (code === 0) return null;
    const [c, ...m] = dec.decode(out).split("|");
    return { code: c, message: m.join("|") };
  }

  /** @internal */ _call = this.call.bind(this);
  /** @internal */ _fail = this.fail.bind(this);
}

export class Writer {
  constructor(
    private readonly engine: HandwritingEngine,
    private readonly x: Exports,
    private handle: number,
  ) {}

  private live(): number {
    if (this.handle <= 0) throw new HandwritingError("This writer was released.");
    return this.handle;
  }

  info(): WriterInfo {
    const { code, out } = this.engine._call([], () => this.x.hw_info(this.live()));
    if (code < 0) this.engine._fail(out);
    return JSON.parse(dec.decode(out)) as WriterInfo;
  }

  /** Bytes to store the learned writer (restore with `engine.load`). */
  save(): Uint8Array {
    const { code, out } = this.engine._call([], () => this.x.hw_save(this.live()));
    if (code < 0) this.engine._fail(out);
    return out;
  }

  /** Characters of `text` the writer has no real sample of (they will be drawn by the generative pen). */
  lowCoverage(text: string): string {
    const { code, out } = this.engine._call([enc.encode(text)], ([t]) => this.x.hw_low_coverage(this.live(), t.p, t.n));
    if (code < 0) this.engine._fail(out);
    return dec.decode(out);
  }

  synthesize(text: string, opt: SynthOptions = {}): SynthResult {
    const { code, out } = this.engine._call([enc.encode(text)], ([t]) =>
      this.x.hw_synth(this.live(), t.p, t.n, opt.seed ?? 1, opt.sizePct ?? 100, opt.spacingPct ?? 100, opt.jitterPct ?? 100, opt.minQualityPct ?? 70),
    );
    if (code < 0) this.engine._fail(out);
    const v = new DataView(out.buffer, out.byteOffset, out.byteLength);
    const width = v.getUint32(0, true);
    const height = v.getUint32(4, true);
    const ngen = v.getUint32(20, true);
    const nuns = v.getUint32(24, true);
    const chars: string[] = [];
    for (let i = 0; i < ngen + nuns; i++) chars.push(String.fromCodePoint(v.getUint32(28 + 4 * i, true)));
    const start = 28 + 4 * (ngen + nuns);
    return {
      width,
      height,
      baseline: v.getFloat32(8, true),
      originX: v.getFloat32(12, true),
      xh: v.getFloat32(16, true),
      generated: chars.slice(0, ngen).join(""),
      unsupported: chars.slice(ngen).join(""),
      alpha: out.slice(start, start + width * height),
    };
  }

  /** The writer's generative pen as vector strokes (for vector sources); crisp at any zoom. */
  vector(text: string, seed = 1): VectorInk {
    const { code, out } = this.engine._call([enc.encode(text)], ([t]) => this.x.hw_vector(this.live(), t.p, t.n, seed));
    if (code < 0) this.engine._fail(out);
    const v = new DataView(out.buffer, out.byteOffset, out.byteLength);
    return { width: v.getFloat32(0, true), baseline: v.getFloat32(4, true), penWidth: v.getFloat32(8, true), xh: v.getFloat32(12, true), path: dec.decode(out.slice(16)) };
  }

  edit(page: GrayImage, region: EditRegion, text: string, opt: { seed?: number; xheight?: number; minQualityPct?: number } = {}): EditResult {
    const head = new Uint8Array(8);
    const hv = new DataView(head.buffer);
    hv.setUint32(0, page.width, true);
    hv.setUint32(4, page.height, true);
    const buf = new Uint8Array(8 + page.data.length);
    buf.set(head, 0);
    buf.set(page.data, 8);
    const { code, out } = this.engine._call([buf, enc.encode(text)], ([pg, t]) =>
      this.x.hw_edit(
        this.live(),
        pg.p,
        pg.n,
        region.x0,
        region.y0,
        region.x1,
        region.y1,
        Math.round((region.shear ?? 0) * 1000),
        Math.max(0, Math.round(region.pivotY ?? 0)),
        t.p,
        t.n,
        opt.seed ?? 1,
        Math.round((opt.xheight ?? 0) * 100),
        opt.minQualityPct ?? 70,
      ),
    );
    if (code < 0) this.engine._fail(out);
    const v = new DataView(out.buffer, out.byteOffset, out.byteLength);
    const width = v.getUint32(0, true);
    const height = v.getUint32(4, true);
    const flags = v.getUint32(12, true);
    const ngen = v.getUint32(16, true);
    const nuns = v.getUint32(20, true);
    const chars: string[] = [];
    for (let i = 0; i < ngen + nuns; i++) chars.push(String.fromCodePoint(v.getUint32(24 + 4 * i, true)));
    const start = 24 + 4 * (ngen + nuns);
    return {
      width,
      height,
      targetXh: v.getFloat32(8, true),
      shrunk: (flags & 1) !== 0,
      clipped: (flags & 2) !== 0,
      generated: chars.slice(0, ngen).join(""),
      unsupported: chars.slice(ngen).join(""),
      pixels: out.slice(start, start + width * height),
    };
  }

  release() {
    if (this.handle > 0) this.x.hw_release(this.handle);
    this.handle = 0;
  }
}
