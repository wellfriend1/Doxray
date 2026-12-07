"use client";

import * as React from "react";

import type { PdfEngineClient } from "@/components/document-editor/pdf-studio/pdf-engine-client";
import { registerEngineFont } from "@/components/document-editor/pdf-studio/pdf-font-library";
import { OcrRequestError } from "@/lib/ocr/api";
import type { FindExtraSource, FindMatch, FindOptions } from "@/components/document-editor/pdf-studio/pdf-studio-find";
import type { StudioSelection } from "@/components/document-editor/pdf-studio/pdf-studio-geometry";
import { DOCUMENT_JOBS_AT_ONCE, DOCUMENT_MAX_PAGES, ReadCancelled, planDocumentJobs, readFailure, readingAgreement, readPageLines, readPagesJob, readRegionText, type ReadStep } from "@/components/document-editor/pdf-studio/pdf-studio-ocr-read";
import { ocrJobsCredits } from "@/lib/ocr/price";
import { visibleReadLines, type ReadState, type ScanKind } from "@/components/document-editor/pdf-studio/pdf-studio-scan-layer";
import type { EditorOperation, EditorTool, FontCatalogEntry, OcrTextLine, PageContentObject, PageObjects, PageRegions, PageTextLayout } from "@/components/document-editor/pdf-studio/pdf-studio-types";

/**
 * The state of scanned and hard pages (the rendering is pdf-studio-ocr.tsx) (docs/pdf-editor/README.md, Scanned pages; QF-9080 to QF-9084).
 *
 * A page with no real text (a scan, a page whose text is only an invisible layer, or text drawn as outlines) is read
 * as soon as the person picks Edit Text on it, with quiet progress on the page ("Reading the text on this page…").
 * The recognised lines show at their exact places as text that can be selected, copied, found and edited; the
 * document changes only when a line is edited, and then only that line (`convertOcrText` for the one line, which
 * keeps the scan's look). In Edit Object the picture regions the engine finds on a scan (`pageRegions`) are
 * objects: the first move or delete lifts the region into its own object and edits it in one operation
 * (`liftRegion` with `edit`, one undo step). An outlined logo selected in Edit Object can be read and replaced with
 * real text (`replaceObjectWithText`).
 *
 * Reading sends the page image to Wellfriend OCR, so:
 * - a guest is asked to create a free account (the page would leave the browser);
 * - the account's AI processing agreement (and Wellfriend OCR's own, when in force) is checked once, as before;
 * - each page read is one OCR job, billed in credits like every tool (`ocrJobCredits(1)`); the editor asks once per
 *   document with the exact cost, and "Always for this document" reads every scanned page opened later without
 *   asking again (remembered in this browser).
 * A page whose text is an invisible layer is read from that layer, with nothing sent and nothing charged.
 *
 * QF-9223: the whole document at once ("Read all pages", "All searchable", "All editable" in Convert): every page is
 * checked, the scanned pages not read yet are planned as jobs of up to 15 pages (`planDocumentJobs`), the exact
 * total is asked once, and the jobs run three at a time (`readPagesJob`). Each job's pages show as soon as the job
 * is in, and with Searchable or Editable each page becomes one operation (one undo step per page) while later pages
 * are still being read. Stop cancels the jobs still running; pages already read stay.
 */

const DEFAULT_TEXT_FONT = "liberation-serif-regular";
const LAYER_FONT = "noto-sans-regular";
const ALWAYS_KEY = "wf.documentEditor.readScans.";
/** QF-9223: single pages read at once. */
const SINGLE_PAGES_AT_ONCE = 3;


/** QF-9223: what a whole-document run does with the text it reads. */
export type DocumentMode = "read" | "layer" | "convert";

/** QF-9223: a whole-document run in progress (or just ended). */
export type DocumentRun = { mode: DocumentMode; total: number; done: number; failed: number; status: "running" };

export type Phase =
  | { kind: "closed" }
  | { kind: "document"; step: "checking"; checked: number; total: number }
  | { kind: "document"; step: "ready"; read: number[]; ready: number[]; layer: number[]; jobs: number[][]; credits: number; more: number }
  | { kind: "document"; step: "none" }
  | { kind: "guest" }
  | { kind: "agreement"; reason: "ai" | "ocr" }
  | { kind: "cost"; page: number; object: PageContentObject | null }
  | { kind: "choose"; page: number; lines: OcrTextLine[] }
  | { kind: "outline"; page: number; object: PageContentObject; step: ReadStep | null; text: string; error: string | null };

export type GuestReading = { signInHref: string; signUpHref: string; keep: () => Promise<boolean> };

