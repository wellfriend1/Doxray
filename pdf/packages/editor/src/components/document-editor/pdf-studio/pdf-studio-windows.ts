/**
 * Large (windowed) documents: the save list of page-scoped edits.
 *
 * The editor records one operation list in display page numbers, as it does
 * for a whole document. A windowed save sends each page's edits to that
 * page's window (a source page, or a page the session inserted) and the page
 * structure operations (delete, move, insert) as they were made; the server
 * replays both into an incremental update, or a full rewrite when a window
 * redacts. The worker keeps the same page map for the preview
 * (`public/editor-engine/pdf-editor-worker.js`).
 */
import { PAGE_STRUCTURE_OPERATIONS, type EditorOperation } from "@/components/document-editor/pdf-studio/pdf-studio-types";

/** Where a displayed page comes from: a source page or the k-th inserted page. */
export type WindowSlot = { source: number } | { insert: number };

export type WindowedSaveList = {
  version: 1;
  windows: ({ page: number; operations: EditorOperation[] } | { insert: number; operations: EditorOperation[] })[];
  structure?: EditorOperation[];
};

/** The page an operation edits (0 when it names none). */
export function operationPage(operation: EditorOperation): number {
  if (operation.op === "batch") {
    // QF-9044: a batch edits the one page all its operations name.
    const pages = new Set(operation.operations.map(operationPage));
    return pages.size === 1 ? [...pages][0] : 0;
  }
  if ("page" in operation && typeof operation.page === "number") return operation.page;
  if ("selector" in operation && "pageNumber" in operation.selector) return operation.selector.pageNumber;
  return 0;
}

/** The operation as its one-page window sees it (page 1). */
export function toWindowOperation(operation: EditorOperation): EditorOperation {
  const copy = JSON.parse(JSON.stringify(operation)) as EditorOperation & { page?: number; selector?: { pageNumber?: number } };
  if (typeof copy.page === "number") copy.page = 1;
  if (copy.selector && typeof copy.selector.pageNumber === "number") copy.selector.pageNumber = 1;
  // QF-9044: every operation of a batch addresses page 1 of the window too.
  if (copy.op === "batch") copy.operations = copy.operations.map(toWindowOperation);
  return copy;
}

/**
 * The displayed page order after `operations`, starting from `pageCount`
 * source pages. `onEdit` sees every other operation with the slot of the
 * page it edits. Inserted pages are numbered in the order they were made,
 * as the server numbers them.
 */
export function replaySlots(pageCount: number, operations: EditorOperation[], onEdit?: (slot: WindowSlot | undefined, operation: EditorOperation) => void): WindowSlot[] {
  const slots: WindowSlot[] = Array.from({ length: pageCount }, (_, index) => ({ source: index + 1 }));
  let inserted = 0;
  for (const operation of operations) {
    switch (operation.op) {
      case "deletePage":
        slots.splice(operation.page - 1, 1);
        break;
      case "movePage": {
        const [slot] = slots.splice(operation.page - 1, 1);
        if (slot) slots.splice(operation.to - 1, 0, slot);
        break;
      }
      case "insertBlankPage":
        slots.splice(operation.after, 0, { insert: inserted++ });
        break;
      case "insertPages":
        slots.splice(operation.after, 0, ...operation.pages.map(() => ({ insert: inserted++ })));
        break;
      default:
        onEdit?.(slots[operationPage(operation) - 1], operation);
    }
  }
  return slots;
}

/**
 * The windowed save list of `operations` (a windowed editor list: inserted
 * PDFs name their pages). Edits of a page that was later deleted are kept;
 * the server skips them.
 */
export function windowedSaveList(pageCount: number, operations: EditorOperation[]): WindowedSaveList {
  const windows = new Map<string, { slot: WindowSlot; operations: EditorOperation[] }>();
  replaySlots(pageCount, operations, (slot, operation) => {
    if (!slot) throw new Error(`The edit "${operation.op}" names a page that does not exist.`);
    const key = "source" in slot ? `s${slot.source}` : `i${slot.insert}`;
    const entry = windows.get(key) ?? { slot, operations: [] };
    entry.operations.push(toWindowOperation(operation));
    windows.set(key, entry);
  });
  const structure = operations.filter((operation) => PAGE_STRUCTURE_OPERATIONS.has(operation.op));
  const ordered = [...windows.values()].sort((a, b) => {
    const rank = (slot: WindowSlot) => ("source" in slot ? slot.source : 1_000_000 + slot.insert);
    return rank(a.slot) - rank(b.slot);
  });
  return {
    version: 1,
    windows: ordered.map(({ slot, operations: list }) => ("source" in slot ? { page: slot.source, operations: list } : { insert: slot.insert, operations: list })),
    ...(structure.length ? { structure } : {}),
  };
}

/** Whether a windowed save redacts: the server then rewrites the whole file. */
export function redactsWindows(operations: EditorOperation[]) {
  return operations.some((operation) => operation.op === "redact");
}
