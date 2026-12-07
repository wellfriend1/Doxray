"use client";

import * as React from "react";

/**
 * QF-7171 (owner, 2026-11-21): the one behaviour of every open popover of the shared UI (PremiumSelect, the font
 * picker, the date and time picker, the help popover).
 *
 * - `useFloatingScrollLock`: while the popover is open, the wheel, a touch drag and the scrolling keys never move
 *   anything behind it (the tool inspector, a dialog body, the page). Inside the popover its own list scrolls, with
 *   overscroll containment; at the list's end the gesture stops there instead of chaining to the panel behind.
 * - `placeFloating`: the popover's place beside its trigger, flipped above when there is more room there, and
 *   shifted and shrunk so its whole rectangle stays inside the visual viewport. A trigger that has left the screen
 *   closes the popover (`floatingTriggerVisible`) instead of dragging it off the edge.
 */

export type FloatingViewport = { left: number; top: number; width: number; height: number };
export type FloatingAnchor = { top: number; bottom: number; left: number; right: number; width: number };

/** The visual viewport in CSS pixels (a phone keyboard or pinch zoom shrinks it). */
export function floatingViewport(): FloatingViewport {
  const visual = typeof window === "undefined" ? null : window.visualViewport;
  return {
    left: visual?.offsetLeft ?? 0,
    top: visual?.offsetTop ?? 0,
    width: visual?.width ?? (typeof window === "undefined" ? 0 : window.innerWidth),
    height: visual?.height ?? (typeof window === "undefined" ? 0 : window.innerHeight),
  };
}

/** Whether any of the trigger is still on screen; a popover whose trigger left the viewport closes. */
export function floatingTriggerVisible(anchor: Pick<FloatingAnchor, "top" | "bottom" | "left" | "right">, viewport: FloatingViewport): boolean {
  return anchor.bottom > viewport.top && anchor.top < viewport.top + viewport.height && anchor.right > viewport.left && anchor.left < viewport.left + viewport.width;
}

export type FloatingPlacement = {
  /** The popover's top edge, already inside the viewport (no transform needed). */
  top: number;
  left: number;
  width: number;
  /** The most the popover may be tall; its content scrolls inside. */
  maxHeight: number;
  placement: "top" | "bottom";
};

/**
 * Where a popover goes: below the trigger, or above it when the room below is short of its content and the room
 * above is larger; then shifted and shrunk so the rectangle `top .. top + maxHeight` (or the content's height) and
 * `left .. left + width` never leave the viewport less `padding`.
 */
export function placeFloating(input: {
  anchor: FloatingAnchor;
  viewport: FloatingViewport;
  /** The content's natural height (measured, or an estimate before it renders). */
  contentHeight: number;
  /** The popover's preferred width (defaults to the trigger's). */
  width?: number;
  minWidth?: number;
  /** The tallest the popover may be on a roomy screen. */
  maxHeight?: number;
  align?: "start" | "end";
  gap?: number;
  padding?: number;
}): FloatingPlacement {
  const { anchor, viewport } = input;
  const gap = input.gap ?? 8;
  const padding = Math.min(input.padding ?? 8, viewport.width / 4, viewport.height / 4);
  const ceiling = input.maxHeight ?? 360;
  const viewportTop = viewport.top + padding;
  const viewportBottom = viewport.top + viewport.height - padding;
  const natural = Math.max(1, Math.min(input.contentHeight, ceiling));
  const below = Math.max(0, viewportBottom - (anchor.bottom + gap));
  const above = Math.max(0, anchor.top - gap - viewportTop);
  const placement: "top" | "bottom" = below < natural && above > below ? "top" : "bottom";
  const room = placement === "top" ? above : below;
  const span = Math.max(1, viewportBottom - viewportTop);
  // The chosen side's room when it holds a usable list; on a screen too short for either side the list may cover
  // its trigger, shifted to fit, rather than shrink to a sliver.
  const usable = Math.min(natural, MIN_USABLE_HEIGHT);
  const maxHeight = Math.max(1, Math.min(ceiling, span, room >= usable ? room : Math.max(room, Math.min(natural, span))));
  const height = Math.min(natural, maxHeight);
  const preferredTop = placement === "bottom" ? anchor.bottom + gap : anchor.top - gap - height;
  const top = Math.max(viewportTop, Math.min(preferredTop, viewportBottom - height));
  const width = Math.max(1, Math.min(Math.max(input.width ?? anchor.width, input.minWidth ?? 0), viewport.width - padding * 2));
  const preferredLeft = input.align === "end" ? anchor.right - width : anchor.left;
  const left = Math.max(viewport.left + padding, Math.min(preferredLeft, viewport.left + viewport.width - width - padding));
  return { top, left, width, maxHeight, placement };
}

