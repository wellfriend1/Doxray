import type { PdfEngineClient } from "@/components/document-editor/pdf-studio/pdf-engine-client";

/**
 * QF-9040: low-resolution copies of the pages the editor has painted, per open document, so a page never shows
 * blank while its sharp raster renders: a page scrolled back into view, the next page in single-page view, a page
 * whose thumbnail was painted. Each copy is keyed by the page and its revision, so an edited page never shows its
 * old content (an edit bumps the revision). Copies are at most `PLACEHOLDER_WIDTH` device pixels wide and only the
 * most recent `PLACEHOLDER_PAGES` are kept, so the cache stays under about 30 MB.
 */
export const PLACEHOLDER_WIDTH = 480;
export const PLACEHOLDER_PAGES = 24;

type Placeholder = { bitmap: ImageBitmap; width: number };

const caches = new WeakMap<PdfEngineClient, Map<string, Placeholder>>();

function cacheOf(engine: PdfEngineClient) {
  let cache = caches.get(engine);
  if (!cache) {
    cache = new Map();
    caches.set(engine, cache);
  }
  return cache;
}

const keyOf = (page: number, revision: number) => `${page}:${revision}`;

/** The placeholder of a page at a revision, if one was kept (it becomes the most recently used). */
export function takePlaceholder(engine: PdfEngineClient, page: number, revision: number): ImageBitmap | null {
  const cache = cacheOf(engine);
  const key = keyOf(page, revision);
  const entry = cache.get(key);
  if (!entry) return null;
  cache.delete(key);
  cache.set(key, entry);
  return entry.bitmap;
}

/**
 * Keep a scaled copy of a freshly rendered page (before the caller closes `source`). A sharper copy replaces a
 * blurrier one; the least recently used copies are closed once the cache is full.
 */
export function keepPlaceholder(engine: PdfEngineClient, page: number, revision: number, source: ImageBitmap) {
  if (typeof createImageBitmap !== "function" || !source.width || !source.height) return;
  const cache = cacheOf(engine);
  const key = keyOf(page, revision);
  const width = Math.min(PLACEHOLDER_WIDTH, source.width);
  const known = cache.get(key);
  if (known && known.width >= width) return;
  const height = Math.max(1, Math.round((source.height * width) / source.width));
  void createImageBitmap(source, { resizeWidth: width, resizeHeight: height, resizeQuality: "medium" })
    .then((bitmap) => {
      const current = cache.get(key);
      if (current && current.width >= width) {
        bitmap.close();
        return;
      }
      current?.bitmap.close();
      cache.delete(key);
      cache.set(key, { bitmap, width });
      // Copies of older revisions of this page are never shown again.
      for (const [other, entry] of cache) {
        if (other !== key && other.startsWith(`${page}:`) && Number(other.split(":")[1]) < revision) {
          entry.bitmap.close();
          cache.delete(other);
        }
      }
      while (cache.size > PLACEHOLDER_PAGES) {
        const [oldest, entry] = cache.entries().next().value as [string, Placeholder];
        entry.bitmap.close();
        cache.delete(oldest);
      }
    })
    .catch(() => undefined);
}

/** Draw a bitmap into a canvas at the bitmap's own size (the canvas's CSS box scales it). */
export function paintBitmap(canvas: HTMLCanvasElement, bitmap: ImageBitmap) {
  if (canvas.width !== bitmap.width) canvas.width = bitmap.width;
  if (canvas.height !== bitmap.height) canvas.height = bitmap.height;
  const context = canvas.getContext("2d");
  if (!context) return;
  context.drawImage(bitmap, 0, 0);
}
