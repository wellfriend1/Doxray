"use client";

import * as React from "react";

import { boxToCss, cssToUser } from "@/components/document-editor/pdf-studio/pdf-engine-client";
import type { StudioSelection } from "@/components/document-editor/pdf-studio/pdf-studio-geometry";
import { inkWithin, paperAround, type PagePreview } from "@/components/document-editor/pdf-studio/pdf-studio-preview-logic";
import { caretIndexAt, orderedRange, type TextRange } from "@/components/document-editor/pdf-studio/pdf-studio-text-range";
import { isEditableAnnotation, type PageAnnotation, type PageContentObject, type PageTextLayout, type PageVector, type Transform } from "@/components/document-editor/pdf-studio/pdf-studio-types";

/**
 * The page overlay's text helpers (paragraph text, caret, markup quads, the minimal replacement) and its interaction
 * helpers (QF-9040 to QF-9045), kept out of the overlay component.
 */

/** Quads `[x0, y0, x1, y1]` (user space), one per text line, of the glyphs inside `box`. */
export function markupQuads(layout: PageTextLayout | null, box: [number, number, number, number]): [number, number, number, number][] {
  if (!layout) return [];
  const [bx0, by0, bx1, by1] = box;
  const lines = new Map<number, [number, number, number, number]>();
  for (const glyph of layout.glyphs) {
    if (!glyph.text.trim() || glyph.invisible) continue;
    const [x0, y0, x1, y1] = glyph.bbox;
    const cx = (x0 + x1) / 2;
    const cy = (y0 + y1) / 2;
    if (cx < bx0 || cx > bx1 || cy < by0 || cy > by1) continue;
    const current = lines.get(glyph.line);
    lines.set(glyph.line, current ? [Math.min(current[0], x0), Math.min(current[1], y0), Math.max(current[2], x1), Math.max(current[3], y1)] : [x0, y0, x1, y1]);
  }
  return [...lines.values()].map((q) => q.map((v) => Math.round(v * 100) / 100) as [number, number, number, number]);
}

/** Line quads of a whole paragraph (a context-menu highlight of the paragraph). */
export function paragraphQuads(layout: PageTextLayout, index: number) {
  return markupQuads(layout, layout.paragraphs[index].bbox);
}


const chars = (value: string) => Array.from(value);

/** The minimal `[start, end)` replacement turning `before` into `after` (scalar offsets). */
export function minimalReplacement(before: string, after: string) {
  const a = chars(before);
  const b = chars(after);
  let prefix = 0;
  while (prefix < a.length && prefix < b.length && a[prefix] === b[prefix]) prefix += 1;
  let suffix = 0;
  while (suffix < a.length - prefix && suffix < b.length - prefix && a[a.length - 1 - suffix] === b[b.length - 1 - suffix]) suffix += 1;
  return {
    start: prefix,
    end: a.length - suffix,
    expected: a.slice(prefix, a.length - suffix).join(""),
    text: b.slice(prefix, b.length - suffix).join(""),
  };
}

export function vectorBox(vector: PageVector): [number, number, number, number] {
  return [vector.bounds.left, vector.bounds.bottom, vector.bounds.right, vector.bounds.top];
}


/** Whether a text object's own text can be typed over (QF-5213): it reads as characters and does not clip. */
export function editableObjectText(object: PageContentObject): boolean {
  return object.selector.kind === "text" && typeof object.text === "string" && !object.traits.includes("textClip");
}

/** Lines of a paragraph as editable display text, one line per row. */
export function paragraphDisplay(layout: PageTextLayout, index: number) {
  const paragraph = layout.paragraphs[index];
  const text = chars(layout.text);
  const lines = layout.lines.slice(paragraph.lines[0], paragraph.lines[1]);
  return lines.map((line) => text.slice(line.range[0], line.range[1]).join("")).join("\n");
}

export function paragraphLogical(layout: PageTextLayout, index: number) {
  const paragraph = layout.paragraphs[index];
  return chars(layout.text).slice(paragraph.range[0], paragraph.range[1]).join("");
}

