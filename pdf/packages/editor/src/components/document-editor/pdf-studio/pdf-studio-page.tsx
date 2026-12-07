"use client";

import * as React from "react";
import { flushSync } from "react-dom";

import type { PdfEngineClient } from "@/components/document-editor/pdf-studio/pdf-engine-client";
import { keepPlaceholder, paintBitmap, takePlaceholder } from "@/components/document-editor/pdf-studio/pdf-studio-raster-cache";

/** QF-9040: a zoom renders the sharp raster once it has settled this long (the scaled raster shows meanwhile). */
export const ZOOM_SETTLE_MS = 140;
/** Highest raster density for a page view (device pixels per inch). */
const MAX_DPI = 288;
/** A page raster above this many device pixels is rendered at a lower density. */
const MAX_PIXELS = 16_000_000;

/**
 * One page of the editor: a canvas the engine paints when the page is near
 * the viewport, plus the tool overlay passed as children. `revision`
 * changes after every applied edit, which repaints visible pages only.
 */
export function PdfStudioPage({
  engine,
  page,
  size,
  cssPerPoint,
  revision,
  visible,
  onVisible,
  onPainted,
  children,
  pageRef,
}: {
  engine: PdfEngineClient;
  page: number;
  size: [number, number];
  cssPerPoint: number;
  revision: number;
  visible: boolean;
  onVisible: (page: number, visible: boolean, ratio: number) => void;
  /** QF-9040: the sharp raster of `revision` is on screen (optimistic previews of the edit give way to it). */
  onPainted?: (page: number, revision: number) => void;
  children?: React.ReactNode;
  pageRef?: (element: HTMLDivElement | null) => void;
}) {
  const host = React.useRef<HTMLDivElement>(null);
  const canvas = React.useRef<HTMLCanvasElement>(null);
  const [painted, setPainted] = React.useState<string | null>(null);
  const [failed, setFailed] = React.useState<string | null>(null);
  const width = Math.round(size[0] * cssPerPoint);
  const height = Math.round(size[1] * cssPerPoint);

  React.useEffect(() => {
    const element = host.current;
    if (!element) return;
    const observer = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) onVisible(page, entry.isIntersecting, entry.intersectionRatio);
      },
      { rootMargin: "600px 0px", threshold: [0, 0.25, 0.5, 0.75, 1] },
    );
    observer.observe(element);
    return () => {
      observer.disconnect();
      // An unmounted page (single-page view, a deleted page) is not on screen.
      onVisible(page, false, 0);
    };
  }, [page, onVisible]);

  const key = `${revision}:${cssPerPoint}`;
  // QF-9040: what the canvas shows: the revision of its content and whether it is only a low-resolution
  // placeholder. The canvas keeps showing it (scaled by its CSS box) until the sharp raster is drawn over it, so a
  // page never blanks or flashes on a zoom, an edit, an undo or a return to it.
  const shown = React.useRef<{ revision: number; placeholder: boolean } | null>(null);
  const reportPainted = React.useEffectEvent((at: number) => onPainted?.(page, at));
  /** The canvas shows this page (its raster or its kept copy): the "Rendering" label hides at once, without a re-render. */
  const markContent = (on: boolean) => {
    if (host.current) host.current.dataset.content = on ? "true" : "false";
  };
  // A page far from the viewport gives its raster back (QF-2565): only the
  // pages on screen hold canvas memory, however far the reader scrolls.
  React.useEffect(() => {
    if (visible || painted === null || !canvas.current) return;
    canvas.current.width = 0;
    canvas.current.height = 0;
    shown.current = null;
    markContent(false);
    const timer = window.setTimeout(() => setPainted(null), 0);
    return () => window.clearTimeout(timer);
  }, [visible, painted]);
  // A page coming into view, or a page component that is new (single-page view), shows its kept copy at once.
  React.useLayoutEffect(() => {
    if (!visible || !canvas.current || shown.current) return;
    const copy = takePlaceholder(engine, page, revision);
    if (!copy) return;
    paintBitmap(canvas.current, copy);
    shown.current = { revision, placeholder: true };
    markContent(true);
  }, [engine, page, revision, visible]);
  React.useEffect(() => {
    if (!visible || painted === key) return;
    let cancelled = false;
    const ratio = typeof window === "undefined" ? 1 : window.devicePixelRatio || 1;
    let dpi = Math.min(MAX_DPI, Math.max(36, Math.round(72 * cssPerPoint * ratio)));
    const pixels = (size[0] * dpi * size[1] * dpi) / (72 * 72);
    if (pixels > MAX_PIXELS) dpi = Math.max(36, Math.floor(dpi * Math.sqrt(MAX_PIXELS / pixels)));
    // A zoom change of a page that already shows its content scales the raster at once and renders quietly once the
    // zoom settles (a wheel or pinch zoom is many steps); an edit renders at once.
    const quiet = shown.current?.revision === revision && !shown.current.placeholder;
    // A render not started yet is dropped when the page leaves the screen or the zoom moves on.
    const abort = new AbortController();
    // QF-9040: an edited page first gets a quick raster at half the density (a quarter of the pixels), then the
    // sharp one; the engine's result replaces the edit's preview sooner.
    const edited = Boolean(shown.current && !shown.current.placeholder && shown.current.revision !== revision);
    const draw = (density: number, sharp: boolean) =>
      engine.render(page, density, { signal: abort.signal }).then(({ bitmap }) => {
        if (cancelled || !canvas.current) {
          bitmap.close();
          return false;
        }
        paintBitmap(canvas.current, bitmap);
        if (sharp) keepPlaceholder(engine, page, revision, bitmap);
        bitmap.close();
        shown.current = { revision, placeholder: !sharp };
        setFailed(null);
        if (sharp) setPainted(key);
        markContent(true);
        reportPainted(revision);
        return true;
      });
    const timer = window.setTimeout(() => {
      void (edited && dpi >= 96 ? draw(Math.round(dpi / 2), false) : Promise.resolve(true))
        .then((go) => (go ? draw(dpi, true) : false))
        .catch((error: Error) => {
          if (!cancelled) setFailed(error.message);
        });
    }, quiet ? ZOOM_SETTLE_MS : 0);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
      abort.abort();
    };
  }, [engine, page, visible, key, painted, cssPerPoint, size, revision]);

  return (
    <div
      ref={(element) => {
        host.current = element;
        pageRef?.(element);
      }}
      data-page={page}
      onPointerDownCapture={(event) => {
        // QF-4403: a page reports itself visible from an IntersectionObserver, which can lag a quick scroll (a busy
        // main thread, a page just scrolled into view): its tools layer was not mounted yet and the press fell on the
        // bare page, so Image, Highlight, Sign… did nothing. A press on the page proves it is on screen: mount its
        // layer now and hand the same press to it.
        if (visible || event.target === event.currentTarget.querySelector("[data-tool]")) return;
        const native = event.nativeEvent;
        flushSync(() => onVisible(page, true, 1));
        const layer = host.current?.querySelector("[data-tool]");
        const target = document.elementFromPoint(native.clientX, native.clientY);
        if (!layer || !target || !layer.contains(target)) return;
        event.stopPropagation();
        target.dispatchEvent(new PointerEvent("pointerdown", {
          bubbles: true, cancelable: true, composed: true, view: window,
          clientX: native.clientX, clientY: native.clientY, screenX: native.screenX, screenY: native.screenY,
          button: native.button, buttons: native.buttons, pointerId: native.pointerId, pointerType: native.pointerType, isPrimary: native.isPrimary,
          ctrlKey: native.ctrlKey, shiftKey: native.shiftKey, altKey: native.altKey, metaKey: native.metaKey,
        }));
      }}
      data-content="false"
      className="group relative mx-auto shrink-0 bg-white shadow-[var(--shadow-md)] ring-1 ring-[var(--border-default)]"
      style={{ width, height }}
      aria-label={`Page ${page}`}
      role="group"
    >
      <canvas ref={canvas} className="absolute inset-0 h-full w-full" aria-hidden="true" />
      {!failed ? (
        <span data-rendering="" className="absolute left-2 top-2 rounded bg-[var(--bg-elevated)] px-2 py-0.5 font-ui text-[11px] text-[var(--text-tertiary)] group-data-[content=true]:hidden">Rendering page {page}…</span>
      ) : null}
      {failed ? (
        <span className="absolute inset-x-4 top-4 rounded-lg border border-[var(--status-danger-border)] bg-[var(--status-danger-bg)] px-3 py-2 font-ui text-xs text-[var(--text-danger)]">
          Page {page} could not be rendered: {failed}
        </span>
      ) : null}
      {children}
    </div>
  );
}

