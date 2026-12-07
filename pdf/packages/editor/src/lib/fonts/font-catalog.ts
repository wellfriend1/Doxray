/**
 * r54 (QF-4260, QF-4262): the fonts every text tool and feature offers, for the shared font picker.
 *
 * - The standard 14 PDF fonts (referenced, never embedded or fetched).
 * - The pinned font catalog: every Google Fonts family at one commit, licence-checked, every script
 *   (`public/fonts/font-list.json`, derived from `shared/contracts/fonts/font-catalog.json`). The server fetches
 *   the chosen file into its size-capped font cache and embeds it; the browser never needs the full file.
 * - Previews are subsets: the Google Fonts CSS API with `text=` returns a few-kilobyte face holding only the glyphs
 *   of the row's sample, read with fetch (connect-src) and handed to `FontFace` as bytes, so the page's
 *   `font-src 'self'` policy holds and a 17 MB CJK family previews in a few kilobytes. A preview that cannot load
 *   (offline, blocked) falls back to the system font and says so; the chosen font is still embedded by the server.
 *
 * A tool's fontFamily option value is a standard name (`helvetica`, `times`, `courier`, `symbol`,
 * `zapfdingbats`) or `gf:<catalog id>`.
 */

export const FONT_LIST_URL = "/fonts/font-list.json";
export const CATALOG_PREFIX = "gf:";

export type FontCategory = "sans" | "serif" | "display" | "handwriting" | "mono";

export type FontChoice = {
  /** The option value: a standard name or `gf:<id>`. */
  value: string;
  name: string;
  /** `upload`: one of the signed-in person's uploaded fonts (r54, QF-4269), value `u:<font id>`. */
  kind: "standard" | "catalog" | "upload";
  /** An uploaded font's CSS family and loader (its owner-only file route), when it is drawn in its own face. */
  previewCss?: string;
  load?: () => Promise<boolean>;
  category: FontCategory;
  subsets: string[];
  weights: number[];
  italic: boolean;
  variable: boolean;
  /** The largest file the server embeds for this family, in bytes. */
  bytes: number;
};

/** The standard 14 as picker families (the four faces of a family are its styles). */
export const STANDARD_FONTS: readonly FontChoice[] = [
  { value: "helvetica", name: "Helvetica", category: "sans" },
  { value: "times", name: "Times", category: "serif" },
  { value: "courier", name: "Courier", category: "mono" },
  { value: "symbol", name: "Symbol", category: "display" },
  { value: "zapfdingbats", name: "ZapfDingbats", category: "display" },
].map((font) => ({ ...font, kind: "standard" as const, category: font.category as FontCategory, subsets: ["latin"], weights: [400, 700], italic: font.value !== "symbol" && font.value !== "zapfdingbats", variable: false, bytes: 0 }));

export const STANDARD_CSS: Readonly<Record<string, string>> = {
  helvetica: "Helvetica, Arial, sans-serif",
  times: "'Times New Roman', Times, serif",
  courier: "'Courier New', Courier, monospace",
  symbol: "Symbol, serif",
  zapfdingbats: "'Zapf Dingbats', serif",
};

/** Script filters a reader looks for, with the catalog subsets each one covers and the words search accepts. */
export const SCRIPT_FILTERS: ReadonlyArray<{ id: string; label: string; subsets: string[]; words: string[]; sample: string }> = [
  { id: "latin", label: "Latin", subsets: ["latin", "latin-ext"], words: ["latin", "english"], sample: "Aa" },
  { id: "devanagari", label: "Devanagari (Hindi)", subsets: ["devanagari"], words: ["devanagari", "hindi", "marathi", "nepali", "sanskrit"], sample: "हिन्दी" },
  { id: "bengali", label: "Bengali", subsets: ["bengali"], words: ["bengali", "bangla"], sample: "বাংলা" },
  { id: "tamil", label: "Tamil", subsets: ["tamil"], words: ["tamil"], sample: "தமிழ்" },
  { id: "telugu", label: "Telugu", subsets: ["telugu"], words: ["telugu"], sample: "తెలుగు" },
  { id: "arabic", label: "Arabic", subsets: ["arabic"], words: ["arabic", "urdu", "persian", "farsi"], sample: "العربية" },
  { id: "chinese", label: "Chinese", subsets: ["chinese-simplified", "chinese-traditional", "chinese-hongkong"], words: ["chinese", "mandarin", "cantonese"], sample: "中文" },
  { id: "japanese", label: "Japanese", subsets: ["japanese"], words: ["japanese"], sample: "日本語" },
  { id: "korean", label: "Korean", subsets: ["korean"], words: ["korean", "hangul"], sample: "한국어" },
  { id: "cyrillic", label: "Cyrillic", subsets: ["cyrillic", "cyrillic-ext"], words: ["cyrillic", "russian", "ukrainian"], sample: "Кириллица" },
];

