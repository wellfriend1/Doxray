"use client";

import * as React from "react";

import { Skeleton } from "@/components/ui/skeleton";
import type { PdfEngineClient } from "@/components/document-editor/pdf-studio/pdf-engine-client";
import { PdfStudioPage } from "@/components/document-editor/pdf-studio/pdf-studio-page";
import { CANVAS_PADDING } from "@/components/document-editor/pdf-studio/pdf-studio-zoom";
import { createFactorCoalescer, createFrameCoalescer, wheelIntent, wheelZoomFactor } from "@/components/document-editor/pdf-studio/pdf-studio-wheel";

/** QF-4400: how a pan started. `right` and `middle` are mouse buttons, `left` the main button with Space or the Hand tool. */
export type PanKind = "right" | "middle" | "left" | "touch";
type PanGesture = { id: number; kind: PanKind; x: number; y: number; left: number; top: number; moved: boolean; target: EventTarget | null };
/** Pixels a pointer moves before a press becomes a pan (below it a right press is still a right click). */
export const PAN_SLOP = 4;
/** Text fields keep the main button even with Space held or the Hand tool on. */
const PAN_EXEMPT = "input, textarea, select, [contenteditable=true], [data-no-pan]";

/** QF-4400: which pan a pointer press starts on the editor canvas, if any. */
export function panKind(event: { button: number; pointerType: string }, state: { hand: boolean; space: boolean }): PanKind | null {
  if (event.pointerType === "touch") return state.hand ? "touch" : null;
  if (event.button === 2) return "right";
  if (event.button === 1) return "middle";
  if (event.button === 0 && (state.hand || state.space)) return "left";
  return null;
}

function typingIn(target: EventTarget | null) {
  return target instanceof HTMLElement && (target.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName) || target.getAttribute("role") === "textbox" || target.getAttribute("role") === "combobox");
}

/**
 * The scrolling canvas: every page (continuous) or the current page
 * (single), centred on the canvas colour. It reports its size (fit zooms
 * follow it), turns Ctrl+wheel into zoom anchored at the pointer, and keeps
 * the point under the pointer (or the centre) in place when the zoom
 * changes. The page itself never scrolls: only this element does.
 */
