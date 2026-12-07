import { boxToCss, cssToUser } from "@/components/document-editor/pdf-studio/pdf-engine-client";
import type { EditableAnnotation, EditorOperation, PageContentObject, PageImage, PageVector, PdfMatrix, PdfRect, Transform } from "@/components/document-editor/pdf-studio/pdf-studio-types";

/** A box on the page overlay, in CSS pixels from the page's top-left corner. */
export type CssBox = { left: number; top: number; width: number; height: number };

/** What is selected on a page (the overlay and the panels share it). */
export type StudioSelection =
  | { kind: "image"; page: number; item: PageImage }
  | { kind: "vector"; page: number; item: PageVector }
  | { kind: "object"; page: number; item: PageContentObject }
  /** QF-9043: an annotation (highlight, ink, note, stamp, link, placed signature) as an object. */
  | { kind: "annotation"; page: number; item: EditableAnnotation }
  /** QF-9044: several objects or annotations of one page, moved, resized, aligned and deleted as one step. */
  | { kind: "multi"; page: number; items: SingleSelection[] }
  | { kind: "paragraph"; page: number; index: number };

/** A selection that moves, resizes, rotates and flips (not text). */
export type ObjectSelection = Exclude<StudioSelection, { kind: "paragraph" }>;
/** One selected object or annotation. */
export type SingleSelection = Exclude<ObjectSelection, { kind: "multi" }>;

export function isObjectSelection(selection: StudioSelection | null): selection is ObjectSelection {
  return Boolean(selection && selection.kind !== "paragraph");
}

const round2 = (value: number) => Math.round(value * 100) / 100;
const round4 = (value: number) => Math.round(value * 10000) / 10000;
/** Placement matrices keep six decimals: a scaled form can draw an image with a tiny matrix. */
const round6 = (value: number) => Math.round(value * 1e6) / 1e6;

/** The user-space rectangle under a CSS box of the page overlay. */
export function userRect(transform: Transform, box: CssBox, cssPerPoint: number): PdfRect {
  const corners = [cssToUser(transform, box.left, box.top, cssPerPoint), cssToUser(transform, box.left + box.width, box.top + box.height, cssPerPoint)];
  const x0 = Math.min(corners[0][0], corners[1][0]);
  const y0 = Math.min(corners[0][1], corners[1][1]);
  return { x: round2(x0), y: round2(y0), width: round2(Math.abs(corners[1][0] - corners[0][0])), height: round2(Math.abs(corners[1][1] - corners[0][1])) };
}

/**
 * QF-9044: the items of a batch, those drawn later in their content first. Image and shape selectors name operator
 * indices that the engine resolves as it goes (content-object selectors and annotations are resolved before the
 * batch), so an edit that adds operators never shifts the indices of an item still to come.
 */
export function laterFirst<T extends SingleSelection>(items: T[]): T[] {
  const index = (item: SingleSelection) => (item.kind === "image" ? item.item.selector.matrixOperationIndex : item.kind === "vector" ? item.item.selector.startOperationIndex : item.kind === "object" ? item.item.selector.start : 0);
  return [...items].sort((a, b) => index(b) - index(a));
}

/** Page-space bounds `[x0, y0, x1, y1]` of a selected object. */
export function selectionBounds(selection: ObjectSelection): [number, number, number, number] {
  if (selection.kind === "multi") {
    const boxes = selection.items.map(selectionBounds);
    if (!boxes.length) return [0, 0, 0, 0];
    return [Math.min(...boxes.map((b) => b[0])), Math.min(...boxes.map((b) => b[1])), Math.max(...boxes.map((b) => b[2])), Math.max(...boxes.map((b) => b[3]))];
  }
  if (selection.kind === "annotation") {
    const r = selection.item.rect;
    return [r.x, r.y, r.x + r.width, r.y + r.height];
  }
  if (selection.kind === "vector") {
    const b = selection.item.bounds;
    return [b.left, b.bottom, b.right, b.top];
  }
  return selection.item.bounds;
}

export function selectionRect(selection: ObjectSelection): PdfRect {
  const [x0, y0, x1, y1] = selectionBounds(selection);
  return { x: round2(x0), y: round2(y0), width: round2(x1 - x0), height: round2(y1 - y0) };
}

/** The selection's box on the page overlay. */
export function selectionCssBox(selection: ObjectSelection, transform: Transform, cssPerPoint: number): CssBox {
  return boxToCss(transform, selectionBounds(selection), cssPerPoint);
}