/** Translate editor rows to the engine's scalar text range, preserving its line separators. */
export function paragraphReplacement(layout: PageTextLayout, index: number, value: string) {
  const paragraph = layout.paragraphs[index];
  const text = chars(layout.text);
  const lines = layout.lines.slice(paragraph.lines[0], paragraph.lines[1]);
  const rows = value.replace(/\r/g, "").split("\n");
  const start = lines[0]?.range[0] ?? paragraph.range[0];
  const end = lines.at(-1)?.range[1] ?? paragraph.range[1];
  const content = rows.length === lines.length
    ? rows.map((row, i) => i === 0 ? row : text.slice(lines[i - 1].range[1], lines[i].range[0]).join("") + row).join("")
    : rows.join(" ");
  const before = text.slice(paragraph.range[0], paragraph.range[1]).join("");
  const after = text.slice(paragraph.range[0], start).join("") + content + text.slice(end, paragraph.range[1]).join("");
  return before === after ? null : minimalReplacement(before, after);
}

/**
 * The caret offset in the paragraph's display text (rows joined by "\n")
 * nearest the user-space point: the glyph under the point, before or after
 * it by which half was clicked.
 */
export function caretAt(layout: PageTextLayout, index: number, point: [number, number]) {
  const paragraph = layout.paragraphs[index];
  let best: { glyph: (typeof layout.glyphs)[number]; distance: number } | null = null;
  for (const glyph of layout.glyphs) {
    if (glyph.range[0] < paragraph.range[0] || glyph.range[1] > paragraph.range[1]) continue;
    const [x0, y0, x1, y1] = glyph.bbox;
    const dx = point[0] < x0 ? x0 - point[0] : point[0] > x1 ? point[0] - x1 : 0;
    const dy = point[1] < y0 ? y0 - point[1] : point[1] > y1 ? point[1] - y1 : 0;
    const distance = dy * 4 + dx;
    if (!best || distance < best.distance) best = { glyph, distance };
  }
  if (!best) return 0;
  const { glyph } = best;
  const after = point[0] > (glyph.bbox[0] + glyph.bbox[2]) / 2;
  const text = chars(layout.text);
  const preceding = layout.lines.slice(paragraph.lines[0], glyph.line)
    .reduce((offset, line) => offset + text.slice(line.range[0], line.range[1]).join("").length + 1, 0);
  return preceding + text.slice(layout.lines[glyph.line].range[0], after ? glyph.range[1] : glyph.range[0]).join("").length;
}

/** The dominant glyph style of a paragraph (size, font resource). */
export function paragraphStyle(layout: PageTextLayout, index: number) {
  const paragraph = layout.paragraphs[index];
  const counts = new Map<string, number>();
  let size = 12;
  let best = 0;
  for (const glyph of layout.glyphs) {
    if (glyph.range[0] < paragraph.range[0] || glyph.range[1] > paragraph.range[1] || !glyph.text.trim()) continue;
    const key = `${glyph.font_resource}|${glyph.font_size}`;
    const count = (counts.get(key) ?? 0) + 1;
    counts.set(key, count);
    if (count > best) {
      best = count;
      size = glyph.font_size;
    }
  }
  const resource = [...counts.entries()].sort((a, b) => b[1] - a[1])[0]?.[0].split("|")[0] ?? "";
  return { size, resource };
}


// ---- QF-9040 to QF-9045: the overlay's interaction helpers ----

type CssRect = { left: number; top: number; width: number; height: number };

/**
 * QF-9040: the text just typed stays on the page, over the paper colour, until the page's raster has the edit (the
 * old text never shows again in between). Its ink colour is read from the page.
 */
export function textHint(host: HTMLElement | null, transform: Transform | null, cssWidth: number, cssPerPoint: number, bbox: [number, number, number, number], text: string, family: string | null, size: number): PagePreview[] | undefined {
  if (!transform) return undefined;
  const box = boxToCss(transform, bbox, cssPerPoint);
  const canvas = host?.parentElement?.querySelector("canvas") ?? null;
  const rows = Math.max(1, text.split("\n").length);
  const lineHeight = rows > 1 ? box.height / rows / Math.max(1, size * cssPerPoint) : 1.18;
  return [{ kind: "text", box: bbox, text, family: family ?? "serif", size, color: inkWithin(canvas, box, cssWidth) ?? "black", align: "left", cover: paperAround(canvas, box, cssWidth) ?? "white", lineHeight }];
}

