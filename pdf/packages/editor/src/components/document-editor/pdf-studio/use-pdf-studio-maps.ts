"use client";

import * as React from "react";

import { PdfEngineError, type PdfEngineClient } from "@/components/document-editor/pdf-studio/pdf-engine-client";
import { MARKUP_TOOLS } from "@/components/document-editor/pdf-studio/pdf-studio-tools";
import type { EditorTool, FontCatalogEntry, PageAnnotations, PageObjects, PageTextLayout, Transform } from "@/components/document-editor/pdf-studio/pdf-studio-types";
import { usePdfStudioWarmup } from "@/components/document-editor/pdf-studio/use-pdf-studio-warmup";

type Maps<T> = Record<string, T>;
type Setter<T> = React.Dispatch<React.SetStateAction<Maps<T>>>;
export type LatestMaps = {
  layouts: Map<number, { revision: number; value: PageTextLayout }>;
  objects: Map<number, { revision: number; value: PageObjects }>;
  annotations: Map<number, { revision: number; value: PageAnnotations }>;
};

/** The newest map of each page among `maps` (keyed `page:revision`). */
function newest<T>(maps: Maps<T>) {
  const out = new Map<number, { revision: number; value: T }>();
  for (const [key, value] of Object.entries(maps)) {
    const [page, revision] = key.split(":").map(Number);
    const known = out.get(page);
    if (!known || known.revision < revision) out.set(page, { revision, value });
  }
  return out;
}

/** Keep one revision of a page's map: the new one replaces older ones once it arrives. */
function store<T>(set: Setter<T>, key: string, value: T) {
  const [page, revision] = key.split(":");
  set((current) => {
    const next: Maps<T> = {};
    for (const [known, entry] of Object.entries(current)) if (known.split(":")[0] !== page || Number(known.split(":")[1]) > Number(revision)) next[known] = entry;
    next[key] = value;
    return next;
  });
}

/**
 * QF-9040, QF-9043: the page maps the editor's tools use (geometry, text layout, objects, annotations), read for the
 * pages on screen. Before the editor is warm only what the current tool needs is read; once warm every visible
 * page's maps are read whatever the tool (in the background: they wait for a quiet engine), so the first click of a
 * tool is instant. A map in flight is never asked for again. `latest` keeps each page's last maps on screen while
 * the maps of its new revision are read.
 */
export function usePdfStudioMaps({
  engine,
  ready,
  pages,
  pageCount,
  tool,
  layersPage,
  revisionOf,
  transforms,
  setTransforms,
  layouts,
  setLayouts,
  objects,
  setObjects,
  fonts,
  font,
}: {
  engine: PdfEngineClient | null;
  ready: boolean;
  /** The pages whose maps are wanted (on screen, or the single page shown). */
  pages: number[];
  pageCount: number;
  tool: EditorTool;
  /** The page the Layers panel lists (its maps are always read), if it is open. */
  layersPage: number | null;
  revisionOf: (page: number) => number;
  transforms: Record<number, Transform>;
  setTransforms: React.Dispatch<React.SetStateAction<Record<number, Transform>>>;
  layouts: Maps<PageTextLayout>;
  setLayouts: Setter<PageTextLayout>;
  objects: Maps<PageObjects>;
  setObjects: Setter<PageObjects>;
  fonts: FontCatalogEntry[];
  font: string;
}) {
  const [annotations, setAnnotations] = React.useState<Maps<PageAnnotations>>({});
  /** This engine build has no annotation reader: pages have no annotation objects. */
  const [annotationsUnavailable, setAnnotationsUnavailable] = React.useState(false);
  const reading = React.useRef(new Set<string>());
  const latest = React.useMemo<LatestMaps>(() => ({ layouts: newest(layouts), objects: newest(objects), annotations: newest(annotations) }), [layouts, objects, annotations]);
  const pageKey = pages.join(",");
  const warmLayouts = React.useMemo(() => pages.map((page) => latest.layouts.get(page)?.value).filter((layout): layout is PageTextLayout => Boolean(layout)), [pageKey, latest]); // eslint-disable-line react-hooks/exhaustive-deps
  const extraFonts = React.useMemo(() => [font], [font]);
  const warm = usePdfStudioWarmup({ engine, ready, fonts, layouts: warmLayouts, extraFonts });

  React.useEffect(() => {
    if (!engine || !ready) return;
    const wanted = new Set(pages);
    if (layersPage) wanted.add(layersPage);
    for (const page of wanted) {
      if (page > pageCount) continue;
      const key = `${page}:${revisionOf(page)}`;
      const read = <T>(kind: string, want: boolean, have: boolean, load: () => Promise<T>, keep: (value: T) => void, failed?: (error: unknown) => void) => {
        const flight = `${kind}:${key}`;
        if (!want || have || reading.current.has(flight)) return;
        reading.current.add(flight);
        void load()
          .then(keep)
          .catch((error) => failed?.(error))
          .finally(() => reading.current.delete(flight));
      };
      const layers = page === layersPage;
      const needsLayout = tool === "editText" || MARKUP_TOOLS.has(tool) || layers;
      const needsObjects = tool === "editObject" || tool === "form" || tool === "sign" || tool === "signDigital" || layers; // QF-9124: the Sign tools read the page's objects
      const needsAnnotations = tool === "editObject" || tool === "eraser";
      read("info", true, Boolean(transforms[page]), () => engine.pageInfo(page), (info) => setTransforms((current) => ({ ...current, [page]: info.transform72 })));
      read("layout", warm || needsLayout, Boolean(layouts[key]), () => engine.textLayout(page, { background: !needsLayout }), (layout) => store(setLayouts, key, layout));
      read("objects", warm || needsObjects, Boolean(objects[key]), () => engine.pageObjects(page, { background: !needsObjects }), (found) => store(setObjects, key, found));
      read(
        "annotations",
        !annotationsUnavailable && (warm || needsAnnotations),
        Boolean(annotations[key]),
        () => engine.pageAnnotations(page, { background: !needsAnnotations }),
        (found) => store(setAnnotations, key, found),
        (error) => {
          if (error instanceof PdfEngineError && (error.code === "EDITOR_ANNOTATIONS_UNAVAILABLE" || /pageAnnotations/.test(error.message))) setAnnotationsUnavailable(true);
          else store<PageAnnotations>(setAnnotations, key, { page, annotations: [] });
        },
      );
    }
  }, [engine, ready, pageKey, pageCount, tool, layersPage, revisionOf, transforms, layouts, objects, annotations, annotationsUnavailable, warm, setTransforms, setLayouts, setObjects]); // eslint-disable-line react-hooks/exhaustive-deps

  return { annotations, annotationsUnavailable, latest, warm };
}