/** The page-space matrix that maps the user rectangle `from` onto `to`. */
export function rectMatrix(from: PdfRect, to: PdfRect): PdfMatrix {
  const sx = to.width / Math.max(0.01, from.width);
  const sy = to.height / Math.max(0.01, from.height);
  return { a: round4(sx), b: 0, c: 0, d: round4(sy), e: round4(to.x - sx * from.x), f: round4(to.y - sy * from.y) };
}

/** `outer ∘ inner`: the matrix that applies `inner`, then `outer` (PDF row-vector order). */
export function composeMatrix(outer: PdfMatrix, inner: PdfMatrix): PdfMatrix {
  return {
    a: round6(outer.a * inner.a + outer.c * inner.b),
    b: round6(outer.b * inner.a + outer.d * inner.b),
    c: round6(outer.a * inner.c + outer.c * inner.d),
    d: round6(outer.b * inner.c + outer.d * inner.d),
    e: round6(outer.a * inner.e + outer.c * inner.f + outer.e),
    f: round6(outer.b * inner.e + outer.d * inner.f + outer.f),
  };
}

/** A linear map `[a b c d]` applied about the point `(cx, cy)`. */
function aboutPoint(a: number, b: number, c: number, d: number, cx: number, cy: number): PdfMatrix {
  return { a: round6(a), b: round6(b), c: round6(c), d: round6(d), e: round6(cx - (a * cx + c * cy)), f: round6(cy - (b * cx + d * cy)) };
}

/** Rotate by `degrees` (counter-clockwise in page space) about the rectangle's centre. */
export function rotationAbout(rect: PdfRect, degrees: number): PdfMatrix {
  const radians = (degrees * Math.PI) / 180;
  // Quarter turns are exact, so a 90° rotation adds no rounding drift.
  const exact = (value: number) => (Math.abs(value) < 1e-9 ? 0 : Math.abs(Math.abs(value) - 1) < 1e-9 ? Math.sign(value) : value);
  const cos = exact(Math.cos(radians));
  const sin = exact(Math.sin(radians));
  return aboutPoint(cos, sin, -sin, cos, rect.x + rect.width / 2, rect.y + rect.height / 2);
}

/** Mirror across the rectangle's vertical (`horizontal` flip) or horizontal axis. */
export function flipAbout(rect: PdfRect, axis: "horizontal" | "vertical"): PdfMatrix {
  const cx = rect.x + rect.width / 2;
  const cy = rect.y + rect.height / 2;
  return axis === "horizontal" ? aboutPoint(-1, 0, 0, 1, cx, cy) : aboutPoint(1, 0, 0, -1, cx, cy);
}

/**
 * The edit that applies the page-space matrix `pageMatrix` to a selected
 * object: images get their new placement matrix (`transformImage`), vector
 * paths their destination matrix (`editVector`), any other content object
 * the matrix itself (`editObject`, applied as C·T·C⁻¹ at the object).
 */
export function selectionTransformOperation(selection: ObjectSelection, pageMatrix: PdfMatrix): EditorOperation {
  if (selection.kind === "multi") {
    // QF-9044: one step; the engine resolves every selector against the page before the batch.
    return { op: "batch", operations: laterFirst(selection.items).map((item) => selectionTransformOperation(item, pageMatrix)) };
  }
  if (selection.kind === "annotation") {
    const translate = pageMatrix.a === 1 && pageMatrix.b === 0 && pageMatrix.c === 0 && pageMatrix.d === 1;
    if (translate) return { op: "editAnnotation", page: selection.page, annotation: selection.item.ref, edit: { kind: "move", dx: round2(pageMatrix.e), dy: round2(pageMatrix.f) } };
    const [x0, y0, x1, y1] = selectionBounds(selection);
    const corners = [applyMatrix(pageMatrix, [x0, y0]), applyMatrix(pageMatrix, [x1, y1]), applyMatrix(pageMatrix, [x0, y1]), applyMatrix(pageMatrix, [x1, y0])];
    const xs = corners.map((p) => p[0]);
    const ys = corners.map((p) => p[1]);
    return { op: "editAnnotation", page: selection.page, annotation: selection.item.ref, edit: { kind: "resize", rect: { x: round2(Math.min(...xs)), y: round2(Math.min(...ys)), width: round2(Math.max(...xs) - Math.min(...xs)), height: round2(Math.max(...ys) - Math.min(...ys)) } } };
  }
  if (selection.kind === "image") {
    return { op: "transformImage", selector: selection.item.selector, matrix: composeMatrix(pageMatrix, selection.item.matrix) };
  }
  if (selection.kind === "vector") {
    const base = selection.item.selector.expectedTransform ?? { a: 1, b: 0, c: 0, d: 1, e: 0, f: 0 };
    return { op: "editVector", selector: selection.item.selector, mutation: { kind: "TRANSFORM", destination_matrix: composeMatrix(pageMatrix, base) } };
  }
  return { op: "editObject", selector: selection.item.selector, edit: { kind: "transform", matrix: pageMatrix } };
}

