/**
 * Main-thread handle on the PDF editor engine worker
 * (`public/editor-engine/pdf-editor-worker.js`, the WellPDF SDK compiled to
 * WebAssembly). Every call is one message; rendering returns ImageBitmaps.
 */
import type {
  EditorOperation,
  EngineError,
  OperationReport,
  PageAnnotations,
  PageInfo,
  PageObjects,
  PageRegions,
  PageTextLayout,
  Rgb,
  SignatureFieldWidget,
} from "@/components/document-editor/pdf-studio/pdf-studio-types";

/**
 * Content version of `public/editor-engine` (next.config.ts). Versioned engine
 * URLs are cached as immutable in production, so the 26 MB WebAssembly is
 * downloaded once per release (QF-2601).
 */
export const ENGINE_VERSION = process.env.NEXT_PUBLIC_EDITOR_ENGINE_VERSION || "unversioned";
export const ENGINE_WORKER_URL = `/editor-engine/pdf-editor-worker.js?v=${ENGINE_VERSION}`;
export const ENGINE_WASM_URL = `/editor-engine/wellfriendpdf_editor_wasm_bg.wasm?v=${ENGINE_VERSION}`;

let compiledEngine: Promise<WebAssembly.Module | null> | null = null;

/**
 * Download and compile the engine once per page (streaming, so it compiles
 * while it downloads, and the browser keeps the compiled code with its HTTP
 * cache). Every worker the page starts, including the fresh workers of a
 * windowed document, instantiates this module and never fetches or compiles
 * it again (QF-2601). Resolves `null` when this browser cannot compile it
 * here; the worker then loads the engine itself.
 */
export function preloadPdfEngine(): Promise<WebAssembly.Module | null> {
  if (compiledEngine) return compiledEngine;
  compiledEngine = (async () => {
    if (typeof WebAssembly === "undefined") return null;
    try {
      if (typeof WebAssembly.compileStreaming === "function") {
        return await WebAssembly.compileStreaming(fetch(ENGINE_WASM_URL, { credentials: "same-origin" }));
      }
    } catch {
      // A server without the application/wasm type: compile from the bytes.
    }
    try {
      const response = await fetch(ENGINE_WASM_URL, { credentials: "same-origin" });
      return response.ok ? await WebAssembly.compile(await response.arrayBuffer()) : null;
    } catch {
      return null;
    }
  })();
  return compiledEngine;
}

type Pending = { resolve: (value: unknown) => void; reject: (error: EngineError) => void; background?: boolean };

/**
 * QF-9040: how a call is scheduled. `foreground` (the default) goes to the worker at once: what the person is
 * waiting for (a page render, an edit, the map the current tool needs). `background` waits until the worker has
 * nothing in the foreground and no other background call: maps read ahead of a first click, thumbnails. One
 * background call at most is ever ahead of an edit, so reading ahead never delays what the person does.
 */
export type EnginePriority = { background?: boolean };
/** A background call starts once the foreground has been quiet this long. */
export const BACKGROUND_QUIET_MS = 40;

export class PdfEngineError extends Error {
  readonly code: string;
  readonly operation?: number;
  readonly details?: Record<string, unknown>;
  constructor(error: EngineError) {
    super(error.message);
    this.code = error.code;
    this.operation = error.operation;
    this.details = error.details;
  }
}

/**
 * WebAssembly memory only grows. A windowed (large) document moves into a
 * fresh worker once the engine passes this size, carrying its edited pages
 * and history, so scrolling through hundreds of heavy pages stays bounded.
 * The engine is the largest part of the editor's memory: 96 MB keeps the
 * whole browser near 230 MB private memory on a 507 MB book, and the move is
 * cheap because the fresh worker boots from the page's compiled module
 * (QF-2600, QF-2601).
 */
export const WINDOWED_WASM_BUDGET = 96 * 1024 * 1024;

export class PdfEngineClient {
  private worker: Worker;
  private next = 1;
  private pending = new Map<number, Pending>();
  private windowed = false;
  private memory = 0;
  private recycling: Promise<void> | null = null;
  /** Background calls waiting for a quiet worker (QF-9040). */
  private waiting: Array<() => void> = [];
  /** Page renders waiting for their turn, and whether one is with the worker (QF-9040). */
  private renders: Array<{ start: () => void }> = [];
  private rendering = false;
  private pumpTimer: ReturnType<typeof setTimeout> | null = null;
  /** How many times the windowed engine moved into a fresh worker. */
  recycles = 0;

  constructor() {
    this.worker = this.spawn();
  }

