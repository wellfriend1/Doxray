import { boxToCss, paintToCss } from "@/components/document-editor/pdf-studio/pdf-engine-client";
import { cssFamily } from "@/components/document-editor/pdf-studio/pdf-font-library";
import { composeMatrix, selectionBounds, type StudioSelection } from "@/components/document-editor/pdf-studio/pdf-studio-geometry";
import type { EditorOperation, PageAnnotation, PageTextLayout, PdfMatrix, Rgb, RgbPaint, Transform } from "@/components/document-editor/pdf-studio/pdf-studio-types";

/**
 * QF-9040: optimistic previews. Every edit shows on the page the moment it is made, drawn over the page by the
 * browser, and gives way to the engine's own raster when the page paints the revision the edit produced. A failed
 * edit removes its preview at once. Nothing here is saved: the engine's output stays the only truth.
 *
 * Geometry is kept in PDF user space, so a preview follows a zoom like the page does.
 */
export type Box = [number, number, number, number];

export type PagePreview =
  /** An object moved, resized, rotated or flipped: its pixels at the new place; its old place is covered. */
  | { kind: "ghost"; source: Box; matrix: PdfMatrix; snapshot: HTMLCanvasElement | null; cover: string | null }
  /** Something removed: its box painted in the paper colour around it. */
  | { kind: "cover"; box: Box; color: string | null }
  | { kind: "quads"; quads: Box[]; color: string; style: "highlight" | "underline" | "strikeout" }
  | { kind: "strokes"; strokes: [number, number][][]; color: string; width: number; opacity: number; multiply: boolean }
  | { kind: "shape"; box: Box; shape: "rectangle" | "ellipse"; stroke: string | null; fill: string | null; width: number }
  | { kind: "line"; from: [number, number]; to: [number, number]; color: string; width: number }
  | { kind: "text"; box: Box; text: string; family: string; size: number; color: string; align: "left" | "center" | "right"; weight?: number; italic?: boolean; cover: string | null; lineHeight?: number }
  | { kind: "image"; box: Box; src: string }
  | { kind: "stamp"; box: Box; label: string; color: string };

type Entry = { id: number; page: number; item: PagePreview; revision: number | null; created: number };

/** How long a preview may wait for its page's raster before it is dropped anyway. */
const PREVIEW_TIMEOUT_MS = 12_000;

/** CSS colour of a paint. */
const css = (paint: Rgb | RgbPaint | null | undefined, fallback = "black") => (paint ? paintToCss(paint) : fallback);

export const rectBox = (rect: { x: number; y: number; width: number; height: number }): Box => [rect.x, rect.y, rect.x + rect.width, rect.y + rect.height];

/**
 * The paper colour just outside a CSS box of a page canvas: the median of samples around it when they agree,
 * else null (a busy background is not covered).
 */
export function paperAround(canvas: HTMLCanvasElement | null, box: { left: number; top: number; width: number; height: number }, cssWidth: number): string | null {
  if (!canvas || !canvas.width || !cssWidth) return null;
  const context = canvas.getContext("2d");
  if (!context) return null;
  const k = canvas.width / cssWidth;
  const pad = 3;
  // One read of the box and a 3 px ring around it (each read waits for the GPU), sampled at eight points of the ring.
  const x0 = Math.max(0, Math.floor((box.left - pad) * k));
  const y0 = Math.max(0, Math.floor((box.top - pad) * k));
  const x1 = Math.min(canvas.width - 1, Math.ceil((box.left + box.width + pad) * k));
  const y1 = Math.min(canvas.height - 1, Math.ceil((box.top + box.height + pad) * k));
  if (x1 <= x0 || y1 <= y0) return null;
  let data: Uint8ClampedArray;
  try {
    data = context.getImageData(x0, y0, x1 - x0 + 1, y1 - y0 + 1).data;
  } catch {
    return null;
  }
  const w = x1 - x0 + 1;
  const samples: [number, number, number][] = [];
  for (const [fx, fy] of [[0, 0], [0.5, 0], [1, 0], [0, 0.5], [1, 0.5], [0, 1], [0.5, 1], [1, 1]]) {
    const x = Math.min(w - 1, Math.round((x1 - x0) * fx));
    const y = Math.min(y1 - y0, Math.round((y1 - y0) * fy));
    const at = (y * w + x) * 4;
    samples.push([data[at], data[at + 1], data[at + 2]]);
  }
  const median = (channel: number) => samples.map((sample) => sample[channel]).sort((a, b) => a - b)[Math.floor(samples.length / 2)];
  const paper: [number, number, number] = [median(0), median(1), median(2)];
  const agree = samples.filter((sample) => Math.abs(sample[0] - paper[0]) + Math.abs(sample[1] - paper[1]) + Math.abs(sample[2] - paper[2]) < 24).length;
  return agree >= samples.length - 1 ? paintToCss({ r: paper[0] / 255, g: paper[1] / 255, b: paper[2] / 255 }) : null;
}