/** The sample a row previews: the script's own word for a non-Latin family, else the family name. */
export function previewSample(font: Pick<FontChoice, "name" | "subsets">): string {
  const script = SCRIPT_FILTERS.find((filter) => filter.id !== "latin" && filter.id !== "cyrillic" && filter.subsets.some((subset) => font.subsets.includes(subset)));
  return script && !font.subsets.includes("latin") ? script.sample : script ? `${font.name} ${script.sample}` : font.name;
}

type FontListFile = { commit: string; fonts: Array<[string, string, FontCategory, string[], number[], 0 | 1, 0 | 1, number]> };

let listPromise: Promise<FontChoice[]> | null = null;

/** The catalog families (loaded once per page, about 200 KB). */
export function loadCatalogFonts(): Promise<FontChoice[]> {
  listPromise ??= fetch(FONT_LIST_URL, { credentials: "same-origin" })
    .then((response) => {
      if (!response.ok) throw new Error("The font list could not be loaded. Try again in a moment.");
      return response.json() as Promise<FontListFile>;
    })
    .then((file) => file.fonts.map(([id, name, category, subsets, weights, italic, variable, bytes]) => ({ value: `${CATALOG_PREFIX}${id}`, name, kind: "catalog" as const, category, subsets, weights, italic: italic === 1, variable: variable === 1, bytes })))
    .catch((error) => {
      listPromise = null;
      throw error;
    });
  return listPromise;
}

/** Families matching a search (name, category or a script word) and a script filter. */
export function filterFonts(fonts: readonly FontChoice[], query: string, script: string | null): FontChoice[] {
  const words = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  const filter = script ? SCRIPT_FILTERS.find((item) => item.id === script) : null;
  return fonts.filter((font) => {
    if (filter && !filter.subsets.some((subset) => font.subsets.includes(subset))) return false;
    if (!words.length) return true;
    const scripts = SCRIPT_FILTERS.filter((item) => item.subsets.some((subset) => font.subsets.includes(subset))).flatMap((item) => item.words);
    const haystack = `${font.name} ${font.category} ${font.subsets.join(" ")} ${scripts.join(" ")}`.toLowerCase();
    return words.every((word) => haystack.includes(word));
  });
}

/** The CSS family a preview is drawn in. */
export function previewFamily(font: Pick<FontChoice, "value" | "kind" | "previewCss">): string {
  if (font.previewCss) return font.previewCss;
  return font.kind === "standard" ? STANDARD_CSS[font.value] ?? "serif" : `wf-font-preview-${font.value.slice(CATALOG_PREFIX.length)}`;
}

const previews = new Map<string, Promise<boolean>>();

/** Loads a family's subset preview for `sample`; resolves false when it cannot (the row keeps the system font). */
export function loadPreview(font: FontChoice, sample = previewSample(font)): Promise<boolean> {
  if (font.load) return font.load();
  if (font.kind === "standard" || typeof FontFace === "undefined") return Promise.resolve(true);
  const key = font.value;
  let loading = previews.get(key);
  if (!loading) {
    const text = [...new Set(`${font.name}${sample}`)].join("");
    loading = fetch(`https://fonts.googleapis.com/css2?family=${encodeURIComponent(font.name)}&text=${encodeURIComponent(text)}`, { credentials: "omit" })
      .then((response) => (response.ok ? response.text() : Promise.reject(new Error(String(response.status)))))
      .then((css) => {
        const url = /url\((https:\/\/fonts\.gstatic\.com\/[^)]+)\)/.exec(css)?.[1];
        if (!url) throw new Error("no subset");
        return fetch(url, { credentials: "omit" });
      })
      .then((response) => (response.ok ? response.arrayBuffer() : Promise.reject(new Error(String(response.status)))))
      .then(async (bytes) => {
        const face = new FontFace(previewFamily(font), bytes);
        document.fonts.add(await face.load());
        return true;
      })
      .catch(() => {
        previews.delete(key);
        return false;
      });
    previews.set(key, loading);
  }
  return loading;
}

/** A font option value the picker shows (the catalog may still be loading). */
export function describeFontValue(value: string, fonts: readonly FontChoice[]): FontChoice | null {
  const normalized = value.trim().toLowerCase();
  return STANDARD_FONTS.find((font) => font.value === normalized) ?? fonts.find((font) => font.value === normalized) ?? null;
}

/** Files above this size cannot be embedded by the text tools (the worker's limit). */
export const MAX_EMBED_BYTES = 32 * 1024 * 1024;
