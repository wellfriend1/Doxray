// Wellfriend PDF editor engine worker.
//
// Runs the WellPDF SDK editor build (WebAssembly, `wellfriendpdf-editor-wasm`)
// off the main thread: page rendering, text and object maps, and operation
// previews. The page talks to it with `{id, method, params}` messages and gets
// `{id, result}` or `{id, error}` back. Rendered pages are transferred as
// ImageBitmaps.
//
// Undo and redo use object-level deltas (`wellfriendpdf_editor::delta`): for
// every applied operation the engine lists the PDF objects it changed with
// their definitions before and after, so a history step holds what changed,
// not the document, and undo/redo set those objects back (exact: the object
// graph, the trailer and the next object number are restored).
//
// Two modes:
// - whole document (`open`): one session holds the PDF; the opened version
//   is step 0 and every later step is a delta.
// - page windows (`openWindowed`, large documents): the worker never holds
//   the whole file. Each visible page is fetched from the server as a
//   one-page window and opened in its own small session; at most
//   MAX_LIVE_WINDOWS sessions stay in WebAssembly memory (least recently
//   used are freed). An edit runs on its page's window and the history step
//   keeps that window's delta, so undo restores one page, never the
//   document. Page structure (delete, move, insert) changes only the
//   worker's page map (displayed page -> source page or inserted page);
//   inserted pages get windows built here.
//
// Fallback: when the engine cannot read one side of an edit as an object
// graph it returns no delta; that step keeps the document (or window) bytes
// after it, as before, within the same memory budget, and steps whose data
// was trimmed are rebuilt by replaying the operation list.
import init, { PdfEditorSession, applyObjectDelta, blankWindow, insertedWindows } from "./wellfriendpdf_editor_wasm.js";
// QF-9124: optional exports read through the namespace, so an engine build without them still loads.
// QF-9080/QF-9082: newer engine exports (`imageDocument`) are read from the module namespace, so an engine build
// without them still loads and the page falls back.
import * as engineExports from "./wellfriendpdf_editor_wasm.js";

/** QF-9080: a JSON answer of the engine, whether the build returns a string or a value. */
function parsed(value) {
  return typeof value === "string" ? parse(value) : value;
}

/** QF-9080: the engine's regions of one page (`session.pageRegions`). */
function regionsOf(target, page, dpi) {
  if (typeof target.pageRegions !== "function") throw structured("EDITOR_ENGINE_OUTDATED", "This engine build cannot find regions on a page.");
  return parsed(dpi ? target.pageRegions(page, dpi) : target.pageRegions(page));
}

/** QF-9082: an image file as a one-page document (1 px = 1 pt), no session needed. */
function imageDocumentOf({ bytes, mimeType }) {
  if (typeof engineExports.imageDocument !== "function") throw structured("EDITOR_ENGINE_OUTDATED", "This engine build cannot open images.");
  const pdf = engineExports.imageDocument(new Uint8Array(bytes), String(mimeType || ""));
  return { transfer: [pdf.buffer], value: pdf };
}

function capabilitiesOf() {
  return {
    pageRegions: typeof PdfEditorSession.prototype.pageRegions === "function",
    imageDocument: typeof engineExports.imageDocument === "function",
  };
}

let ready = null;
let session = null;
/** The opened version (history step 0). */
let original = null;
/**
 * One entry per applied operation: `{delta}` (objects before and after),
 * `{after}` (the document after it, when no delta could be computed) or `{}`
 * (trimmed: rebuilt by replaying the operation).
 */
let steps = [];
let position = 0;
const MAX_HISTORY_BYTES = 768 * 1024 * 1024;

/** Page-window state of a large document, or null. */
let windowed = null;
/**
 * Live window sessions (and cached source windows). Each live session keeps
 * its parsed page; four cover the pages on screen and their neighbours
 * (QF-2600).
 */
const MAX_LIVE_WINDOWS = 4;
/** Fonts registered by the page, replayed into every new window session. */
const fonts = new Map();