/** The shortest list worth showing on one side of its trigger before it may cover the trigger instead. */
const MIN_USABLE_HEIGHT = 120;

const SCROLL_KEYS =new Set(["PageUp", "PageDown", "Home", "End", "ArrowUp", "ArrowDown", " ", "Spacebar"]);

function scrollsVertically(node: HTMLElement): boolean {
  const overflow = window.getComputedStyle(node).overflowY;
  return (overflow === "auto" || overflow === "scroll") && node.scrollHeight > node.clientHeight + 1;
}

/** Whether `node` or an ancestor up to `boundary` can still scroll by `deltaY` (the gesture belongs to it). */
export function floatingCanScroll(target: EventTarget | null, boundary: HTMLElement, deltaY: number): boolean {
  let node = target instanceof Element ? (target as HTMLElement) : null;
  while (node) {
    if (scrollsVertically(node)) {
      if (deltaY < 0 ? node.scrollTop > 0 : deltaY > 0 ? node.scrollTop + node.clientHeight < node.scrollHeight - 1 : false) return true;
    }
    if (node === boundary) return false;
    node = node.parentElement;
  }
  return false;
}

/**
 * While `open`, nothing outside the popovers in `refs` scrolls from the wheel, a touch drag or a scrolling key; a
 * gesture inside one scrolls only its own list and stops at the list's ends.
 */
export function useFloatingScrollLock(open: boolean, refs: ReadonlyArray<React.RefObject<HTMLElement | null>>) {
  const latest = React.useRef(refs);
  latest.current = refs;
  React.useEffect(() => {
    if (!open || typeof document === "undefined") return;
    const owner = (target: EventTarget | null): HTMLElement | null => {
      if (!(target instanceof Node)) return null;
      for (const ref of latest.current) if (ref.current?.contains(target)) return ref.current;
      return null;
    };
    const onWheel = (event: WheelEvent) => {
      const inside = owner(event.target);
      if (inside && floatingCanScroll(event.target, inside, event.deltaY)) return;
      if (event.cancelable) event.preventDefault();
    };
    let touchY = 0;
    const onTouchStart = (event: TouchEvent) => {
      touchY = event.touches[0]?.clientY ?? 0;
    };
    const onTouchMove = (event: TouchEvent) => {
      const y = event.touches[0]?.clientY ?? touchY;
      const deltaY = touchY - y;
      touchY = y;
      const inside = owner(event.target);
      if (inside && floatingCanScroll(event.target, inside, deltaY)) return;
      if (event.cancelable) event.preventDefault();
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (!SCROLL_KEYS.has(event.key) || owner(event.target)) return;
      const target = event.target as HTMLElement | null;
      if (target && (target.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(target.tagName))) return;
      event.preventDefault();
    };
    const options: AddEventListenerOptions = { capture: true, passive: false };
    document.addEventListener("wheel", onWheel, options);
    document.addEventListener("touchstart", onTouchStart, { capture: true, passive: true });
    document.addEventListener("touchmove", onTouchMove, options);
    document.addEventListener("keydown", onKeyDown, true);
    return () => {
      document.removeEventListener("wheel", onWheel, options);
      document.removeEventListener("touchstart", onTouchStart, { capture: true });
      document.removeEventListener("touchmove", onTouchMove, options);
      document.removeEventListener("keydown", onKeyDown, true);
    };
  }, [open]);
}
