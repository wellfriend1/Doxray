/**
 * QF-9402: an edit never breaks the document. After the engine applies a page-structure edit, what came back is
 * checked against what the edit must have done (the page count, the pages that must be untouched, their order);
 * a result that disagrees is rolled back to the step before and the person is told calmly. The checks are pure
 * and need no engine. Edits also run one at a time and never while a save is reading the document.
 */
import type { PdfEngineClient } from "@/components/document-editor/pdf-studio/pdf-engine-client";
import { PAGE_STRUCTURE_OPERATIONS, type EditorOperation } from "@/components/document-editor/pdf-studio/pdf-studio-types";

export type PageSize = [number, number];

const SAME = 0.5;
const same = (a: PageSize | undefined, b: PageSize | undefined) => Boolean(a && b) && Math.abs(a![0] - b![0]) <= SAME && Math.abs(a![1] - b![1]) <= SAME;
const sameRun = (a: PageSize[], b: PageSize[]) => a.length === b.length && a.every((size, index) => same(size, b[index]));
const finite = (sizes: PageSize[]) => sizes.every(([width, height]) => Number.isFinite(width) && Number.isFinite(height) && width > 0 && height > 0);

/** What a page-structure edit must have done to the page sizes, or null when the edit is not about pages. */
export function verifyPageStructure(operation: EditorOperation, before: PageSize[], after: PageSize[]): string | null {
  if (!finite(after)) return "a page came back without a size";
  switch (operation.op) {
    case "movePage": {
      if (after.length !== before.length) return "the page count changed while moving a page";
      const expected = before.slice();
      const [moved] = expected.splice(operation.page - 1, 1);
      if (moved) expected.splice(operation.to - 1, 0, moved);
      return sameRun(expected, after) ? null : "the pages are not in the order the move asked for";
    }
    case "deletePage": {
      if (after.length !== before.length - 1) return "the page count is not one fewer after the delete";
      const expected = before.slice();
      expected.splice(operation.page - 1, 1);
      return sameRun(expected, after) ? null : "a page other than the deleted one changed";
    }
    case "insertBlankPage": {
      if (after.length !== before.length + 1) return "the page count is not one more after the insert";
      const inserted = after[operation.after];
      if (!inserted || Math.abs(inserted[0] - operation.width) > 1 || Math.abs(inserted[1] - operation.height) > 1) return "the new page has the wrong size";
      const rest = after.slice();
      rest.splice(operation.after, 1);
      return sameRun(before, rest) ? null : "an existing page changed while inserting";
    }
    case "insertPages": {
      if (after.length < before.length) return "pages are missing after the insert";
      const head = before.slice(0, operation.after);
      const tail = before.slice(operation.after);
      const gained = after.length - before.length;
      if (!sameRun(head, after.slice(0, operation.after)) || !sameRun(tail, after.slice(operation.after + gained))) return "an existing page changed while inserting";
      return null;
    }
    case "rotatePage": {
      if (after.length !== before.length) return "the page count changed while rotating";
      for (let index = 0; index < before.length; index += 1) {
        if (index === operation.page - 1) continue;
        if (!same(before[index], after[index])) return "a page other than the rotated one changed";
      }
      return null;
    }
    default:
      // Every other edit leaves the page list alone.
      return after.length === before.length ? null : "the page count changed";
  }
}

/** Cheap sanity check of PDF bytes the engine produced: header, trailer marker, and a plausible size. */
export function looksLikePdf(bytes: Uint8Array): boolean {
  if (bytes.length < 64) return false;
  const head = String.fromCharCode(...bytes.subarray(0, 8));
  if (!head.startsWith("%PDF-")) return false;
  const tail = bytes.subarray(Math.max(0, bytes.length - 2048));
  let text = "";
  for (let index = 0; index < tail.length; index += 1) text += String.fromCharCode(tail[index]);
  return text.includes("%%EOF");
}

/**
 * Runs tasks one at a time, in order. `hold()` stops new tasks from starting (a save reading the document) and
 * returns the function that lets them go again; a task already running finishes first.
 */
export function createEditQueue() {
  let tail: Promise<unknown> = Promise.resolve();
  let holds = 0;
  let waiting: Array<() => void> = [];
  /** The task that is running now (not the ones waiting behind a hold). */
  let active: Promise<void> | null = null;
  const released = () => (holds === 0 ? Promise.resolve() : new Promise<void>((resolve) => waiting.push(resolve)));
  return {
    run<T>(task: () => Promise<T>): Promise<T> {
      const result = tail.then(async () => {
        await released();
        const running = task();
        active = running.then(() => undefined, () => undefined);
        try {
          return await running;
        } finally {
          active = null;
        }
      });
      tail = result.catch(() => undefined);
      return result;
    },
    hold(): () => void {
      holds += 1;
      let done = false;
      return () => {
        if (done) return;
        done = true;
        holds -= 1;
        if (holds === 0) {
          const go = waiting;
          waiting = [];
          for (const resolve of go) resolve();
        }
      };
    },
    /** Resolves when the task running now has finished (tasks waiting behind a hold do not count). */
    quiet(): Promise<void> {
      return active ?? Promise.resolve();
    },
    get held() {
      return holds > 0;
    },
  };
}

/**
 * Checks what the engine just applied. A page-structure edit (or a rotation) that came back wrong is rolled back to
 * the step before it (`next` is the engine's step after the edit; `operations` the history up to it) and the problem
 * is returned; null means the result is as the edit asked for.
 */
export async function checkAppliedEdit(engine: Pick<PdfEngineClient, "pageSizes" | "goTo">, operation: EditorOperation, before: PageSize[], next: number, operations: EditorOperation[]): Promise<string | null> {
  if (!PAGE_STRUCTURE_OPERATIONS.has(operation.op) && operation.op !== "rotatePage") return null;
  const problem = verifyPageStructure(operation, before, await engine.pageSizes());
  if (problem) await engine.goTo(next - 1, operations.slice(0, next - 1));
  return problem;
}