function stepBytes(step) {
  return (step.delta ? step.delta.byteLength : 0) + (step.after ? step.after.byteLength : 0) + (step.before ? step.before.byteLength : 0);
}

function historyBytes() {
  return (original ? original.byteLength : 0) + steps.reduce((total, step) => total + stepBytes(step), 0);
}

/** Keep the opened version and the newest steps within the budget. */
function trimHistory() {
  for (let index = 0; index < position - 1 && historyBytes() > MAX_HISTORY_BYTES; index += 1) {
    steps[index] = {};
  }
}

/** The history entry of an operation `target` just applied. */
function takeStep(target) {
  const delta = target.takeDelta();
  return delta ? { delta } : { after: target.bytes() };
}

function parse(text) {
  return JSON.parse(text);
}

function errorPayload(error) {
  const text = typeof error === "string" ? error : error && error.message ? error.message : String(error);
  try {
    const parsed = JSON.parse(text);
    if (parsed && typeof parsed === "object" && parsed.code) return parsed;
  } catch {
    // Not a structured editor error.
  }
  return { code: "EDITOR_ENGINE_ERROR", message: text };
}

function structured(code, message) {
  return new Error(JSON.stringify({ code, message }));
}

// ---- page windows ----

/** The page an operation targets (0 when it names none). A batch (QF-9044) targets the page all its operations name. */
function pageOf(operation) {
  if (operation.op === "batch") {
    const pages = new Set((operation.operations || []).map(pageOf));
    return pages.size === 1 ? [...pages][0] : 0;
  }
  if (typeof operation.page === "number") return operation.page;
  if (operation.selector && typeof operation.selector.pageNumber === "number") return operation.selector.pageNumber;
  return 0;
}

/** The operation as its one-page window sees it (page 1). */
function toWindow(operation) {
  const copy = JSON.parse(JSON.stringify(operation));
  const local = (item) => {
    if (typeof item.page === "number") item.page = 1;
    if (item.selector && typeof item.selector.pageNumber === "number") item.selector.pageNumber = 1;
    if (item.op === "batch") for (const inner of item.operations || []) local(inner);
  };
  local(copy);
  return copy;
}

const STRUCTURE = new Set(["deletePage", "movePage", "insertBlankPage", "insertPages"]);

/**
 * A displayed page is a slot: `{source: n}` (page n of the opened version,
 * fetched from the server) or `{insert: k}` (the k-th page this session
 * inserted, whose window the engine built here, as the server builds it on
 * save). `windowed.slots` maps displayed page numbers to slots.
 */
function keyOf(slot) {
  return slot.insert !== undefined ? `i${slot.insert}` : `s${slot.source}`;
}

/** The slot a window key names (`s{n}` or `i{k}`). */
function slotOfKey(key) {
  const n = Number(key.slice(1));
  return key[0] === "i" ? { insert: n } : { source: n };
}

function slotAt(page) {
  const slot = Number.isInteger(page) && page >= 1 ? windowed.slots[page - 1] : undefined;
  if (!slot) throw structured("EDITOR_PAGE_OUT_OF_RANGE", `There is no page ${page}.`);
  return slot;
}

/** The current bytes of a slot's window: edited bytes, or the original. */
async function windowBytes(slot) {
  const key = keyOf(slot);
  const edited = windowed.edited.get(key);
  if (edited) return edited;
  if (slot.insert !== undefined) return windowed.inserts[slot.insert];
  const cached = windowed.sources.get(slot.source);
  if (cached) return cached;
  const response = await fetch(windowed.pageUrl.replace("{page}", String(slot.source)), { credentials: "same-origin" });
  if (!response.ok) throw structured("EDITOR_WINDOW_UNAVAILABLE", `Page ${slot.source} could not be loaded (${response.status}).`);
  const bytes = new Uint8Array(await response.arrayBuffer());
  windowed.sources.set(slot.source, bytes);
  // Source windows are cheap to fetch again: keep only a few in memory.
  while (windowed.sources.size > MAX_LIVE_WINDOWS) {
    const oldest = windowed.sources.keys().next().value;
    windowed.sources.delete(oldest);
  }
  return bytes;
}

