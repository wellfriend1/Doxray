import * as React from "react";

import type { PdfEngineClient } from "@/components/document-editor/pdf-studio/pdf-engine-client";
import { nearestByCenter } from "@/components/document-editor/pdf-studio/pdf-studio-geometry";
import { VALIDATE_ON_OPEN, entriesFromEngine, withServerResult, type EngineSignatureReport, type SignatureEntry } from "@/components/document-editor/pdf-studio/pdf-studio-signatures";
import { validateSavedVersion } from "@/components/document-editor/pdf-studio/pdf-studio-signing-api";
import type { PageContentObject, PageImage, PageObjects, SignatureFieldWidget } from "@/components/document-editor/pdf-studio/pdf-studio-types";
import type { SignatureValidationView } from "@/components/dashboard/signature-validation-adapter";

/* ------------------------------------------------------------------------------------------------------------------
 * State: the opened PDF's signatures, their validation, the signature fields of each page, the placed signatures
 * (QF-9121 to QF-9127).
 * ---------------------------------------------------------------------------------------------------------------- */

export type SignatureField = { name: string; page: number; box: [number, number, number, number]; entry: SignatureEntry | null; signed: boolean };

type Validation = { running: boolean; key: string | null; error: string | null };

export type StudioSignatures = ReturnType<typeof useStudioSignatures>;

/**
 * The signatures of the opened version. They are listed at once from the engine's own check (signer, time, reason,
 * location) and shown as "not checked yet" until validated. Signed in, validation runs the Signatures > Validate
 * check of the saved version (trust, revocation, time-stamp); a PDF from this browser is checked in the browser.
 */
