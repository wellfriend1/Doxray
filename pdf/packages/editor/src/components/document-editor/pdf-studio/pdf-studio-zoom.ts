/**
 * Zoom of the PDF Studio canvas. `zoom` 1 is actual size (a point is 4/3 CSS
 * pixels, 96 dpi); the fit modes follow the canvas size as panels open and
 * close or the window resizes; `auto` opens at actual size, or at the page
 * width when the page is wider than the canvas.
 */
export type ZoomMode = "auto" | "fitWidth" | "fitPage" | number;

export const ZOOM_MIN = 0.1;
export const ZOOM_MAX = 6.4;
export const ZOOM_PRESETS = [0.5, 0.75, 1, 1.25, 1.5, 2, 3, 4];
/** CSS pixels per PDF point at zoom 1. */
export const CSS_PER_POINT = 4 / 3;
/** Canvas padding around the pages (CSS px, each side). */
export const CANVAS_PADDING = 24;

export function clampZoom(value: number) {
  return Math.min(ZOOM_MAX, Math.max(ZOOM_MIN, Math.round(value * 1000) / 1000));
}

/** The zoom a mode resolves to on a canvas of `viewport` CSS px showing pages of `page` points. */
export function resolveZoom(mode: ZoomMode, viewport: { width: number; height: number } | null, page: [number, number] | null): number {
  if (typeof mode === "number") return clampZoom(mode);
  if (!viewport || !page || viewport.width <= 0) return 1;
  const width = (viewport.width - CANVAS_PADDING * 2) / (page[0] * CSS_PER_POINT);
  const height = (viewport.height - CANVAS_PADDING * 2) / (page[1] * CSS_PER_POINT);
  if (mode === "fitWidth") return clampZoom(width);
  if (mode === "fitPage") return clampZoom(Math.min(width, height));
  return clampZoom(Math.min(1, width));
}

/**
 * The next zoom step from any zoom, not only from a preset: a fitted zoom of
 * 87% steps to 100% or 75% (QF-2612).
 */
export function stepZoom(zoom: number, direction: 1 | -1): number {
  if (direction > 0) return ZOOM_PRESETS.find((value) => value > zoom + 0.001) ?? clampZoom(zoom * 1.25);
  return [...ZOOM_PRESETS].reverse().find((value) => value < zoom - 0.001) ?? clampZoom(zoom / 1.25);
}