function openSession(bytes) {
  const created = new PdfEditorSession(bytes);
  for (const [id, font] of fonts) created.registerFont(id, font);
  return created;
}

/** The live session of displayed page `page`'s window, opening it when needed. */
async function windowSession(page) {
  const slot = slotAt(page);
  const key = keyOf(slot);
  const live = windowed.live.get(key);
  if (live) {
    windowed.live.delete(key);
    windowed.live.set(key, live);
    return live;
  }
  const pending = windowed.opening.get(key);
  if (pending) return pending;
  const opening = (async () => {
    const created = openSession(await windowBytes(slot));
    windowed.live.set(key, created);
    windowed.opening.delete(key);
    while (windowed.live.size > MAX_LIVE_WINDOWS) {
      const [oldest, evicted] = windowed.live.entries().next().value;
      windowed.live.delete(oldest);
      evicted.free();
    }
    return created;
  })();
  windowed.opening.set(key, opening);
  try {
    return await opening;
  } catch (error) {
    windowed.opening.delete(key);
    throw error;
  }
}

/** Set a window's bytes (`null`: back to the original) and its page size. */
function setWindow(key, bytes, size) {
  if (bytes) windowed.edited.set(key, bytes);
  else windowed.edited.delete(key);
  const live = windowed.live.get(key);
  if (live) {
    if (bytes) {
      live.setBytes(bytes);
    } else {
      windowed.live.delete(key);
      live.free();
    }
  }
  const index = windowed.slots.findIndex((slot) => keyOf(slot) === key);
  if (index >= 0 && size) windowed.pageSizes[index] = size;
}

function pushHistory(step) {
  windowed.history = windowed.history.slice(0, windowed.position);
  windowed.history.push(step);
  windowed.position = windowed.history.length;
}

function decodeBase64(text) {
  const binary = atob(text);
  const bytes = new Uint8Array(binary.length);
  for (let index = 0; index < binary.length; index += 1) bytes[index] = binary.charCodeAt(index);
  return bytes;
}

function firstPageSize(bytes) {
  const probe = new PdfEditorSession(bytes);
  try {
    return parse(probe.pageSizes())[0];
  } finally {
    probe.free();
  }
}

/**
 * Delete, move or insert pages: the page map changes, no page is fetched.
 * Inserted pages get windows built by the engine (the same bytes the server
 * builds when it saves the insertion).
 */
function applyStructure(operation) {
  const slots = windowed.slots.slice();
  const sizes = windowed.pageSizes.slice();
  const count = slots.length;
  const check = (page, allowZero) => {
    if (!Number.isInteger(page) || page < (allowZero ? 0 : 1) || page > count) throw structured("EDITOR_PAGE_NOT_FOUND", `There is no page ${page}.`);
  };
  let inserted = [];
  switch (operation.op) {
    case "deletePage":
      check(operation.page, false);
      if (count === 1) throw structured("EDITOR_PAGES_REFUSED", "A PDF must keep at least one page.");
      slots.splice(operation.page - 1, 1);
      sizes.splice(operation.page - 1, 1);
      break;
    case "movePage": {
      check(operation.page, false);
      check(operation.to, false);
      const [slot] = slots.splice(operation.page - 1, 1);
      const [size] = sizes.splice(operation.page - 1, 1);
      slots.splice(operation.to - 1, 0, slot);
      sizes.splice(operation.to - 1, 0, size);
      break;
    }
    case "insertBlankPage":
      check(operation.after, true);
      inserted = [blankWindow(operation.width, operation.height)];
      break;
    case "insertPages": {
      check(operation.after, true);
      const windows = insertedWindows(decodeBase64(operation.pdf), JSON.stringify(operation.pages || []));
      inserted = Array.from(windows);
      break;
    }
    default:
      throw structured("EDITOR_OPERATION_INVALID", `${operation.op} is not a page structure operation.`);
  }
  inserted.forEach((bytes, offset) => {
    const k = windowed.inserts.push(bytes) - 1;
    slots.splice(operation.after + offset, 0, { insert: k });
    sizes.splice(operation.after + offset, 0, firstPageSize(bytes));
  });
  pushHistory({ kind: "structure", before: { slots: windowed.slots, pageSizes: windowed.pageSizes }, after: { slots, pageSizes: sizes } });
  windowed.slots = slots;
  windowed.pageSizes = sizes;
  const report = { index: 0, op: operation.op, page: pageOf(operation) || operation.after || 0, inserted: inserted.length };
  return { report, step: windowed.position, pageCount: slots.length };
}

