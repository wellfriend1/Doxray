"use client";

import * as React from "react";

import { Button } from "@/components/ui/button";
import { TooltipProvider } from "@/components/ui/tooltip";
import { OperationFeedback, type OperationFeedbackState } from "@/components/ui/operation-feedback";
import { studioRequest as browserRequest } from "@/components/document-editor/pdf-studio/host";
import { nativePdfClientKey } from "@/components/document-editor/native-pdf-editor-contracts";
import { PdfEngineClient, PdfEngineError, boxToCss, fileToImageData } from "@/components/document-editor/pdf-studio/pdf-engine-client";
import { PdfStudioCanvas } from "@/components/document-editor/pdf-studio/pdf-studio-canvas";
import { checkAppliedEdit, createEditQueue, looksLikePdf } from "@/components/document-editor/pdf-studio/pdf-studio-edit-guard";
import { usePdfStudioPageActions } from "@/components/document-editor/pdf-studio/use-pdf-studio-page-actions";
import { PdfStudioContextMenu, type StudioMenu, type StudioMenuCommands } from "@/components/document-editor/pdf-studio/pdf-studio-context-menu";
import { describe, pageOf } from "@/components/document-editor/pdf-studio/pdf-studio-describe";
import { PdfStudioDialogs, type OverflowChoice, type StudioDialog } from "@/components/document-editor/pdf-studio/pdf-studio-dialogs";
import { PdfStudioFindBar, usePdfStudioFind, type FindMatch } from "@/components/document-editor/pdf-studio/pdf-studio-find";
import { cssFamily, deleteStoredFont, engineFontId, fontBytes, fontsToSend, keepUploadedFont, loadCssFont, loadFontCatalog, loadGoogleFonts, loadStoredFonts, registerEngineFont, saveFontPayload, savesWithLibrary, storedFontEntry, uploadedFont, withMissingUploadsReplaced, type FontStoreState, type StoredFont } from "@/components/document-editor/pdf-studio/pdf-font-library";
import { FontStoreContext, FontUploadContext, type FontStoreControls, type FontUploadResult } from "@/components/document-editor/pdf-studio/pdf-studio-font-picker";
import {
  editedCenter,
  flipAbout,
  isObjectSelection,
  nearestByCenter,
  rotationAbout,
  selectionCssBox,
  selectionMoveOperation,
  selectionRect,
  selectionTransformOperation,
  userRect,
  type StudioSelection,
} from "@/components/document-editor/pdf-studio/pdf-studio-geometry";
import { download, downloadImage, fileToBase64, imageForDownload, openSource, useEditorScans } from "@/components/document-editor/pdf-studio/pdf-studio-editor-scans";
import { editorImageType, isEditorImageType } from "@/components/document-editor/pdf-studio/pdf-studio-image";
import {
  PdfStudioOverlay,
  contentObjectLabel,
  paragraphLogical,
  paragraphQuads,
  type MarkupSettings,
  type OverlayContextEvent,
  type OverlayRequest,
  type OverlayRequestInput,
  type TextSettings,
} from "@/components/document-editor/pdf-studio/pdf-studio-overlay";
import { usePrefillFields, useSnippets, type StudioSnippet } from "@/components/document-editor/pdf-studio/pdf-studio-prefill-panel";
import { PdfStudioProperties, type PropertiesTab } from "@/components/document-editor/pdf-studio/pdf-studio-properties";
import { PdfStudioRail, type RailTab } from "@/components/document-editor/pdf-studio/pdf-studio-rail";
import { PdfStudioRibbon, type RibbonTab, type StudioCommands } from "@/components/document-editor/pdf-studio/pdf-studio-ribbon";
import { PdfStudioStatusBar } from "@/components/document-editor/pdf-studio/pdf-studio-status-bar";
import { MARKUP_TOOLS, STAMPS } from "@/components/document-editor/pdf-studio/pdf-studio-tools";
import { usePdfStudioShortcuts } from "@/components/document-editor/pdf-studio/pdf-studio-shortcuts";
import { InlineEditContext, usePdfStudioEditState } from "./pdf-studio-inline-edit";
import { PageInteractionLayers, engineMessage, interactionPanel, usePdfStudioInteraction, usePdfStudioMaps } from "@/components/document-editor/pdf-studio/use-pdf-studio-interaction";
import { clampZoom, resolveZoom, stepZoom, CSS_PER_POINT, type ZoomMode } from "@/components/document-editor/pdf-studio/pdf-studio-zoom";
import { clearDraft, readDraft, readServerDraft, writeDraft, writeServerDraft } from "@/components/document-editor/pdf-studio/pdf-studio-drafts";
import type { EditorOperation, EditorTool, FontCatalogEntry, OperationReport, PageObjects, PageTextLayout, Rgb, RgbPaint, TextOverflowDetails, Transform } from "@/components/document-editor/pdf-studio/pdf-studio-types";
import { OVERFLOW_OPERATIONS, PAGE_STRUCTURE_OPERATIONS } from "@/components/document-editor/pdf-studio/pdf-studio-types";
import { changedPages } from "@/components/document-editor/pdf-studio/pdf-studio-refresh";
import { redactsWindows, windowedSaveList } from "@/components/document-editor/pdf-studio/pdf-studio-windows";
import { PdfStudioStructureDialog } from "@/components/document-editor/pdf-studio/pdf-studio-structure";
import { usePdfStudioStructure } from "@/components/document-editor/pdf-studio/pdf-studio-structure-controller";
import { rememberSavedFlash, takeSavedFlash } from "@/components/document-editor/pdf-studio/pdf-studio-saved-flash";
import { useStudioHost } from "@/components/document-editor/pdf-studio/host";
import { PdfStudioShareDialog, createEditorShareLink, shareFailureMessage, type ShareState } from "@/components/document-editor/pdf-studio/pdf-studio-share";
import { savePendingEditorFile } from "@/lib/pdf-editor/pending-upload";
import { documentContentErrorMessage } from "@/lib/document-content-errors";
import { PdfStudioSignatureBar, PdfStudioSigningDialogs, PdfStudioSigningPage, PdfStudioSigningPanel, signingCommands, usePdfStudioSigning, useSignaturePictureSize, type SigningContext } from "@/components/document-editor/pdf-studio/pdf-studio-signing";

/** Documents larger than this open as page windows (never downloaded whole). */
const WINDOWED_BYTES = 64 * 1024 * 1024;
const DEFAULT_FONT = "liberation-sans-regular";
/** Arrow-key nudges within this pause become one move. */
const NUDGE_SETTLE_MS = 450;

/** QF-3464: an operation with each font it names as the engine knows it (a standard font is its library face). */
function withEngineFonts(operation: EditorOperation, fonts: FontCatalogEntry[]): EditorOperation {
  const record = operation as unknown as Record<string, unknown>;
  let changed: Record<string, unknown> | null = null;
  for (const key of ["font", "fallbackFont"]) {
    const value = record[key];
    if (typeof value !== "string") continue;
    const id = engineFontId(fonts, value);
    if (id !== value) changed = { ...(changed ?? record), [key]: id };
  }
  return (changed ?? record) as unknown as EditorOperation;
}

type SaveResult = {
  version?: { id: string; versionNumber: number };
  domainCode?: string;
  message?: string;
  /** QF-3682: the uploaded faces the save embedded, kept in the person's fonts (or why not). */
  keptFonts?: Array<{ fontId: string; family: string; kept: boolean; reason?: string; font?: StoredFont }>;
};
/** After an edit of the selection: select the same object (or paragraph) again in the page's new maps. */
/** `objectKind`: a content object is selected again among objects of its own kind (a text run, not the group around it). */
type Reselect = { page: number; kind: StudioSelection["kind"]; center: [number, number]; objectKind?: string };

/** Panels start open when the window has room for them (the skeleton draws the same frame). */
function initialPanels() {
  const width = typeof window === "undefined" ? 1440 : window.innerWidth;
  return { rail: width >= 768, properties: width >= 1024 };
}

/** The edited file's name: the title as a PDF name, marked edited when it has edits. */
export function editedFileName(title: string, edited: boolean) {
  const stem = title.replace(/\.pdf$/i, "").trim() || "document";
  return `${stem}${edited ? " (edited)" : ""}.pdf`;
}

/**
 * A PDF opened from this browser, not from Documents (QF-3465): a guest on `/tools/document-editor` edits it here and
 * downloads the result; saving and sharing need an account (`signInHref`, `signUpHref`).
 */
export type LocalEditorSource = { file: File; signInHref: string; signUpHref: string; backHref: string };

