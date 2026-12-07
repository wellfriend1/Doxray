import {
  editedCenter,
  laterFirst,
  nearestByCenter,
  selectionBounds,
  selectionMoveOperation,
  selectionRect,
  type ObjectSelection,
  type SingleSelection,
  type StudioSelection,
} from "@/components/document-editor/pdf-studio/pdf-studio-geometry";
import { isEditableAnnotation, type EditorOperation, type PageAnnotation, type PageObjects, type PdfRect, type RgbPaint } from "@/components/document-editor/pdf-studio/pdf-studio-types";

/**
 * QF-9043, QF-9044: selecting several objects and annotations of a page, and acting on them as one step.
 * A multi-selection is one `batch` operation for every move, resize, alignment, recolour and deletion, so Undo
 * steps back over all of it at once.
 */

type Box = [number, number, number, number];

/** A stable identity of one selected thing (its kind and selector, or annotation reference). */
export function selectionId(item: SingleSelection): string {
  switch (item.kind) {
    case "annotation":
      return `a:${item.item.ref.number}:${item.item.ref.generation}`;
    case "image":
      return `i:${JSON.stringify(item.item.selector)}`;
    case "vector":
      return `v:${JSON.stringify(item.item.selector)}`;
    case "object":
      return `o:${JSON.stringify(item.item.selector)}`;
  }
}

/** The single things a selection holds. */
export function selectionItems(selection: StudioSelection | null): SingleSelection[] {
  if (!selection || selection.kind === "paragraph") return [];
  return selection.kind === "multi" ? selection.items : [selection];
}

/** A selection of `items` on `page`: none, one, or several. */
export function selectionOf(page: number, items: SingleSelection[]): ObjectSelection | null {
  if (!items.length) return null;
  if (items.length === 1) return items[0];
  return { kind: "multi", page, items };
}

/** Shift, Ctrl or Cmd + click: add the item to the selection, or take it out when it is already in. */
export function toggleSelection(current: StudioSelection | null, item: SingleSelection): ObjectSelection | null {
  const items = current && current.page === item.page ? selectionItems(current) : [];
  const id = selectionId(item);
  const kept = items.filter((candidate) => selectionId(candidate) !== id);
  return selectionOf(item.page, kept.length === items.length ? [...items, item] : kept);
}

/** Whether `item` is part of the selection. */
export function selects(selection: StudioSelection | null, item: SingleSelection) {
  const id = selectionId(item);
  return selectionItems(selection).some((candidate) => selectionId(candidate) === id);
}

const area = (b: Box) => Math.max(0, b[2] - b[0]) * Math.max(0, b[3] - b[1]);

/** Everything selectable on a page as single selections (groups only when asked: they repeat their members). */
export function pageItems(page: number, objects: PageObjects | null, annotations: PageAnnotation[], { groups = false, pageBox }: { groups?: boolean; pageBox?: Box } = {}): SingleSelection[] {
  const items: SingleSelection[] = [];
  if (objects) {
    for (const image of objects.images) items.push({ kind: "image", page, item: image });
    for (const vector of objects.vectors) items.push({ kind: "vector", page, item: vector });
    for (const object of objects.objects ?? []) {
      if (object.selector.kind === "group" && !groups) continue;
      items.push({ kind: "object", page, item: object });
    }
  }
  for (const annotation of annotations.filter(isEditableAnnotation)) {
    if (annotation.kind === "widget") continue;
    items.push({ kind: "annotation", page, item: annotation });
  }
  // A page-sized background (a scan, a full-page panel) is never part of select-all or a marquee.
  const limit = pageBox ? area(pageBox) * 0.9 : Infinity;
  return items.filter((item) => area(selectionBounds(item)) < limit);
}

/** The items whose centre lies inside the marquee (user space). */
export function marqueeItems(items: SingleSelection[], marquee: Box): SingleSelection[] {
  const [x0, y0, x1, y1] = [Math.min(marquee[0], marquee[2]), Math.min(marquee[1], marquee[3]), Math.max(marquee[0], marquee[2]), Math.max(marquee[1], marquee[3])];
  return items.filter((item) => {
    const b = selectionBounds(item);
    const cx = (b[0] + b[2]) / 2;
    const cy = (b[1] + b[3]) / 2;
    return cx >= x0 && cx <= x1 && cy >= y0 && cy <= y1;
  });
}

/**
 * QF-9044 (c): the PDF's own group (`q … Q` drawing two or more objects) that holds the item: the smallest group
 * of the same container whose box contains the item's box and that is not the item itself.
 */