const windowedMethods = {
  pageSizes() {
    return windowed.pageSizes;
  },
  async pageInfo({ page }) {
    const info = parse((await windowSession(page)).pageInfo(1));
    return info;
  },
  async render({ page, dpi }) {
    const { width, height, data } = (await windowSession(page)).renderPage(1, dpi);
    const bitmap = await createImageBitmap(new ImageData(data, width, height));
    return { transfer: [bitmap], value: { bitmap, width, height } };
  },
  async textLayout({ page }) {
    const layout = parse((await windowSession(page)).textLayout(1));
    layout.page = page;
    return layout;
  },
  async pageRegions({ page, dpi }) {
    const found = regionsOf(await windowSession(page), 1, dpi);
    found.page = page;
    return found;
  },
  async pageObjects({ page }) {
    const found = parse((await windowSession(page)).pageObjects(1));
    found.page = page;
    for (const image of found.images || []) image.selector.pageNumber = page;
    for (const vector of found.vectors || []) vector.selector.pageNumber = page;
    for (const object of found.objects || []) object.selector.pageNumber = page;
    for (const field of found.forms || []) field.pageNumber = page;
    return found;
  },
  async pageAnnotations({ page }) {
    const found = parse(annotationsOf(await windowSession(page), 1));
    found.page = page;
    return found;
  },
  async apply({ operation, allowSignatureInvalidation }) {
    if (STRUCTURE.has(operation.op)) return applyStructure(operation);
    const page = pageOf(operation);
    if (!page) throw structured("EDITOR_WINDOW_PAGE_REQUIRED", "Large documents are edited page by page: this edit must name its page.");
    const slot = slotAt(page);
    const key = keyOf(slot);
    const target = await windowSession(page);
    const before = windowed.edited.get(key) || null;
    const sizeBefore = windowed.pageSizes[page - 1];
    const report = parse(target.apply(JSON.stringify(toWindow(operation)), Boolean(allowSignatureInvalidation)));
    report.page = page;
    const delta = target.takeDelta();
    const after = target.bytes();
    const sizeAfter = operation.op === "rotatePage" ? parse(target.pageSizes())[0] : sizeBefore;
    // The step keeps the window's delta; `fromOriginal`: undo goes back to
    // the server's window. Without a delta, the window bytes as before.
    pushHistory(delta ? { kind: "edit", key, delta, fromOriginal: !before, sizeBefore, sizeAfter } : { kind: "edit", key, before, after, sizeBefore, sizeAfter });
    windowed.edited.set(key, after);
    windowed.pageSizes[page - 1] = sizeAfter;
    return { report, step: windowed.position, pageCount: windowed.slots.length };
  },
  async goTo({ step }) {
    if (step < 0 || step > windowed.history.length) throw new Error("no such history step");
    while (windowed.position > step) {
      windowed.position -= 1;
      const entry = windowed.history[windowed.position];
      if (entry.kind === "structure") {
        windowed.slots = entry.before.slots;
        windowed.pageSizes = entry.before.pageSizes;
      } else if (entry.delta) {
        const current = windowed.edited.get(entry.key);
        setWindow(entry.key, entry.fromOriginal ? null : applyObjectDelta(current, entry.delta, false), entry.sizeBefore);
      } else {
        setWindow(entry.key, entry.before, entry.sizeBefore);
      }
    }
    while (windowed.position < step) {
      const entry = windowed.history[windowed.position];
      if (entry.kind === "structure") {
        windowed.slots = entry.after.slots;
        windowed.pageSizes = entry.after.pageSizes;
      } else if (entry.delta) {
        const current = windowed.edited.get(entry.key) || (await windowBytes(slotOfKey(entry.key)));
        setWindow(entry.key, applyObjectDelta(current, entry.delta, true), entry.sizeAfter);
      } else {
        setWindow(entry.key, entry.after, entry.sizeAfter);
      }
      windowed.position += 1;
    }
    return { step, pageCount: windowed.slots.length };
  },
  /** The current one-page PDF of displayed page `page` (Extract). */
  async windowPdf({ page }) {
    const bytes = (await windowBytes(slotAt(page))).slice();
    return { transfer: [bytes.buffer], value: bytes };
  },
  /**
   * The windowed state as plain data, so the page can move it into a fresh
   * worker: WebAssembly memory only grows, and a new instance is the way to
   * give it back after scrolling through many heavy pages.
   */
  exportWindowed() {
    return {
      pageUrl: windowed.pageUrl,
      pageCount: windowed.pageCount,
      pageSizes: windowed.pageSizes,
      slots: windowed.slots,
      inserts: windowed.inserts,
      edited: [...windowed.edited.entries()],
      history: windowed.history,
      position: windowed.position,
      fonts: [...fonts.entries()],
    };
  },
  /** Memory the worker holds for the document (bytes). */
  footprint() {
    let total = 0;
    for (const bytes of windowed.sources.values()) total += bytes.byteLength;
    for (const bytes of windowed.edited.values()) total += bytes.byteLength;
    for (const bytes of windowed.inserts) total += bytes.byteLength;
    let historyBytes = 0;
    for (const step of windowed.history) if (step.kind === "edit") historyBytes += stepBytes(step);
    total += historyBytes;
    return { liveWindows: windowed.live.size, heldBytes: total, historyBytes, historySteps: windowed.history.length, wasmBytes: wasmMemoryBytes() };
  },
};