/** QF-9043: a page's annotations as selection targets (they lie over the content, so they come last, on top). */
export function annotationTargets(annotations: PageAnnotation[] | null, page: number, boxOf: (box: [number, number, number, number]) => CssRect | null) {
  return (annotations ?? [])
    .filter(isEditableAnnotation)
    .filter((annotation) => annotation.kind !== "widget")
    .map((annotation, index) => ({
      key: `a${index}`,
      box: boxOf([annotation.rect.x, annotation.rect.y, annotation.rect.x + annotation.rect.width, annotation.rect.y + annotation.rect.height]),
      select: { kind: "annotation" as const, page, item: annotation } as StudioSelection,
      label: `Comment ${annotation.kind === "highlightInk" ? "brush highlight" : annotation.kind} ${index + 1}`,
      parts: null,
      object: null,
    }));
}

/** QF-9043: Escape cancels a drawing in progress, in the capture phase, before the editor's own Escape (which would leave the tool). */
export function useCancelDrawing(active: boolean, cancel: () => void) {
  const latest = React.useRef(cancel);
  React.useEffect(() => {
    latest.current = cancel;
  });
  React.useEffect(() => {
    if (!active) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      event.stopPropagation();
      latest.current();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [active]);
}

type Point = { x: number; y: number };

/**
 * QF-9045: with Edit Text, a press on a paragraph that moves becomes a selection of characters (it may cross
 * paragraphs); a Shift+click extends the selection from its anchor (or the paragraph's start). A plain click still
 * opens the paragraph editor.
 */
export function useRangePress({ page, cssPerPoint, busy, textRange, onTextRange, point }: { page: number; cssPerPoint: number; busy: boolean; textRange: TextRange | null; onTextRange?: (range: TextRange | null) => void; point: (event: React.PointerEvent | React.MouseEvent) => Point }) {
  const press = React.useRef<{ x: number; y: number; anchor: number | null; dragging: boolean } | null>(null);
  const suppress = React.useRef(false);
  const caret = (layout: PageTextLayout, transform: Transform, at: Point) => caretIndexAt(layout, cssToUser(transform, at.x, at.y, cssPerPoint));
  return {
    handlers: (layout: PageTextLayout, transform: Transform | null) => ({
      onPointerDown: (event: React.PointerEvent<HTMLElement>) => {
        if (event.button !== 0 || busy || !transform) return;
        const at = point(event);
        press.current = { x: at.x, y: at.y, anchor: caret(layout, transform, at), dragging: false };
        event.currentTarget.setPointerCapture?.(event.pointerId);
      },
      onPointerMove: (event: React.PointerEvent<HTMLElement>) => {
        const current = press.current;
        if (!current || current.anchor === null || !transform) return;
        const at = point(event);
        if (!current.dragging && Math.hypot(at.x - current.x, at.y - current.y) < 4) return;
        current.dragging = true;
        const focus = caret(layout, transform, at);
        if (focus !== null) onTextRange?.(orderedRange(page, current.anchor, focus));
      },
      onPointerUp: () => {
        if (press.current?.dragging) suppress.current = true;
        press.current = null;
      },
    }),
    /** A click after a drag, or a Shift+click, is the range's (true: the click is handled). */
    click(event: React.MouseEvent, layout: PageTextLayout, transform: Transform | null, paragraphStart: number) {
      if (suppress.current) {
        suppress.current = false;
        return true;
      }
      if (event.shiftKey && transform) {
        const focus = caret(layout, transform, point(event));
        const anchor = textRange && textRange.page === page ? textRange.anchor : paragraphStart;
        if (focus !== null) onTextRange?.(orderedRange(page, anchor, focus));
        return true;
      }
      onTextRange?.(null);
      return false;
    },
  };
}
