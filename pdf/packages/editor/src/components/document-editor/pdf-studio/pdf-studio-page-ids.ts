"use client";

import * as React from "react";

import type { EditorOperation } from "@/components/document-editor/pdf-studio/pdf-studio-types";

/**
 * QF-9088: a stable identity for each page of the document as it is now, so what the editor knows about a page
 * (the lines read from a scan, what kind of page it is) follows the page when pages are added, deleted or moved,
 * and comes back with Undo and Redo. `ids[page - 1]` is the identity of page `page`.
 *
 * The identities are derived from the applied operations: one list per history step, each computed from the one
 * before by the step's page-structure operation (the same rules as the editor's page windows: delete removes the
 * page, move takes it out and puts it at `to`, insert adds pages after `after`). A list whose length disagrees with
 * the document starts over, so a page never takes another page's reading.
 */
export function pageIdsAfter(previous: number[], operation: EditorOperation, pageCountAfter: number | null, fresh: () => number): number[] {
  const ids = previous.slice();
  switch (operation.op) {
    case "deletePage":
      ids.splice(operation.page - 1, 1);
      break;
    case "movePage": {
      const [moved] = ids.splice(operation.page - 1, 1);
      if (moved !== undefined) ids.splice(operation.to - 1, 0, moved);
      break;
    }
    case "insertBlankPage":
      ids.splice(operation.after, 0, fresh());
      break;
    case "insertPages": {
      const count = operation.pages.length || (pageCountAfter !== null ? pageCountAfter - previous.length : 1);
      ids.splice(operation.after, 0, ...Array.from({ length: Math.max(0, count) }, fresh));
      break;
    }
    default:
      break;
  }
  return ids;
}

export function usePageIds(operations: EditorOperation[], pageCount: number): number[] {
  /** `steps[k]`: the identities after the first k operations, and the k-th operation itself (sparse). */
  const steps = React.useRef<({ operation: EditorOperation | null; ids: number[] } | undefined)[]>([]);
  const next = React.useRef(1);
  const shown = React.useRef<number[]>([]);
  return React.useMemo(() => {
    if (!pageCount) return [];
    const fresh = () => next.current++;
    const cache = steps.current;
    // The newest step this history still holds: an operation list only grows or is cut and grown again with new
    // operations, so a cached step whose operation is the same object has the same history before it.
    let known = Math.min(operations.length, cache.length - 1);
    while (known >= 0 && !(cache[known] && (known === 0 || cache[known]!.operation === operations[known - 1]))) known -= 1;
    if (known < 0) {
      cache.length = 0;
      cache[operations.length] = { operation: operations[operations.length - 1] ?? null, ids: Array.from({ length: pageCount }, fresh) };
      known = operations.length;
    }
    let ids = cache[known]!.ids;
    for (let index = known; index < operations.length; index += 1) {
      ids = pageIdsAfter(ids, operations[index], index === operations.length - 1 ? pageCount : null, fresh);
    }
    if (ids.length === pageCount) {
      // Only a result that fits the document is kept: an edit is recorded a moment before the page count is read
      // again, and in that moment the identities shown stay those of the pages on screen.
      let base = cache[known]!.ids;
      for (let index = known; index < operations.length; index += 1) {
        base = index === operations.length - 1 ? ids : pageIdsAfter(base, operations[index], null, fresh);
        cache[index + 1] = { operation: operations[index], ids: base };
      }
      shown.current = ids;
      return ids;
    }
    if (shown.current.length === pageCount) return shown.current;
    cache.length = 0;
    cache[operations.length] = { operation: operations[operations.length - 1] ?? null, ids: Array.from({ length: pageCount }, fresh) };
    shown.current = cache[operations.length]!.ids;
    return shown.current;
  }, [operations, pageCount]);
}