let wasmModule = null;
function wasmMemoryBytes() {
  return wasmModule && wasmModule.memory ? wasmModule.memory.buffer.byteLength : 0;
}

const methods = {
  async open({ bytes }) {
    await ready;
    closeWindowed();
    session = openSession(new Uint8Array(bytes));
    // QF-9029: opening adds /ToUnicode to fonts the engine recognised, so step 0 is the document the session holds
    // (undo all the way back, then redo, replays the deltas onto the same object graph they were taken from).
    original = session.bytes();
    steps = [];
    position = 0;
    return { pageCount: session.pageCount(), pageSizes: parse(session.pageSizes()) };
  },
  /**
   * Open a large document as page windows: `pageUrl` contains `{page}`;
   * `pageCount` and `pageSizes` come from the server's page index.
   */
  async openWindowed({ pageUrl, pageCount, pageSizes }) {
    await ready;
    if (session) session.free();
    session = null;
    original = null;
    steps = [];
    closeWindowed();
    windowed = {
      pageUrl,
      pageCount,
      pageSizes: pageSizes.slice(),
      slots: Array.from({ length: pageCount }, (_, index) => ({ source: index + 1 })),
      inserts: [],
      live: new Map(),
      opening: new Map(),
      sources: new Map(),
      edited: new Map(),
      history: [],
      position: 0,
    };
    return { pageCount, pageSizes, windowed: true };
  },
  /** Continue a windowed document exported from another worker. */
  async importWindowed(state) {
    await ready;
    for (const [id, font] of state.fonts) fonts.set(id, font);
    closeWindowed();
    windowed = {
      pageUrl: state.pageUrl,
      pageCount: state.pageCount,
      pageSizes: state.pageSizes,
      slots: state.slots,
      inserts: state.inserts,
      live: new Map(),
      opening: new Map(),
      sources: new Map(),
      edited: new Map(state.edited),
      history: state.history,
      position: state.position,
    };
    return { pageCount: state.slots.length, windowed: true };
  },
  pageSizes() {
    return parse(session.pageSizes());
  },
  pageInfo({ page }) {
    return parse(session.pageInfo(page));
  },
  async render({ page, dpi, transparent }) {
    // QF-9089: renderPage(page, dpi, transparent) keeps the page background transparent (an image's alpha survives);
    // an engine without the third argument renders over white.
    const { width, height, data } = transparent && session.renderPage.length >= 3 ? session.renderPage(page, dpi, true) : session.renderPage(page, dpi);
    const bitmap = await createImageBitmap(new ImageData(data, width, height));
    return { transfer: [bitmap], value: { bitmap, width, height } };
  },
  textLayout({ page }) {
    return parse(session.textLayout(page));
  },
  pageObjects({ page }) {
    return parse(session.pageObjects(page));
  },
  pageRegions({ page, dpi }) {
    return regionsOf(session, page, dpi);
  },
  imageDocument: imageDocumentOf,
  capabilities: capabilitiesOf,
  pageAnnotations({ page }) {
    return parse(annotationsOf(session, page));
  },
  registerFont({ id, bytes }) {
    const font = new Uint8Array(bytes);
    fonts.set(id, font);
    if (windowed) {
      for (const live of windowed.live.values()) live.registerFont(id, font);
      return true;
    }
    return session.registerFont(id, font);
  },
  hasFont({ id }) {
    return windowed ? fonts.has(id) : session.hasFont(id);
  },
  /** Apply one operation; on success it becomes the newest history step. */
  apply({ operation, allowSignatureInvalidation }) {
    const report = parse(session.apply(JSON.stringify(operation), Boolean(allowSignatureInvalidation)));
    steps = steps.slice(0, position);
    steps.push(takeStep(session));
    position = steps.length;
    trimHistory();
    return { report, step: position, pageCount: session.pageCount() };
  },
  /**
   * Move to history step `step`: undo applies the crossed steps' deltas
   * backwards, redo forwards; step 0 is the opened version itself. A step
   * without a delta is reached from the nearest document the history holds
   * (the opened version or a step's `after`), replaying `operations` (the
   * page's operation list) where a step's data was trimmed.
   */
  goTo({ step, operations }) {
    if (step < 0 || step > steps.length) throw new Error("no such history step");
    if (step === 0) {
      session.setBytes(original);
    } else if (step < position && steps.slice(step, position).every((entry) => entry.delta)) {
      for (let index = position - 1; index >= step; index -= 1) session.applyDelta(steps[index].delta, false);
    } else if (step > position && steps.slice(position, step).every((entry) => entry.delta)) {
      for (let index = position; index < step; index += 1) session.applyDelta(steps[index].delta, true);
    } else if (step !== position) {
      let base = step;
      while (base > 0 && !steps[base - 1].after) base -= 1;
      session.setBytes(base === 0 ? original : steps[base - 1].after);
      for (let index = base; index < step; index += 1) {
        if (steps[index].delta) {
          session.applyDelta(steps[index].delta, true);
        } else {
          session.apply(JSON.stringify(operations[index]), true);
          steps[index] = takeStep(session);
        }
      }
    }
    position = step;
    return { step, pageCount: session.pageCount() };
  },
  /** A new PDF of the listed pages of the current document. */
  extractPages({ pages }) {
    const bytes = session.extractPages(JSON.stringify(pages));
    return { transfer: [bytes.buffer], value: bytes };
  },
  bytes() {
    const bytes = session.bytes();
    return { transfer: [bytes.buffer], value: bytes };
  },
  /**
   * QF-9124: the digital signatures of the opened version (`which: "original"`) or of the PDF as edited now
   * (`"current"`), verified offline by the engine: ByteRange, digest, CMS signature and coverage. Trust is not
   * evaluated here (no trust anchors); the server validator does that.
   */
  verifySignatures({ which = "original", now = Date.now() }) {
    if (typeof engineExports.verifySignatures !== "function") throw structured("EDITOR_SIGNATURE_CHECK_UNAVAILABLE", "This editor version cannot check signatures in the browser.");
    const bytes = which === "current" ? session.bytes() : original;
    return parse(engineExports.verifySignatures(bytes, Math.floor(now / 1000)));
  },
  /** QF-9121: every signature field drawn on the pages of the PDF as edited now (signed or empty). */
  signatureFields() {
    if (typeof session.signatureFields !== "function") throw structured("EDITOR_SIGNATURE_CHECK_UNAVAILABLE", "This editor version cannot list signature fields.");
    return parse(session.signatureFields());
  },
  /** QF-9126: the opened version's bytes up to `end`: the revision a signature signed. */
  revisionBytes({ end }) {
    const bytes = original.slice(0, Math.max(0, Math.min(original.byteLength, end)));
    return { transfer: [bytes.buffer], value: bytes };
  },
  footprint() {
    const held = historyBytes();
    return { liveWindows: session ? 1 : 0, heldBytes: held, historyBytes: held - (original ? original.byteLength : 0), historySteps: steps.length, wasmBytes: wasmMemoryBytes() };
  },
};

