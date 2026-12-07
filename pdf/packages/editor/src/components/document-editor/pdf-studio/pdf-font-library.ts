/**
 * The editor's fonts (QF-3464). Four kinds, one list:
 *   * the standard PDF fonts (Helvetica, Times, Courier), embedded as their metric-compatible library faces, so a
 *     PDF looks the same everywhere;
 *   * the self-hosted library (`public/editor-fonts`, open licences listed per file in `catalog.json`), installed
 *     for the server's replay too (`WELLFRIEND_PDF_EDITOR_FONT_DIR`), so a saved version embeds the same face;
 *   * the Google Fonts catalogue (r54: the pinned font catalog's list, `public/fonts/font-list.json`, every family in
 *     every script; a family with several scripts is listed once per script, "Hind (Devanagari)"), each face
 *     fetched from the Fontsource CDN for that script's subset only when it is shown or chosen;
 *   * fonts the person uploads (TrueType or OpenType); signed in, each is kept in their fonts (QF-3682: encrypted on
 *     the server, listed again in later sessions), signed out it stays in this browser for the session.
 * The browser engine embeds whichever face text uses, so Download always carries it. A saved version is replayed
 * on the server with the library, and (QF-3644) every Google or uploaded face the edits use travels with the save
 * (`saveFontPayload`): the server checks it, embeds it and records it with the version, so Save matches Download.
 */
import type { FontCatalogEntry } from "@/components/document-editor/pdf-studio/pdf-studio-types";
import type { PdfEngineClient } from "@/components/document-editor/pdf-studio/pdf-engine-client";

export const FONT_BASE = "/editor-fonts";
/** Google Fonts files, per family, weight and style (Latin subset), with CORS. */
export const GOOGLE_FONT_CDN = "https://cdn.jsdelivr.net/fontsource/fonts";

let catalogPromise: Promise<FontCatalogEntry[]> | null = null;

export function loadFontCatalog(): Promise<FontCatalogEntry[]> {
  catalogPromise ??= fetch(`${FONT_BASE}/catalog.json`, { credentials: "same-origin" })
    .then((response) => {
      if (!response.ok) throw new Error("The font library is unavailable.");
      return response.json() as Promise<{ fonts: FontCatalogEntry[] }>;
    })
    .then((catalog) => [...standardFonts(catalog.fonts), ...catalog.fonts.map((font) => ({ ...font, origin: "library" as const }))])
    .catch((error) => {
      catalogPromise = null;
      throw error;
    });
  return catalogPromise;
}

const STYLE_OF = (weight: number, italic: boolean): FontCatalogEntry["style"] => (weight >= 600 ? (italic ? "bold-italic" : "bold") : italic ? "italic" : "regular");

/** The standard PDF fonts, as aliases of the library faces that share their metrics. */
const STANDARD: Array<{ family: string; familyId: string; library: string; category: FontCatalogEntry["category"] }> = [
  { family: "Helvetica", familyId: "std-helvetica", library: "liberation-sans", category: "sans" },
  { family: "Times", familyId: "std-times", library: "liberation-serif", category: "serif" },
  { family: "Courier", familyId: "std-courier", library: "liberation-mono", category: "mono" },
];

function standardFonts(library: FontCatalogEntry[]): FontCatalogEntry[] {
  return STANDARD.flatMap((standard) =>
    library
      .filter((face) => face.familyId === standard.library)
      .map((face) => ({ ...face, id: `${standard.familyId}-${face.style}`, family: standard.family, familyId: standard.familyId, category: standard.category, origin: "standard" as const, aliasOf: face.id })),
  );
}

let googlePromise: Promise<FontCatalogEntry[]> | null = null;

/** r54 (QF-4263): the font catalog's browser list (every script), shared with the tools' font picker. */
export const CATALOG_FONT_LIST = "/fonts/font-list.json";

/** The scripts a family is listed under besides Latin, by Fontsource subset name, with the label the list shows. */
const SCRIPT_SUBSETS: ReadonlyArray<[string, string]> = [
  ["devanagari", "Devanagari"], ["bengali", "Bengali"], ["tamil", "Tamil"], ["telugu", "Telugu"], ["arabic", "Arabic"],
  ["chinese-simplified", "Chinese Simplified"], ["chinese-traditional", "Chinese Traditional"], ["chinese-hongkong", "Chinese Hong Kong"],
  ["japanese", "Japanese"], ["korean", "Korean"], ["cyrillic", "Cyrillic"], ["greek", "Greek"], ["hebrew", "Hebrew"], ["thai", "Thai"],
  ["gujarati", "Gujarati"], ["gurmukhi", "Gurmukhi"], ["kannada", "Kannada"], ["malayalam", "Malayalam"], ["oriya", "Odia"], ["sinhala", "Sinhala"],
];

