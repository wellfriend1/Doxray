import type { PageTextLayout } from "@/components/document-editor/pdf-studio/pdf-studio-types";

/**
 * QF-9045: part of a page's text, selected by dragging across characters (or Shift+click) with Edit Text.
 * `start` and `end` index the page's layout text by Unicode scalar, as `replaceText` and `restyleTextRange` do;
 * `anchor` is where the drag or the first click began.
 */
export type TextRange = { page: number; start: number; end: number; anchor: number };

const chars = (value: string) => Array.from(value);

/** The caret position (layout text index) nearest a user-space point: before or after the glyph under it. */
export function caretIndexAt(layout: PageTextLayout, point: [number, number]): number | null {
  let best: { glyph: PageTextLayout["glyphs"][number]; distance: number } | null = null;
  for (const glyph of layout.glyphs) {
    if (glyph.invisible && !glyph.text.trim()) continue;
    const [x0, y0, x1, y1] = glyph.bbox;
    const dx = point[0] < x0 ? x0 - point[0] : point[0] > x1 ? point[0] - x1 : 0;
    const dy = point[1] < y0 ? y0 - point[1] : point[1] > y1 ? point[1] - y1 : 0;
    // A line is chosen first, then the glyph along it.
    const distance = dy * 6 + dx;
    if (!best || distance < best.distance) best = { glyph, distance };
  }
  if (!best) return null;
  const { glyph } = best;
  return point[0] > (glyph.bbox[0] + glyph.bbox[2]) / 2 ? glyph.range[1] : glyph.range[0];
}

/** A range between two caret positions, in order. */
export function orderedRange(page: number, anchor: number, focus: number): TextRange {
  return { page, start: Math.min(anchor, focus), end: Math.max(anchor, focus), anchor };
}

/** The text of a range. */
export function rangeText(layout: PageTextLayout, range: { start: number; end: number }): string {
  return chars(layout.text).slice(range.start, range.end).join("");
}

/** One box per line (user space) of the glyphs inside a range: what is drawn as the selection. */
export function rangeBoxes(layout: PageTextLayout, range: { start: number; end: number }): [number, number, number, number][] {
  const lines = new Map<number, [number, number, number, number]>();
  for (const glyph of layout.glyphs) {
    if (glyph.range[0] < range.start || glyph.range[1] > range.end || glyph.range[1] <= glyph.range[0]) continue;
    const [x0, y0, x1, y1] = glyph.bbox;
    const current = lines.get(glyph.line);
    lines.set(glyph.line, current ? [Math.min(current[0], x0), Math.min(current[1], y0), Math.max(current[2], x1), Math.max(current[3], y1)] : [x0, y0, x1, y1]);
  }
  return [...lines.values()];
}

/** The dominant size and font resource of a range's glyphs (what the properties panel starts from). */
export function rangeStyle(layout: PageTextLayout, range: { start: number; end: number }) {
  const counts = new Map<string, number>();
  let size = 12;
  let best = 0;
  for (const glyph of layout.glyphs) {
    if (glyph.range[0] < range.start || glyph.range[1] > range.end || !glyph.text.trim()) continue;
    const key = `${glyph.font_resource}|${glyph.font_size}`;
    const count = (counts.get(key) ?? 0) + 1;
    counts.set(key, count);
    if (count > best) {
      best = count;
      size = glyph.font_size;
    }
  }
  const resource = [...counts.entries()].sort((a, b) => b[1] - a[1])[0]?.[0].split("|")[0] ?? "";
  return { size, resource, font: layout.fonts.find((candidate) => candidate.resource === resource) ?? null };
}

/** The whole page's text as one range (Ctrl+A with Edit Text). */
export function wholePage(layout: PageTextLayout, page: number): TextRange | null {
  const length = chars(layout.text).length;
  return length ? { page, start: 0, end: length, anchor: 0 } : null;
}
