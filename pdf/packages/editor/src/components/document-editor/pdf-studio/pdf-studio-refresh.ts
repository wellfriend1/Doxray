import type { EditorOperation, OperationReport } from "@/components/document-editor/pdf-studio/pdf-studio-types";

/**
 * The pages whose raster, thumbnail, text layout and object map one or more
 * applied (or undone, or redone) operations changed. Everything else keeps
 * what it has: an edit on page 150 of a 352-page document repaints page 150
 * and its thumbnail only.
 *
 * - An edit names its page (`report.page`, else the operation's page); text
 *   that continued onto the next page changes the pages from that one on.
 * - An operation without a page (a form field filled by name, an image
 *   XObject replaced wherever it is drawn) can change any page: all pages.
 * - Page structure re-indexes: deleting page p changes what pages p..n show,
 *   moving p to q changes p..q, inserting after a changes a+1..n. Pages
 *   before keep their rasters.
 */
export function changedPages(steps: { operation: EditorOperation; report?: OperationReport }[], pageCount: number): number[] {
  const pages = new Set<number>();
  const range = (from: number, to: number) => {
    for (let page = Math.max(1, from); page <= Math.min(pageCount, to); page += 1) pages.add(page);
  };
  const visit = (operation: EditorOperation, report?: OperationReport) => {
    switch (operation.op) {
      case "deletePage":
        range(operation.page, pageCount);
        break;
      case "movePage":
        range(Math.min(operation.page, operation.to), Math.max(operation.page, operation.to));
        break;
      case "insertBlankPage":
      case "insertPages":
        range(operation.after + 1, pageCount);
        break;
      case "batch":
        // QF-9044: a batch changes the pages its operations change.
        operation.operations.forEach((inner, index) => visit(inner, report?.reports?.[index]));
        break;
      default: {
        const page = report?.page || pageOf(operation);
        if (!page) {
          range(1, pageCount);
          break;
        }
        pages.add(page);
        // Text continued on the next page may have inserted that page: the
        // pages from it on are re-indexed.
        const next = report?.overflow?.nextPage;
        if (next) range(next, pageCount);
      }
    }
  };
  for (const { operation, report } of steps) visit(operation, report);
  return [...pages].sort((a, b) => a - b);
}

function pageOf(operation: EditorOperation): number {
  if ("page" in operation && typeof operation.page === "number") return operation.page;
  if ("selector" in operation && "pageNumber" in operation.selector) return operation.selector.pageNumber;
  return 0;
}