/** The Google Fonts catalogue as faces (regular, bold, italic, bold italic where the family has them), per script. */
export function loadGoogleFonts(): Promise<FontCatalogEntry[]> {
  googlePromise ??= fetch(CATALOG_FONT_LIST, { credentials: "same-origin" })
    .then((response) => {
      if (!response.ok) throw new Error("The Google Fonts list is unavailable.");
      return response.json() as Promise<{ fonts: Array<[string, string, string, string[], number[], number, number, number]> }>;
    })
    .then((list) =>
      list.fonts.flatMap(([id, family, , subsets, weights, italic]) => {
        const scripts = SCRIPT_SUBSETS.filter(([subset]) => subsets.includes(subset));
        const latin = subsets.includes("latin");
        return [
          ...(latin ? googleFaces(id, family, weights, italic === 1) : []),
          ...scripts.map(([subset, label], index) => googleFaces(id, latin || index > 0 ? `${family} (${label})` : family, weights, italic === 1, subset)).flat(),
        ];
      }),
    )
    .catch((error) => {
      googlePromise = null;
      throw error;
    });
  return googlePromise;
}

const nearest = (weights: number[], target: number) => weights.reduce((best, weight) => (Math.abs(weight - target) < Math.abs(best - target) ? weight : best), weights[0] ?? 400);

export function googleFaces(id: string, family: string, weights: number[], italic: boolean, subset = "latin"): FontCatalogEntry[] {
  const regular = nearest(weights, 400);
  const bold = weights.filter((weight) => weight >= 600).length ? nearest(weights.filter((weight) => weight >= 600), 700) : null;
  const faces: Array<{ weight: number; italic: boolean; bold: boolean }> = [{ weight: regular, italic: false, bold: false }];
  if (bold && bold !== regular) faces.push({ weight: bold, italic: false, bold: true });
  if (italic) {
    faces.push({ weight: regular, italic: true, bold: false });
    if (bold && bold !== regular) faces.push({ weight: bold, italic: true, bold: true });
  }
  return faces.map((face) => {
    const slant = face.italic ? "italic" : "normal";
    const path = `${GOOGLE_FONT_CDN}/${id}@latest/${subset}-${face.weight}-${slant}`;
    const key = subset === "latin" ? id : `${id}-${subset}`;
    return {
      id: `g-${key}-${face.weight}-${slant}`,
      family,
      familyId: `g-${key}`,
      style: face.bold ? (face.italic ? "bold-italic" : "bold") : face.italic ? "italic" : "regular",
      weight: face.weight,
      italic: face.italic,
      category: "sans",
      file: "",
      format: "truetype",
      bytes: 0,
      licence: "Google Fonts (OFL-1.1 or Apache-2.0)",
      source: "Google Fonts",
      metricCompatibleWith: [],
      origin: "google",
      url: `${path}.ttf`,
      previewUrl: `${path}.woff2`,
    } satisfies FontCatalogEntry;
  });
}

/** Whether the server's own library has this face (a standard or library font); any other face is sent with the save. */
export function savesWithLibrary(entry: FontCatalogEntry | undefined | null) {
  return !entry || entry.origin === undefined || entry.origin === "library" || entry.origin === "standard";
}

/** The most font data one save sends (the server's limit), and a single file's. */
export const MAX_SAVE_FONT_BYTES = 20 * 1024 * 1024;

/** QF-3644: the faces an operation list names that the server's library does not have (Google and uploaded fonts). */
export function fontsToSend(operations: ReadonlyArray<Record<string, unknown>>, fonts: FontCatalogEntry[]): FontCatalogEntry[] {
  const found = new Map<string, FontCatalogEntry>();
  const visit = (operation: Record<string, unknown>) => {
    for (const key of ["font", "fallbackFont"]) {
      const value = operation[key];
      const entry = typeof value === "string" ? fonts.find((font) => font.id === value) : null;
      if (entry && !savesWithLibrary(entry)) found.set(entry.id, entry);
    }
  };
  operations.forEach(visit);
  return [...found.values()];
}