/**
 * QF-9040: a recoloured object's pixels in its new colour: every pixel of the box that is not paper takes the colour,
 * as strongly as it differed from the paper (anti-aliased edges stay soft).
 */
export function tintSnapshot(canvas: HTMLCanvasElement | null, box: { left: number; top: number; width: number; height: number }, cssWidth: number, color: { r: number; g: number; b: number }): HTMLCanvasElement | null {
  const copy = snapshotOf(canvas, box, cssWidth);
  const context = copy?.getContext("2d");
  if (!copy || !context) return null;
  const image = context.getImageData(0, 0, copy.width, copy.height);
  const data = image.data;
  const paper = [data[0], data[1], data[2]];
  const target = [color.r * 255, color.g * 255, color.b * 255];
  for (let index = 0; index < data.length; index += 4) {
    const distance = Math.min(1, (Math.abs(data[index] - paper[0]) + Math.abs(data[index + 1] - paper[1]) + Math.abs(data[index + 2] - paper[2])) / 180);
    for (let channel = 0; channel < 3; channel += 1) data[index + channel] = paper[channel] + (target[channel] - paper[channel]) * distance;
  }
  context.putImageData(image, 0, 0);
  return copy;
}

/** The ink colour inside a CSS box of a page canvas: the sample farthest from the paper (text drawn there). */
export function inkWithin(canvas: HTMLCanvasElement | null, box: { left: number; top: number; width: number; height: number }, cssWidth: number): string | null {
  if (!canvas || !canvas.width || !cssWidth) return null;
  const context = canvas.getContext("2d");
  if (!context) return null;
  const k = canvas.width / cssWidth;
  const sx = Math.max(0, Math.floor(box.left * k));
  const sy = Math.max(0, Math.floor(box.top * k));
  const sw = Math.min(canvas.width - sx, Math.ceil(box.width * k));
  const sh = Math.min(canvas.height - sy, Math.ceil(box.height * k));
  if (sw <= 0 || sh <= 0) return null;
  let data: Uint8ClampedArray;
  try {
    data = context.getImageData(sx, sy, sw, sh).data;
  } catch {
    return null;
  }
  // The paper is the brightest common colour; the ink the darkest sample (a stride keeps this cheap).
  let best: [number, number, number] | null = null;
  let darkest = Infinity;
  const stride = Math.max(1, Math.floor((sw * sh) / 20_000)) * 4;
  for (let index = 0; index < data.length; index += stride) {
    const luma = data[index] * 0.3 + data[index + 1] * 0.59 + data[index + 2] * 0.11;
    if (luma < darkest) {
      darkest = luma;
      best = [data[index], data[index + 1], data[index + 2]];
    }
  }
  return best && darkest < 200 ? paintToCss({ r: best[0] / 255, g: best[1] / 255, b: best[2] / 255 }) : null;
}