export function PdfStudioCanvas({
  engine,
  ready,
  sizes,
  cssPerPoint,
  viewMode,
  currentPage,
  visible,
  onVisible,
  revisionOf,
  registerPage,
  renderOverlay,
  onPainted,
  viewportRef,
  onResize,
  onZoomBy,
  failure,
  hand = false,
  children,
}: {
  engine: PdfEngineClient | null;
  ready: boolean;
  sizes: [number, number][];
  cssPerPoint: number;
  viewMode: "continuous" | "single";
  currentPage: number;
  visible: Set<number>;
  onVisible: (page: number, visible: boolean, ratio: number) => void;
  revisionOf: (page: number) => number;
  registerPage: (page: number, element: HTMLDivElement | null) => void;
  renderOverlay: (page: number) => React.ReactNode;
  /** QF-9040: a page painted its sharp raster of a revision. */
  onPainted?: (page: number, revision: number) => void;
  viewportRef: React.RefObject<HTMLDivElement | null>;
  onResize: (size: { width: number; height: number }) => void;
  /** Ctrl+wheel: zoom by `factor`. */
  onZoomBy: (factor: number) => void;
  failure: string | null;
  /** QF-4400: the Hand tool is on: a main-button (or one-finger) drag moves the pages. */
  hand?: boolean;
  /** Floating layers over the canvas (find bar, banners, feedback). */
  children?: React.ReactNode;
}) {
  const anchor = React.useRef<{ x: number; y: number } | null>(null);
  const previous = React.useRef(cssPerPoint);
  const zoomBy = React.useEffectEvent((factor: number) => onZoomBy(factor));
  const resized = React.useEffectEvent((size: { width: number; height: number }) => onResize(size));
  const handOn = React.useEffectEvent(() => hand);
  /** QF-9400: Space is held (the temporary Hand): the wheel scrolls, it does not zoom. */
  const spaceHeld = React.useRef(false);

  // QF-4400 (owner): the pages move with the mouse. The right button dragged (a plain right click, with no drag,
  // still opens the editor's menu), the middle button, Space + the main button, or the Hand tool (main button, one
  // finger). Listeners run in the capture phase so a pan never reaches the page's own tools (no text box, shape or
  // selection starts under a pan), and a drag never opens the context menu.
  React.useEffect(() => {
    const element = viewportRef.current;
    if (!element) return;
    let pan: PanGesture | null = null;
    // QF-9403: the pointer moves many times a frame; the pages scroll once per frame, to the last place it reached.
    const scrollFrame = createFrameCoalescer<[number, number]>(([left, top]) => {
      element.scrollLeft = left;
      element.scrollTop = top;
    });
    let space = false;
    let hovering = false;
    /** A contextmenu that arrived while the right button was still down (Linux, macOS): replayed on release without a drag. */
    let heldMenu = false;
    /** The right button was dragged: the contextmenu that follows the release (Windows) is dropped. */
    let dropMenu = false;
    let dropClick = false;
    let replaying = false;
    const touches = new Set<number>();
    const show = () => {
      if (pan?.moved) element.dataset.pan = "active";
      else if (space) element.dataset.pan = "ready";
      else delete element.dataset.pan;
    };
    const end = (event: PointerEvent | null) => {
      const gesture = pan;
      if (!gesture) return;
      scrollFrame.flush();
      pan = null;
      try { element.releasePointerCapture(gesture.id); } catch {}
      show();
      if (gesture.kind === "right") {
        if (gesture.moved) {
          dropMenu = true;
          window.setTimeout(() => { dropMenu = false; }, 600);
        } else if (heldMenu && event && gesture.target instanceof Element && gesture.target.isConnected) {
          replaying = true;
          try {
            gesture.target.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, composed: true, view: window, button: 2, clientX: gesture.x, clientY: gesture.y, screenX: event.screenX, screenY: event.screenY }));
          } finally {
            replaying = false;
          }
        }
        heldMenu = false;
      } else if (gesture.moved) {
        dropClick = true;
        window.setTimeout(() => { dropClick = false; }, 0);
      }
    };
    const pointerDown = (event: PointerEvent) => {
      if (event.pointerType === "touch") {
        touches.add(event.pointerId);
        // A second finger is a pinch (the touch listeners below), never a pan.
        if (touches.size > 1) {
          if (pan?.kind === "touch") end(null);
          return;
        }
        if (!handOn()) return;
      }
      const kind = panKind(event, { hand: handOn(), space });
      if (!kind || pan) return;
      if (kind === "left" && event.target instanceof Element && event.target.closest(PAN_EXEMPT)) return;
      pan = { id: event.pointerId, kind, x: event.clientX, y: event.clientY, left: element.scrollLeft, top: element.scrollTop, moved: false, target: event.target };
      try { element.setPointerCapture(event.pointerId); } catch {}
      event.stopPropagation();
      if (kind === "touch") event.preventDefault();
    };
    // The mouse's own default (text selection, middle-button autoscroll, focus moving away) is stopped here; the
    // pointerdown above already kept the event from the page's tools.
    const mouseDown = (event: MouseEvent) => {
      if (event.button === 1 || event.button === 2 || (event.button === 0 && (space || handOn()) && !(event.target instanceof Element && event.target.closest(PAN_EXEMPT)))) {
        event.preventDefault();
        event.stopPropagation();
      }
    };
    const pointerMove = (event: PointerEvent) => {
      if (!pan || event.pointerId !== pan.id) return;
      const dx = event.clientX - pan.x;
      const dy = event.clientY - pan.y;
      if (!pan.moved && Math.hypot(dx, dy) < PAN_SLOP) return;
      if (!pan.moved) {
        pan.moved = true;
        show();
      }
      scrollFrame.push([pan.left - dx, pan.top - dy]);
      event.stopPropagation();
    };
    const pointerUp = (event: PointerEvent) => {
      if (event.pointerType === "touch") touches.delete(event.pointerId);
      if (!pan || event.pointerId !== pan.id) return;
      event.stopPropagation();
      end(event);
    };
    const contextMenu = (event: MouseEvent) => {
      if (replaying) return;
      if (pan?.kind === "right") {
        event.preventDefault();
        event.stopPropagation();
        heldMenu = true;
      } else if (dropMenu || pan?.moved) {
        event.preventDefault();
        event.stopPropagation();
        dropMenu = false;
      }
    };
    const click = (event: MouseEvent) => {
      if (!dropClick) return;
      event.preventDefault();
      event.stopPropagation();
      dropClick = false;
    };
    const keyDown = (event: KeyboardEvent) => {
      if (event.code !== "Space" || event.ctrlKey || event.metaKey || event.altKey || typingIn(event.target)) return;
      const active = document.activeElement;
      if (!hovering && !(active && element.contains(active))) return;
      event.preventDefault();
      if (!space) {
        space = true;
        spaceHeld.current = true;
        show();
      }
    };
    const keyUp = (event: KeyboardEvent) => {
      if (event.code !== "Space" || !space) return;
      space = false;
      spaceHeld.current = false;
      show();
    };
    const blur = () => {
      space = false;
      spaceHeld.current = false;
      touches.clear();
      if (pan) end(null);
      show();
    };
    const enter = () => { hovering = true; };
    const leave = () => { hovering = false; };
    element.addEventListener("pointerdown", pointerDown, true);
    element.addEventListener("mousedown", mouseDown, true);
    element.addEventListener("pointermove", pointerMove, true);
    element.addEventListener("pointerup", pointerUp, true);
    element.addEventListener("pointercancel", pointerUp, true);
    element.addEventListener("contextmenu", contextMenu, true);
    element.addEventListener("click", click, true);
    element.addEventListener("pointerenter", enter);
    element.addEventListener("pointerleave", leave);
    window.addEventListener("keydown", keyDown);
    window.addEventListener("keyup", keyUp);
    window.addEventListener("blur", blur);
    return () => {
      element.removeEventListener("pointerdown", pointerDown, true);
      element.removeEventListener("mousedown", mouseDown, true);
      element.removeEventListener("pointermove", pointerMove, true);
      element.removeEventListener("pointerup", pointerUp, true);
      element.removeEventListener("pointercancel", pointerUp, true);
      element.removeEventListener("contextmenu", contextMenu, true);
      element.removeEventListener("click", click, true);
      element.removeEventListener("pointerenter", enter);
      element.removeEventListener("pointerleave", leave);
      scrollFrame.cancel();
      window.removeEventListener("keydown", keyDown);
      window.removeEventListener("keyup", keyUp);
      window.removeEventListener("blur", blur);
      delete element.dataset.pan;
    };
  }, [viewportRef]);

  React.useEffect(() => {
    const element = viewportRef.current;
    if (!element) return;
    const observer = new ResizeObserver(([entry]) => resized({ width: Math.round(entry.contentRect.width), height: Math.round(entry.contentRect.height) }));
    observer.observe(element);
    // QF-4213 (owner, r54): the plain wheel zooms the pages too (not only Ctrl+wheel or a trackpad pinch, which
    // arrives as Ctrl+wheel); the point under the pointer stays put. A sideways swipe and Shift+wheel still scroll.
    // QF-9400 (owner): with the Hand tool on, or Space held, the wheel scrolls the document; a trackpad's smooth scroll
    // scrolls too. Only a zoom is taken from the browser (preventDefault), and many wheel steps of a frame zoom once.
    const zoomFrame = createFactorCoalescer((factor) => zoomBy(factor));
    const onWheel = (event: WheelEvent) => {
      if (wheelIntent(event, { hand: handOn(), space: spaceHeld.current }) === "scroll") return;
      event.preventDefault();
      const rect = element.getBoundingClientRect();
      anchor.current = { x: event.clientX - rect.left, y: event.clientY - rect.top };
      zoomFrame.push(wheelZoomFactor(event));
    };
    // QF-3462: a two-finger touch pinch zooms around its middle, like Ctrl+wheel around the pointer (touch events,
    // not passive, so the browser's own gesture does not take the second finger).
    let spread = 0;
    const gap = (list: TouchList) => Math.hypot(list[0].clientX - list[1].clientX, list[0].clientY - list[1].clientY);
    const touchStart = (event: TouchEvent) => {
      if (event.touches.length === 2) spread = gap(event.touches);
    };
    const touchMove = (event: TouchEvent) => {
      if (event.touches.length !== 2 || spread <= 0) return;
      event.preventDefault();
      const now = gap(event.touches);
      const rect = element.getBoundingClientRect();
      anchor.current = { x: (event.touches[0].clientX + event.touches[1].clientX) / 2 - rect.left, y: (event.touches[0].clientY + event.touches[1].clientY) / 2 - rect.top };
      if (Math.abs(now / spread - 1) > 0.02) {
        zoomBy(now / spread);
        spread = now;
      }
    };
    const touchEnd = (event: TouchEvent) => {
      if (event.touches.length < 2) spread = 0;
    };
    element.addEventListener("wheel", onWheel, { passive: false });
    element.addEventListener("touchstart", touchStart, { passive: true });
    element.addEventListener("touchmove", touchMove, { passive: false });
    element.addEventListener("touchend", touchEnd);
    element.addEventListener("touchcancel", touchEnd);
    return () => {
      observer.disconnect();
      zoomFrame.cancel();
      element.removeEventListener("wheel", onWheel);
      element.removeEventListener("touchstart", touchStart);
      element.removeEventListener("touchmove", touchMove);
      element.removeEventListener("touchend", touchEnd);
      element.removeEventListener("touchcancel", touchEnd);
    };
  }, [viewportRef]);

  React.useLayoutEffect(() => {
    const element = viewportRef.current;
    const before = previous.current;
    previous.current = cssPerPoint;
    if (!element || before === cssPerPoint) return;
    const ratio = cssPerPoint / before;
    const at = anchor.current ?? { x: element.clientWidth / 2, y: element.clientHeight / 2 };
    anchor.current = null;
    element.scrollLeft = (element.scrollLeft + at.x) * ratio - at.x;
    element.scrollTop = (element.scrollTop + at.y) * ratio - at.y;
  }, [cssPerPoint, viewportRef]);

  const pages = viewMode === "single" ? [currentPage] : sizes.map((_, index) => index + 1);
  return (
    <div className="relative min-h-0 min-w-0 flex-1">
      <div
        ref={viewportRef}
        className="absolute inset-0 overflow-auto overscroll-contain bg-[var(--bg-subtle)]"
        data-ui="pdf-studio-viewport"
        data-hand={hand ? "true" : undefined}
        style={hand ? { touchAction: "none" } : undefined}
        tabIndex={-1}
      >
        {failure ? (
          <p className="m-6 rounded-lg border border-[var(--status-danger-border)] bg-[var(--status-danger-bg)] p-4 font-ui text-sm text-[var(--text-danger)]">The editor could not open this version: {failure}</p>
        ) : null}
        {!ready && !failure ? (
          <div className="flex justify-center" style={{ padding: CANVAS_PADDING }}>
            <Skeleton className="aspect-[17/22] w-[min(816px,100%)] rounded-none bg-[var(--bg-elevated)] shadow-[var(--shadow-pdf-preview)]" />
          </div>
        ) : null}
        {engine && ready ? (
          <div className="flex min-w-max flex-col items-center gap-4" style={{ padding: CANVAS_PADDING }}>
            {pages.map((page) => {
              const size = sizes[page - 1];
              if (!size) return null;
              return (
                <PdfStudioPage
                  key={page}
                  engine={engine}
                  page={page}
                  size={size}
                  cssPerPoint={cssPerPoint}
                  revision={revisionOf(page)}
                  visible={viewMode === "single" || visible.has(page)}
                  onVisible={onVisible}
                  onPainted={onPainted}
                  pageRef={(element) => registerPage(page, element)}
                >
                  {viewMode === "single" || visible.has(page) ? renderOverlay(page) : null}
                </PdfStudioPage>
              );
            })}
          </div>
        ) : null}
      </div>
      {children}
    </div>
  );
}