function base64(bytes: ArrayBuffer): string {
  const view = new Uint8Array(bytes);
  let binary = "";
  for (let index = 0; index < view.length; index += 0x8000) binary += String.fromCharCode(...view.subarray(index, index + 0x8000));
  return btoa(binary);
}

/** The save's `fonts`: each face's file (from the browser's own copy), its SHA-256 and its kind; or why it cannot go. */
export async function saveFontPayload(entries: FontCatalogEntry[]): Promise<{ fonts: Array<{ id: string; family: string; origin: "google" | "upload"; sha256: string; data: string; keep?: false }> } | { error: string }> {
  const fonts: Array<{ id: string; family: string; origin: "google" | "upload"; sha256: string; data: string; keep?: false }> = [];
  let total = 0;
  for (const entry of entries) {
    let bytes: ArrayBuffer;
    try {
      bytes = await fontBytes(entry);
    } catch (error) {
      return { error: (error as Error).message };
    }
    total += bytes.byteLength;
    if (bytes.byteLength > MAX_UPLOADED_FONT_BYTES) return { error: `${entry.family} is over 16 MB, too large to save. Download the PDF, or use a smaller font.` };
    if (total > MAX_SAVE_FONT_BYTES) return { error: `These edits use ${entries.length} fonts of over 20 MB together, too much to save at once. Use fewer fonts, or Download the PDF.` };
    const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
    // QF-3682: an uploaded face the save carries is kept in the person's fonts, unless they deleted it this session.
    fonts.push({ id: entry.id, family: entry.family, origin: entry.origin === "google" ? "google" : "upload", sha256: [...digest].map((byte) => byte.toString(16).padStart(2, "0")).join(""), data: base64(bytes), ...(entry.removed ? { keep: false as const } : {}) });
  }
  return { fonts };
}

/** The id the engine knows a face by: a standard font is its library face. */
export function engineFontId(fonts: FontCatalogEntry[], id: string) {
  return fonts.find((entry) => entry.id === id)?.aliasOf ?? id;
}

// ---- uploads ----

/** The family name in a TrueType/OpenType `name` table (ID 16, then 1), or null. */
export function fontFamilyName(bytes: ArrayBuffer): string | null {
  try {
    const view = new DataView(bytes);
    const tables = view.getUint16(4);
    for (let index = 0; index < tables; index += 1) {
      const record = 12 + index * 16;
      if (String.fromCharCode(view.getUint8(record), view.getUint8(record + 1), view.getUint8(record + 2), view.getUint8(record + 3)) !== "name") continue;
      const start = view.getUint32(record + 8);
      const count = view.getUint16(start + 2);
      const strings = start + view.getUint16(start + 4);
      const found = new Map<number, string>();
      for (let n = 0; n < count; n += 1) {
        const at = start + 6 + n * 12;
        const platform = view.getUint16(at);
        const nameId = view.getUint16(at + 6);
        const length = view.getUint16(at + 8);
        const offset = view.getUint16(at + 10);
        if (nameId !== 1 && nameId !== 16) continue;
        const raw = new Uint8Array(bytes, strings + offset, length);
        const text = platform === 3 || platform === 0 ? new TextDecoder("utf-16be").decode(raw) : new TextDecoder("latin1").decode(raw);
        if (text.trim() && (!found.has(nameId) || platform === 3)) found.set(nameId, text.trim());
      }
      return found.get(16) ?? found.get(1) ?? null;
    }
  } catch {
    return null;
  }
  return null;
}

export const MAX_UPLOADED_FONT_BYTES = 16 * 1024 * 1024;

/**
 * QF-3646: why a TrueType/OpenType file cannot be used, read from its own table directory (the server checks the
 * same: wf-documents `font_file_problem`): cut off, damaged, or without a character map, metrics or outlines.
 */
