/**
 * QF-9400: what a mouse wheel or trackpad scroll does on the editor canvas.
 *
 * - Ctrl or Cmd with the wheel (also a trackpad pinch, which arrives as Ctrl+wheel) zooms around the pointer.
 * - With the Hand tool on, or Space held, the wheel is never taken from the page: it scrolls the document like any
 *   other page (Shift+wheel scrolls sideways, which the browser does by itself).
 * - Shift+wheel and a sideways swipe scroll.
 * - A trackpad's smooth two-finger scroll (small pixel steps) scrolls: it used to zoom the page, which felt like
 *   the document running away under the fingers. A mouse wheel notch (QF-4213, the owner's choice) still zooms in
 *   the editing tools.
 */
export type WheelIntent = "zoom" | "scroll";

export type WheelLike = { ctrlKey: boolean; metaKey: boolean; shiftKey: boolean; deltaX: number; deltaY: number; deltaMode: number };

/** A wheel notch is a whole step of 100 or more pixels (or a line step); trackpads send small and fractional pixel deltas. */
export function isTrackpadScroll(event: Pick<WheelLike, "deltaX" | "deltaY" | "deltaMode">): boolean {
  if (event.deltaMode !== 0) return false;
  if (event.deltaX !== 0 && Math.abs(event.deltaX) >= 1) return true;
  const step = Math.abs(event.deltaY);
  return step < 50 || !Number.isInteger(event.deltaY);
}

export function wheelIntent(event: WheelLike, state: { hand: boolean; space: boolean }): WheelIntent {
  if (event.ctrlKey || event.metaKey) return "zoom";
  if (state.hand || state.space) return "scroll";
  if (event.shiftKey || Math.abs(event.deltaX) > Math.abs(event.deltaY)) return "scroll";
  if (isTrackpadScroll(event)) return "scroll";
  return "zoom";
}

/** The zoom factor of one wheel event (a notch is about 25%), bounded so one event never jumps the page. */
export function wheelZoomFactor(event: Pick<WheelLike, "deltaY" | "deltaMode">): number {
  const delta = event.deltaMode === 1 ? event.deltaY * 16 : event.deltaY;
  return Math.exp(-Math.max(-120, Math.min(120, delta)) * 0.0025);
}

/**
 * Wheel zooms and pan moves arrive many times per frame; applying each one re-lays-out the pages. This collects what
 * arrives and applies it once per animation frame.
 */
export function createFrameCoalescer<T>(run: (latest: T) => void, schedule: (callback: () => void) => number = (callback) => requestAnimationFrame(callback), cancel: (id: number) => void = (id) => cancelAnimationFrame(id)) {
  let latest: T | undefined;
  let pending: number | null = null;
  let has = false;
  const flush = () => {
    if (pending !== null) {
      cancel(pending);
      pending = null;
    }
    if (!has) return;
    const value = latest as T;
    latest = undefined;
    has = false;
    run(value);
  };
  return {
    /** Keeps only the latest value of the frame. */
    push(value: T) {
      latest = value;
      has = true;
      if (pending === null) pending = schedule(() => {
        pending = null;
        flush();
      });
    },
    /** Applies what is waiting now (before a release or a commit reads the final position). */
    flush,
    /** Drops what is waiting. */
    cancel() {
      if (pending !== null) cancel(pending);
      pending = null;
      latest = undefined;
      has = false;
    },
  };
}

/** A zoom coalescer multiplies the factors of a frame instead of keeping the last one. */
export function createFactorCoalescer(apply: (factor: number) => void, schedule?: (callback: () => void) => number, cancel?: (id: number) => void) {
  let total = 1;
  const frame = createFrameCoalescer<number>(() => {
    const factor = total;
    total = 1;
    if (factor !== 1) apply(factor);
  }, schedule, cancel);
  return {
    push(factor: number) {
      total *= factor;
      frame.push(total);
    },
    flush: frame.flush,
    cancel() {
      total = 1;
      frame.cancel();
    },
  };
}

const POINTER_FIELDS = ["clientX", "clientY", "screenX", "screenY", "pageX", "pageY", "altKey", "shiftKey", "ctrlKey", "metaKey", "pointerId", "pointerType", "pressure", "button", "buttons", "target", "currentTarget", "timeStamp", "isPrimary", "nativeEvent"] as const;

/**
 * A pointer event as it was, kept to be handled in the next frame: React clears `currentTarget` once the handler
 * returns, and the handlers read it to find the page, so the fields they use are copied.
 */
export function snapshotPointer<E extends { currentTarget: unknown }>(event: E): E {
  const source = event as unknown as Record<string, unknown>;
  const copy: Record<string, unknown> = {};
  for (const field of POINTER_FIELDS) copy[field] = source[field];
  copy.preventDefault = () => undefined;
  copy.stopPropagation = () => undefined;
  return copy as unknown as E;
}