export function PdfStudioEditor({ documentId, versionId, versionNumber, title, local = null }: { documentId: string; versionId: string; versionNumber: number; title: string; local?: LocalEditorSource | null }) {
  const { router, paths: hostPaths } = useStudioHost();
  const [engine, setEngine] = React.useState<PdfEngineClient | null>(null);
  const [status, setStatus] = React.useState<"loading" | "ready" | "failed">("loading");
  const [loadError, setLoadError] = React.useState<string | null>(null);
  const [sizes, setSizes] = React.useState<[number, number][]>([]);
  const [zoomMode, setZoomMode] = React.useState<ZoomMode>("auto");
  const [viewportSize, setViewportSize] = React.useState<{ width: number; height: number } | null>(null);
  const [viewMode, setViewMode] = React.useState<"continuous" | "single">("continuous");
  const [tool, setToolState] = React.useState<EditorTool>("editText");
  const [shape, setShape] = React.useState<"rectangle" | "ellipse" | "line">("rectangle");
  const [feedback, setFeedback] = React.useState<OperationFeedbackState | null>(null);
  const { operations, step, history, updateHistory, inlineEdit } = usePdfStudioEditState(setFeedback);
  const [reports, setReports] = React.useState<OperationReport[]>([]);
  /**
   * Per-page revisions: an edit, undo or redo bumps only the pages it changed
   * (a page-structure change re-indexes the pages after it), so the other
   * pages keep their raster, thumbnail, text layout and object map.
   */
  const [pageRevisions, setPageRevisions] = React.useState<Record<number, number>>({});
  /** Every applied change, for readings that follow any edit (memory). */
  const [edits, setEdits] = React.useState(0);
  const revisionCounter = React.useRef(0);
  const revisionOf = React.useCallback((page: number) => pageRevisions[page] ?? 0, [pageRevisions]);
  const [busy, setBusy] = React.useState(false);
  /** QF-4403: saved, waiting for the editor to reopen on the new version (it remounts, keyed by the version). */
  const [reopening, setReopening] = React.useState(false);
  React.useEffect(() => {
    if (!reopening) return;
    // The refresh normally remounts the editor within a moment; if the new version never arrives, load it fully.
    const timer = window.setTimeout(() => window.location.reload(), 20_000);
    return () => window.clearTimeout(timer);
  }, [reopening]);
  const [visible, setVisible] = React.useState<Set<number>>(() => new Set([1]));
  const [currentPage, setCurrentPage] = React.useState(1);
  const [transforms, setTransforms] = React.useState<Record<number, Transform>>({});
  const touchPages = React.useCallback((pages: number[], geometry = true) => {
    revisionCounter.current += 1;
    const revision = revisionCounter.current;
    setPageRevisions((current) => {
      const next = { ...current };
      for (const page of pages) next[page] = revision;
      return next;
    });
    if (geometry) setTransforms((current) => { // QF-9040: an edit that keeps the page geometry keeps its transform.
      if (!pages.some((page) => page in current)) return current;
      const next = { ...current };
      for (const page of pages) delete next[page];
      return next;
    });
    setEdits((value) => value + 1);
  }, []);
  const [layouts, setLayouts] = React.useState<Record<string, PageTextLayout>>({});
  const [objects, setObjects] = React.useState<Record<string, PageObjects>>({});
  const [selection, setSelection] = React.useState<StudioSelection | null>(null);
  const [reselect, setReselect] = React.useState<Reselect | null>(null);
  const [fonts, setFonts] = React.useState<FontCatalogEntry[]>([]);
  /** QF-3682: the person's stored fonts in this session (read once; signed out, uploads stay in this browser). */
  const [fontStore, setFontStore] = React.useState<FontStoreState>(local ? { status: "signed-out" } : { status: "loading" });
  const [font, setFont] = React.useState(DEFAULT_FONT);
  const [fontSize, setFontSize] = React.useState(12);
  const [color, setColor] = React.useState<Rgb>({ r: 0.122, g: 0.161, b: 0.216 });
  const [markupColor, setMarkupColor] = React.useState<RgbPaint>({ r: 1, g: 0.85, b: 0 });
  const [stampLabel, setStampLabel] = React.useState(STAMPS[0]);
  const [signature, setSignature] = React.useState<StudioSnippet | null>(null);
  const [dialog, setDialog] = React.useState<StudioDialog | null>(null);
  const [windowed, setWindowed] = React.useState(false);
  const [imageSource, setImageSource] = React.useState<{ type: string; original: ArrayBuffer } | null>(null); // QF-9082: an opened image
  /** Pages of the opened version (a windowed save replays structure from it). */
  const [sourcePages, setSourcePages] = React.useState(0);
  const [footprint, setFootprint] = React.useState<{ liveWindows: number; heldBytes: number; wasmBytes: number; recycles: number } | null>(null);
  const [align, setAlign] = React.useState<"left" | "center" | "right">("left");
  const [pendingText, setPendingText] = React.useState<string | null>(null);
  const [draftOffer, setDraftOffer] = React.useState<EditorOperation[] | null>(null);
  const [autosave, setAutosave] = React.useState<"idle" | "server" | "saved" | "unavailable">("idle");
  const [saving, setSaving] = React.useState(false);
  const [savedVersion, setSavedVersion] = React.useState<{ id: string; versionNumber: number } | null>(null);
  const [panel, setPanel] = React.useState<PropertiesTab>("properties");
  const [ribbonTab, setRibbonTab] = React.useState<RibbonTab>("home");
  const [ribbonCollapsed, setRibbonCollapsed] = React.useState(false);
  const [railTab, setRailTab] = React.useState<RailTab>("pages");
  const [panels, setPanels] = React.useState(initialPanels);
  const showPanel = React.useCallback((name: "rail" | "properties", open: boolean) => setPanels((current) => ({ ...current, [name]: open })), []);
  const togglePanel = React.useCallback((name: "rail" | "properties") => setPanels((current) => ({ ...current, [name]: !current[name] })), []);
  const [menu, setMenu] = React.useState<StudioMenu | null>(null);
  const [request, setRequest] = React.useState<OverlayRequest | null>(null);
  const [nudge, setNudge] = React.useState<{ dx: number; dy: number } | null>(null);
  const nudgeTimer = React.useRef<number | null>(null);
  const requestCounter = React.useRef(0);
  const sizesRef = React.useRef<[number, number][]>([]);
  const viewport = React.useRef<HTMLDivElement>(null);
  const pageElements = React.useRef(new Map<number, HTMLDivElement>());
  const ratios = React.useRef(new Map<number, number>());
  const imageInput = React.useRef<HTMLInputElement>(null);
  const pdfInput = React.useRef<HTMLInputElement>(null);
  const pdfResolver = React.useRef<((file: File | null) => void) | null>(null);
  const imageResolver = React.useRef<((file: File | null) => void) | null>(null);
  const zoom = resolveZoom(zoomMode, viewportSize, sizes[currentPage - 1] ?? sizes[0] ?? null);
  const cssPerPoint = zoom * CSS_PER_POINT;
  const active = operations.slice(0, step);
  const prefill = usePrefillFields(title);
  const snippets = useSnippets();
  const author = prefill.fields?.find((field) => field.id === "name")?.value ?? null;
  const ask = React.useCallback(<T,>(make: (resolve: (value: T) => void) => StudioDialog) => new Promise<T>((resolve) => setDialog(make(resolve))), []);
  const ready = status === "ready";
  const signing = usePdfStudioSigning({ engine, ready, guest: Boolean(local), documentId, versionId, windowed, edits }); // QF-9121: signatures

  React.useEffect(() => {
    sizesRef.current = sizes;
  }, [sizes]);

  const setTool = React.useCallback((next: EditorTool) => {
    setToolState(next);
    setSelection(null);
    setTextRange(null);
    setNudge(null);
  }, []);

  // ---- open ----
  React.useEffect(() => {
    const client = new PdfEngineClient();
    let cancelled = false;
    (async () => {
      // The version size decides the mode before any PDF byte is fetched.
      const meta = local ? null : await fetch(`/api/documents/${encodeURIComponent(documentId)}`, { credentials: "same-origin" })
        .then((reply) => (reply.ok ? (reply.json() as Promise<{ document?: { currentVersion?: { id: string; sizeBytes: string; mimeType?: string } | null; version?: { id: string; sizeBytes: string; mimeType?: string } | null } }>) : null))
        .catch(() => null);
      const current = meta?.document?.currentVersion ?? meta?.document?.version ?? null;
      const length = current && current.id === versionId ? Number(current.sizeBytes) : 0;
      const imageType = local ? editorImageType(local.file) : current && isEditorImageType(current.mimeType) ? current.mimeType!.toLowerCase() : null;
      let opened: { pageCount: number; pageSizes: [number, number][] };
      if (local) {
        // A guest's PDF from this browser (QF-3465): opened whole, never uploaded.
        opened = await openSource(client, await local.file.arrayBuffer(), imageType, setImageSource);
        if (cancelled) return;
        setEngine(client);
        setSizes(opened.pageSizes);
        setStatus("ready");
        return;
      }
      if (length > WINDOWED_BYTES && !imageType) {
        // A large document is never downloaded whole: the worker fetches
        // one-page windows of the pages on screen from the server.
        const base = `/api/document-platform/editor/documents/${encodeURIComponent(documentId)}/versions/${encodeURIComponent(versionId)}`;
        const indexResponse = await fetch(`${base}/pdf-index`, { credentials: "same-origin" });
        if (!indexResponse.ok) throw new Error("The pages could not be loaded. Reload the editor to try again.");
        const index = (await indexResponse.json()) as { pageCount: number; pageSizes: [number, number][] };
        opened = await client.openWindowed(`${base}/pdf-pages/{page}`, index.pageCount, index.pageSizes);
        if (cancelled) return;
        setWindowed(true);
        setSourcePages(index.pageCount);
      } else {
        const response = await fetch(`/api/documents/${encodeURIComponent(documentId)}/content?versionId=${encodeURIComponent(versionId)}`, { credentials: "same-origin" });
        if (!response.ok) throw new Error(documentContentErrorMessage(response.status, "The PDF could not be downloaded. Try again in a moment."));
        opened = await openSource(client, await response.arrayBuffer(), imageType, setImageSource);
      }
      if (cancelled) return;
      setEngine(client);
      setSizes(opened.pageSizes);
      setStatus("ready");
      const saved = takeSavedFlash(documentId);
      if (saved !== null) {
        setFeedback({ tone: "success", title: `Saved as version ${saved}`, message: "Your edits are saved in a new version. The original is unchanged." });
      }
      const server = await readServerDraft(documentId, versionId);
      const draft = server?.length ? server : (await readDraft(documentId, versionId))?.operations ?? null;
      if (!cancelled && draft?.length) setDraftOffer(draft);
    })().catch((error: Error) => {
      if (cancelled) return;
      setStatus("failed");
      setLoadError(error.message);
    });
    void loadFontCatalog().then((catalog) => {
      if (cancelled) return;
      setFonts((current) => [...current.filter((font) => font.origin === "upload" || font.origin === "google"), ...catalog]);
      // QF-3464: the Google Fonts catalogue joins the list once its index has loaded (each face loads when used).
      void loadGoogleFonts().then((google) => {
        if (!cancelled) setFonts((current) => [...current.filter((font) => font.origin !== "google"), ...google]);
      }).catch(() => undefined);
    }).catch(() => undefined);
    return () => {
      cancelled = true;
      client.terminate();
    };
    // A local file opens once; its identity is the File itself.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [documentId, versionId, local?.file]);

  // QF-3682: the person's stored fonts join the list once per session, first in the picker; a draft that names
  // one finds it under the same id. Signed out there is no request at all.
  React.useEffect(() => {
    if (local) {
      setFontStore({ status: "signed-out" });
      return;
    }
    const controller = new AbortController();
    void loadStoredFonts(controller.signal).then((result) => {
      if (result.status !== "ready") {
        setFontStore(result);
        return;
      }
      setFontStore({ status: "ready", limits: result.limits });
      const entries = result.fonts.map(storedFontEntry);
      setFonts((current) => [
        ...entries.filter((entry) => !current.some((known) => known.id === entry.id)),
        ...current.map((known) => {
          const stored = entries.find((entry) => entry.id === known.id);
          return stored && !known.storedId ? { ...known, storedId: stored.storedId } : known;
        }),
      ]);
    }).catch(() => undefined);
    return () => controller.abort();
  }, [local]);

  const fontEntry = fonts.find((entry) => entry.id === font) ?? null;
  React.useEffect(() => {
    if (engine && fontEntry) {
      void registerEngineFont(engine, fontEntry);
      void loadCssFont(fontEntry);
    }
  }, [engine, fontEntry]);

  // ---- page maps (per revision) ----
  const onVisible = React.useCallback((page: number, isVisible: boolean, ratio: number) => {
    ratios.current.set(page, isVisible ? ratio : 0);
    setVisible((current) => {
      if (current.has(page) === isVisible) return current;
      const next = new Set(current);
      if (isVisible) next.add(page);
      else next.delete(page);
      return next;
    });
    let best = 0;
    let bestPage = 0;
    for (const [candidate, value] of ratios.current) {
      if (value > best) {
        best = value;
        bestPage = candidate;
      }
    }
    if (bestPage) setCurrentPage(bestPage);
  }, []);

  const layersOpen = panels.rail && railTab === "layers";
  // QF-9040, QF-9043: the page maps the tools use, read ahead once the editor is warm (use-pdf-studio-maps.ts).
  const mapPages = React.useMemo(() => (viewMode === "single" ? [currentPage] : [...visible].sort((a, b) => a - b)), [viewMode, currentPage, visible]);
  const { annotations, annotationsUnavailable, latest } = usePdfStudioMaps({ engine, ready: status === "ready", pages: mapPages, pageCount: sizes.length, tool, layersPage: layersOpen ? currentPage : null, revisionOf, transforms, setTransforms, layouts, setLayouts, objects, setObjects, fonts, font });

  // An edited object (or restyled paragraph) is selected again once its page's new map arrives.
  if (reselect && reselect.kind !== "annotation") {
    const key = `${reselect.page}:${revisionOf(reselect.page)}`;
    if (reselect.kind === "paragraph") {
      const layout = layouts[key];
      if (layout) {
        const found = nearestByCenter(layout.paragraphs.map((paragraph, index) => ({ bounds: paragraph.bbox, index })), reselect.center, 72);
        setSelection(found ? { kind: "paragraph", page: reselect.page, index: found.index } : null);
        setReselect(null);
      }
    } else {
      const found = objects[key];
      if (found) {
        const all = reselect.kind === "image" ? found.images : reselect.kind === "vector" ? found.vectors : found.objects ?? [];
        const sameKind = reselect.objectKind ? (found.objects ?? []).filter((object) => object.selector.kind === reselect.objectKind) : [];
        const candidates = reselect.kind === "object" && sameKind.length ? sameKind : all;
        const item = nearestByCenter<(typeof candidates)[number]>(candidates, reselect.center);
        const lifted = !item && reselect.kind === "image" ? nearestByCenter((found.objects ?? []).filter((object) => object.selector.kind === "image"), reselect.center) : null;
        setSelection(item ? ({ kind: reselect.kind, page: reselect.page, item } as StudioSelection) : lifted ? { kind: "object", page: reselect.page, item: lifted } : null);
        setReselect(null);
      }
    }
  }

  // Page fonts open in the matching library face while being edited.
  const libraryCssFamily = React.useCallback(
    (page: number) => (resource: string) => {
      const layout = layouts[`${page}:${revisionOf(page)}`];
      const match = layout?.fonts.find((candidate) => candidate.resource === resource)?.libraryMatch?.font;
      const entry = fonts.find((candidate) => candidate.id === match);
      if (!entry) return null;
      void loadCssFont(entry);
      return cssFamily(entry.id);
    },
    [layouts, revisionOf, fonts],
  );

  // ---- autosave ----
  React.useEffect(() => {
    if (status !== "ready" || draftOffer || local) return;
    const timer = window.setTimeout(() => {
      const list = operations.slice(0, step);
      void writeServerDraft(documentId, versionId, list, windowed).then(async (onServer) => {
        const local = await writeDraft(documentId, versionId, list);
        setAutosave(onServer ? "server" : local ? "saved" : "unavailable");
      });
    }, 1200);
    return () => window.clearTimeout(timer);
  }, [operations, step, status, documentId, versionId, draftOffer, windowed, local]);

  // Memory held for a windowed document (shown in the status bar).
  React.useEffect(() => {
    if (!engine || !windowed) return;
    const read = () => void engine.footprint().then(setFootprint).catch(() => undefined);
    read();
    const timer = window.setInterval(read, 4000);
    return () => window.clearInterval(timer);
  }, [engine, windowed, edits]);

  // ---- applying ----
  // QF-9402: edits run one at a time, and wait while a save is reading the document.
  const editQueue = React.useMemo(() => createEditQueue(), []);
  const applyUnqueued = React.useCallback(
    async (requested: EditorOperation): Promise<OperationReport | false> => {
      if (!engine || !(await signing.signatures.confirmEdit())) return false; // QF-9123: the first edit of a signed PDF asks plainly
      setBusy(true);
      setFeedback(null);
      let operation = requested;
      try {
        // Fonts the operation names must be in the engine first (QF-3464: any face, under the id the engine uses).
        // QF-5213: every font an operation names (a text object's fallback, a replacement's face) is registered.
        const named = operation as unknown as { font?: unknown; fallbackFont?: unknown };
        const needed = [typeof named.font === "string" ? named.font : null, typeof named.fallbackFont === "string" ? named.fallbackFont : null, "noto-sans-regular", "dejavu-sans-regular"];
        for (const id of needed) {
          const entry = id ? fonts.find((candidate) => candidate.id === id) : null;
          if (entry) await registerEngineFont(engine, entry);
        }
        operation = withEngineFonts(operation, fonts);
        // Text that does not fit is never applied silently (QF-2576): the
        // user chooses how to place it, and the choice is recorded in the
        // operation the server replays.
        let applied: Awaited<ReturnType<PdfEngineClient["apply"]>> | null = null;
        while (!applied) {
          try {
            applied = await engine.apply(operation, true);
          } catch (error) {
            if (!(error instanceof PdfEngineError) || error.code !== "EDITOR_TEXT_OVERFLOW" || !OVERFLOW_OPERATIONS.has(operation.op)) throw error;
            const tried = ("overflow" in operation && operation.overflow) || "refuse";
            setBusy(false);
            const choice = await ask<OverflowChoice | null>((resolve) => ({ kind: "overflow", page: pageOf(operation), tried, details: (error.details ?? {}) as TextOverflowDetails, resolve }));
            if (!choice) {
              setFeedback({ tone: "info", title: "The edit was not applied", message: "Nothing changed on the page. Your text is still in the editor." });
              return false;
            }
            setBusy(true);
            operation = { ...operation, overflow: choice } as EditorOperation;
          }
        }
        const { report, step: next, pageCount } = applied;
        // QF-9402: a page-structure result is checked against what the edit must have done; a result that disagrees
        // goes back to the step before, so the document is never left broken.
        const problem = windowed ? null : await checkAppliedEdit(engine, operation, sizesRef.current, next, history.current.operations);
        if (problem) {
          setFeedback({ tone: "error", title: "The edit was not applied", message: `Wellfriend checked the result and put the document back as it was (${problem}). Nothing changed. Try again, or tell support if it keeps happening.` });
          return false;
        }
        // A windowed save replays insertions page by page: the recorded
        // operation names the pages it inserted.
        if (windowed && operation.op === "insertPages" && operation.pages.length === 0) {
          operation = { ...operation, pages: Array.from({ length: Math.max(0, pageCount - sizesRef.current.length) }, (_, index) => index + 1) };
        }
        // The engine's history position is the truth: the list is cut there
        // (QF-2613). A closure's `step` is stale when edits are applied in a
        // loop (restoring a draft, Replace all) and would overwrite them.
        const recorded = operation;
        updateHistory([...history.current.operations.slice(0, next - 1), recorded], next);
        setReports((current) => [...current.slice(0, next - 1), report]);
        if (pageCount !== sizesRef.current.length || PAGE_STRUCTURE_OPERATIONS.has(operation.op) || operation.op === "rotatePage") {
          const fresh = await engine.pageSizes();
          sizesRef.current = fresh;
          setSizes(fresh);
        }
        // Only the pages the edit changed repaint and re-read their maps.
        touchPages(changedPages([{ operation, report }], Math.max(pageCount, sizes.length)), pageCount !== sizes.length || PAGE_STRUCTURE_OPERATIONS.has(operation.op) || operation.op === "rotatePage");
        // An edit of the selected object keeps it selected (in the page's new map).
        const center = isObjectSelection(selection) ? editedCenter(selection, operation) : null;
        const restyled = selection?.kind === "paragraph" && operation.op === "restyleText" && operation.page === selection.page ? layouts[`${selection.page}:${pageRevisions[selection.page] ?? 0}`]?.paragraphs[selection.index]?.bbox : null;
        if (selection && center)
          setReselect({ page: selection.page, kind: selection.kind, center, objectKind: selection.kind === "object" ? (operation.op === "replaceObjectWithText" ? "text" : selection.item.selector.kind) : undefined });
        else if (selection && restyled) setReselect({ page: selection.page, kind: "paragraph", center: [(restyled[0] + restyled[2]) / 2, (restyled[1] + restyled[3]) / 2] });
        setSelection(null);
        setPendingText(null);
        const notes = report.notes?.filter(Boolean) ?? [];
        setFeedback({ tone: notes.length ? "info" : "success", title: describe(operation), message: notes.join(" ") || "Applied. Save to create a new version." });
        return report; // QF-9043: the caller selects a comment the edit added (its `annotation` reference).
      } catch (error) {
        const engineError = error instanceof PdfEngineError ? error : null;
        setFeedback({ tone: "error", title: "The edit was not applied", message: engineError ? engineMessage(engineError) : (error as Error).message });
        return false;
      } finally {
        setBusy(false);
      }
    },
    [engine, fonts, sizes.length, ask, windowed, touchPages, layouts, pageRevisions, selection, signing.signatures.confirmEdit, updateHistory],
  );
  const applyNow = React.useCallback((requested: EditorOperation) => editQueue.run(() => applyUnqueued(requested)), [editQueue, applyUnqueued]);

  // QF-9040 to QF-9045: previews around every edit, the brush, the eraser, text ranges and multi-selections.
  const interaction = usePdfStudioInteraction({ applyNow, revisionCounter, pageElements, transforms, cssPerPoint, selection, setSelection, reselect, setReselect, tool, setToolState, currentPage, revisionOf, layouts, objects, annotations, annotationsUnavailable, latest, setFeedback, setNudge });
  const { apply, textRange, setTextRange, previews, deleteSelection, selectGroup, selectAll, copyRange, selectionLabel } = interaction;
  const ocr = useEditorScans({ engine, currentPage, pageCount: sizes.length, windowed, operations: active, visible, revisionOf, layouts, objects, ready, busy, tool, fonts, documentId, local, selection, apply, setFeedback, setSelection, reselectImage: (page, center) => setReselect({ page, kind: "image", center }), keep: keepEditedForSignIn });

  const goTo = React.useCallback(
    async (target: number) => {
      if (!engine || target < 0 || target > operations.length || busy) return;
      setBusy(true);
      try {
        const { pageCount } = await engine.goTo(target, operations);
        // The steps between the two positions name the pages they changed.
        const from = Math.min(step, target);
        const crossed = operations.slice(from, Math.max(step, target)).map((operation, index) => ({ operation, report: reports[from + index] }));
        updateHistory(history.current.operations, target);
        if (pageCount !== sizes.length || crossed.some(({ operation }) => PAGE_STRUCTURE_OPERATIONS.has(operation.op) || operation.op === "rotatePage")) setSizes(await engine.pageSizes());
        touchPages(changedPages(crossed, Math.max(pageCount, sizes.length)), pageCount !== sizes.length || crossed.some(({ operation }) => PAGE_STRUCTURE_OPERATIONS.has(operation.op) || operation.op === "rotatePage"));
        setSelection(null);
        setTextRange(null);
      } finally {
        setBusy(false);
      }
    },
    [engine, operations, reports, step, busy, sizes.length, touchPages, updateHistory],
  );

  async function restoreDraft() {
    // QF-3682: a face the draft names that is no longer in the person's fonts falls back to the default font.
    const { operations: draft, missing } = withMissingUploadsReplaced(draftOffer ?? [], fonts, DEFAULT_FONT);
    setDraftOffer(null);
    let restored = true;
    for (const operation of draft) {
      const ok = await apply(operation);
      if (!ok) {
        restored = false;
        break;
      }
    }
    if (restored && missing.length) {
      setFeedback({ tone: "info", title: missing.length === 1 ? "A font of your draft was removed" : "Fonts of your draft were removed", message: `Your draft used ${missing.length === 1 ? "an uploaded font that is" : `${missing.length} uploaded fonts that are`} no longer in your fonts, so that text uses Liberation Sans instead. Upload the font again and choose it to use it.` });
    }
  }

  // ---- navigation ----
  const scrollToPage = React.useCallback((page: number, offset = 0) => {
    const element = pageElements.current.get(page);
    const container = viewport.current;
    if (!element || !container) return;
    // Scroll the canvas only, never the dashboard around the editor.
    const top = element.getBoundingClientRect().top - container.getBoundingClientRect().top + container.scrollTop - 16 + offset;
    container.scrollTo({ top, behavior: "smooth" });
  }, []);

  const goToPage = React.useCallback(
    (page: number, offset = 0) => {
      const target = Math.max(1, Math.min(sizes.length, page));
      if (!target) return;
      setCurrentPage(target);
      if (viewMode === "continuous") scrollToPage(target, offset);
      else if (offset && viewport.current) viewport.current.scrollTo({ top: Math.max(0, offset), behavior: "smooth" });
    },
    [sizes.length, viewMode, scrollToPage],
  );

  const revealMatch = React.useCallback(
    (match: FindMatch) => {
      const transform = transforms[match.page];
      const rect = match.rects[0];
      const offset = transform && rect ? Math.max(0, boxToCss(transform, rect, cssPerPoint).top - 120) : 0;
      goToPage(match.page, offset);
    },
    [transforms, cssPerPoint, goToPage],
  );
  const reportFind = React.useCallback((title: string, message: string) => setFeedback({ tone: "success", title, message }), []);
  const find = usePdfStudioFind({ engine, pageCount: sizes.length, pageRevisions, apply, onReveal: revealMatch, onReport: reportFind, extra: ocr.findSource });

  // ---- selection edits ----
  function transformSelection(kind: "rotate" | "flip", degrees = 90) {
    if (!isObjectSelection(selection)) return;
    const rect = selectionRect(selection);
    void apply(selectionTransformOperation(selection, kind === "rotate" ? rotationAbout(rect, degrees) : flipAbout(rect, "horizontal")));
  }

  /** Arrow keys: 1 pt (Shift: 10 pt) in the direction pressed; a burst of presses is one move. */
  function nudgeSelection(dx: number, dy: number) {
    if (!isObjectSelection(selection) || busy) return;
    const next = { dx: (nudge?.dx ?? 0) + dx, dy: (nudge?.dy ?? 0) + dy };
    setNudge(next);
    if (nudgeTimer.current) window.clearTimeout(nudgeTimer.current);
    const target = selection;
    nudgeTimer.current = window.setTimeout(() => {
      nudgeTimer.current = null;
      setNudge(null);
      const transform = transforms[target.page];
      if (!transform || (!next.dx && !next.dy)) return;
      const box = selectionCssBox(target, transform, cssPerPoint);
      const moved = { ...box, left: box.left + next.dx * cssPerPoint, top: box.top + next.dy * cssPerPoint };
      void apply(selectionMoveOperation(target, userRect(transform, box, cssPerPoint), userRect(transform, moved, cssPerPoint)));
    }, NUDGE_SETTLE_MS);
  }

  // QF-4403: closing the file chooser without a file resolves the pending choice (it stayed pending for ever, so a
  // placed image or inserted PDF never finished and the next choice raced it).
  React.useEffect(() => {
    const inputs: Array<[HTMLInputElement | null, React.RefObject<((file: File | null) => void) | null>]> = [[imageInput.current, imageResolver], [pdfInput.current, pdfResolver]];
    const cleanups = inputs.map(([input, resolver]) => {
      if (!input) return () => undefined;
      const cancel = () => {
        resolver.current?.(null);
        resolver.current = null;
      };
      input.addEventListener("cancel", cancel);
      return () => input.removeEventListener("cancel", cancel);
    });
    return () => cleanups.forEach((cleanup) => cleanup());
  }, []);

  /** QF-4403: a page's geometry on demand (a click on a page that just scrolled into view, before its info arrived). */
  async function needTransform(page: number): Promise<Transform | null> {
    if (transforms[page]) return transforms[page];
    if (!engine) return null;
    try {
      const info = await engine.pageInfo(page);
      setTransforms((current) => ({ ...current, [page]: info.transform72 }));
      return info.transform72;
    } catch {
      return null;
    }
  }

  function chooseImage(): Promise<File | null> {
    return new Promise((resolve) => {
      imageResolver.current = resolve;
      imageInput.current?.click();
    });
  }

  async function requestImage() {
    const file = await chooseImage();
    if (!file) return null;
    return fileToImageData(file, false);
  }

  async function replaceSelectedImage() {
    if (selection?.kind !== "image" || !selection.item.image) return;
    const file = await chooseImage();
    if (!file) return;
    // JPEG stays JPEG; PNG, WebP and other formats become PNG (transparency kept).
    const image = await fileToImageData(file, false);
    await apply({ op: "replaceImage", selector: selection.item.image.selector, image: { mimeType: image.mimeType, base64: image.base64 } });
  }

  function requestLink() {
    return ask<{ url?: string; targetPage?: number } | null>((resolve) => ({ kind: "link", pageCount: sizes.length, resolve }));
  }

  function requestNote() {
    return ask<string | null>((resolve) => ({ kind: "note", resolve }));
  }

  async function newSignature() {
    const created = await ask<{ base64: string; width: number; height: number; label: string } | null>((resolve) => ({ kind: "signature", resolve }));
    if (!created) return;
    const saved = await snippets.add("SIGNATURE", created.label, created.base64);
    const chosen = saved ?? { id: "unsaved", kind: "SIGNATURE" as const, label: created.label, value: created.base64, updatedAt: new Date().toISOString() };
    setSignature(chosen);
    setTool("sign");
    setFeedback({ tone: "info", title: "Place your signature", message: saved ? "Saved to your account. Click or drag on the page." : "It could not be saved to your account, but you can place it now." });
  }

  // ---- pages ----
  function choosePdf(): Promise<File | null> {
    return new Promise((resolve) => {
      pdfResolver.current = resolve;
      pdfInput.current?.click();
    });
  }

  const { rotatePage, insertFromFile, extractPage, movePageToPosition, duplicatePage, insertBlank } = usePdfStudioPageActions({ engine, apply, ask, windowed, title, sizes, setFeedback, choosePdf });

  // ---- save ----
  /**
   * Saves the edits as a new version. `stay` keeps this editor open on the old version (Share saves first and
   * shows the link before the editor moves to the new version); otherwise the editor reopens on the new one.
   */
  async function save({ stay = false, extra = [] }: { stay?: boolean; extra?: EditorOperation[] } = {}): Promise<{ id: string; versionNumber: number } | null> {
    if (!ready || saving || reopening || !(await inlineEdit.finish())) return null;
    if (local) {
      // A guest's edits stay in this browser: Save asks them to sign in, as Share does.
      void askSignIn();
      return null;
    }
    const active = [...history.current.operations.slice(0, history.current.step), ...extra]; // QF-9125: a certificate signature's picture is saved with the edits
    if (!active.length) return null;
    setSaving(true);
    setFeedback(null);
    // QF-9402: no edit starts while the save reads the document, and the one running finishes first.
    const releaseEdits = editQueue.hold();
    try {
      await editQueue.quiet();
      // QF-9402: what the engine would save is a PDF (header and trailer) before anything is sent.
      if (engine && !windowed && !looksLikePdf(await engine.bytes())) throw new Error("The edited document did not pass its integrity check, so it was not saved. Your edits are still here: undo the last one and try again.");
      // QF-3644: every Google or uploaded face the edits use goes with the save; the server embeds it in the new
      // version and records it there, so the saved PDF has the same fonts as a Download.
      const sending = fontsToSend(active as unknown as Array<Record<string, unknown>>, fonts);
      const payload = sending.length ? await saveFontPayload(sending) : { fonts: [] };
      if ("error" in payload) throw new Error(payload.error);
      const opened = await browserRequest(`/api/document-platform/editor/documents/${encodeURIComponent(documentId)}/pdf-session`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ sourceVersionId: versionId, idempotencyKey: nativePdfClientKey("pdf_open"), ...(windowed ? { windowed: true } : {}) }),
      });
      const session = (await opened.json().catch(() => ({}))) as { session?: { id: string }; inspection?: { signatures?: unknown[] }; domainCode?: string; message?: string };
      if (!opened.ok || !session.session) throw new Error(session.message ?? session.domainCode ?? "The document could not be opened for saving.");
      const signed = (session.inspection?.signatures?.length ?? 0) > 0;
      if (signed && !signing.signatures.editsAcknowledged() && !(await ask<boolean>((resolve) => ({ kind: "signed", resolve })))) return null;
      // A windowed save sends each page's edits to its window (page 1 inside
      // it, as the preview ran them) and the page structure as it was made.
      const edits = windowed ? { windows: windowedSaveList(sourcePages, active) } : { operations: { version: 1, operations: active } };
      if (windowed && redactsWindows(active)) {
        setFeedback({ tone: "info", title: "Saving the redaction", message: "The whole file is rewritten so the removed content exists nowhere in the new version. This takes longer than other saves." });
      }
      const response = await browserRequest(`/api/document-platform/editor/pdf-sessions/${encodeURIComponent(session.session.id)}/operation-lists`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          ...edits,
          ...(payload.fonts.length ? { fonts: payload.fonts } : {}),
          idempotencyKey: nativePdfClientKey("pdf_studio_save"),
          signatureInvalidationConfirmation: signed ? { confirmed: true, statementVersion: "wellfriend.pdf-signature-invalidation.v1" } : null,
        }),
      });
      const result = (await response.json().catch(() => ({}))) as SaveResult;
      if (!response.ok || !result.version) throw new Error([result.message, result.domainCode ? `(${result.domainCode})` : null].filter(Boolean).join(" ") || "The edits could not be saved.");
      await clearDraft(documentId, versionId);
      await writeServerDraft(documentId, versionId, [], windowed);
      setSavedVersion(result.version);
      rememberSavedFlash(documentId, result.version.versionNumber);
      // QF-3682: the uploaded faces the save embedded are now in the person's fonts (or the reason they are not).
      const kept = (result.keptFonts ?? []).filter((entry) => entry.kept && entry.font);
      if (kept.length) setFonts((current) => current.map((entry) => { const stored = kept.find((item) => item.fontId === entry.id); return stored?.font ? { ...entry, storedId: stored.font.id, removed: false } : entry; }));
      const notKept = (result.keptFonts ?? []).filter((entry) => !entry.kept).map((entry) => `${entry.family}: ${entry.reason ?? "not added to your fonts"}`);
      setFeedback({ tone: notKept.length ? "info" : "success", title: `Saved as version ${result.version.versionNumber}`, message: [sending.length ? `Your edits are saved in a new version, with ${sending.map((font) => font.family).join(", ")} embedded.` : "Your edits are saved in a new version. The original is unchanged.", ...notKept].join(" ") });
      if (!stay) {
        // QF-4403: the saved edits now live in the new version. Until the editor reopens on it, nothing is shown as
        // unsaved and nothing can be saved twice or edited against the old version (no stale state after Save).
        updateHistory([], 0);
        setBusy(true);
        setReopening(true);
        reopenOnSaved();
      }
      return result.version;
    } catch (error) {
      setFeedback({ tone: "error", title: "Not saved", message: (error as Error).message });
      if (stay) throw error;
      return null;
    } finally {
      releaseEdits();
      setSaving(false);
    }
  }

  function reopenOnSaved() {
    router.replace(hostPaths.editor(documentId));
    router.refresh();
  }

  // ---- download and share (QF-3465) ----
  /** The document as edited waits in this browser while a guest signs in (QF-3465; an image as the image, QF-9082). */
  async function keepEditedForSignIn() {
    return Boolean(local) && savePendingEditorFile(engine && ready && active.length ? (imageSource ? await imageForDownload(engine, imageSource, title, true) : new File([(await engine.bytes()) as BlobPart], editedFileName(title, true), { type: "application/pdf" })) : local!.file);
  }

  /** Download the PDF as edited now: the engine's own bytes, with every edit and embedded font, nothing uploaded. */
  async function downloadEdited() {
    if (!engine || !ready || reopening || !(await inlineEdit.finish())) return;
    const editCount = history.current.step;
    try {
      if (imageSource) return void setFeedback(await downloadImage(engine, imageSource, title, editCount));
      if (windowed) {
        // A large document is never held whole in the browser: the saved version downloads from Documents.
        if (editCount) {
          setFeedback({ tone: "info", title: "Save first to download", message: "This large PDF is edited page by page, so it downloads once your edits are saved. Save, then Download." });
          return;
        }
        const response = await fetch(`/api/documents/${encodeURIComponent(documentId)}/content?versionId=${encodeURIComponent(savedVersion?.id ?? versionId)}`, { credentials: "same-origin" });
        if (!response.ok) throw new Error(documentContentErrorMessage(response.status, "The PDF could not be downloaded. Try again in a moment."));
        download(await response.arrayBuffer(), editedFileName(title, false));
        return;
      }
      download(await engine.bytes(), editedFileName(title, editCount > 0));
      setFeedback({ tone: "success", title: "Downloaded", message: editCount ? `Your PDF with ${editCount} edit${editCount === 1 ? "" : "s"}, as it is on screen.` : "Your PDF, as it is on screen." });
    } catch (error) {
      setFeedback({ tone: "error", title: "Not downloaded", message: error instanceof PdfEngineError ? `${error.message} (${error.code})` : (error as Error).message });
    }
  }

  /**
   * QF-3464: a TrueType/OpenType file becomes a font of this session and the font for new text. QF-3682: signed in,
   * it is also kept in the person's fonts for later sessions; when it cannot be kept (signed out, fonts full, the
   * store unavailable) it still works in this session and the note says why.
   */
  const addUploadedFont = React.useCallback(async (file: File): Promise<FontUploadResult> => {
    // The outcome is said in the editor's feedback (the picker closes on anything but an error).
    // The title says the outcome (the feedback shows it); the sentence behind its info button says the rest.
    const noted = (title: string, message: string, tone: "success" | "info" = "info") => {
      setFeedback({ tone, title, message });
      return null;
    };
    const uploaded = await uploadedFont(file);
    if (typeof uploaded === "string") return uploaded;
    // QF-3646: the same file twice is one font; a different file with a family name already listed is told apart by its file name.
    let entry = uploaded;
    const known = fonts.find((font) => font.id === entry.id);
    if (known) {
      setFont(known.id);
      if (known.storedId && !known.removed) return noted(`${known.family} is already in your fonts`, "The same file is already kept, so nothing was uploaded. It is the font for new text.", "success");
      entry = known;
    } else {
      if (fonts.some((font) => font.family === entry.family && font.style === entry.style)) entry = { ...entry, family: `${entry.family} (${file.name.replace(/\.(ttf|otf)$/i, "")})` };
      setFonts((current) => [entry, ...current.filter((font) => font.id !== entry.id)]);
      setFont(entry.id);
      if (engine) {
        const ok = await registerEngineFont(engine, entry).catch(() => false);
        if (!ok) return "The editor could not read that font. Try another file.";
      }
    }
    if (local || fontStore.status === "signed-out") return noted(`${entry.family} works in this session only`, "Fonts you upload stay in this browser. Sign in to keep them for later sessions.");
    const outcome = await keepUploadedFont(file.name, await file.arrayBuffer());
    const added = entry;
    if (outcome.status === "kept" || outcome.status === "duplicate") {
      setFonts((current) => current.map((font) => (font.id === added.id ? { ...font, storedId: outcome.font.id, removed: false } : font)));
      if (outcome.status === "kept") {
        setFontStore((state) => (state.status === "ready" ? { status: "ready", limits: { ...state.limits, usedFonts: state.limits.usedFonts + 1, usedBytes: state.limits.usedBytes + outcome.font.sizeBytes } } : state));
      }
      return outcome.status === "kept"
        ? noted(`${added.family} is kept in your fonts`, "It is listed first in the font picker in your next sessions, on any device. Delete it there when you no longer need it.", "success")
        : noted(`${added.family} is already in your fonts`, "The same file is already kept, so nothing was added. It is the font for new text.", "success");
    }
    if (outcome.status === "refused") {
      // The server's fuller check found the file unusable: it leaves this session too.
      setFonts((current) => current.filter((font) => font.id !== added.id || Boolean(font.storedId)));
      setFont((current) => (current === added.id ? DEFAULT_FONT : current));
      return outcome.message;
    }
    if (outcome.status === "signed-out") {
      setFontStore({ status: "signed-out" });
      return noted(`${added.family} works in this session only`, "You're signed out, so it isn't kept. Sign in and upload it again to keep it for later sessions.");
    }
    return noted(`${added.family} works in this session only`, outcome.message);
  }, [engine, fonts, local, fontStore.status]);

  /**
   * QF-3682: deletes a stored font. A face this session uses (chosen, in the edits or in the draft on offer) is
   * loaded first and stays in the list marked "removed", so edits, Download and Save keep working.
   */
  const removeStoredFont = React.useCallback(async (entry: FontCatalogEntry): Promise<string | null> => {
    if (!entry.storedId) return null;
    const names = (operation: unknown) => {
      const record = operation as Record<string, unknown>;
      return record.font === entry.id || record.fallbackFont === entry.id;
    };
    const inUse = font === entry.id || active.some(names) || (draftOffer ?? []).some(names);
    if (inUse) {
      try {
        await fontBytes(entry);
        await loadCssFont(entry);
      } catch {
        return `${entry.family} could not be kept for this session, so it was not deleted. Try again.`;
      }
    }
    const failure = await deleteStoredFont(entry.storedId);
    if (failure) return failure;
    setFonts((current) => (inUse ? current.map((known) => (known.id === entry.id ? { ...known, removed: true } : known)) : current.filter((known) => known.id !== entry.id)));
    setFontStore((state) => (state.status === "ready" ? { status: "ready", limits: { ...state.limits, usedFonts: Math.max(0, state.limits.usedFonts - 1), usedBytes: Math.max(0, state.limits.usedBytes - entry.bytes) } } : state));
    return null;
  }, [font, active, draftOffer]);
  const fontStoreControls = React.useMemo<FontStoreControls>(() => ({ remove: removeStoredFont, state: fontStore }), [removeStoredFont, fontStore]);

  const [share, setShare] = React.useState<ShareState | null>(null);
  const [reopenAfterShare, setReopenAfterShare] = React.useState(false);

  const { structure, setStructure, openStructure, structureSaved } = usePdfStudioStructure({ documentId, guest: Boolean(local), hasEdits: active.length > 0, askSignIn, setFeedback, setSavedVersion, resetHistory: () => updateHistory([], 0), setBusy, setReopening, reopenOnSaved });

  async function askSignIn() {
    if (!local) return;
    let kept = false;
    try {
      // The PDF as edited waits in this browser and opens in the editor after sign-in.
      kept = await keepEditedForSignIn();
    } catch {
      kept = false;
    }
    setShare({ kind: "sign-in", signInHref: local.signInHref, signUpHref: local.signUpHref, kept });
  }

  function startShare() {
    if (local) {
      void askSignIn();
      return;
    }
    setShare({ kind: "confirm", unsaved: active.length });
  }

  async function confirmShare() {
    // QF-4404: a link is only made for a saved version. When saving the edits fails, the dialog says so and why
    // (it no longer just closed, or showed the server's generic "Some fields are invalid"), and Download still works.
    let step: "saving" | "linking" = "linking";
    try {
      let version = savedVersion?.id ?? versionId;
      if (active.length) {
        step = "saving";
        setShare({ kind: "working", step: "saving" });
        const saved = await save({ stay: true });
        if (!saved) {
          // Only a cancelled "this PDF is digitally signed" confirmation closes the dialog quietly.
          setShare(saving ? { kind: "failed", message: shareFailureMessage(new Error("A save is already running. Try again when it finishes."), "saving") } : null);
          return;
        }
        version = saved.id;
        setReopenAfterShare(true);
      }
      step = "linking";
      setShare({ kind: "working", step: "linking" });
      const link = await createEditorShareLink(documentId, version, () => setShare({ kind: "working", step: "preparing" }));
      setShare({ kind: "ready", link });
    } catch (error) {
      setShare({ kind: "failed", message: shareFailureMessage(error as Error, step) });
    }
  }

  function closeShare() {
    setShare(null);
    // The edits now live in the new version: the editor reopens on it.
    if (reopenAfterShare) {
      setReopenAfterShare(false);
      reopenOnSaved();
    }
  }

  // ---- zoom ----
  const zoomTo = React.useCallback((mode: ZoomMode) => setZoomMode(typeof mode === "number" ? clampZoom(mode) : mode), []);
  const zoomStep = React.useCallback((direction: 1 | -1) => setZoomMode(stepZoom(zoom, direction)), [zoom]);
  const zoomBy = React.useCallback((factor: number) => setZoomMode(clampZoom(zoom * factor)), [zoom]);

  // ---- context menus ----
  function openMenu(event: OverlayContextEvent) {
    const { page, target } = event;
    const point = { x: event.clientX, y: event.clientY };
    if (target.kind === "paragraph") {
      const layout = layouts[`${page}:${revisionOf(page)}`];
      const preview = layout ? paragraphLogical(layout, target.index).slice(0, 28) : "";
      setMenu({ point, target: { kind: "paragraph", page, index: target.index, preview: preview + (preview.length >= 28 ? "…" : "") } });
    } else if (target.kind === "object") {
      const label = target.selection.kind === "paragraph" ? "Object" : selectionLabel(target.selection);
      setMenu({ point, target: { kind: "object", page, selection: target.selection, label } });
    } else {
      setMenu({ point, target: { kind: "page", page, at: event.css, thumbnail: false } });
    }
  }

  function overlayRequest(next: OverlayRequestInput) {
    requestCounter.current += 1;
    setRequest({ ...next, nonce: requestCounter.current });
  }
  const requestDone = React.useCallback((nonce: number) => setRequest((current) => (current?.nonce === nonce ? null : current)), []);

  function markParagraph(page: number, index: number, kind: "highlight" | "underline" | "strikeout") {
    const layout = layouts[`${page}:${revisionOf(page)}`];
    if (!layout) return;
    const quads = paragraphQuads(layout, index);
    if (!quads.length) return;
    const xs = quads.flatMap((q) => [q[0], q[2]]);
    const ys = quads.flatMap((q) => [q[1], q[3]]);
    void apply({ op: "addAnnotation", page, kind, rect: { x: Math.min(...xs), y: Math.min(...ys), width: Math.max(...xs) - Math.min(...xs), height: Math.max(...ys) - Math.min(...ys) }, quads, color: markupColor, author });
  }

  const menuCommands: StudioMenuCommands = {
    editParagraph: (page, index) => {
      setToolState("editText");
      overlayRequest({ page, kind: "editParagraph", index });
    },
    copyParagraph: (page, index) => {
      if (textRange && textRange.page === page) return copyRange();
      const layout = layouts[`${page}:${revisionOf(page)}`];
      if (layout) void navigator.clipboard?.writeText(paragraphLogical(layout, index)).then(() => setFeedback({ tone: "success", title: "Copied", message: "The paragraph's text is on the clipboard." })).catch(() => undefined);
    },
    markParagraph,
    redactParagraph: (page, index) => {
      const box = layouts[`${page}:${revisionOf(page)}`]?.paragraphs[index]?.bbox;
      if (box) void apply({ op: "redact", page, rect: { x: box[0], y: box[1], width: box[2] - box[0], height: box[3] - box[1] }, fill: { r: 0, g: 0, b: 0 } });
    },
    showProperties: () => {
      showPanel("properties", true);
      setPanel("properties");
    },
    replaceImage: () => void replaceSelectedImage(),
    rotateSelection: (degrees) => transformSelection("rotate", degrees),
    flipSelection: () => transformSelection("flip"),
    deleteSelection: () => void deleteSelection(),
    selectGroup,
    addTextAt: (page, at) => {
      setToolState("addText");
      setSelection(null);
      overlayRequest({ page, kind: "addText", at });
    },
    addImageAt: () => {
      setTool("image");
      setFeedback({ tone: "info", title: "Add an image", message: "Click or drag on the page where the image goes." });
    },
    addNoteAt: () => {
      setTool("note");
      setFeedback({ tone: "info", title: "Add a note", message: "Click where the note goes." });
    },
    rotatePage: (page, delta) => void rotatePage(page, delta),
    movePage: (page, to) => void apply({ op: "movePage", page, to }),
    movePageTo: (page) => void movePageToPosition(page),
    duplicatePage: (page) => void duplicatePage(page),
    insertBlank,
    insertPdf: (after) => void insertFromFile(after),
    extractPage: (page) => void extractPage(page),
    deletePage: (page) => void apply({ op: "deletePage", page }),
  };

  const signingContext: SigningContext = { local, engine, ready, documentId, title, author, versionId: savedVersion?.id ?? versionId, page: currentPage, unsaved: active.length, busy, tool, transforms, cssPerPoint, objects, revisionOf, selection, select: (next) => { setSelection(next); setNudge(null); }, setTool, apply, save, feedback: setFeedback, navigate: (href) => router.push(href), reopen: () => { updateHistory([], 0); setBusy(true); setReopening(true); reopenOnSaved(); }, goToPage, savedSignatures: (snippets.items ?? []).filter((item) => item.kind === "SIGNATURE"), closeRail: () => showPanel("rail", false) };
  const signingActions = signingCommands(signing, signingContext);
  const commands: StudioCommands = {
    ...signingActions,
    setTool,
    setShape,
    undo: () => void goTo(step - 1),
    redo: () => void goTo(step + 1),
    save: () => void save(),
    download: () => void downloadEdited(),
    share: startShare,
    zoomIn: () => zoomStep(1),
    zoomOut: () => zoomStep(-1),
    fitWidth: () => zoomTo("fitWidth"),
    fitPage: () => zoomTo("fitPage"),
    actualSize: () => zoomTo(1),
    find: (replace) => find.openBar(replace),
    rotatePage: (page, delta) => void rotatePage(page, delta),
    movePage: (page, to) => void apply({ op: "movePage", page, to }),
    insertBlank,
    insertPdf: (after) => void insertFromFile(after),
    extractPage: (page) => void extractPage(page),
    deletePage: (page) => void apply({ op: "deletePage", page }),
    makeEditable: () => ocr.start(),
    readAllPages: (mode) => ocr.startDocument(mode),
    newSignature: () => void newSignature(),
    openPanel: (next) => {
      showPanel("properties", true);
      setPanel(next);
    },
    openRail: (next) => {
      setRailTab(next);
      showPanel("rail", true);
    },
    openStructure,
    toggleRail: () => togglePanel("rail"),
    toggleProperties: () => togglePanel("properties"),
    selectGroup: interaction.canSelectGroup ? selectGroup : undefined,
  };

  // ---- keyboard ----
  usePdfStudioShortcuts((event, { inField, inText }) => {
    const mod = event.metaKey || event.ctrlKey;
    const key = event.key.toLowerCase();
    if (mod && key === "s") {
      event.preventDefault();
      if (local) void downloadEdited();
      else void save();
      return;
    }
    if (mod && (key === "f" || key === "h")) {
      event.preventDefault();
      find.openBar(key === "h");
      return;
    }
    if (dialog || !ready || inText) return;
    // A tab row or slider keeps its plain keys; only Ctrl/Cmd shortcuts reach here from it.
    if (inField && !mod) return;
    if (mod && key === "z" && !event.shiftKey) {
      event.preventDefault();
      void goTo(step - 1);
    } else if (mod && (key === "y" || (key === "z" && event.shiftKey))) {
      event.preventDefault();
      void goTo(step + 1);
    } else if (mod && (key === "0" || key === "1" || key === "2")) {
      event.preventDefault();
      zoomTo(key === "0" ? "fitPage" : key === "1" ? 1 : "fitWidth");
    } else if (mod && (key === "=" || key === "+")) {
      event.preventDefault();
      zoomStep(1);
    } else if (mod && key === "-") {
      event.preventDefault();
      zoomStep(-1);
    } else if (!mod && !event.altKey && (event.key === "+" || event.key === "=" || event.key === "-" || event.key === "0")) {
      // QF-3462: plain + / − / 0 zoom too, as in every other preview (0 fits the page).
      event.preventDefault();
      if (event.key === "0") zoomTo("fitPage");
      else zoomStep(event.key === "-" ? -1 : 1);
    } else if (mod && ((key === "a" && (tool === "editObject" || tool === "editText")) || (key === "c" && textRange))) {
      event.preventDefault(); // QF-9044: Ctrl+A selects everything on the page; QF-9045: Ctrl+C copies the selected characters.
      if (key === "a") selectAll();
      else copyRange();
    } else if ((event.key === "Delete" || event.key === "Backspace") && isObjectSelection(selection)) {
      event.preventDefault();
      void deleteSelection();
    } else if (event.key.startsWith("Arrow") && isObjectSelection(selection) && tool === "editObject" && !mod) {
      event.preventDefault();
      const amount = event.shiftKey ? 10 : 1;
      nudgeSelection(event.key === "ArrowLeft" ? -amount : event.key === "ArrowRight" ? amount : 0, event.key === "ArrowUp" ? -amount : event.key === "ArrowDown" ? amount : 0);
    } else if (event.key === "PageDown" || event.key === "PageUp") {
      event.preventDefault();
      goToPage(currentPage + (event.key === "PageDown" ? 1 : -1));
    } else if (mod && (event.key === "Home" || event.key === "End")) {
      event.preventDefault();
      goToPage(event.key === "Home" ? 1 : sizes.length);
    } else if (event.key === "ContextMenu" || (event.shiftKey && event.key === "F10")) {
      event.preventDefault();
      const rect = viewport.current?.getBoundingClientRect();
      const point = { x: (rect?.left ?? 0) + (rect?.width ?? 0) / 2, y: (rect?.top ?? 0) + (rect?.height ?? 0) / 3 };
      if (isObjectSelection(selection)) setMenu({ point, target: { kind: "object", page: selection.page, selection, label: selectionLabel(selection) } });
      else setMenu({ point, target: { kind: "page", page: currentPage, at: null, thumbnail: false } });
    } else if (!mod && !event.altKey && key === "h") {
      // QF-4400: H turns the Hand tool on (pan with the main button); Escape returns to Edit Text.
      event.preventDefault();
      setTool("hand");
    } else if (event.key === "Escape") {
      if (find.open) find.close();
      else if (nudge) setNudge(null);
      else if (textRange) setTextRange(null);
      else if (selection) setSelection(null);
      else if (tool !== "editText" && tool !== "editObject") setTool("editText");
    }
  });

  // ---- render ----
  const textSettings: TextSettings = {
    font,
    size: fontSize,
    color,
    align,
    cssFamily: cssFamily(font),
    weight: fontEntry?.weight ?? 400,
    italic: fontEntry?.italic ?? false,
  };
  const markup: MarkupSettings = { color: markupColor, stampLabel, author, signature: signature ? { base64: signature.value, width: 480, height: 160 } : null };
  const signatureSize = useSignaturePictureSize(signature);
  if (markup.signature && signatureSize) markup.signature = { ...markup.signature, ...signatureSize };

  const selectionLayout = selection?.kind === "paragraph" ? layouts[`${selection.page}:${revisionOf(selection.page)}`] ?? null : null;
  const selectionPanel = interactionPanel({ interaction, selection, tool, layouts, revisionOf, fonts, engine, busy: busy || !ready, markupColor, setMarkupColor, annotationsUnavailable, onEditParagraph: () => selection?.kind === "paragraph" && menuCommands.editParagraph(selection.page, selection.index) });
  const currentKey = `${currentPage}:${revisionOf(currentPage)}`;
  const { matches: findMatches, current: findCurrent } = find;
  const findByPage = React.useMemo(() => {
    const map = new Map<number, { rects: [number, number, number, number][]; current: boolean }[]>();
    for (const match of findMatches) {
      const list = map.get(match.page) ?? [];
      list.push({ rects: match.rects, current: match === findCurrent });
      map.set(match.page, list);
    }
    return map;
  }, [findMatches, findCurrent]);
  const nudgeCss = nudge ? { dx: nudge.dx * cssPerPoint, dy: nudge.dy * cssPerPoint } : null;

  const renderOverlay = (page: number) => {
    const size = sizes[page - 1] ?? [612, 792];
    const { layout, found, pageAnnotations, stale } = interaction.mapsOf(page); // QF-9040: a page's last maps stay on screen while new ones are read.
    return (
      <>
      <PageInteractionLayers interaction={interaction} page={page} tool={tool} transform={transforms[page] ?? null} cssPerPoint={cssPerPoint} markupColor={markupColor} annotations={pageAnnotations} author={author} busy={busy} onNeedTransform={needTransform} />
      <PdfStudioOverlay
        page={page}
        tool={tool}
        shape={shape}
        transform={transforms[page] ?? null}
        cssPerPoint={cssPerPoint}
        pageCss={{ width: Math.round(size[0] * cssPerPoint), height: Math.round(size[1] * cssPerPoint) }}
        layout={layout}
        objects={found}
        annotations={tool === "editObject" ? pageAnnotations : null}
        selection={selection}
        onSelect={interaction.overlay.onSelect}
        textRange={textRange}
        onTextRange={interaction.overlay.onTextRange}
        onMarquee={interaction.overlay.onMarquee}
        textSettings={textSettings}
        libraryCssFamily={libraryCssFamily(page)}
        pendingText={pendingText}
        onApply={signingActions.applyFromOverlay}
        onRequestImage={requestImage}
        onNeedTransform={needTransform}
        onRequestLink={requestLink}
        onRequestNote={requestNote}
        onContextMenu={openMenu}
        request={request}
        onRequestDone={requestDone}
        nudge={selection?.page === page ? nudgeCss : null}
        findMatches={findByPage.get(page) ?? []}
        markup={markup}
        busy={busy || stale}
      />
      </>
    );
  };
  const renderPageLayers = (page: number) => <>{renderOverlay(page)}{ocr.layer(page, transforms[page] ?? null, cssPerPoint)}<PdfStudioSigningPage signing={signing} context={signingContext} page={page} /></>; // QF-9080, QF-9124

  const windowedNote = windowed
    ? `Large document: pages load as you scroll${footprint ? ` · ${footprint.liveWindows} page${footprint.liveWindows === 1 ? "" : "s"} open` : ""}`
    : null;

  return (
    <TooltipProvider delayDuration={400}>
      <FontUploadContext.Provider value={addUploadedFont}>
      <FontStoreContext.Provider value={fontStoreControls}>
      <InlineEditContext.Provider value={inlineEdit.track}>
      <div ref={inlineEdit.root} onFocusCapture={inlineEdit.onFocusCapture} onBlurCapture={inlineEdit.onBlurCapture} className="relative flex h-full min-h-0 flex-col overflow-hidden bg-[var(--bg-elevated)]" data-ui="pdf-studio">
        <PdfStudioRibbon
          guest={Boolean(local)}
          backHref={local?.backHref}
          documentId={documentId}
          title={title}
          versionNumber={savedVersion?.versionNumber ?? versionNumber}
          tab={ribbonTab}
          onTab={setRibbonTab}
          collapsed={ribbonCollapsed}
          onCollapsedChange={setRibbonCollapsed}
          commands={commands}
          state={{
            tool,
            shape,
            ready,
            busy,
            saving,
            canUndo: step > 0,
            canRedo: step < operations.length,
            unsaved: active.length,
            inlineEditFocused: inlineEdit.focused,
            currentPage,
            pageCount: sizes.length,
            windowed,
            scanned: ocr.scanned,
            image: Boolean(imageSource),
            railOpen: panels.rail,
            propertiesOpen: panels.properties,
            zoomLabel: `${Math.round(zoom * 100)}%`,
          }}
        />
        {/* QF-3466: below a tablet the side panels lie over the page instead of squeezing it to a sliver. */}
        <div className="relative flex min-h-0 flex-1">
          <PdfStudioRail
            tab={railTab}
            open={panels.rail}
            onTab={setRailTab}
            onToggle={() => togglePanel("rail")}
            engine={engine}
            ready={ready}
            documentId={documentId}
            versionId={versionId}
            windowed={windowed}
            sizes={sizes}
            revisionOf={revisionOf}
            currentPage={currentPage}
            onGoTo={(page) => goToPage(page)}
            onMovePage={(page, to) => void apply({ op: "movePage", page, to })}
            onPageContextMenu={(page, point) => setMenu({ point, target: { kind: "page", page, at: null, thumbnail: true } })}
            operations={active}
            layout={layouts[currentKey] ?? null}
            objects={objects[currentKey] ?? null}
            selection={selection}
            signaturesPanel={<PdfStudioSigningPanel signing={signing} context={signingContext} />}
            onEditBookmarks={() => openStructure("bookmarks")}
            onSelectLayer={(next) => {
              if (next.kind === "paragraph") setToolState("editText");
              else setToolState("editObject");
              setSelection(next);
              setNudge(null);
              const transform = transforms[next.page];
              const bounds = next.kind === "paragraph" ? layouts[`${next.page}:${revisionOf(next.page)}`]?.paragraphs[next.index]?.bbox : null;
              const box = transform ? (next.kind === "paragraph" ? (bounds ? boxToCss(transform, bounds, cssPerPoint) : null) : selectionCssBox(next, transform, cssPerPoint)) : null;
              goToPage(next.page, box ? Math.max(0, box.top - 120) : 0);
            }}
          />
          <div className="relative flex min-w-0 flex-1 flex-col">
            {draftOffer ? (
              <div className="flex h-9 shrink-0 items-center gap-3 border-b border-[var(--border-default)] bg-[var(--status-info-bg)] px-3 font-ui text-[13px]">
                <span className="min-w-0 flex-1 truncate text-[var(--text-primary)]">
                  {draftOffer.length} unsaved edit{draftOffer.length === 1 ? "" : "s"} from your last session on version {versionNumber} can be restored.
                </span>
                <Button type="button" size="sm" variant="secondary" className="h-7" disabled={fontStore.status === "loading"} onClick={() => void restoreDraft()} data-ui="draft-restore">{fontStore.status === "loading" ? "Loading your fonts…" : "Restore"}</Button>
                <Button type="button" size="sm" variant="ghost" className="h-7" onClick={() => { setDraftOffer(null); void clearDraft(documentId, versionId); }}>Discard</Button>
              </div>
            ) : null}
            {ocr.banner}
            <PdfStudioSignatureBar signatures={signing.signatures} onOpenPanel={() => commands.openRail("signatures")} />
            <PdfStudioCanvas
              engine={engine}
              ready={ready}
              sizes={sizes}
              cssPerPoint={cssPerPoint}
              viewMode={viewMode}
              currentPage={currentPage}
              visible={visible}
              onVisible={onVisible}
              revisionOf={revisionOf}
              registerPage={(page, element) => {
                if (element) pageElements.current.set(page, element);
                else pageElements.current.delete(page);
              }}
              renderOverlay={renderPageLayers}
              onPainted={previews.onPainted}
              viewportRef={viewport}
              onResize={setViewportSize}
              onZoomBy={zoomBy}
              failure={status === "failed" ? loadError : null}
              hand={tool === "hand"}
            >
              {find.open ? <PdfStudioFindBar find={find} busy={busy} windowed={windowed} /> : null}
              {feedback ? (
                <div className="pointer-events-none absolute inset-x-0 bottom-3 z-30 flex justify-center px-4">
                  <div className="pointer-events-auto w-[min(520px,100%)] shadow-[var(--shadow-lg)]" data-ui="pdf-studio-feedback">
                    <OperationFeedback state={feedback} onDismiss={() => setFeedback(null)} />
                  </div>
                </div>
              ) : null}
            </PdfStudioCanvas>
          </div>
          {panels.properties ? (
            <PdfStudioProperties
              tab={panel}
              onTab={setPanel}
              onClose={() => showPanel("properties", false)}
              tool={tool}
              shape={shape}
              setShape={setShape}
              selection={selection}
              selectionLayout={selectionLayout}
              fonts={fonts}
              engine={engine}
              busy={busy || !ready}
              ready={ready}
              windowed={windowed}
              versionNumber={savedVersion?.versionNumber ?? versionNumber}
              apply={apply}
              newText={{ font, setFont, size: fontSize, setSize: setFontSize, color, setColor, align, setAlign }}
              markup={{ color: markupColor, setColor: setMarkupColor, stampLabel, setStampLabel, author }}
              signature={signature}
              setSignature={setSignature}
              snippets={snippets}
              onNewSignature={() => void newSignature()}
              prefillFields={prefill.fields}
              prefillFailed={prefill.failed}
              onInsertPrefill={(field) => {
                setPendingText(field.value);
                setTool("addText");
                setFeedback({ tone: "info", title: `Insert ${field.label}`, message: "Click the page where the text goes." });
              }}
              onPlaceSignature={(item) => {
                setSignature(item);
                setTool("sign");
                setFeedback({ tone: "info", title: `Place ${item.label}`, message: "Click or drag on the page." });
              }}
              operations={operations}
              step={step}
              goTo={(target) => void goTo(target)}
              onReplaceImage={() => void replaceSelectedImage()}
              onDeleteSelection={() => void deleteSelection()}
              onEditParagraph={() => selection?.kind === "paragraph" && menuCommands.editParagraph(selection.page, selection.index)}
              override={selectionPanel}
              pageTools={{
                page: currentPage,
                pageCount: sizes.length,
                size: sizes[currentPage - 1] ?? null,
                rotation: layouts[currentKey]?.rotation ?? null,
                rotate: (delta) => void rotatePage(currentPage, delta),
                ...(imageSource ? { pixels: true } : { insertBlank: () => insertBlank(currentPage), insertPdf: () => void insertFromFile(currentPage), extract: () => void extractPage(currentPage), remove: () => void apply({ op: "deletePage", page: currentPage }) }),
              }}
            />
          ) : null}
        </div>
        <PdfStudioStatusBar
          page={currentPage}
          pageCount={sizes.length}
          onJump={(page) => goToPage(page)}
          zoom={zoom}
          zoomMode={zoomMode}
          onZoom={zoomTo}
          onZoomStep={zoomStep}
          viewMode={viewMode}
          onViewMode={setViewMode}
          save={{ unsaved: active.length, saving, autosave, versionNumber, savedVersion: savedVersion?.versionNumber ?? null }}
          windowedNote={windowedNote}
          ready={ready}
        />
        <PdfStudioContextMenu menu={menu} onClose={() => setMenu(null)} commands={menuCommands} pageCount={sizes.length} editable={selectionLayout?.editable ?? true} pageStructure={!imageSource} />
        <PdfStudioDialogs dialog={dialog} onClose={() => setDialog(null)} />
        {local ? null : <PdfStudioStructureDialog open={structure !== null} tab={structure ?? "fields"} onTab={setStructure} documentId={documentId} versionId={savedVersion?.id ?? versionId} onSaved={structureSaved} onClose={() => setStructure(null)} />}
        <PdfStudioShareDialog state={share} onConfirm={() => void confirmShare()} onClose={closeShare} />
        <PdfStudioSigningDialogs signing={signing} context={signingContext} />
        {ocr.dialog}
        <input
          ref={pdfInput}
          type="file"
          accept="application/pdf"
          className="hidden"
          onChange={(event) => {
            const file = event.target.files?.[0] ?? null;
            event.target.value = "";
            pdfResolver.current?.(file);
            pdfResolver.current = null;
          }}
        />
        <input
          ref={imageInput}
          type="file"
          accept="image/*"
          className="hidden"
          onChange={(event) => {
            const file = event.target.files?.[0] ?? null;
            event.target.value = "";
            imageResolver.current?.(file);
            imageResolver.current = null;
          }}
        />
      </div>
      </InlineEditContext.Provider>
      </FontStoreContext.Provider>
      </FontUploadContext.Provider>
    </TooltipProvider>
  );
}
