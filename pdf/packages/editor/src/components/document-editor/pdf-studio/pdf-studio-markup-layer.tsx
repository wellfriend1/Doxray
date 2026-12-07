"use client";

import * as React from "react";

import { cssToUser, paintToCss } from "@/components/document-editor/pdf-studio/pdf-engine-client";
import type { PagePreview } from "@/components/document-editor/pdf-studio/pdf-studio-previews";
import { isEditableAnnotation, type EditableAnnotation, type EditorOperation, type PageAnnotation, type RgbPaint, type Transform } from "@/components/document-editor/pdf-studio/pdf-studio-types";

/**
 * QF-9041 and QF-9042: freehand drawing on a page. The highlighter brush paints a translucent stroke under the
 * pointer and adds it as a `highlightInk` annotation when the pointer lifts; the eraser removes the parts of
 * highlights, brush highlights, ink, underlines and strike-outs it passes over (`editAnnotation` erase), one step
 * per stroke. Escape cancels a stroke in progress.
 */
export type BrushSettings = { color: RgbPaint; size: number; opacity: number };
export type EraserSettings = { size: number };
export const DEFAULT_BRUSH: BrushSettings = { color: { r: 1, g: 0.85, b: 0 }, size: 14, opacity: 0.4 };
export const DEFAULT_ERASER: EraserSettings = { size: 16 };
/** Annotations the eraser takes parts out of. */
export const ERASABLE = new Set<PageAnnotation["kind"]>(["highlight", "underline", "strikeout", "ink", "highlightInk"]);

type Point = [number, number];
const round2 = (value: number) => Math.round(value * 100) / 100;

/** Drop points closer than `min` to the previous one (user space), keeping the last. */
export function simplifyStroke(points: Point[], min = 0.6): Point[] {
  const out: Point[] = [];
  for (const point of points) {
    const last = out[out.length - 1];
    if (!last || Math.hypot(point[0] - last[0], point[1] - last[1]) >= min) out.push(point);
  }
  const end = points[points.length - 1];
  if (end && out[out.length - 1] !== end) out.push(end);
  return out;
}

/** The annotations an eraser path of `radius` touches (user space). */
export function erasedBy(annotations: PageAnnotation[], path: Point[], radius: number): EditableAnnotation[] {
  return annotations.filter(isEditableAnnotation).filter((annotation) => {
    if (!ERASABLE.has(annotation.kind) || annotation.locked) return false;
    const r = annotation.rect;
    const pad = radius + (annotation.lineWidth ?? 0) / 2;
    return path.some(([x, y]) => x >= r.x - pad && x <= r.x + r.width + pad && y >= r.y - pad && y <= r.y + r.height + pad);
  });
}