export function fontFileProblem(bytes: ArrayBuffer): string | null {
  const view = new DataView(bytes);
  if (bytes.byteLength < 12) return "the file is cut off";
  const tables = view.getUint16(4);
  if (tables === 0 || tables > 128) return "its table directory is damaged";
  const names = new Set<string>();
  let os2: { offset: number; length: number } | null = null;
  for (let index = 0; index < tables; index += 1) {
    const record = 12 + index * 16;
    if (record + 16 > bytes.byteLength) return "its table directory is cut off";
    const tag = String.fromCharCode(view.getUint8(record), view.getUint8(record + 1), view.getUint8(record + 2), view.getUint8(record + 3));
    const offset = view.getUint32(record + 8);
    const length = view.getUint32(record + 12);
    if (offset + length > bytes.byteLength) return "its tables are cut off";
    names.add(tag);
    if (tag === "OS/2") os2 = { offset, length };
  }
  if (!["cmap", "head", "hhea", "hmtx", "maxp"].every((tag) => names.has(tag))) return "it has no character map or metrics";
  if (!((names.has("glyf") && names.has("loca")) || names.has("CFF ") || names.has("CFF2"))) return "it has no glyph outlines";
  // r54 (QF-4264): the font's own licence flags (OS/2 fsType). "Restricted licence embedding" forbids putting the
  // font in a document, so it is refused before it can be embedded.
  if (os2 && os2.length >= 10 && fontEmbeddingRestricted(view.getUint16(os2.offset + 8))) return "its licence does not allow embedding it in documents (the font marks itself restricted)";
  return null;
}

/** OS/2 fsType: bits 0-3 equal to 2 is "Restricted License embedding" (no embedding without the owner's permission). */
export function fontEmbeddingRestricted(fsType: number): boolean {
  return (fsType & 0x000f) === 0x0002;
}

/** A TrueType or OpenType file the person chose, as a face of its own (or why it cannot be used). */
export async function uploadedFont(file: File): Promise<FontCatalogEntry | string> {
  if (file.size > MAX_UPLOADED_FONT_BYTES) return "That font file is over 16 MB. Choose a smaller file (a single weight, or a subset).";
  if (file.size === 0) return "That font file is empty.";
  const bytes = await file.arrayBuffer();
  const head = new Uint8Array(bytes.slice(0, 4));
  const tag = String.fromCharCode(...head);
  const truetype = head[0] === 0 && head[1] === 1 && head[2] === 0 && head[3] === 0;
  if (!truetype && tag !== "true" && tag !== "OTTO") return tag === "wOF2" || tag === "wOFF" ? "That is a web font (WOFF). Choose the TTF or OTF file." : "That is not a TrueType or OpenType font.";
  const problem = fontFileProblem(bytes);
  if (problem) return `That font file can't be used: ${problem}. It may be damaged; download it again or choose another.`;
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
  const hex = [...digest.slice(0, 6)].map((byte) => byte.toString(16).padStart(2, "0")).join("");
  const family = fontFamilyName(bytes) ?? file.name.replace(/\.(ttf|otf)$/i, "");
  const bold = /bold|black|heavy/i.test(file.name);
  const italic = /italic|oblique/i.test(file.name);
  const weight = bold ? 700 : 400;
  uploadedBytes.set(`u-${hex}`, Promise.resolve(bytes));
  return {
    id: `u-${hex}`,
    family,
    familyId: `u-${hex}`,
    style: STYLE_OF(weight, italic),
    weight,
    italic,
    category: "sans",
    file: "",
    format: tag === "OTTO" ? "opentype" : "truetype",
    bytes: file.size,
    licence: "Your font",
    source: file.name,
    metricCompatibleWith: [],
    origin: "upload",
    url: URL.createObjectURL(new Blob([bytes], { type: "font/ttf" })),
  };
}

// ---- loading ----

const cssLoaded = new Map<string, Promise<void>>();

/** The CSS family name the UI uses to preview a font. */
export function cssFamily(id: string) {
  return `wf-editor-${id}`;
}

function sourceOf(entry: FontCatalogEntry, purpose: "preview" | "embed") {
  if (purpose === "preview" && entry.previewUrl) return entry.previewUrl;
  return entry.url ?? `${FONT_BASE}/${entry.file}`;
}

/** Load a font for on-screen previews (picker, inline editing). */
export function loadCssFont(entry: FontCatalogEntry): Promise<void> {
  let loading = cssLoaded.get(entry.id);
  if (!loading) {
    const face = new FontFace(cssFamily(entry.id), `url(${sourceOf(entry, "preview")})`, {
      weight: String(entry.weight),
      style: entry.italic ? "italic" : "normal",
    });
    loading = face
      .load()
      .then((loaded) => {
        document.fonts.add(loaded);
      })
      .catch(() => {
        cssLoaded.delete(entry.id);
      });
    cssLoaded.set(entry.id, loading);
  }
  return loading;
}

/** The browser's copy of each face's file, by id: fetched once, reused by the engine and by Save (QF-3644). */
const fileCache = new Map<string, Promise<ArrayBuffer>>();
const uploadedBytes = new Map<string, Promise<ArrayBuffer>>();