export function containingGroup(objects: PageObjects | null, item: SingleSelection): SingleSelection | null {
  if (!objects || item.kind === "annotation") return null;
  const [x0, y0, x1, y1] = selectionBounds(item);
  const tolerance = 0.75;
  const forms = item.kind === "object" ? JSON.stringify(item.item.selector.forms) : "[]";
  const range = item.kind === "object" ? [item.item.selector.start, item.item.selector.end] : null;
  let best: { group: NonNullable<PageObjects["objects"]>[number]; area: number } | null = null;
  for (const group of objects.objects ?? []) {
    if (group.selector.kind !== "group") continue;
    if (item.kind === "object" && group.selector.start === item.item.selector.start && group.selector.end === item.item.selector.end && JSON.stringify(group.selector.forms) === forms) continue;
    const [g0, g1, g2, g3] = group.bounds;
    if (g0 > x0 + tolerance || g1 > y0 + tolerance || g2 < x1 - tolerance || g3 < y1 - tolerance) continue;
    // Same container: an operator range that encloses the item's, when the item's range is known.
    if (range && JSON.stringify(group.selector.forms) === forms && !(group.selector.start <= range[0] && group.selector.end >= range[1])) continue;
    const size = area(group.bounds);
    if (!best || size < best.area) best = { group, area: size };
  }
  return best ? { kind: "object", page: item.page, item: best.group } : null;
}

/** The operation that deletes the selection (one step for several). */
export function deleteOperation(selection: ObjectSelection): EditorOperation {
  switch (selection.kind) {
    case "multi":
      return { op: "batch", operations: laterFirst(selection.items).map(deleteOperation) };
    case "image":
      return { op: "deleteImage", selector: selection.item.selector };
    case "vector":
      return { op: "editVector", selector: selection.item.selector, mutation: { kind: "DELETE" } };
    case "object":
      return { op: "editObject", selector: selection.item.selector, edit: { kind: "delete" } };
    case "annotation":
      return { op: "editAnnotation", page: selection.page, annotation: selection.item.ref, edit: { kind: "delete" } };
  }
}

export type Alignment = "left" | "centerX" | "right" | "top" | "centerY" | "bottom";

/** QF-9044 (d): align every item of a multi-selection to the selection's edge or centre, as one step. */
export function alignOperation(selection: ObjectSelection, how: Alignment): EditorOperation | null {
  const items = selectionItems(selection);
  if (items.length < 2) return null;
  const [ux0, uy0, ux1, uy1] = selectionBounds(selection);
  const moves: EditorOperation[] = [];
  for (const item of laterFirst(items)) {
    const before = selectionRect(item);
    let { x, y } = before;
    if (how === "left") x = ux0;
    if (how === "right") x = ux1 - before.width;
    if (how === "centerX") x = (ux0 + ux1) / 2 - before.width / 2;
    if (how === "bottom") y = uy0;
    if (how === "top") y = uy1 - before.height;
    if (how === "centerY") y = (uy0 + uy1) / 2 - before.height / 2;
    if (Math.abs(x - before.x) < 0.01 && Math.abs(y - before.y) < 0.01) continue;
    moves.push(selectionMoveOperation(item, before, { ...before, x: Math.round(x * 100) / 100, y: Math.round(y * 100) / 100 }));
  }
  if (!moves.length) return null;
  return moves.length === 1 ? moves[0] : { op: "batch", operations: moves };
}

/** Whether an item can take a new colour, and the operation that gives it one. */
export function recolorOperation(item: SingleSelection, color: RgbPaint): EditorOperation | null {
  switch (item.kind) {
    case "annotation":
      return item.item.locked ? null : { op: "editAnnotation", page: item.page, annotation: item.item.ref, edit: { kind: "style", color } };
    case "vector": {
      const fill = item.item.supportsFill && item.item.fillColor ? { red: color.r, green: color.g, blue: color.b } : null;
      const stroke = item.item.supportsStroke && item.item.strokeColor ? { red: color.r, green: color.g, blue: color.b } : null;
      return fill || stroke ? { op: "editVector", selector: item.item.selector, mutation: { kind: "RECOLOR", destination_fill_color: fill, destination_stroke_color: stroke } } : null;
    }
    case "object":
      if (!item.item.canRecolor) return null;
      return { op: "editObject", selector: item.item.selector, edit: { kind: "recolor", ...(item.item.fill ? { fill: color } : {}), ...(item.item.stroke ? { stroke: color } : {}) } };
    default:
      return null;
  }
}

/** The colour every item shares, if they share one. */
export function sharedColor(items: SingleSelection[]): RgbPaint | null {
  const colors = items.map((item): RgbPaint | null => {
    if (item.kind === "annotation") return item.item.color;
    if (item.kind === "vector") {
      const paint = item.item.fillColor ?? item.item.strokeColor;
      return paint ? { r: paint.red, g: paint.green, b: paint.blue } : null;
    }
    if (item.kind === "object") {
      const paint = item.item.fill ?? item.item.stroke;
      return paint ? { r: paint[0], g: paint[1], b: paint[2] } : null;
    }
    return null;
  });
  const first = colors[0];
  if (!first) return null;
  return colors.every((color) => color && Math.abs(color.r - first.r) + Math.abs(color.g - first.g) + Math.abs(color.b - first.b) < 0.01) ? first : null;
}