  private spawn() {
    const worker = new Worker(ENGINE_WORKER_URL, { type: "module", name: "wellfriend-pdf-editor" });
    // The worker waits for this first message: the page's compiled engine.
    void preloadPdfEngine().then((module) => {
      try {
        worker.postMessage({ id: 0, method: "boot", params: { module } });
      } catch {
        worker.postMessage({ id: 0, method: "boot", params: { module: null } });
      }
    });
    worker.onmessage = (event: MessageEvent<{ id: number; result?: unknown; error?: EngineError; memory?: number }>) => {
      const { id, result, error, memory } = event.data;
      if (typeof memory === "number") this.memory = memory;
      const pending = this.pending.get(id);
      if (!pending) return;
      this.pending.delete(id);
      if (error) pending.reject(error);
      else pending.resolve(result);
      if (this.windowed && !this.recycling && this.pending.size === 0 && this.memory > WINDOWED_WASM_BUDGET) void this.recycle();
      this.schedulePump();
    };
    worker.onerror = (event) => {
      const error = { code: "EDITOR_ENGINE_UNAVAILABLE", message: event.message || "The editor could not start. Reload the page." };
      for (const pending of this.pending.values()) pending.reject(error);
      this.pending.clear();
    };
    return worker;
  }

  private post<T>(method: string, params?: Record<string, unknown>, transfer: Transferable[] = [], background = false): Promise<T> {
    const id = this.next++;
    return new Promise<T>((resolve, reject) => {
      this.pending.set(id, {
        resolve: resolve as (value: unknown) => void,
        reject: (error) => reject(new PdfEngineError(error)),
        background,
      });
      this.worker.postMessage({ id, method, params }, transfer);
    });
  }

  private async call<T>(method: string, params?: Record<string, unknown>, transfer: Transferable[] = [], priority: EnginePriority = {}): Promise<T> {
    while (this.recycling) await this.recycling;
    if (!priority.background) return this.post<T>(method, params, transfer);
    return new Promise<T>((resolve, reject) => {
      this.waiting.push(() => {
        this.post<T>(method, params, transfer, true).then(resolve, reject);
      });
      this.schedulePump();
    });
  }

  /** Start the next background call once the worker has been quiet for a moment. */
  private schedulePump() {
    if (!this.waiting.length || this.pumpTimer !== null) return;
    this.pumpTimer = setTimeout(() => {
      this.pumpTimer = null;
      if (this.recycling) {
        void this.recycling.then(() => this.schedulePump());
        return;
      }
      for (const pending of this.pending.values()) if (pending) return;
      this.waiting.shift()?.();
    }, BACKGROUND_QUIET_MS);
  }

  /** Move the windowed document into a fresh worker (new WebAssembly memory). */
  private recycle() {
    this.recycling = (async () => {
      try {
        const state = await this.post<Record<string, unknown>>("exportWindowed");
        this.worker.terminate();
        this.worker = this.spawn();
        this.memory = 0;
        await this.post("importWindowed", { ...state });
        this.recycles += 1;
      } catch {
        // The old worker keeps serving if the move fails.
      }
    })().finally(() => {
      this.recycling = null;
    });
    return this.recycling;
  }

  open(bytes: ArrayBuffer) {
    return this.call<{ pageCount: number; pageSizes: [number, number][] }>("open", { bytes }, [bytes]);
  }

  /**
   * Open a large document as page windows: the worker fetches each page it
   * needs from `pageUrl` (`{page}` is replaced) and never holds the file.
   */
  openWindowed(pageUrl: string, pageCount: number, pageSizes: [number, number][]) {
    this.windowed = true;
    return this.call<{ pageCount: number; pageSizes: [number, number][]; windowed: true }>("openWindowed", { pageUrl, pageCount, pageSizes });
  }

  pageSizes() {
    return this.call<[number, number][]>("pageSizes");
  }

  /** A new PDF of the listed pages (whole-document mode). */
  extractPages(pages: number[]) {
    return this.call<Uint8Array>("extractPages", { pages });
  }

  /** The current one-page PDF of displayed page `page` (windowed mode). */
  windowPdf(page: number) {
    return this.call<Uint8Array>("windowPdf", { page });
  }

  /** Bytes the worker holds for the document and the WebAssembly memory size. */
  async footprint() {
    const value = await this.call<{ liveWindows: number; heldBytes: number; wasmBytes: number; historyBytes?: number; historySteps?: number }>("footprint");
    return { ...value, recycles: this.recycles };
  }

  pageInfo(page: number) {
    return this.call<PageInfo>("pageInfo", { page });
  }