export type ScanProps = {
  engine: PdfEngineClient | null;
  /** The current page. */
  page: number;
  pageCount: number;
  /** QF-9223: the document opens page by page (whole-document reading needs it whole). */
  windowed: boolean;
  /** QF-9088: the identity of each page (`pageIds[page - 1]`), stable when pages are added, deleted or moved. */
  pageIds: number[];
  visible: Set<number>;
  revisionOf: (page: number) => number;
  layouts: Record<string, PageTextLayout>;
  objects: Record<string, PageObjects>;
  ready: boolean;
  busy: boolean;
  tool: EditorTool;
  fonts: FontCatalogEntry[];
  documentId: string;
  /** A guest's file from this browser: reading needs an account. */
  guest: GuestReading | null;
  selection: StudioSelection | null;
  apply: (operation: EditorOperation) => Promise<boolean>;
  /** Selects the object nearest `center` once the page's new object map arrives (after a lift). */
  selectObjectNear: (page: number, center: [number, number]) => void;
  clearSelection: () => void;
  notify: (tone: "success" | "info" | "error", title: string, message: string) => void;
};

function readAlways(documentId: string) {
  try {
    return Boolean(documentId) && window.localStorage.getItem(ALWAYS_KEY + documentId) === "1";
  } catch {
    return false;
  }
}

function writeAlways(documentId: string) {
  try {
    if (documentId) window.localStorage.setItem(ALWAYS_KEY + documentId, "1");
  } catch {
    // Storage unavailable: the choice lasts for this session.
  }
}

const chars = (value: string) => Array.from(value);
const WORD = /[\p{L}\p{N}_]/u;

/** Every occurrence of `query` in `text` as scalar ranges (the Find rules: case, whole words). */
function occurrences(text: string, query: string, options: FindOptions): [number, number][] {
  const fold = (value: string) => (options.matchCase ? value : value.toLocaleLowerCase());
  const hay = chars(text).map(fold);
  const needle = chars(query).map(fold);
  const raw = chars(text);
  const found: [number, number][] = [];
  if (!needle.length) return found;
  for (let index = 0; index + needle.length <= hay.length; index += 1) {
    if (needle.some((value, offset) => hay[index + offset] !== value)) continue;
    const end = index + needle.length;
    if (options.wholeWord && ((index > 0 && WORD.test(raw[index - 1])) || (end < raw.length && WORD.test(raw[end])))) continue;
    found.push([index, end]);
    index = end - 1;
  }
  return found;
}

/** The user-space box of characters `[start, end)` of a read line (its words' boxes, else a share of the line). */
function rangeBox(line: OcrTextLine, start: number, end: number): [number, number, number, number] {
  const { rect } = line;
  if (line.words?.length) {
    let at = 0;
    const hit: { x0: number; y0: number; x1: number; y1: number }[] = [];
    for (const word of line.words) {
      const length = chars(word.text).length;
      if (at < end && at + length > start) hit.push({ x0: word.rect.x, y0: word.rect.y, x1: word.rect.x + word.rect.width, y1: word.rect.y + word.rect.height });
      at += length + 1;
    }
    if (hit.length) return [Math.min(...hit.map((b) => b.x0)), Math.min(...hit.map((b) => b.y0)), Math.max(...hit.map((b) => b.x1)), Math.max(...hit.map((b) => b.y1))];
  }
  const total = Math.max(1, chars(line.text).length);
  return [rect.x + (rect.width * start) / total, rect.y, rect.x + (rect.width * end) / total, rect.y + rect.height];
}

/** A page's invisible text layer as lines (read with nothing sent). */
function layerLines(layout: PageTextLayout): OcrTextLine[] {
  const text = chars(layout.text);
  const lines: OcrTextLine[] = [];
  for (const line of layout.lines) {
    const glyphs = layout.glyphs.slice(line.glyphs[0], line.glyphs[1]);
    if (!glyphs.length || !glyphs.every((glyph) => glyph.invisible || !glyph.text.trim())) continue;
    const value = text.slice(line.range[0], line.range[1]).join("").replace(/\s+/g, " ").trim();
    if (!value) continue;
    const words: { text: string; rect: OcrTextLine["rect"] }[] = [];
    let current: typeof glyphs = [];
    const flush = () => {
      if (!current.length) return;
      const x0 = Math.min(...current.map((glyph) => glyph.bbox[0]));
      const y0 = Math.min(...current.map((glyph) => glyph.bbox[1]));
      const x1 = Math.max(...current.map((glyph) => glyph.bbox[2]));
      const y1 = Math.max(...current.map((glyph) => glyph.bbox[3]));
      words.push({ text: current.map((glyph) => glyph.text).join(""), rect: { x: x0, y: y0, width: x1 - x0, height: y1 - y0 } });
      current = [];
    };
    for (const glyph of glyphs) {
      if (!glyph.text.trim()) flush();
      else current.push(glyph);
    }
    flush();
    const [x0, y0, x1, y1] = line.bbox;
    lines.push({ text: value, rect: { x: x0, y: y0, width: x1 - x0, height: y1 - y0 }, words: words.length === value.split(" ").length ? words : undefined });
  }
  return lines;
}


