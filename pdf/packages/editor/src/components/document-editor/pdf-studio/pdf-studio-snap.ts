import type { CssBox } from "@/components/document-editor/pdf-studio/pdf-studio-geometry";

/** A guide line drawn while an object snaps: vertical (`x`) or horizontal (`y`), in overlay CSS pixels. */
export type SnapGuide = { axis: "x" | "y"; at: number };

/** The lines an object may snap to: the page's edges and centre lines, and other objects' edges and centres. */
export type SnapTargets = { xs: number[]; ys: number[] };

/** Screen distance (CSS px) within which an edge snaps. */
export const SNAP_THRESHOLD = 6;

export function snapTargets(page: { width: number; height: number }, others: CssBox[]): SnapTargets {
  const xs = [0, page.width / 2, page.width];
  const ys = [0, page.height / 2, page.height];
  for (const box of others) {
    xs.push(box.left, box.left + box.width / 2, box.left + box.width);
    ys.push(box.top, box.top + box.height / 2, box.top + box.height);
  }
  return { xs, ys };
}

/** The smallest correction that puts one of `edges` on one of `lines`, within the threshold. */
function nearest(edges: number[], lines: number[], threshold: number): { delta: number; at: number[] } | null {
  let best: { delta: number; at: number[] } | null = null;
  for (const edge of edges) {
    for (const line of lines) {
      const delta = line - edge;
      if (Math.abs(delta) > threshold) continue;
      if (!best || Math.abs(delta) < Math.abs(best.delta) - 0.01) best = { delta, at: [line] };
      else if (Math.abs(Math.abs(delta) - Math.abs(best.delta)) <= 0.01 && !best.at.includes(line)) best.at.push(line);
    }
  }
  return best;
}

/** Snap a moved box: its left, centre or right edge (and top, middle or bottom) to the nearest target. */
export function snapMove(box: CssBox, targets: SnapTargets, threshold = SNAP_THRESHOLD): { box: CssBox; guides: SnapGuide[] } {
  const x = nearest([box.left, box.left + box.width / 2, box.left + box.width], targets.xs, threshold);
  const y = nearest([box.top, box.top + box.height / 2, box.top + box.height], targets.ys, threshold);
  const guides: SnapGuide[] = [];
  if (x) for (const at of x.at) guides.push({ axis: "x", at });
  if (y) for (const at of y.at) guides.push({ axis: "y", at });
  return { box: { ...box, left: box.left + (x?.delta ?? 0), top: box.top + (y?.delta ?? 0) }, guides };
}

/** Snap a resized box: only the edges the handle moves follow the targets. */
export function snapResize(box: CssBox, handle: string, targets: SnapTargets, threshold = SNAP_THRESHOLD): { box: CssBox; guides: SnapGuide[] } {
  let { left, top, width, height } = box;
  const guides: SnapGuide[] = [];
  if (handle.includes("e")) {
    const x = nearest([left + width], targets.xs, threshold);
    if (x) {
      width = Math.max(8, width + x.delta);
      guides.push({ axis: "x", at: x.at[0] });
    }
  } else if (handle.includes("w")) {
    const x = nearest([left], targets.xs, threshold);
    if (x) {
      const right = left + width;
      left += x.delta;
      width = Math.max(8, right - left);
      guides.push({ axis: "x", at: x.at[0] });
    }
  }
  if (handle.includes("s")) {
    const y = nearest([top + height], targets.ys, threshold);
    if (y) {
      height = Math.max(8, height + y.delta);
      guides.push({ axis: "y", at: y.at[0] });
    }
  } else if (handle.includes("n")) {
    const y = nearest([top], targets.ys, threshold);
    if (y) {
      const bottom = top + height;
      top += y.delta;
      height = Math.max(8, bottom - top);
      guides.push({ axis: "y", at: y.at[0] });
    }
  }
  return { box: { left, top, width, height }, guides };
}