/** QF-9042: a page's annotations as objects; an engine without the reader answers with a structured error. */
function annotationsOf(target, page) {
  if (typeof target.pageAnnotations !== "function") throw structured("EDITOR_ANNOTATIONS_UNAVAILABLE", "This editor build cannot list annotations.");
  return target.pageAnnotations(page);
}

function closeWindowed() {
  if (!windowed) return;
  for (const live of windowed.live.values()) live.free();
  windowed = null;
}

// The page's first message boots the engine with the WebAssembly module it
// compiled once (pdf-engine-client.ts `preloadPdfEngine`), so a new worker
// neither downloads nor compiles it (QF-2601). Without one, the worker loads
// the versioned file itself, as it does when the page's module does not fit
// this glue (a page left open across a release).
let boot;
const engineUrl = () => new URL(`wellfriendpdf_editor_wasm_bg.wasm${self.location.search}`, import.meta.url);
ready = new Promise((resolve) => {
  boot = resolve;
})
  .then((module) => (module ? init({ module_or_path: module }).catch(() => init({ module_or_path: engineUrl() })) : init({ module_or_path: engineUrl() })))
  .then((exports) => {
    wasmModule = exports;
  });

const ALWAYS = new Set(["open", "openWindowed", "importWindowed", "registerFont", "hasFont", "imageDocument", "capabilities"]);

self.onmessage = async (event) => {
  const { id, method, params } = event.data || {};
  if (method === "boot") {
    boot(params && params.module instanceof WebAssembly.Module ? params.module : null);
    return;
  }
  try {
    await ready;
    const table = windowed && windowedMethods[method] ? windowedMethods : methods;
    if (!table[method]) throw new Error(`unknown method ${method}`);
    if (!ALWAYS.has(method) && !session && !windowed) throw new Error("no document is open");
    if (windowed && table === methods && !ALWAYS.has(method)) {
      throw structured("EDITOR_WINDOWED_UNSUPPORTED", `${method} needs the whole document.`);
    }
    const outcome = await table[method](params || {});
    const memory = wasmMemoryBytes();
    if (outcome && outcome.transfer) {
      self.postMessage({ id, result: outcome.value, memory }, outcome.transfer);
    } else {
      self.postMessage({ id, result: outcome, memory });
    }
  } catch (error) {
    self.postMessage({ id, error: errorPayload(error), memory: wasmMemoryBytes() });
  }
};
