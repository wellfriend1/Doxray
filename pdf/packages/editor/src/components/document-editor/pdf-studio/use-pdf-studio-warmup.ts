"use client";

import * as React from "react";

import type { PdfEngineClient } from "@/components/document-editor/pdf-studio/pdf-engine-client";
import { loadCssFont, registerEngineFont } from "@/components/document-editor/pdf-studio/pdf-font-library";
import type { FontCatalogEntry, PageTextLayout } from "@/components/document-editor/pdf-studio/pdf-studio-types";

/**
 * QF-9040: the editor gets ready for the first click while the person looks at the page. Once the visible pages
 * are painted and the engine has been quiet for a moment, it:
 *   - registers the faces the editor always needs (new text's default face, the substitutes every text edit may
 *     use) and the library matches of the visible pages' fonts, in the engine and for on-screen previews;
 *   - reports `warm`, after which the page maps every tool needs (text layout, objects, annotations) are read for
 *     the visible pages whatever the tool, so the first click of Edit Object, Highlight or the eraser is instant.
 * Everything runs in idle time, one font at a time, after the pages are on screen.
 */
export const WARMUP_DELAY_MS = 400;
/** Faces every text edit may need: the default for new text and the engine's substitutes. */
export const WARM_FONTS = ["liberation-sans-regular", "noto-sans-regular", "dejavu-sans-regular", "liberation-serif-regular"];

function idle(callback: () => void, timeout = 1500) {
  if (typeof window === "undefined") return () => undefined;
  if (typeof window.requestIdleCallback === "function") {
    const handle = window.requestIdleCallback(callback, { timeout });
    return () => window.cancelIdleCallback(handle);
  }
  const handle = window.setTimeout(callback, 60);
  return () => window.clearTimeout(handle);
}

export function usePdfStudioWarmup({ engine, ready, fonts, layouts, extraFonts = [] }: { engine: PdfEngineClient | null; ready: boolean; fonts: FontCatalogEntry[]; layouts: PageTextLayout[]; extraFonts?: string[] }) {
  const [warm, setWarm] = React.useState(false);
  React.useEffect(() => {
    if (!engine || !ready || warm) return;
    let cancelIdle: () => void = () => undefined;
    const timer = window.setTimeout(() => {
      cancelIdle = idle(() => setWarm(true));
    }, WARMUP_DELAY_MS);
    return () => {
      window.clearTimeout(timer);
      cancelIdle();
    };
  }, [engine, ready, warm]);

  // The faces to have ready: the always-needed ones, the chosen one, and the visible pages' library matches.
  const wanted = React.useMemo(() => {
    const ids = new Set<string>([...WARM_FONTS, ...extraFonts]);
    for (const layout of layouts) for (const font of layout.fonts) if (font.libraryMatch?.font) ids.add(font.libraryMatch.font);
    return [...ids].sort();
  }, [layouts, extraFonts]);
  const done = React.useRef(new Set<string>());
  const key = wanted.join("|");
  React.useEffect(() => {
    if (!engine || !warm || !fonts.length) return;
    let cancelled = false;
    let cancelIdle: () => void = () => undefined;
    const queue = wanted.filter((id) => !done.current.has(id));
    const next = () => {
      if (cancelled) return;
      const id = queue.shift();
      if (!id) return;
      const entry = fonts.find((candidate) => candidate.id === id);
      if (!entry) {
        next();
        return;
      }
      done.current.add(id);
      void Promise.all([registerEngineFont(engine, entry).catch(() => false), loadCssFont(entry)]).finally(() => {
        cancelIdle = idle(next);
      });
    };
    cancelIdle = idle(next);
    return () => {
      cancelled = true;
      cancelIdle();
    };
    // `key` stands for `wanted`.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [engine, warm, fonts, key]);
  return warm;
}