export function PdfStudioMarkupLayer({
  page,
  mode,
  transform,
  cssPerPoint,
  brush,
  eraser,
  annotations,
  author,
  busy,
  onApply,
  onNeedTransform,
}: {
  page: number;
  mode: "brush" | "eraser";
  transform: Transform | null;
  cssPerPoint: number;
  brush: BrushSettings;
  eraser: EraserSettings;
  /** The page's annotations (the eraser's targets); null while they load. */
  annotations: PageAnnotation[] | null;
  author: string | null;
  busy: boolean;
  onApply: (operation: EditorOperation, hint?: PagePreview[]) => Promise<boolean>;
  onNeedTransform: (page: number) => Promise<Transform | null>;
}) {
  const [stroke, setStroke] = React.useState<Point[] | null>(null);
  const [hover, setHover] = React.useState<Point | null>(null);
  const drawing = React.useRef<number | null>(null);
  /** The stroke's points as they arrive (the state copy draws them). */
  const points = React.useRef<Point[]>([]);
  const size = mode === "brush" ? brush.size : eraser.size;
  const diameter = Math.max(2, size * cssPerPoint);

  // Escape cancels the stroke in progress, before the editor's own Escape (which would change the tool).
  React.useEffect(() => {
    if (!stroke) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      event.stopPropagation();
      drawing.current = null;
      points.current = [];
      setStroke(null);
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [stroke]);

  const local = (event: React.PointerEvent | PointerEvent, element: HTMLElement): Point => {
    const rect = element.getBoundingClientRect();
    return [event.clientX - rect.left, event.clientY - rect.top];
  };

  async function finish(drawn: Point[]) {
    const matrix = transform ?? (await onNeedTransform(page));
    if (!matrix || !drawn.length) return;
    const user = simplifyStroke(drawn.map(([x, y]) => cssToUser(matrix, x, y, cssPerPoint).map(round2) as Point));
    if (mode === "brush") {
      // A click without a drag paints a dot.
      const path = user.length === 1 ? [user[0], [user[0][0] + 0.5, user[0][1]] as Point] : user;
      const half = brush.size / 2;
      const xs = path.map((p) => p[0]);
      const ys = path.map((p) => p[1]);
      const rect = { x: round2(Math.min(...xs) - half), y: round2(Math.min(...ys) - half), width: round2(Math.max(...xs) - Math.min(...xs) + brush.size), height: round2(Math.max(...ys) - Math.min(...ys) + brush.size) };
      await onApply({ op: "addAnnotation", page, kind: "highlightInk", rect, ink: [path], color: brush.color, opacity: brush.opacity, lineWidth: brush.size, blend: "multiply", author });
      return;
    }
    const radius = round2(eraser.size / 2);
    const hit = erasedBy(annotations ?? [], user, radius);
    if (!hit.length) return;
    const edits: EditorOperation[] = hit.map((annotation) => ({ op: "editAnnotation", page, annotation: annotation.ref, edit: { kind: "erase", path: user, radius } }));
    const trail: PagePreview = { kind: "strokes", strokes: [user], color: "white", width: eraser.size, opacity: 0.55, multiply: false };
    await onApply(edits.length === 1 ? edits[0] : { op: "batch", operations: edits }, [trail]);
  }

  const cursor = (
    <span
      aria-hidden="true"
      className="pointer-events-none absolute rounded-full border border-[var(--text-primary)] shadow-[0_0_0_1px_var(--bg-page)]"
      style={
        hover
          ? {
              left: hover[0] - diameter / 2,
              top: hover[1] - diameter / 2,
              width: diameter,
              height: diameter,
              background: mode === "brush" ? `color-mix(in srgb, ${paintToCss(brush.color)} ${Math.round(brush.opacity * 100)}%, transparent)` : "color-mix(in srgb, var(--bg-page) 40%, transparent)",
            }
          : { display: "none" }
      }
    />
  );

  return (
    <div
      className="absolute inset-0 z-[5] select-none"
      data-tool={mode === "brush" ? "highlight" : "eraser"}
      data-markup-layer={mode}
      style={{ cursor: "none", touchAction: "none" }}
      onPointerDown={(event) => {
        // A stroke may start while an edit or an undo is still being applied: the engine applies them in order.
        if (event.button !== 0) return;
        event.preventDefault();
        event.stopPropagation();
        event.currentTarget.setPointerCapture?.(event.pointerId);
        drawing.current = event.pointerId;
        const start = local(event, event.currentTarget);
        points.current = [start];
        setHover(start);
        setStroke([start]);
      }}
      onPointerMove={(event) => {
        const element = event.currentTarget;
        const now = local(event, element);
        setHover(now);
        if (drawing.current !== event.pointerId) return;
        const coalesced = typeof event.nativeEvent.getCoalescedEvents === "function" ? event.nativeEvent.getCoalescedEvents() : [];
        points.current = [...points.current, ...(coalesced.length ? coalesced.map((item) => local(item, element)) : [now])];
        setStroke(points.current);
      }}
      onPointerUp={(event) => {
        if (drawing.current !== event.pointerId) return;
        drawing.current = null;
        const done = points.current;
        points.current = [];
        setStroke(null);
        void finish(done);
      }}
      onPointerCancel={() => {
        drawing.current = null;
        points.current = [];
        setStroke(null);
      }}
      onPointerLeave={() => setHover(null)}
    >
      {stroke && stroke.length ? (
        <svg className="pointer-events-none absolute inset-0 size-full overflow-visible" aria-hidden="true" data-testid={mode === "brush" ? "brush-stroke" : "eraser-stroke"}>
          {mode === "brush" ? (
            <polyline
              points={(stroke.length === 1 ? [stroke[0], [stroke[0][0] + 0.5, stroke[0][1]]] : stroke).map((p) => p.join(",")).join(" ")}
              fill="none"
              stroke={paintToCss(brush.color)}
              strokeOpacity={brush.opacity}
              strokeWidth={diameter}
              strokeLinecap="round"
              strokeLinejoin="round"
              style={{ mixBlendMode: "multiply" }}
            />
          ) : (
            <polyline points={stroke.map((p) => p.join(",")).join(" ")} fill="none" stroke="white" strokeOpacity={0.6} strokeWidth={diameter} strokeLinecap="round" strokeLinejoin="round" />
          )}
        </svg>
      ) : null}
      {cursor}
    </div>
  );
}