/** A copy of the pixels of a CSS box of a page canvas (the ghost of a moved object). */
function snapshotOf(canvas: HTMLCanvasElement | null, box: { left: number; top: number; width: number; height: number }, cssWidth: number): HTMLCanvasElement | null {
  if (!canvas || !canvas.width || !cssWidth || typeof document === "undefined") return null;
  const k = canvas.width / cssWidth;
  const sx = Math.max(0, Math.floor(box.left * k));
  const sy = Math.max(0, Math.floor(box.top * k));
  const sw = Math.min(canvas.width - sx, Math.ceil(box.width * k) + 1);
  const sh = Math.min(canvas.height - sy, Math.ceil(box.height * k) + 1);
  if (sw <= 0 || sh <= 0 || sw * sh > 12_000_000) return null;
  const copy = document.createElement("canvas");
  copy.width = sw;
  copy.height = sh;
  copy.getContext("2d")?.drawImage(canvas, sx, sy, sw, sh, 0, 0, sw, sh);
  return copy;
}

export const IDENTITY: PdfMatrix = { a: 1, b: 0, c: 0, d: 1, e: 0, f: 0 };
export function invert(m: PdfMatrix): PdfMatrix {
  const det = m.a * m.d - m.b * m.c || 1;
  const a = m.d / det;
  const b = -m.b / det;
  const c = -m.c / det;
  const d = m.a / det;
  return { a, b, c, d, e: -(a * m.e + c * m.f), f: -(b * m.e + d * m.f) };
}

/** What the editor knows when it previews an operation. */
export type PreviewContext = {
  transform: Transform | null;
  cssPerPoint: number;
  /** The page's canvas (pixels for ghosts and paper colours) and its CSS width. */
  canvas: HTMLCanvasElement | null;
  cssWidth: number;
  selection: StudioSelection | null;
  annotations: PageAnnotation[];
  /** The page's text layout (a restyled paragraph is previewed in its new style). */
  layout?: PageTextLayout | null;
  /** Extra previews the caller knows better (the text typed in an editor that is closing). */
  hint?: PagePreview[];
};

function sameRef(a: { number: number; generation: number } | null, b: { number: number; generation: number }) {
  return a !== null && a.number === b.number && a.generation === b.generation;
}

/** The page-space matrix an object edit applies to its selection, and the selection's bounds (for a ghost). */
function movedBounds(operation: EditorOperation, context: PreviewContext): { source: Box; matrix: PdfMatrix } | null {
  const selection = context.selection;
  const items = !selection ? [] : selection.kind === "multi" ? selection.items : selection.kind !== "paragraph" ? [selection] : [];
  const json = (value: unknown) => JSON.stringify(value);
  switch (operation.op) {
    case "editObject": {
      if (operation.edit.kind !== "transform") return null;
      const item = items.find((candidate) => candidate.kind === "object" && json(candidate.item.selector) === json(operation.selector));
      return item ? { source: selectionBounds(item), matrix: operation.edit.matrix } : null;
    }
    case "transformImage": {
      const item = items.find((candidate) => candidate.kind === "image" && json(candidate.item.selector) === json(operation.selector));
      if (!item || item.kind !== "image") return null;
      return { source: selectionBounds(item), matrix: composeMatrix(operation.matrix, invert(item.item.matrix)) };
    }
    case "editVector": {
      if (operation.mutation.kind !== "TRANSFORM") return null;
      const item = items.find((candidate) => candidate.kind === "vector" && json(candidate.item.selector) === json(operation.selector));
      if (!item || item.kind !== "vector") return null;
      return { source: selectionBounds(item), matrix: composeMatrix(operation.mutation.destination_matrix, invert(item.item.selector.expectedTransform ?? IDENTITY)) };
    }
    case "editAnnotation": {
      const annotation = context.annotations.find((candidate) => sameRef(candidate.ref, operation.annotation));
      if (!annotation) return null;
      const source = rectBox(annotation.rect);
      if (operation.edit.kind === "move") return { source, matrix: { a: 1, b: 0, c: 0, d: 1, e: operation.edit.dx, f: operation.edit.dy } };
      if (operation.edit.kind === "resize") {
        const to = operation.edit.rect;
        const sx = to.width / Math.max(0.01, annotation.rect.width);
        const sy = to.height / Math.max(0.01, annotation.rect.height);
        return { source, matrix: { a: sx, b: 0, c: 0, d: sy, e: to.x - sx * annotation.rect.x, f: to.y - sy * annotation.rect.y } };
      }
      return null;
    }
    default:
      return null;
  }
}