/** Move or resize: the object's user rectangle `before` becomes `after`. */
export function selectionMoveOperation(selection: ObjectSelection, before: PdfRect, after: PdfRect): EditorOperation {
  return selectionTransformOperation(selection, rectMatrix(before, after));
}

/** The current rotation of an image placement (degrees, counter-clockwise), from its matrix. */
export function imageRotation(image: PageImage): number {
  const degrees = (Math.atan2(image.matrix.b, image.matrix.a) * 180) / Math.PI;
  return Math.round(degrees * 10) / 10;
}

function invertMatrix(m: PdfMatrix): PdfMatrix {
  const det = m.a * m.d - m.b * m.c || 1;
  const a = m.d / det;
  const b = -m.b / det;
  const c = -m.c / det;
  const d = m.a / det;
  return { a, b, c, d, e: -(a * m.e + c * m.f), f: -(b * m.e + d * m.f) };
}

function applyMatrix(m: PdfMatrix, [x, y]: [number, number]): [number, number] {
  return [m.a * x + m.c * y + m.e, m.b * x + m.d * y + m.f];
}

/**
 * Where the centre of the selected object is after `operation` (an edit of
 * that object), so the editor can select it again in the new object map: a
 * moved, resized, rotated, cropped or recoloured object stays selected, as
 * in desktop editors. `null` when the operation is not an edit of it.
 */
export function editedCenter(selection: ObjectSelection, operation: EditorOperation): [number, number] | null {
  const [x0, y0, x1, y1] = selectionBounds(selection);
  const center: [number, number] = [(x0 + x1) / 2, (y0 + y1) / 2];
  switch (operation.op) {
    case "transformImage":
      return applyMatrix(operation.matrix, [0.5, 0.5]);
    case "editVector":
      if (operation.mutation.kind === "DELETE") return null;
      if (operation.mutation.kind === "RECOLOR" || selection.kind !== "vector") return center;
      return applyMatrix(composeMatrix(operation.mutation.destination_matrix, invertMatrix(selection.item.selector.expectedTransform ?? { a: 1, b: 0, c: 0, d: 1, e: 0, f: 0 })), center);
    case "editObject":
      if (operation.edit.kind === "delete") return null;
      return operation.edit.kind === "transform" ? applyMatrix(operation.edit.matrix, center) : center;
    case "editObjectText":
      return operation.text.trim() ? center : null;
    case "replaceObjectWithText":
      return center;
    case "cropImage":
    case "setImageOpacity":
      return center;
    case "editAnnotation":
      if (operation.edit.kind === "delete" || operation.edit.kind === "erase") return null;
      if (operation.edit.kind === "move") return [center[0] + operation.edit.dx, center[1] + operation.edit.dy];
      if (operation.edit.kind === "resize") return [operation.edit.rect.x + operation.edit.rect.width / 2, operation.edit.rect.y + operation.edit.rect.height / 2];
      return center;
    default:
      return null;
  }
}

/** The candidate whose bounds centre is nearest `center`, within `tolerance` points. */
export function nearestByCenter<T extends { bounds: [number, number, number, number] | { left: number; bottom: number; right: number; top: number } }>(candidates: T[], center: [number, number], tolerance = 36): T | null {
  let best: { item: T; distance: number } | null = null;
  for (const item of candidates) {
    const b = Array.isArray(item.bounds) ? item.bounds : [item.bounds.left, item.bounds.bottom, item.bounds.right, item.bounds.top];
    const distance = Math.hypot((b[0] + b[2]) / 2 - center[0], (b[1] + b[3]) / 2 - center[1]);
    if (distance <= tolerance && (!best || distance < best.distance)) best = { item, distance };
  }
  return best?.item ?? null;
}
