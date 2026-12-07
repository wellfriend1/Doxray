/**
 * QF-9401: moving pages from the right-click menu and the thumbnail rail. Pure helpers (no React), so the rules are
 * tested without a browser. Pages are numbered from 1; a destination is the place the page takes once it is out of
 * the list, which is what the engine's movePage operation takes.
 */
export type PageDropPosition = "before" | "after";

/** Where a page dragged onto `target`'s upper (before) or lower (after) half ends up. */
export function dropDestination(from: number, target: number, position: PageDropPosition, count: number): number {
  const before = position === "before";
  const to = before ? (from < target ? target - 1 : target) : from < target ? target : target + 1;
  return Math.max(1, Math.min(count, to));
}

export type MoveChoices = { first: number | null; earlier: number | null; later: number | null; last: number | null };

/** The destinations the menu offers for a page: null where the move would change nothing. */
export function moveChoices(page: number, count: number): MoveChoices {
  return {
    first: page > 1 ? 1 : null,
    earlier: page > 1 ? page - 1 : null,
    later: page < count ? page + 1 : null,
    last: page < count ? count : null,
  };
}

/** "3", " 3 " and "03" are page 3; anything else, and a page outside the document, is refused. */
export function parsePagePosition(text: string, count: number): number | null {
  const trimmed = text.trim();
  if (!/^\d{1,6}$/.test(trimmed)) return null;
  const value = Number(trimmed);
  return value >= 1 && value <= count ? value : null;
}

/** How far the rail scrolls this frame while a page is dragged near its top or bottom edge (0 in the middle). */
export function edgeScrollDelta(pointerY: number, top: number, bottom: number, edge = 56, max = 22): number {
  if (bottom - top < edge * 2) return 0;
  if (pointerY < top + edge) return -Math.round(max * Math.min(1, (top + edge - pointerY) / edge));
  if (pointerY > bottom - edge) return Math.round(max * Math.min(1, (pointerY - (bottom - edge)) / edge));
  return 0;
}