/** A face's file. Offline, a face not loaded before cannot be fetched: the error says so (QF-3646). */
export function fontBytes(entry: FontCatalogEntry): Promise<ArrayBuffer> {
  const id = entry.aliasOf ?? entry.id;
  const known = uploadedBytes.get(id) ?? fileCache.get(id);
  if (known) return known;
  const loading = fetch(sourceOf(entry, "embed"), { credentials: entry.origin === "google" ? "omit" : "same-origin" })
    .then((response) => {
      if (!response.ok) throw new Error(`${entry.family} is unavailable right now. Choose another font, or try again.`);
      return response.arrayBuffer();
    })
    .catch((error: Error) => {
      fileCache.delete(id);
      const offline = typeof navigator !== "undefined" && navigator.onLine === false;
      throw new Error(offline || error instanceof TypeError ? `${entry.family} can't be loaded: you seem to be offline. Fonts you have already used keep working; choose one of them, or try again when you're back online.` : error.message);
    });
  fileCache.set(id, loading);
  return loading;
}

const engineLoaded = new WeakMap<PdfEngineClient, Map<string, Promise<boolean>>>();

/** Make a font available to the engine (added text, substitutions), under the id operations name it by. */
export function registerEngineFont(engine: PdfEngineClient, entry: FontCatalogEntry): Promise<boolean> {
  let loaded = engineLoaded.get(engine);
  if (!loaded) {
    loaded = new Map();
    engineLoaded.set(engine, loaded);
  }
  const id = entry.aliasOf ?? entry.id;
  let loading = loaded.get(id);
  if (!loading) {
    // The engine takes the bytes over (transfer), so it gets its own copy of the cached file.
    loading = fontBytes(entry).then((bytes) => engine.registerFont(id, bytes.slice(0)));
    loaded.set(id, loading);
    loading.catch(() => loaded?.delete(id));
  }
  return loading;
}

export function fontLabel(entry: FontCatalogEntry) {
  const style = { regular: "Regular", bold: "Bold", italic: "Italic", "bold-italic": "Bold Italic" }[entry.style];
  return `${entry.family} ${style}`;
}

/** A family's name as the picker shows it (the regular face's own name; no style, category or licence words). */
export function familyLabel(entry: FontCatalogEntry) {
  return entry.family;
}

// ---- your fonts (QF-3682) ----

/** The person's stored fonts (Rust `wf_documents::editor::pdf::fonts`): uploads are kept for later sessions. */
export const STORED_FONTS = "/api/document-platform/editor/pdf-fonts";

export type StoredFont = {
  id: string;
  /** The editor id of the face (`u-` and twelve hex digits of the file's SHA-256), as `uploadedFont` names it. */
  fontId: string;
  family: string;
  subfamily: string | null;
  weight: number;
  italic: boolean;
  style: FontCatalogEntry["style"];
  format: "ttf" | "otf";
  fileName: string;
  sizeBytes: number;
  sha256: string;
  source: "upload" | "save";
  createdAt: string;
  url: string;
};

export type StoredFontLimits = { maxFonts: number; maxBytes: number; maxFileBytes: number; usedFonts: number; usedBytes: number };

/** Where the person's fonts stand in this session. */
export type FontStoreState =
  | { status: "loading" }
  | { status: "ready"; limits: StoredFontLimits }
  | { status: "signed-out" }
  | { status: "unavailable"; message: string };

/** A stored font as a face of the picker (it loads from the owner-only file route). */
export function storedFontEntry(font: StoredFont): FontCatalogEntry {
  return {
    id: font.fontId,
    family: font.family,
    familyId: font.fontId,
    style: font.style,
    weight: font.weight,
    italic: font.italic,
    category: "sans",
    file: "",
    format: font.format === "otf" ? "opentype" : "truetype",
    bytes: font.sizeBytes,
    licence: "Your font",
    source: font.fileName,
    metricCompatibleWith: [],
    origin: "upload",
    url: font.url,
    storedId: font.id,
  };
}

/**
 * The person's stored fonts, read once per editor session. Signed out (401) is an answer, not a failure, and
 * nothing is retried: the editor keeps working with this browser's fonts.
 */