export function usePdfStudioScanState(props: ScanProps) {
  const { engine, page, pageCount, windowed, pageIds, visible, revisionOf, layouts, objects, ready, busy, tool, fonts, documentId, guest, selection, apply, selectObjectNear, clearSelection, notify } = props;
  // QF-9088: what is known about a page is kept by its identity, so it follows the page when pages move.
  const [kindsById, setKindsById] = React.useState<Record<number, ScanKind>>({});
  const idsRef = React.useRef(pageIds);
  React.useEffect(() => {
    idsRef.current = pageIds;
  }, [pageIds]);
  /** The identity of page `target` now (an unknown page gets a number of its own that matches nothing). */
  const idOf = React.useCallback((target: number) => idsRef.current[target - 1] ?? -target, []);
  const [regions, setRegions] = React.useState<Record<string, PageRegions>>({});
  const [readsById, setReadsById] = React.useState<Record<number, ReadState>>({});
  const kinds = React.useMemo(() => byPage(kindsById, pageIds), [kindsById, pageIds]);
  const reads = React.useMemo(() => byPage(readsById, pageIds), [readsById, pageIds]);
  const setReadOf = React.useCallback((id: number, state: ReadState) => setReadsById((current) => ({ ...current, [id]: state })), []);
  const [phase, setPhase] = React.useState<Phase>({ kind: "closed" });
  const [agreement, setAgreement] = React.useState<"unknown" | "ok" | "ai" | "ocr">("unknown");
  const [always, setAlways] = React.useState(false);
  const [mode, setMode] = React.useState<"layer" | "convert">("layer");
  const [font, setFont] = React.useState(DEFAULT_TEXT_FONT);
  const [regionsSupported, setRegionsSupported] = React.useState<boolean | null>(null);
  /**
   * Read lines being turned into text: hidden from the edit until the page's text layout of a later revision than
   * `after` arrives (then the converted text itself hides them).
   */
  const [converting, setConverting] = React.useState<Record<number, { index: number; after: number }[]>>({});
  const pendingOf = React.useCallback(
    (target: number) => {
      const newest = latestLayoutRevision(layouts, target);
      return (converting[idOf(target)] ?? []).filter((entry) => newest <= entry.after).map((entry) => entry.index);
    },
    [converting, layouts, idOf],
  );
  const [chooseAfterRead, setChooseAfterRead] = React.useState<number | null>(null);
  const approved = React.useRef(new Set<number>());
  const asked = React.useRef({ agreement: false, cost: false });
  const classifying = React.useRef(new Set<number>());
  const queue = React.useRef<number[]>([]);
  const running = React.useRef(0);
  const generation = React.useRef(0);
  const outlineRun = React.useRef(0);
  const readsRef = React.useRef(reads);
  const layoutsRef = React.useRef(layouts);
  const revisionRef = React.useRef(revisionOf);
  const kindsRef = React.useRef(kinds);
  React.useEffect(() => {
    readsRef.current = reads;
    layoutsRef.current = layouts;
    revisionRef.current = revisionOf;
    kindsRef.current = kinds;
  }, [reads, layouts, revisionOf, kinds]);
  // QF-9223: the whole-document run, its mode and font, and the counter that stops it (or a check in progress).
  const [documentRun, setDocumentRun] = React.useState<DocumentRun | null>(null);
  const [documentMode, setDocumentMode] = React.useState<DocumentMode>("read");
  const documentEpoch = React.useRef(0);
  const checkEpoch = React.useRef(0);

  React.useEffect(() => setAlways(readAlways(documentId)), [documentId]);


  React.useEffect(() => {
    if (!engine || !ready) return;
    let live = true;
    void engine
      .capabilities()
      .then((found) => live && setRegionsSupported(found.pageRegions))
      .catch(() => live && setRegionsSupported(false));
    return () => {
      live = false;
    };
  }, [engine, ready]);

  // ---- what each page is ----
  /** What page `target` is (scan, invisible text layer or real text), recorded by its identity; null when unknown. */
  const classify = React.useCallback(
    async (target: number): Promise<ScanKind | null> => {
      if (!engine || regionsSupported === null) return null;
      const epoch = generation.current;
      const id = idOf(target);
      const layout = await engine.textLayout(target);
      const visibleGlyphs = layout.glyphs.filter((glyph) => glyph.text.trim() && !glyph.invisible).length;
      const hiddenGlyphs = layout.glyphs.filter((glyph) => glyph.text.trim() && glyph.invisible).length;
      let kind: ScanKind = "text";
      let found: PageRegions | null = null;
      if (regionsSupported) found = await engine.pageRegions(target).catch(() => null);
      if (hiddenGlyphs > 0 && visibleGlyphs === 0) kind = "layer";
      else if (found) kind = found.scanned || (visibleGlyphs === 0 && found.regions.some((region) => region.kind === "textLine" || region.kind === "textBlock")) ? "scan" : "text";
      else if (visibleGlyphs === 0) kind = (await engine.pageObjects(target)).images.length > 0 ? "scan" : "text";
      if (generation.current !== epoch) return null;
      setKindsById((current) => ({ ...current, [id]: kind }));
      if (found) setRegions((current) => ({ ...current, [`${target}:${revisionRef.current(target)}`]: found }));
      if (kind === "layer") setReadsById((current) => (current[id] ? current : { ...current, [id]: { status: "ready", lines: layerLines(layout), source: "layer" } }));
      return kind;
    },
    [engine, regionsSupported, idOf],
  );

  React.useEffect(() => {
    if (!engine || !ready || regionsSupported === null) return;
    const pages = new Set([page]);
    if (tool === "editText" || tool === "editObject") for (const shown of visible) pages.add(shown);
    for (const target of pages) {
      if (target < 1 || target > pageCount || target in kinds || classifying.current.has(target)) continue;
      classifying.current.add(target);
      void classify(target)
        .catch(() => undefined)
        .finally(() => classifying.current.delete(target));
    }
  }, [engine, ready, regionsSupported, page, pageCount, visible, tool, kinds, classify]);

  // Edit Object on a scan: the regions of the page as it is now (a lift changes them).
  React.useEffect(() => {
    if (!engine || !ready || !regionsSupported || tool !== "editObject") return;
    const epoch = generation.current;
    for (const target of new Set([page, ...visible])) {
      if (kinds[target] !== "scan") continue;
      const key = `${target}:${revisionOf(target)}`;
      if (regions[key]) continue;
      void engine
        .pageRegions(target)
        .then((found) => generation.current === epoch && setRegions((current) => ({ ...current, [key]: found })))
        .catch(() => undefined);
    }
  }, [engine, ready, regionsSupported, tool, page, visible, kinds, regions, revisionOf]);

  // ---- reading ----
  // QF-9223: up to three single pages are read at once (each its own job), so "Always for this document" keeps up
  // with scrolling instead of reading the pages on screen one after another.
  const runQueue = React.useCallback(async () => {
    if (running.current >= SINGLE_PAGES_AT_ONCE || !engine) return;
    running.current += 1;
    if (queue.current.length > 1) void runQueue();
    try {
      while (queue.current.length) {
        const id = queue.current.shift()!;
        const target = idsRef.current.indexOf(id) + 1;
        if (!target) continue;
        const epoch = generation.current;
        const stale = () => generation.current !== epoch;
        try {
          const lines = await readPageLines(engine, target, (step) => !stale() && setReadOf(id, { status: "reading", step }), stale);
          if (stale()) continue;
          setReadOf(id, { status: "ready", lines, source: "ocr" });
        } catch (error) {
          if (error instanceof ReadCancelled || stale()) continue;
          const failure = readFailure(error);
          if (failure.agreement) {
            setAgreement("ai");
            setReadOf(id, { status: "waiting" });
            setPhase({ kind: "agreement", reason: "ai" });
          } else {
            setReadOf(id, { status: "failed", message: failure.message });
          }
        }
      }
    } finally {
      running.current -= 1;
    }
  }, [engine, setReadOf]);

  const enqueue = React.useCallback(
    (target: number) => {
      const state = readsRef.current[target];
      if (state?.status === "reading" || state?.status === "ready" || queue.current.includes(idOf(target))) return;
      queue.current.push(idOf(target));
      setReadOf(idOf(target), { status: "reading", step: "preparing" });
      void runQueue();
    },
    [runQueue, idOf, setReadOf],
  );

  /**
   * Before anything leaves the browser: an account, the agreements, and the go-ahead for the credits. `auto`: the
   * editor asked on its own (Edit Text on the page), so each question opens by itself only once.
   */
  const gate = React.useCallback(
    async (auto: boolean, then: () => void, costTarget: { page: number; object: PageContentObject | null }) => {
      if (guest) {
        // QF-9080: opening a scan shows the quiet chip and banner; the account question waits until they edit text.
        if (!auto) setPhase({ kind: "guest" });
        return;
      }
      let state = agreement;
      if (state !== "ok") {
        state = await readingAgreement().catch(() => "ok" as const);
        setAgreement(state);
      }
      if (state !== "ok") {
        if (!auto || !asked.current.agreement) setPhase({ kind: "agreement", reason: state });
        asked.current.agreement = true;
        return;
      }
      if (always || (costTarget.object === null && approved.current.has(idOf(costTarget.page)))) {
        then();
        return;
      }
      if (!auto || !asked.current.cost) setPhase({ kind: "cost", ...costTarget });
      asked.current.cost = true;
    },
    [guest, agreement, always],
  );

  const request = React.useCallback(
    (target: number, auto: boolean) => {
      const state = readsRef.current[target];
      if (state?.status === "reading" || state?.status === "ready") return;
      if (!state || state.status === "failed") setReadOf(idOf(target), { status: "waiting" });
      void gate(auto, () => enqueue(target), { page: target, object: null });
    },
    [gate, enqueue],
  );

  // Edit Text on a scanned page reads it.
  React.useEffect(() => {
    if (tool !== "editText" || !ready || kinds[page] !== "scan" || reads[page]) return;
    request(page, true);
  }, [tool, ready, page, kinds, reads, request]);

  // "Always for this document": every scanned page shown in Edit Text is read.
  React.useEffect(() => {
    if (!always || tool !== "editText" || guest || agreement !== "ok") return;
    for (const target of [page, ...visible]) if (kinds[target] === "scan" && (!reads[target] || reads[target].status === "waiting")) enqueue(target);
  }, [always, tool, guest, agreement, page, visible, kinds, reads, enqueue]);

  // Make editable waits for the page's lines, then offers the whole-page choices.
  React.useEffect(() => {
    if (chooseAfterRead === null) return;
    const state = reads[chooseAfterRead];
    if (state?.status === "ready") {
      setChooseAfterRead(null);
      const lines = visibleReadLines(state.lines, latestLayout(layoutsRef.current, chooseAfterRead), pendingOf(chooseAfterRead));
      if (lines.length) setPhase({ kind: "choose", page: chooseAfterRead, lines });
      else notify("info", "No text to add", `Page ${chooseAfterRead} has no lines left to read.`);
    } else if (state?.status === "failed") setChooseAfterRead(null);
  }, [chooseAfterRead, reads, pendingOf, notify]);

  // ---- editing a read line ----
  const editLine = React.useCallback(
    async (target: number, index: number, text: string): Promise<boolean> => {
      const state = readsRef.current[target];
      if (state?.status !== "ready") return false;
      const line = state.lines[index];
      const value = text.replace(/\s+/g, " ").trim();
      if (!line || value === line.text) return true;
      if (!value) {
        notify("info", "The line was kept", "Type the line's new text. To remove a line, cover it with Whiteout or redact it.");
        return false;
      }
      const parts = value.split(" ");
      const words = line.words && line.words.length === parts.length ? line.words.map((word, position) => ({ ...word, text: parts[position] })) : undefined;
      const entry = fonts.find((candidate) => candidate.id === DEFAULT_TEXT_FONT);
      if (engine && entry) await registerEngineFont(engine, entry);
      const after = revisionRef.current(target);
      const id = idOf(target);
      setConverting((current) => ({ ...current, [id]: [...(current[id] ?? []), { index, after }] }));
      const ok = await apply({ op: "convertOcrText", page: target, lines: [{ text: value, rect: line.rect, replaces: line.text, ...(words ? { words } : {}) }], font: DEFAULT_TEXT_FONT });
      if (!ok) setConverting((current) => ({ ...current, [id]: (current[id] ?? []).filter((entry) => entry.index !== index || entry.after !== after) }));
      return ok;
    },
    [apply, engine, fonts, notify],
  );

  // ---- Find over read lines ----
  const findSource = React.useMemo<FindExtraSource>(() => {
    const linesOf = (target: number) => {
      const state = readsRef.current[target];
      if (state?.status !== "ready" || state.source !== "ocr") return [] as { line: OcrTextLine; index: number }[];
      const shown = new Set(visibleReadLines(state.lines, latestLayout(layoutsRef.current, target), []));
      return state.lines.map((line, index) => ({ line, index })).filter(({ line }) => shown.has(line));
    };
    return {
      matches: (target, query, options) =>
        linesOf(target).flatMap(({ line, index }) =>
          occurrences(line.text, query, options).map(([start, end]): FindMatch => ({ page: target, start, end, expected: chars(line.text).slice(start, end).join(""), rects: [rangeBox(line, start, end)], fallbackFont: null, virtual: { line: index } })),
        ),
      replace: async (match, text) => {
        const state = readsRef.current[match.page];
        if (!match.virtual || state?.status !== "ready") return false;
        const value = chars(state.lines[match.virtual.line]?.text ?? "");
        if (value.slice(match.start, match.end).join("") !== match.expected) return false;
        return editLine(match.page, match.virtual.line, [...value.slice(0, match.start), ...chars(text), ...value.slice(match.end)].join(""));
      },
      replaceAll: async (query, options, text) => {
        let done = 0;
        for (const key of Object.keys(readsRef.current)) {
          const target = Number(key);
          for (const { line, index } of linesOf(target)) {
            const found = occurrences(line.text, query, options);
            if (!found.length) continue;
            let value = chars(line.text);
            for (const [start, end] of [...found].reverse()) value = [...value.slice(0, start), ...chars(text), ...value.slice(end)];
            if (!(await editLine(target, index, value.join("")))) return done;
            done += found.length;
          }
        }
        return done;
      },
    };
  }, [editLine]);

  // ---- outlined text (Edit Object) ----
  /** Reads the letters of an outlined object (after the agreement and cost checks). */
  const runOutline = React.useCallback(
    (target: number, object: PageContentObject) => {
      if (!engine) return;
      outlineRun.current += 1;
      const run = outlineRun.current;
      const stale = () => outlineRun.current !== run;
      setPhase({ kind: "outline", page: target, object, step: "preparing", text: "", error: null });
      void readRegionText(engine, target, object.bounds, (step) => !stale() && setPhase((current) => (current.kind === "outline" ? { ...current, step } : current)), stale)
        .then((text) => !stale() && setPhase((current) => (current.kind === "outline" ? { ...current, step: null, text, error: text ? null : "No letters were found in this object." } : current)))
        .catch((error) => {
          if (error instanceof ReadCancelled || stale()) return;
          const failure = readFailure(error);
          if (failure.agreement) {
            setAgreement("ai");
            setPhase({ kind: "agreement", reason: "ai" });
          } else setPhase((current) => (current.kind === "outline" ? { ...current, step: null, error: failure.message } : current));
        });
    },
    [engine],
  );

  const readOutline = React.useCallback((target: number, object: PageContentObject) => void gate(false, () => runOutline(target, object), { page: target, object }), [gate, runOutline]);

  // ---- the whole document (QF-9223) ----
  /** The page number a page identity has now (0 when the page is gone). */
  const pageOfId = React.useCallback((id: number) => idsRef.current.indexOf(id) + 1, []);
  /** The pages of the run in progress, so Stop clears only what it started. */
  const documentIds = React.useRef(new Set<number>());

  /**
   * "Read all pages", "All searchable", "All editable": an account and the agreements first (as for one page), then
   * every page is checked and the jobs planned, and the dialog asks once with the exact total.
   */
  const startDocument = React.useCallback(
    (mode: DocumentMode) => {
      setDocumentMode(mode);
      if (documentRun) return;
      if (guest) {
        setPhase({ kind: "guest" });
        return;
      }
      if (windowed || !engine) return;
      checkEpoch.current += 1;
      const epoch = checkEpoch.current;
      const live = () => checkEpoch.current === epoch;
      void (async () => {
        let state = agreement;
        if (state !== "ok") {
          state = await readingAgreement().catch(() => "ok" as const);
          setAgreement(state);
        }
        if (state !== "ok") {
          setPhase({ kind: "agreement", reason: state });
          return;
        }
        const total = pageCount;
        setPhase({ kind: "document", step: "checking", checked: 0, total });
        const read: number[] = [];
        const done: number[] = [];
        const layer: number[] = [];
        for (let target = 1; target <= total; target += 1) {
          if (!live()) return;
          const kind = kindsRef.current[target] ?? (await classify(target).catch(() => null));
          const id = idOf(target);
          const current = readsRef.current[target];
          if (kind === "scan") {
            if (current?.status === "ready") done.push(id);
            else if (current?.status !== "reading") read.push(id);
          } else if (kind === "layer") layer.push(id);
          setPhase((now) => (now.kind === "document" && now.step === "checking" ? { ...now, checked: target } : now));
        }
        if (!live()) return;
        if (!read.length && !done.length && !layer.length) {
          setPhase({ kind: "document", step: "none" });
          return;
        }
        const chosen = read.slice(0, DOCUMENT_MAX_PAGES);
        const jobs = await planDocumentJobs(chosen, async (ids) => (await engine.extractPages(ids.map(pageOfId).filter((target) => target > 0))).byteLength);
        if (!live()) return;
        setPhase({ kind: "document", step: "ready", read: chosen, ready: done, layer, jobs, credits: ocrJobsCredits(jobs.map((job) => job.length)), more: read.length - chosen.length });
      })().catch((error) => {
        if (!live()) return;
        setPhase({ kind: "closed" });
        notify("error", "The pages could not be checked", readFailure(error).message);
      });
    },
    [documentRun, guest, windowed, engine, agreement, pageCount, classify, idOf, pageOfId, notify],
  );

  /** Reads the planned jobs three at a time and, with Searchable or Editable, turns each page's text into one operation. */
  const runDocument = React.useCallback(async () => {
    if (phase.kind !== "document" || phase.step !== "ready" || !engine) return;
    const plan = phase;
    const mode = documentMode;
    const fontId = mode === "layer" ? LAYER_FONT : font;
    setPhase({ kind: "closed" });
    documentEpoch.current += 1;
    const epoch = documentEpoch.current;
    const stopped = () => documentEpoch.current !== epoch;
    const ids = plan.jobs.flat();
    const total = ids.length;
    documentIds.current = new Set(ids);
    setDocumentRun({ mode, total, done: 0, failed: 0, status: "running" });
    setReadsById((current) => {
      const next = { ...current };
      for (const id of ids) if (next[id]?.status !== "ready") next[id] = { status: "reading", step: "queued" };
      return next;
    });
    if (mode !== "read") {
      const entry = fonts.find((candidate) => candidate.id === fontId);
      if (entry) await registerEngineFont(engine, entry);
    }
    // One operation per page, one after another, while later pages are still being read.
    let placing = Promise.resolve();
    let placed = 0;
    const place = (id: number, lines: OcrTextLine[]) => {
      if (mode === "read") return;
      placing = placing
        .then(async () => {
          const target = pageOfId(id);
          if (stopped() || !target) return;
          const shown = visibleReadLines(lines, latestLayout(layoutsRef.current, target), pendingOf(target));
          if (!shown.length) return;
          const operation: EditorOperation = mode === "layer" ? { op: "addTextLayer", page: target, lines: shown } : { op: "convertOcrText", page: target, lines: shown, font: fontId };
          if (await apply(operation)) placed += 1;
        })
        .catch(() => undefined);
    };
    for (const id of mode === "convert" ? [...plan.ready, ...plan.layer] : mode === "layer" ? plan.ready : []) {
      const state = readsRef.current[pageOfId(id)];
      if (state?.status === "ready") place(id, state.lines);
    }
    const partial = new Map<number, number>();
    let settled = 0;
    let failed = 0;
    let refused: string | null = null;
    const report = () => {
      if (stopped()) return;
      const reading = [...partial.values()].reduce((sum, value) => sum + value, 0);
      setDocumentRun((current) => (current ? { ...current, done: Math.min(total, settled + reading), failed } : current));
    };
    let next = 0;
    const worker = async () => {
      while (!stopped() && refused === null && next < plan.jobs.length) {
        const index = next;
        next += 1;
        const group = plan.jobs[index].map((id) => ({ id, target: pageOfId(id) })).filter((entry) => entry.target > 0);
        if (!group.length) continue;
        try {
          const lines = await readPagesJob(
            engine,
            group.map((entry) => entry.target),
            (step) => {
              if (!stopped()) for (const entry of group) setReadOf(entry.id, { status: "reading", step });
            },
            stopped,
            ({ done }) => {
              partial.set(index, done);
              report();
            },
          );
          partial.delete(index);
          if (stopped()) return;
          for (const entry of group) {
            const found = lines.get(entry.target) ?? [];
            setReadOf(entry.id, { status: "ready", lines: found, source: "ocr" });
            place(entry.id, found);
          }
          settled += group.length;
          report();
        } catch (error) {
          partial.delete(index);
          if (error instanceof ReadCancelled || stopped()) return;
          const failure = readFailure(error);
          if (failure.agreement) {
            documentEpoch.current += 1;
            setDocumentRun(null);
            setAgreement("ai");
            setPhase({ kind: "agreement", reason: "ai" });
            return;
          }
          for (const entry of group) setReadOf(entry.id, { status: "failed", message: failure.message });
          settled += group.length;
          failed += group.length;
          if (error instanceof OcrRequestError && /insufficient_credits/i.test(error.code)) refused = failure.message;
          report();
        }
      }
    };
    await Promise.all(Array.from({ length: Math.min(DOCUMENT_JOBS_AT_ONCE, plan.jobs.length) }, () => worker()));
    await placing;
    const ended = documentEpoch.current === epoch;
    // Pages a stop or a refusal never started go back to unread.
    setReadsById((current) => {
      const next = { ...current };
      for (const id of ids) if (next[id]?.status === "reading") delete next[id];
      return next;
    });
    if (!ended) return;
    documentEpoch.current += 1;
    setDocumentRun(null);
    const read = settled - failed;
    if (refused) {
      notify("error", "Reading stopped", `${refused} ${read} of ${total} pages were read and keep their text.`);
      return;
    }
    const counted = (count: number) => `${count} page${count === 1 ? "" : "s"}`;
    const extra = failed ? ` ${counted(failed)} could not be read; nothing is charged for ${failed === 1 ? "it" : "them"}.` : "";
    if (mode === "read") notify(failed ? "info" : "success", "Pages read", `The text of ${counted(read)} is ready to select, copy, find and edit.${extra}`);
    else if (mode === "layer") notify(failed ? "info" : "success", "Pages made searchable", `${counted(placed)} now have searchable text. Undo removes it one page at a time.${extra}`);
    else notify(failed ? "info" : "success", "Pages made editable", `${counted(placed)} now have real text. Undo removes it one page at a time.${extra}`);
  }, [phase, engine, documentMode, font, fonts, pageOfId, pendingOf, apply, setReadOf, notify]);

  /** Stops a whole-document run: the jobs still running are cancelled; the pages read so far keep their text. */
  const stopDocument = React.useCallback(() => {
    documentEpoch.current += 1;
    setDocumentRun(null);
    const ids = documentIds.current;
    setReadsById((current) => {
      const next = { ...current };
      for (const id of ids) if (next[id]?.status === "reading") delete next[id];
      return next;
    });
    notify("info", "Reading stopped", "The pages read so far keep their text.");
  }, [notify]);

  // ---- dialog actions ----
  const close = React.useCallback(() => {
    outlineRun.current += 1;
    checkEpoch.current += 1;
    setPhase({ kind: "closed" });
  }, []);

  const approve = React.useCallback(
    (forDocument: boolean) => {
      if (phase.kind !== "cost") return;
      if (forDocument) {
        setAlways(true);
        writeAlways(documentId);
      }
      setPhase({ kind: "closed" });
      if (phase.object) runOutline(phase.page, phase.object);
      else {
        approved.current.add(idOf(phase.page));
        enqueue(phase.page);
      }
    },
    [phase, documentId, runOutline, enqueue],
  );

  /** Convert tab: read the page if needed, then add its text as a searchable layer or convert all of it. */
  const start = React.useCallback(() => {
    if (readsRef.current[page]?.status === "ready") {
      const state = readsRef.current[page] as Extract<ReadState, { status: "ready" }>;
      const lines = visibleReadLines(state.lines, latestLayout(layoutsRef.current, page), pendingOf(page));
      if (lines.length) setPhase({ kind: "choose", page, lines });
      return;
    }
    setChooseAfterRead(page);
    request(page, false);
  }, [page, request, pendingOf]);

  const finish = React.useCallback(async () => {
    if (phase.kind !== "choose" || !engine) return;
    const id = mode === "layer" ? LAYER_FONT : font;
    const entry = fonts.find((candidate) => candidate.id === id);
    if (entry) await registerEngineFont(engine, entry);
    const operation: EditorOperation = mode === "layer" ? { op: "addTextLayer", page: phase.page, lines: phase.lines } : { op: "convertOcrText", page: phase.page, lines: phase.lines, font };
    setPhase({ kind: "closed" });
    await apply(operation);
  }, [phase, engine, mode, font, fonts, apply]);

  const replaceOutline = React.useCallback(async () => {
    if (phase.kind !== "outline" || !phase.text.trim() || !engine) return;
    const entry = fonts.find((candidate) => candidate.id === font);
    if (entry) await registerEngineFont(engine, entry);
    const fill = phase.object.fill;
    const operation: EditorOperation = { op: "replaceObjectWithText", selector: phase.object.selector, text: phase.text.trim(), font, ...(fill ? { color: { r: fill[0], g: fill[1], b: fill[2] } } : {}) };
    setPhase({ kind: "closed" });
    await apply(operation);
  }, [phase, engine, fonts, font, apply]);

  const keepAndGo = React.useCallback(
    async (href: string) => {
      await guest?.keep().catch(() => false);
      window.location.assign(href);
    },
    [guest],
  );

  return { kinds, regions, reads, phase, setPhase, mode, setMode, font, setFont, close, approve, start, request, editLine, readOutline, findSource, pendingOf, finish, replaceOutline, keepAndGo, documentRun, documentMode, setDocumentMode, startDocument, runDocument, stopDocument };
}

/** The revision of the page's newest text layout this editor has read (-1 when none). */
function latestLayoutRevision(layouts: Record<string, PageTextLayout>, page: number): number {
  let best = -1;
  for (const key of Object.keys(layouts)) {
    const [owner, revision] = key.split(":").map(Number);
    if (owner === page && revision > best) best = revision;
  }
  return best;
}

/** The page's newest text layout this editor has read. */
export function latestLayout(layouts: Record<string, PageTextLayout>, page: number): PageTextLayout | null {
  let best: { revision: number; layout: PageTextLayout } | null = null;
  for (const [key, layout] of Object.entries(layouts)) {
    const [owner, revision] = key.split(":").map(Number);
    if (owner === page && (!best || revision > best.revision)) best = { revision, layout };
  }
  return best?.layout ?? null;
}

/** A map by page identity as a map by page number (pages in the order of `pageIds`). */
function byPage<T>(byId: Record<number, T>, pageIds: number[]): Record<number, T> {
  const out: Record<number, T> = {};
  pageIds.forEach((id, index) => {
    if (id in byId) out[index + 1] = byId[id];
  });
  return out;
}