/** A batch of the operations that exist (null when none does). */
export function batchOf(operations: Array<EditorOperation | null>): EditorOperation | null {
  const list = operations.filter((operation): operation is EditorOperation => Boolean(operation));
  if (!list.length) return null;
  return list.length === 1 ? list[0] : { op: "batch", operations: list };
}

/** Where each item's centre is after the same page-space change (to select them again in the page's new maps). */
export function centersAfter(items: SingleSelection[], before: PdfRect, after: PdfRect): [number, number][] {
  const sx = after.width / Math.max(0.01, before.width);
  const sy = after.height / Math.max(0.01, before.height);
  return items.map((item) => {
    const b = selectionBounds(item);
    const cx = (b[0] + b[2]) / 2;
    const cy = (b[1] + b[3]) / 2;
    return [after.x + (cx - before.x) * sx, after.y + (cy - before.y) * sy];
  });
}

/** The items of a page's new maps nearest the given centres, kind by kind (a multi-selection kept after an edit). */
export function reselectItems(page: number, kinds: SingleSelection["kind"][], centers: [number, number][], objects: PageObjects | null, annotations: PageAnnotation[]): SingleSelection[] {
  const found: SingleSelection[] = [];
  kinds.forEach((kind, index) => {
    const center = centers[index];
    if (kind === "annotation") {
      const hit = nearestByCenter(annotations.filter(isEditableAnnotation).map((annotation) => ({ bounds: [annotation.rect.x, annotation.rect.y, annotation.rect.x + annotation.rect.width, annotation.rect.y + annotation.rect.height] as Box, annotation })), center, 6);
      if (hit) found.push({ kind: "annotation", page, item: hit.annotation });
    } else if (objects) {
      const list = kind === "image" ? objects.images : kind === "vector" ? objects.vectors : (objects.objects ?? []).filter((object) => object.selector.kind !== "group");
      const hit = nearestByCenter<(typeof list)[number]>(list, center, 6);
      if (hit) found.push({ kind, page, item: hit } as SingleSelection);
    }
  });
  const seen = new Set<string>();
  return found.filter((item) => {
    const id = selectionId(item);
    if (seen.has(id)) return false;
    seen.add(id);
    return true;
  });
}

/** Whether an operation edits this selected item (its selector, or its annotation). */
function edits(operation: EditorOperation, item: SingleSelection) {
  if (item.kind === "annotation") return operation.op === "editAnnotation" && operation.annotation.number === item.item.ref.number && operation.annotation.generation === item.item.ref.generation;
  return "selector" in operation && JSON.stringify(operation.selector) === JSON.stringify(item.item.selector);
}

/**
 * Where each item of a multi-selection is after `operation` (a batch of edits of some of them): the kinds and
 * centres to select them again in the page's new maps. Deleted items are left out.
 */
export function centersAfterOperation(items: SingleSelection[], operation: EditorOperation): { kinds: SingleSelection["kind"][]; centers: [number, number][] } {
  const operations = operation.op === "batch" ? operation.operations : [operation];
  const kinds: SingleSelection["kind"][] = [];
  const centers: [number, number][] = [];
  for (const item of items) {
    const own = operations.find((candidate) => edits(candidate, item));
    const b = selectionBounds(item);
    const center = own ? editedCenter(item, own) : ([(b[0] + b[2]) / 2, (b[1] + b[3]) / 2] as [number, number]);
    if (!center) continue;
    kinds.push(item.kind);
    centers.push(center);
  }
  return { kinds, centers };
}

/**
 * QF-9044: a multi-selection holds content objects (`editObject` selectors, read before a batch and carried through
 * it) for images and shapes too: an image or shape found by the certified readers is swapped for the content object
 * drawn at the same place, so moving, resizing, aligning or deleting several of them is one batch the engine applies
 * exactly. A single selection keeps its own kind (an image's crop, opacity and replacement).
 */
export function asContentObjects(selection: ObjectSelection | null, objects: PageObjects | null): ObjectSelection | null {
  if (!selection || selection.kind !== "multi" || !objects?.objects?.length) return selection;
  const near = (a: Box, b: Box) => Math.abs(a[0] - b[0]) < 0.75 && Math.abs(a[1] - b[1]) < 0.75 && Math.abs(a[2] - b[2]) < 0.75 && Math.abs(a[3] - b[3]) < 0.75;
  const items = selection.items.map((item): SingleSelection => {
    if (item.kind !== "image" && item.kind !== "vector") return item;
    const kinds = item.kind === "image" ? ["image", "inlineImage"] : ["path", "shading"];
    const bounds = selectionBounds(item);
    const match = (objects.objects ?? []).find((object) => kinds.includes(object.selector.kind) && near(object.bounds, bounds));
    return match ? { kind: "object", page: item.page, item: match } : item;
  });
  return { kind: "multi", page: selection.page, items };
}