  /**
   * QF-9040: page renders go to the worker one at a time, in the order asked, and a render whose page left the
   * screen before its turn (`signal` aborted: a page passed during a scroll, a zoom step superseded) is dropped,
   * so the page the person stops on renders next instead of after every page on the way.
   */
  render(page: number, dpi: number, options?: boolean | (EnginePriority & { signal?: AbortSignal; transparent?: boolean })) {
    // QF-9089: `transparent` keeps the page background transparent where the engine supports it.
    const priority = typeof options === "boolean" ? { transparent: options } : options;
    const params = { page, dpi, ...(priority?.transparent ? { transparent: true } : {}) };
    type Rendered = { bitmap: ImageBitmap; width: number; height: number };
    if (priority?.background) return this.call<Rendered>("render", params, [], priority);
    return new Promise<Rendered>((resolve, reject) => {
      const signal = priority?.signal;
      const entry = {
        start: () => {
          this.call<Rendered>("render", params)
            .then(resolve, reject)
            .finally(() => {
              this.rendering = false;
              this.nextRender();
            });
        },
      };
      if (signal?.aborted) {
        reject(new PdfEngineError({ code: "EDITOR_RENDER_CANCELLED", message: "The page left the screen." }));
        return;
      }
      signal?.addEventListener(
        "abort",
        () => {
          const index = this.renders.indexOf(entry);
          if (index < 0) return;
          this.renders.splice(index, 1);
          reject(new PdfEngineError({ code: "EDITOR_RENDER_CANCELLED", message: "The page left the screen." }));
        },
        { once: true },
      );
      this.renders.push(entry);
      this.nextRender();
    });
  }

  private nextRender() {
    if (this.rendering) return;
    const next = this.renders.shift();
    if (!next) return;
    this.rendering = true;
    next.start();
  }

  textLayout(page: number, priority?: EnginePriority) {
    return this.call<PageTextLayout>("textLayout", { page }, [], priority);
  }

  /** QF-9080: the regions found on the rendered page (text lines, blocks, pictures) and whether it is a scan. */
  pageRegions(page: number, dpi?: number) {
    return this.call<PageRegions>("pageRegions", { page, ...(dpi ? { dpi } : {}) });
  }

  /** QF-9082: an image file as a one-page document of its pixel size (1 px = 1 pt); no document needs to be open. */
  imageDocument(bytes: ArrayBuffer, mimeType: string) {
    return this.call<Uint8Array>("imageDocument", { bytes, mimeType }, [bytes]);
  }

  /** QF-9080: which newer engine calls this build has. */
  capabilities() {
    return this.call<{ pageRegions: boolean; imageDocument: boolean }>("capabilities");
  }

  pageObjects(page: number, priority?: EnginePriority) {
    return this.call<PageObjects>("pageObjects", { page }, [], priority);
  }

  /** QF-9042: the page's annotations as objects (highlights, ink, notes, stamps, links, signatures). */
  pageAnnotations(page: number, priority?: EnginePriority) {
    return this.call<PageAnnotations>("pageAnnotations", { page }, [], priority);
  }

  registerFont(id: string, bytes: ArrayBuffer, priority?: EnginePriority) {
    return this.call<boolean>("registerFont", { id, bytes }, [bytes], priority);
  }

  hasFont(id: string) {
    return this.call<boolean>("hasFont", { id });
  }

  apply(operation: EditorOperation, allowSignatureInvalidation = false) {
    return this.call<{ report: OperationReport; step: number; pageCount: number }>("apply", { operation, allowSignatureInvalidation });
  }

  goTo(step: number, operations: EditorOperation[]) {
    return this.call<{ step: number; pageCount: number }>("goTo", { step, operations });
  }

  bytes() {
    return this.call<Uint8Array>("bytes");
  }

  /** QF-9124: the engine's offline signature reports (snake_case `SignatureReport` JSON) of the opened or current PDF. */
  verifySignatures(which: "original" | "current" = "original") {
    return this.call<unknown[]>("verifySignatures", { which, now: Date.now() });
  }

  /** QF-9121: every signature field drawn on the pages, signed or empty. */
  signatureFields() {
    return this.call<SignatureFieldWidget[]>("signatureFields");
  }

  /** QF-9126: the opened version's first `end` bytes: the revision a signature covers. */
  revisionBytes(end: number) {
    return this.call<Uint8Array>("revisionBytes", { end });
  }

  terminate() {
    this.waiting = [];
    if (this.pumpTimer !== null) clearTimeout(this.pumpTimer);
    this.worker.terminate();
    for (const pending of this.pending.values()) pending.reject({ code: "EDITOR_CLOSED", message: "The editor closed." });
    this.pending.clear();
  }
}