export async function loadStoredFonts(signal?: AbortSignal): Promise<{ status: "ready"; fonts: StoredFont[]; limits: StoredFontLimits } | { status: "signed-out" } | { status: "unavailable"; message: string }> {
  try {
    const response = await fetch(STORED_FONTS, { credentials: "same-origin", signal });
    if (response.status === 401) return { status: "signed-out" };
    if (!response.ok) return { status: "unavailable", message: `Your saved fonts couldn't be loaded. Fonts you upload work in this session.` };
    const body = (await response.json()) as { items: StoredFont[]; limits: StoredFontLimits };
    return { status: "ready", fonts: body.items, limits: body.limits };
  } catch (error) {
    if ((error as Error).name === "AbortError") throw error;
    return { status: "unavailable", message: "Your saved fonts couldn't be loaded: you seem to be offline. Fonts you upload work in this session." };
  }
}

export type KeepFontOutcome =
  | { status: "kept"; font: StoredFont }
  | { status: "duplicate"; font: StoredFont }
  | { status: "quota"; message: string }
  | { status: "refused"; message: string }
  | { status: "signed-out" }
  | { status: "unavailable"; message: string };

function hex(bytes: ArrayBuffer) {
  return [...new Uint8Array(bytes)].map((byte) => byte.toString(16).padStart(2, "0")).join("");
}

/** Keeps an uploaded font in the person's fonts: kept, already kept, refused (with the server's reason), or full. */
export async function keepUploadedFont(fileName: string, bytes: ArrayBuffer): Promise<KeepFontOutcome> {
  try {
    const sha256 = hex(await crypto.subtle.digest("SHA-256", bytes));
    const response = await fetch(STORED_FONTS, {
      method: "POST",
      credentials: "same-origin",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ fileName, data: base64(bytes), sha256 }),
    });
    if (response.status === 401) return { status: "signed-out" };
    // The core's refusals carry their sentence in `reason` (wf_documents::editor::pdf::fonts::refuse).
    const body = (await response.json().catch(() => ({}))) as { font?: StoredFont; duplicate?: boolean; reason?: string; domainCode?: string };
    if (response.ok && body.font) return { status: body.duplicate ? "duplicate" : "kept", font: body.font };
    if (body.domainCode === "DOCUMENT_EDITOR_FONT_QUOTA") return { status: "quota", message: body.reason ?? "Your fonts are full. Delete a font you no longer use, then upload it again." };
    if (response.status === 400 || response.status === 413) return { status: "refused", message: body.reason ?? "That font file can't be used. Choose another TTF or OTF file." };
    return { status: "unavailable", message: "Your fonts are unavailable right now. Try again in a moment." };
  } catch {
    return { status: "unavailable", message: "Your fonts are unavailable right now: you seem to be offline." };
  }
}

/** Removes a font from the person's fonts; one already gone counts as removed. */
export async function deleteStoredFont(storedId: string): Promise<string | null> {
  try {
    const response = await fetch(`${STORED_FONTS}/${encodeURIComponent(storedId)}`, { method: "DELETE", credentials: "same-origin" });
    if (response.ok || response.status === 404) return null;
    if (response.status === 401) return "Sign in again to manage your fonts.";
    return "The font could not be deleted. Try again.";
  } catch {
    return "The font could not be deleted: you seem to be offline. Try again when you're back online.";
  }
}

/**
 * QF-3682: a restored draft can name an uploaded face that is no longer in the person's fonts (deleted in another
 * session). Its text falls back to `fallback`; the families it named are returned so the editor can say so.
 */
export function withMissingUploadsReplaced<T extends Record<string, unknown>>(operations: T[], fonts: FontCatalogEntry[], fallback: string): { operations: T[]; missing: string[] } {
  const known = new Set(fonts.map((font) => font.id));
  const missing = new Set<string>();
  const replaced = operations.map((operation) => {
    let next = operation;
    for (const key of ["font", "fallbackFont"]) {
      const value = operation[key];
      if (typeof value === "string" && value.startsWith("u-") && !known.has(value)) {
        missing.add(value);
        next = { ...next, [key]: fallback };
      }
    }
    return next;
  });
  return { operations: replaced, missing: [...missing] };
}

/** "3 of 50 fonts · 4.2 of 100 MB". */
export function fontStoreUsage(limits: StoredFontLimits) {
  const mb = (bytes: number) => (bytes / (1024 * 1024)).toFixed(bytes < 10 * 1024 * 1024 ? 1 : 0);
  return `${limits.usedFonts} of ${limits.maxFonts} fonts · ${mb(limits.usedBytes)} of ${Math.round(limits.maxBytes / (1024 * 1024))} MB`;
}