/** Where a dragged thumbnail would land: before or after this page. */
export type ThumbnailDrop = "before" | "after" | null;

/**
 * A thumbnail of the Pages panel, painted at low density when scrolled into
 * view. It is a drag source and drop target for reordering (the panel turns
 * a drop into `movePage`) and opens the page context menu on right-click.
 */
export function PdfStudioThumbnail({
  engine,
  page,
  size,
  revision,
  active,
  onSelect,
  drop,
  onDragStart,
  onDragOver,
  onDrop,
  onDragEnd,
  onContextMenu,
}: {
  engine: PdfEngineClient;
  page: number;
  size: [number, number];
  revision: number;
  active: boolean;
  onSelect: (page: number) => void;
  drop?: ThumbnailDrop;
  onDragStart?: (page: number, event: React.DragEvent) => void;
  onDragOver?: (page: number, position: "before" | "after", event: React.DragEvent) => void;
  onDrop?: (page: number, event: React.DragEvent) => void;
  onDragEnd?: () => void;
  onContextMenu?: (page: number, event: React.MouseEvent) => void;
}) {
  const host = React.useRef<HTMLButtonElement>(null);
  const canvas = React.useRef<HTMLCanvasElement>(null);
  const [near, setNear] = React.useState(false);
  const [painted, setPainted] = React.useState<number | null>(null);
  const width = 120;
  const height = Math.max(40, Math.round((size[1] / Math.max(size[0], 1)) * width));
  React.useEffect(() => {
    const element = host.current;
    if (!element) return;
    const observer = new IntersectionObserver((entries) => setNear(entries.some((entry) => entry.isIntersecting)), { rootMargin: "400px 0px" });
    observer.observe(element);
    return () => observer.disconnect();
  }, []);
  React.useEffect(() => {
    if (!near || painted === revision) return;
    let cancelled = false;
    const dpi = Math.max(12, Math.min(72, Math.round((width * 2 * 72) / Math.max(size[0], 1))));
    // Thumbnails wait a moment so visible pages render first.
    const timer = window.setTimeout(() => {
      // QF-9040: thumbnails render when the worker is quiet, never ahead of a page or an edit.
      void engine
        .render(page, dpi, { background: true })
        .then(({ bitmap, width: w, height: h }) => {
          if (cancelled || !canvas.current) {
            bitmap.close();
            return;
          }
          canvas.current.width = w;
          canvas.current.height = h;
          canvas.current.getContext("2d")?.drawImage(bitmap, 0, 0);
          // QF-9040: a page whose thumbnail was painted never opens blank in the canvas.
          keepPlaceholder(engine, page, revision, bitmap);
          bitmap.close();
          setPainted(revision);
        })
        .catch(() => undefined);
    }, 120);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [engine, page, near, revision, painted, size]);
  return (
    <button
      ref={host}
      type="button"
      data-ui="pdf-studio-thumb"
      draggable={Boolean(onDragStart)}
      onClick={() => onSelect(page)}
      onDragStart={(event) => onDragStart?.(page, event)}
      onDragOver={(event) => {
        if (!onDragOver) return;
        const rect = event.currentTarget.getBoundingClientRect();
        onDragOver(page, event.clientY < rect.top + rect.height / 2 ? "before" : "after", event);
      }}
      onDrop={(event) => onDrop?.(page, event)}
      onDragEnd={() => onDragEnd?.()}
      onContextMenu={(event) => {
        if (!onContextMenu) return;
        event.preventDefault();
        onContextMenu(page, event);
      }}
      aria-current={active ? "page" : undefined}
      aria-label={`Page ${page}`}
      className={`group relative flex w-full flex-col items-center gap-1 rounded-lg px-2 pb-1.5 pt-2 outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-brand)] ${active ? "bg-[color-mix(in_srgb,var(--brand)_10%,transparent)]" : "hover:bg-[var(--bg-hover)]"}`}
    >
      {drop ? (
        <span aria-hidden="true" className={`pointer-events-none absolute inset-x-2 h-0.5 rounded-full bg-[var(--brand)] ${drop === "before" ? "-top-px" : "-bottom-px"}`} />
      ) : null}
      <span
        className={`block bg-white shadow-[var(--shadow-xs)] ring-1 ${active ? "ring-2 ring-[var(--border-brand)]" : "ring-[var(--border-default)]"}`}
        style={{ width, height }}
      >
        <canvas ref={canvas} className="h-full w-full" aria-hidden="true" />
      </span>
      <span className={`font-ui text-[11px] tabular-nums ${active ? "font-semibold text-[var(--text-brand)]" : "text-[var(--text-secondary)]"}`}>{page}</span>
    </button>
  );
}