export function useStudioSignatures({ engine, ready, guest, documentId, versionId, windowed, edits }: { engine: PdfEngineClient | null; ready: boolean; guest: boolean; documentId: string; versionId: string; windowed: boolean; edits: number }) {
  const [entries, setEntries] = React.useState<SignatureEntry[]>([]);
  const [loaded, setLoaded] = React.useState(false);
  const [validation, setValidation] = React.useState<Validation>({ running: false, key: null, error: null });
  const [server, setServer] = React.useState<SignatureValidationView | null>(null);
  const [details, setDetails] = React.useState<string | null>(null);
  const [widgets, setWidgets] = React.useState<SignatureFieldWidget[]>([]);
  /** Signature images placed with the Sign tool in this session: pending (page and centre) until found, then their image objects. */
  const [placed, setPlaced] = React.useState<{ pending: { page: number; center: [number, number] }[]; refs: number[] }>({ pending: [], refs: [] });
  const acknowledged = React.useRef(false);
  const [editWarning, setEditWarning] = React.useState<((value: boolean) => void) | null>(null);
  const entriesRef = React.useRef(entries);
  entriesRef.current = entries;

  React.useEffect(() => {
    if (!engine || !ready) return;
    if (windowed) {
      // A large document is never held whole in the browser: its signatures are read by the server check.
      setLoaded(true);
      return;
    }
    let cancelled = false;
    void engine.verifySignatures("original").then((reports) => {
      if (cancelled) return;
      setEntries(entriesFromEngine(reports as EngineSignatureReport[]));
      setLoaded(true);
    }).catch(() => {
      if (!cancelled) setLoaded(true);
    });
    return () => {
      cancelled = true;
    };
  }, [engine, ready, windowed]);

  const validate = React.useCallback(async (key: string | null = null) => {
    // The browser's own check shows at once; signed in, the full check follows and replaces it.
    setEntries((current) => current.map((entry) => (key && entry.key !== key) || !entry.browser ? entry : { ...entry, status: entry.detail?.by === "server" ? entry.status : entry.browser.status, detail: entry.detail?.by === "server" ? entry.detail : entry.browser }));
    if (guest || !documentId || !versionId) return;
    if (server) {
      setEntries((current) => withServerResult(current, server));
      return;
    }
    setValidation({ running: true, key, error: null });
    try {
      const view = await validateSavedVersion(documentId, versionId);
      setServer(view);
      setEntries((current) => withServerResult(current, view));
      setValidation({ running: false, key: null, error: null });
    } catch (error) {
      setValidation({ running: false, key: null, error: (error as Error).message });
    }
  }, [guest, documentId, versionId, server]);

  // The editor that opens on a version it just signed checks that signature at once.
  React.useEffect(() => {
    if (!loaded || guest) return;
    try {
      if (window.sessionStorage.getItem(VALIDATE_ON_OPEN) !== documentId) return;
      window.sessionStorage.removeItem(VALIDATE_ON_OPEN);
    } catch {
      return;
    }
    void validate(null);
  }, [loaded, guest, documentId, validate]);

  const showDetails = React.useCallback((key: string) => {
    setDetails(key);
    const entry = entriesRef.current.find((item) => item.key === key);
    if (entry && entry.detail?.by !== "server") void validate(key);
  }, [validate]);

  /**
   * Every signature field drawn on the pages (signed or empty), read from the engine once per edit (QF-9121): a
   * badge goes on each signed one, the Fill & Sign tools offer the empty ones.
   */
  React.useEffect(() => {
    if (!engine || !ready || windowed) return;
    let cancelled = false;
    void engine.signatureFields().then((found) => {
      if (!cancelled) setWidgets(found);
    }).catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [engine, ready, windowed, edits]);

  const entryOf = React.useCallback((name: string) => entries.find((item) => item.fieldName && (item.fieldName === name || name.endsWith(`.${item.fieldName}`) || item.fieldName.endsWith(`.${name}`))) ?? null, [entries]);

  /** The page and box of a listed signature's field. */
  const locate = React.useCallback((entry: SignatureEntry): { page: number; box: [number, number, number, number] } | null => {
    const widget = widgets.find((item) => entryOf(item.name) === entry && item.rect[2] - item.rect[0] > 1);
    return widget ? { page: widget.page, box: widget.rect } : null;
  }, [widgets, entryOf]);

  const fieldsOf = React.useCallback((page: number): SignatureField[] => widgets
    .filter((widget) => widget.page === page && widget.rect[2] - widget.rect[0] > 1 && widget.rect[3] - widget.rect[1] > 1)
    .map((widget) => ({ name: widget.name, page, box: widget.rect, entry: widget.signed ? entryOf(widget.name) : null, signed: widget.signed })), [widgets, entryOf]);

  /**
   * QF-9123: editing a signed PDF changes what was signed. The first edit asks once, plainly; the signed version
   * stays unchanged in the history.
   */
  const declinedAt = React.useRef(0);
  const confirmEdit = React.useCallback((): Promise<boolean> => {
    if (!entriesRef.current.length || acknowledged.current) return Promise.resolve(true);
    // Cancel keeps the typed text in its box (QF-2576); the box committing again as the dialog closes is not asked twice.
    if (Date.now() - declinedAt.current < 1500) return Promise.resolve(false);
    return new Promise((resolve) => setEditWarning(() => (value: boolean) => {
      if (value) acknowledged.current = true;
      else declinedAt.current = Date.now();
      setEditWarning(null);
      resolve(value);
    }));
  }, []);

  const notePlaced = React.useCallback((page: number, center: [number, number]) => setPlaced((current) => ({ ...current, pending: [...current.pending, { page, center }] })), []);
  /**
   * Resolves pending placed signatures against a page's object map: the image the Sign tool just added (a PNG with
   * transparency is listed with the page's other objects, an opaque one with its images). Returns the last one found,
   * to select it.
   */
  const resolvePlaced = React.useCallback((page: number, objects: PageObjects | null): PlacedSignature | null => {
    if (!objects) return null;
    const waiting = placed.pending.filter((item) => item.page === page);
    if (!waiting.length) return null;
    const refs: number[] = [];
    let last: PlacedSignature | null = null;
    for (const item of waiting) {
      const found = nearestByCenter<PlacedSignature["item"]>(placedCandidates(objects), item.center);
      const ref = found ? imageRef(found) : null;
      if (found && ref !== null) {
        refs.push(ref);
        last = { kind: "selector" in found && "kind" in found.selector ? "object" : "image", page, item: found } as PlacedSignature;
      }
    }
    setPlaced((current) => ({ pending: current.pending.filter((item) => item.page !== page), refs: [...current.refs, ...refs] }));
    return last;
  }, [placed.pending]);

  const isPlacedSignature = React.useCallback((item: PlacedSignature["item"]) => {
    const ref = imageRef(item);
    return ref !== null && placed.refs.includes(ref);
  }, [placed.refs]);

  return {
    entries,
    loaded,
    count: entries.length,
    signed: entries.length > 0,
    validation,
    validate,
    details,
    showDetails,
    closeDetails: () => setDetails(null),
    fieldsOf,
    locate,
    confirmEdit,
    editWarning,
    acknowledgeEdits: () => {
      acknowledged.current = true;
    },
    editsAcknowledged: () => acknowledged.current,
    notePlaced,
    resolvePlaced,
    isPlacedSignature,
    hasPending: placed.pending.length > 0,
    guest,
    windowed,
    engine,
  };
}

/** A signature picture on the page: an image placement, or an image object (with transparency). */
export type PlacedSignature = { kind: "image"; page: number; item: PageImage } | { kind: "object"; page: number; item: PageContentObject };

export function imageRef(item: PageImage | PageContentObject): number | null {
  if ("matrix" in item && "image" in item && "selector" in item && "expectedImageObject" in (item as PageImage).selector) {
    const image = item as PageImage;
    return image.image?.selector.imageObject.number ?? image.selector.expectedImageObject.number;
  }
  const object = item as PageContentObject;
  return object.selector.kind === "image" && object.imageObject ? object.imageObject.number : null;
}

export function placedCandidates(objects: PageObjects): Array<PageImage | PageContentObject> {
  return [...objects.images, ...(objects.objects ?? []).filter((object) => object.selector.kind === "image" && object.imageObject)];
}

export function placedKey(item: PageImage | PageContentObject) {
  return `${imageRef(item)}:${(item.bounds as number[]).map((value) => Math.round(value)).join(",")}`;
}