/** The box an object deletion removes, if it is the selection (or part of it). */
function deletedBox(operation: EditorOperation, context: PreviewContext): Box | null {
  const selection = context.selection;
  const items = !selection ? [] : selection.kind === "multi" ? selection.items : selection.kind !== "paragraph" ? [selection] : [];
  const json = (value: unknown) => JSON.stringify(value);
  const find = (kind: string, selector: unknown) => items.find((candidate) => candidate.kind === kind && json((candidate.item as { selector?: unknown }).selector) === json(selector));
  if (operation.op === "editObject" && operation.edit.kind === "delete") {
    const item = find("object", operation.selector);
    return item ? selectionBounds(item) : null;
  }
  if (operation.op === "deleteImage") {
    const item = find("image", operation.selector);
    return item ? selectionBounds(item) : null;
  }
  if (operation.op === "editVector" && operation.mutation.kind === "DELETE") {
    const item = find("vector", operation.selector);
    return item ? selectionBounds(item) : null;
  }
  if (operation.op === "editAnnotation" && operation.edit.kind === "delete") {
    const annotation = context.annotations.find((candidate) => sameRef(candidate.ref, operation.annotation));
    return annotation ? rectBox(annotation.rect) : null;
  }
  return null;
}

/** RGB (0 to 1) of a paint, CMYK and spot through their alternate. */
function rgbOf(paint: Rgb): { r: number; g: number; b: number } {
  if ("r" in paint) return paint;
  const tint = "spot" in paint ? paint.tint : 1;
  const channel = (value: number) => (1 - Math.min(1, value * tint)) * (1 - Math.min(1, paint.k * tint));
  return { r: channel(paint.c), g: channel(paint.m), b: channel(paint.y) };
}

/** The box and new colour of a recoloured object or comment that is (part of) the selection. */
function recolored(operation: EditorOperation, context: PreviewContext): { box: Box; color: { r: number; g: number; b: number } } | null {
  const selection = context.selection;
  const items = !selection ? [] : selection.kind === "multi" ? selection.items : selection.kind !== "paragraph" ? [selection] : [];
  const json = (value: unknown) => JSON.stringify(value);
  const find = (kind: string, selector: unknown) => items.find((candidate) => candidate.kind === kind && json((candidate.item as { selector?: unknown }).selector) === json(selector));
  if (operation.op === "editObject" && operation.edit.kind === "recolor") {
    const item = find("object", operation.selector);
    const paint = operation.edit.fill ?? operation.edit.stroke;
    return item && paint ? { box: selectionBounds(item), color: rgbOf(paint) } : null;
  }
  if (operation.op === "editVector" && operation.mutation.kind === "RECOLOR") {
    const item = find("vector", operation.selector);
    const paint = operation.mutation.destination_fill_color ?? operation.mutation.destination_stroke_color;
    return item && paint ? { box: selectionBounds(item), color: { r: paint.red, g: paint.green, b: paint.blue } } : null;
  }
  if (operation.op === "editAnnotation" && operation.edit.kind === "style" && operation.edit.color) {
    const annotation = context.annotations.find((candidate) => sameRef(candidate.ref, operation.annotation));
    return annotation ? { box: rectBox(annotation.rect), color: operation.edit.color } : null;
  }
  return null;
}