/** Apply `[a, b, c, d, e, f]` to a point. */
export function transformPoint(m: readonly number[], x: number, y: number): [number, number] {
  return [m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]];
}

/** Inverse of an affine `[a, b, c, d, e, f]`. */
export function invertTransform(m: readonly number[]): [number, number, number, number, number, number] {
  const det = m[0] * m[3] - m[1] * m[2] || 1;
  const a = m[3] / det;
  const b = -m[1] / det;
  const c = -m[2] / det;
  const d = m[0] / det;
  return [a, b, c, d, -(a * m[4] + c * m[5]), -(b * m[4] + d * m[5])];
}

/** A user-space box `[x0, y0, x1, y1]` as a CSS rectangle at `scale` (CSS px per 72-dpi px). */
export function boxToCss(transform72: readonly number[], box: readonly number[], scale: number) {
  const corners = [
    transformPoint(transform72, box[0], box[1]),
    transformPoint(transform72, box[2], box[1]),
    transformPoint(transform72, box[0], box[3]),
    transformPoint(transform72, box[2], box[3]),
  ];
  const xs = corners.map((p) => p[0]);
  const ys = corners.map((p) => p[1]);
  const left = Math.min(...xs) * scale;
  const top = Math.min(...ys) * scale;
  return { left, top, width: Math.max(...xs) * scale - left, height: Math.max(...ys) * scale - top };
}

/** A CSS point on the page to user space. */
export function cssToUser(transform72: readonly number[], x: number, y: number, scale: number): [number, number] {
  return transformPoint(invertTransform(transform72), x / scale, y / scale);
}

/** A paint as CSS: RGB directly, CMYK and spot through their (tinted) CMYK alternate. */
export function paintToCss(paint: Rgb): string {
  if ("r" in paint) return `rgb(${Math.round(paint.r * 255)} ${Math.round(paint.g * 255)} ${Math.round(paint.b * 255)})`;
  const tint = "spot" in paint ? paint.tint : 1;
  const channel = (value: number) => Math.round(255 * (1 - Math.min(1, value * tint)) * (1 - Math.min(1, paint.k * tint)));
  return `rgb(${channel(paint.c)} ${channel(paint.m)} ${channel(paint.y)})`;
}

export function hexToRgb(hex: string) {
  const value = /^#?([0-9a-f]{6})$/i.exec(hex.trim())?.[1] ?? "000000";
  return {
    r: Math.round((parseInt(value.slice(0, 2), 16) / 255) * 1000) / 1000,
    g: Math.round((parseInt(value.slice(2, 4), 16) / 255) * 1000) / 1000,
    b: Math.round((parseInt(value.slice(4, 6), 16) / 255) * 1000) / 1000,
  };
}

export function rgbToHex(color: { r: number; g: number; b: number } | { red: number; green: number; blue: number } | null | undefined) {
  if (!color) return "#000000";
  const [r, g, b] = "r" in color ? [color.r, color.g, color.b] : [color.red, color.green, color.blue];
  return `#${[r, g, b].map((v) => Math.round(Math.max(0, Math.min(1, v)) * 255).toString(16).padStart(2, "0")).join("")}`;
}

export async function fileToImageData(file: File, jpegOnly: boolean): Promise<{ mimeType: "image/jpeg" | "image/png"; base64: string; width: number; height: number }> {
  const bitmap = await createImageBitmap(file);
  const { width, height } = bitmap;
  let blob: Blob = file;
  let mimeType: "image/jpeg" | "image/png" = file.type === "image/png" ? "image/png" : "image/jpeg";
  if (jpegOnly ? file.type !== "image/jpeg" : file.type !== "image/jpeg" && file.type !== "image/png") {
    // Re-encode other formats in the browser: WebP, GIF and the like become
    // PNG (keeping transparency) unless JPEG is required.
    const canvas = new OffscreenCanvas(width, height);
    const context = canvas.getContext("2d");
    if (!context) throw new Error("This browser cannot convert the image.");
    if (jpegOnly) {
      context.fillStyle = "#ffffff";
      context.fillRect(0, 0, width, height);
    }
    context.drawImage(bitmap, 0, 0);
    mimeType = jpegOnly ? "image/jpeg" : "image/png";
    blob = await canvas.convertToBlob(jpegOnly ? { type: "image/jpeg", quality: 0.92 } : { type: "image/png" });
  }
  bitmap.close();
  const buffer = new Uint8Array(await blob.arrayBuffer());
  let binary = "";
  for (let index = 0; index < buffer.length; index += 0x8000) {
    binary += String.fromCharCode(...buffer.subarray(index, index + 0x8000));
  }
  return { mimeType, base64: btoa(binary), width, height };
}