/** The previews of one operation (a batch: of each of its operations). */
export function previewsOf(operation: EditorOperation, context: PreviewContext): PagePreview[] {
  const toCss = (box: Box) => (context.transform ? boxToCss(context.transform, box, context.cssPerPoint) : null);
  const out: PagePreview[] = [];
  if (operation.op === "batch") {
    for (const inner of operation.operations) out.push(...previewsOf(inner, { ...context, hint: undefined }));
    return [...out, ...(context.hint ?? [])];
  }
  const moved = movedBounds(operation, context);
  if (moved) {
    const box = toCss(moved.source);
    out.push({ kind: "ghost", source: moved.source, matrix: moved.matrix, snapshot: box ? snapshotOf(context.canvas, box, context.cssWidth) : null, cover: box ? paperAround(context.canvas, box, context.cssWidth) : null });
  }
  const removed = deletedBox(operation, context);
  if (removed) {
    const box = toCss(removed);
    out.push({ kind: "cover", box: removed, color: box ? paperAround(context.canvas, box, context.cssWidth) : null });
  }
  const tinted = recolored(operation, context);
  if (tinted) {
    const box = toCss(tinted.box);
    const snapshot = box ? tintSnapshot(context.canvas, box, context.cssWidth, tinted.color) : null;
    if (snapshot) out.push({ kind: "ghost", source: tinted.box, matrix: IDENTITY, snapshot, cover: null });
  }
  switch (operation.op) {
    case "addAnnotation": {
      const color = css(operation.color, "gold");
      if (operation.kind === "highlight" || operation.kind === "underline" || operation.kind === "strikeout") {
        out.push({ kind: "quads", quads: (operation.quads ?? [[operation.rect.x, operation.rect.y, operation.rect.x + operation.rect.width, operation.rect.y + operation.rect.height]]) as Box[], color, style: operation.kind });
      } else if (operation.kind === "ink" || operation.kind === "highlightInk") {
        const brush = operation.kind === "highlightInk";
        out.push({ kind: "strokes", strokes: operation.ink ?? [], color, width: operation.lineWidth ?? (brush ? 14 : 2), opacity: operation.opacity ?? (brush ? 0.4 : 1), multiply: brush || operation.blend === "multiply" });
      } else if (operation.kind === "stamp") {
        out.push({ kind: "stamp", box: rectBox(operation.rect), label: operation.label ?? "", color });
      } else if (operation.kind === "note") {
        out.push({ kind: "shape", box: rectBox(operation.rect), shape: "rectangle", stroke: "olive", fill: color, width: 0.75 });
      }
      break;
    }
    case "addShape":
      out.push({ kind: "shape", box: rectBox(operation.rect), shape: operation.shape, stroke: operation.stroke ? css(operation.stroke) : null, fill: operation.fill ? css(operation.fill) : null, width: operation.lineWidth ?? 1 });
      break;
    case "addLine":
      out.push({ kind: "line", from: operation.from, to: operation.to, color: css(operation.color), width: operation.lineWidth ?? 1 });
      break;
    case "addWhiteout":
      out.push({ kind: "shape", box: rectBox(operation.rect), shape: "rectangle", stroke: null, fill: css(operation.color, "white"), width: 0 });
      break;
    case "redact":
      out.push({ kind: "shape", box: rectBox(operation.rect), shape: "rectangle", stroke: null, fill: css(operation.fill, "black"), width: 0 });
      break;
    case "addImage":
      out.push({ kind: "image", box: rectBox(operation.rect), src: `data:${operation.image.mimeType};base64,${operation.image.base64}` });
      break;
    case "restyleText": {
      // The paragraph in its new face, size and colour, over the paper, until the raster has it.
      const layout = context.layout;
      const paragraph = layout?.paragraphs.find((candidate) => candidate.range[0] <= operation.start && candidate.range[1] >= operation.end);
      if (!layout || !paragraph) break;
      const box = toCss(paragraph.bbox);
      const chars = Array.from(layout.text);
      const rows = layout.lines.slice(paragraph.lines[0], paragraph.lines[1]).map((line) => chars.slice(line.range[0], line.range[1]).join(""));
      const sizes = layout.glyphs.filter((glyph) => glyph.range[0] >= paragraph.range[0] && glyph.range[1] <= paragraph.range[1] && glyph.text.trim()).map((glyph) => glyph.font_size).sort((a, b) => a - b);
      const sourceSize = sizes[Math.floor(sizes.length / 2)] ?? 12;
      const size = operation.size ?? sourceSize;
      const pitch = rows.length > 1 ? (paragraph.bbox[3] - paragraph.bbox[1]) / rows.length / Math.max(1, sourceSize) : 1.18;
      out.push({
        kind: "text",
        box: paragraph.bbox,
        text: rows.join("\n"),
        family: cssFamily(operation.font),
        size,
        color: operation.color ? css(operation.color) : (box ? inkWithin(context.canvas, box, context.cssWidth) : null) ?? "black",
        align: operation.align ?? "left",
        cover: (box ? paperAround(context.canvas, box, context.cssWidth) : null) ?? "white",
        lineHeight: operation.lineHeight ?? pitch,
      });
      break;
    }
    case "addText":
      out.push({ kind: "text", box: rectBox(operation.rect), text: operation.text, family: cssFamily(operation.font), size: operation.size, color: css(operation.color), align: operation.align ?? "left", cover: null, lineHeight: operation.lineHeight ?? 1.2 });
      break;
    default:
      break;
  }
  return [...out, ...(context.hint ?? [])];
}

/**
 * The previews of every page, outside React state: showing one re-renders only that page's preview layer, never the
 * editor, so it is painted in the frame of the input. `begin` shows an operation's previews, `settle` ties them to
 * the revision the edit produced (they go when the page paints it), `drop` removes them (the edit failed).
 */
export class PagePreviewStore {
  private entries: Entry[] = [];
  private painted = new Map<number, number>();
  private counter = 0;
  private listeners = new Set<() => void>();
  private pages = new Map<number, PagePreview[]>();
  private timer: ReturnType<typeof setTimeout> | null = null;
  private static readonly EMPTY: PagePreview[] = [];

  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };

  /** The previews of a page (the same array until they change). */
  itemsOf = (page: number) => this.pages.get(page) ?? PagePreviewStore.EMPTY;

  begin(page: number, items: PagePreview[]) {
    if (!items.length || !page) return null;
    const created = Date.now();
    const added = items.map((item) => ({ id: ++this.counter, page, item, revision: null, created }) satisfies Entry);
    this.update([...this.entries, ...added]);
    return added.map((entry) => entry.id);
  }

  settle(ids: number[] | null, revision: number) {
    if (!ids) return;
    this.update(this.entries.map((entry) => (ids.includes(entry.id) ? { ...entry, revision } : entry)).filter((entry) => entry.revision === null || (this.painted.get(entry.page) ?? -1) < entry.revision));
  }

  drop(ids: number[] | null) {
    if (ids) this.update(this.entries.filter((entry) => !ids.includes(entry.id)));
  }

  /** A page painted the raster of `revision`: the previews of edits up to it give way. */
  onPainted = (page: number, revision: number) => {
    this.painted.set(page, Math.max(revision, this.painted.get(page) ?? -1));
    const next = this.entries.filter((entry) => !(entry.page === page && entry.revision !== null && entry.revision <= revision) && Date.now() - entry.created < PREVIEW_TIMEOUT_MS);
    if (next.length !== this.entries.length) this.update(next);
  };

  /** Clear every preview (a page-structure change re-indexes the pages). */
  clear() {
    if (this.entries.length) this.update([]);
  }

  dispose() {
    if (this.timer) clearTimeout(this.timer);
    this.listeners.clear();
  }

  private update(entries: Entry[]) {
    const touched = new Set([...this.entries, ...entries].map((entry) => entry.page));
    this.entries = entries;
    for (const page of touched) {
      const items = entries.filter((entry) => entry.page === page).map((entry) => entry.item);
      if (items.length) this.pages.set(page, items);
      else this.pages.delete(page);
    }
    // A preview whose page never paints (the page scrolled away) goes after a while.
    if (this.timer) clearTimeout(this.timer);
    this.timer = entries.length ? setTimeout(() => this.update(this.entries.filter((entry) => Date.now() - entry.created < PREVIEW_TIMEOUT_MS)), PREVIEW_TIMEOUT_MS) : null;
    for (const listener of this.listeners) listener();
  }
}
