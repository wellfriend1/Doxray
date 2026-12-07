"use client";

import * as React from "react";

import { pageOf } from "@/components/document-editor/pdf-studio/pdf-studio-describe";
import { isObjectSelection, nearestByCenter, type ObjectSelection, type SingleSelection, type StudioSelection } from "@/components/document-editor/pdf-studio/pdf-studio-geometry";
import { DEFAULT_BRUSH, DEFAULT_ERASER, type BrushSettings, type EraserSettings } from "@/components/document-editor/pdf-studio/pdf-studio-markup-layer";
import { contentObjectLabel } from "@/components/document-editor/pdf-studio/pdf-studio-overlay";
import { previewsOf, usePagePreviews, type PagePreview } from "@/components/document-editor/pdf-studio/pdf-studio-previews";
import { asContentObjects, centersAfterOperation, containingGroup, deleteOperation, marqueeItems, pageItems, reselectItems, selectionItems, selectionOf, toggleSelection } from "@/components/document-editor/pdf-studio/pdf-studio-selection";
import { annotationLabel } from "@/components/document-editor/pdf-studio/pdf-studio-selection-panels";
import { rangeText, wholePage, type TextRange } from "@/components/document-editor/pdf-studio/pdf-studio-text-range";
import { PAGE_STRUCTURE_OPERATIONS, isEditableAnnotation, type EditorOperation, type EditorTool, type PageAnnotations, type PageObjects, type OperationReport, type PageTextLayout, type PdfObjectId, type Transform } from "@/components/document-editor/pdf-studio/pdf-studio-types";
import type { LatestMaps } from "@/components/document-editor/pdf-studio/use-pdf-studio-maps";
import { MARKUP_TOOLS } from "@/components/document-editor/pdf-studio/pdf-studio-tools";

export { PageInteractionLayers, interactionPanel } from "@/components/document-editor/pdf-studio/pdf-studio-interaction-panels";
export { usePdfStudioMaps } from "@/components/document-editor/pdf-studio/use-pdf-studio-maps";

/** QF-9042 to QF-9045: what the engine's refusals of the new edits mean, in plain words. */
const ENGINE_MESSAGES: Record<string, string> = {
  EDITOR_ANNOTATION_REFUSED: "The eraser takes parts out of highlights, brush highlights, drawings, underlines and strike-outs. To remove a note, stamp or link, select it with Edit Object and delete it.",
  EDITOR_ANNOTATION_STALE: "That comment changed a moment ago. Select it again and repeat the change.",
  EDITOR_SIGNATURE_CONFIRMATION_REQUIRED: "This signature is signed, so it stays exactly as it is and the signature remains valid.",
  EDITOR_FONT_UNAVAILABLE: "That font could not be loaded. Choose another font, or try again.",
  EDITOR_FONT_GLYPHS_MISSING: "The chosen font does not have every letter of this text. Choose another font.",
  EDITOR_TEXT_STALE: "The text changed a moment ago. Select it again and repeat the change.",
  EDITOR_TEXT_NOT_EDITABLE: "Style this text through its paragraph: click it with Edit Text and use the paragraph's font settings.",
  EDITOR_TEXT_LAYOUT_FAILED: "That style could not be set on these characters. Try a smaller selection, or style the whole paragraph.",
};

/** The message the editor shows for an engine refusal. */
export function engineMessage(error: { code: string; message: string }) {
  return ENGINE_MESSAGES[error.code] ?? error.message;
}

/** Resolves once the browser has painted the next frame. */
function afterPaint() {
  return new Promise<void>((resolve) => requestAnimationFrame(() => setTimeout(resolve, 0)));
}

type Feedback = { tone: "success" | "info" | "error"; title: string; message: string };
/** An edited single object or paragraph to select again in its page's new maps (the editor's own reselect). */
type Reselect = { page: number; kind: StudioSelection["kind"]; center: [number, number]; objectKind?: string };

/**
 * QF-9040 to QF-9045: the editor's interaction state and commands, kept out of the editor's coordinator: optimistic
 * previews around every edit (`apply`), the highlighter's mode and brush, the eraser, a selected range of text, and
 * the multi-selection (marquee, Shift or Ctrl+click, Ctrl+A, Select group, re-selection after an edit, one-step
 * deletion). Annotations selected again after an edit are found here too.
 */
export function usePdfStudioInteraction(ctx: {
  applyNow: (operation: EditorOperation) => Promise<OperationReport | false>;
  revisionCounter: React.RefObject<number>;
  pageElements: React.RefObject<Map<number, HTMLDivElement>>;
  transforms: Record<number, Transform>;
  cssPerPoint: number;
  selection: StudioSelection | null;
  setSelection: React.Dispatch<React.SetStateAction<StudioSelection | null>>;
  reselect: Reselect | null;
  setReselect: (reselect: Reselect | null) => void;
  tool: EditorTool;
  setToolState: (tool: EditorTool) => void;
  currentPage: number;
  revisionOf: (page: number) => number;
  layouts: Record<string, PageTextLayout>;
  objects: Record<string, PageObjects>;
  annotations: Record<string, PageAnnotations>;
  annotationsUnavailable: boolean;
  latest: LatestMaps;
  setFeedback: (feedback: Feedback) => void;
  setNudge: (nudge: null) => void;
}) {
  const { applyNow, selection, setSelection, revisionOf, layouts, objects, annotations, latest, setFeedback } = ctx;
  const [textRange, setTextRange] = React.useState<TextRange | null>(null);
  const [highlightMode, setHighlightMode] = React.useState<"text" | "brush">("text");
  const [brush, setBrush] = React.useState<BrushSettings>(DEFAULT_BRUSH);
  const [eraser, setEraser] = React.useState<EraserSettings>(DEFAULT_ERASER);
  const [multiReselect, setMultiReselect] = React.useState<{ page: number; kinds: SingleSelection["kind"][]; centers: [number, number][] } | null>(null);
  const previews = usePagePreviews();
  /** QF-9043: a comment the last edit added, selected as soon as its page's new annotations arrive. */
  const [added, setAdded] = React.useState<{ page: number; ref: PdfObjectId } | null>(null);

  // An edited annotation, or an edited multi-selection, is selected again once its page's new maps arrive.
  const { reselect, setReselect, annotationsUnavailable } = ctx;
  if (reselect?.kind === "annotation") {
    const found = annotations[`${reselect.page}:${revisionOf(reselect.page)}`];
    if (found || annotationsUnavailable) {
      const box = (rect: { x: number; y: number; width: number; height: number }): [number, number, number, number] => [rect.x, rect.y, rect.x + rect.width, rect.y + rect.height];
      const item = found ? nearestByCenter(found.annotations.filter(isEditableAnnotation).map((annotation) => ({ bounds: box(annotation.rect), annotation })), reselect.center, 24) : null;
      setSelection(item ? { kind: "annotation", page: reselect.page, item: item.annotation } : null);
      setReselect(null);
    }
  }
  if (added) {
    const found = annotations[`${added.page}:${revisionOf(added.page)}`];
    const item = found?.annotations.filter(isEditableAnnotation).find((annotation) => annotation.ref.number === added.ref.number && annotation.ref.generation === added.ref.generation);
    if (item || annotationsUnavailable) {
      if (item) setSelection({ kind: "annotation", page: added.page, item });
      setAdded(null);
    }
  }
  if (multiReselect) {
    const key = `${multiReselect.page}:${revisionOf(multiReselect.page)}`;
    const needsAnnotations = multiReselect.kinds.includes("annotation") && !annotationsUnavailable;
    if (objects[key] && (!needsAnnotations || annotations[key])) {
      setSelection(selectionOf(multiReselect.page, reselectItems(multiReselect.page, multiReselect.kinds, multiReselect.centers, objects[key], annotations[key]?.annotations ?? [])));
      setMultiReselect(null);
    }
  }

  /**
   * QF-9040: every edit shows at once. Its preview (and any `hint` from the tool that made it) is drawn over the
   * page before the engine runs, and gives way to the engine's raster when the page paints the edit; a failed edit
   * removes it. QF-9044: a multi-selection stays selected after an edit of it.
   */
  const { transforms, cssPerPoint, pageElements, revisionCounter } = ctx;
  const apply = React.useCallback(
    async (operation: EditorOperation, hint?: PagePreview[]): Promise<boolean> => {
      const page = PAGE_STRUCTURE_OPERATIONS.has(operation.op) ? 0 : pageOf(operation);
      const element = page ? pageElements.current?.get(page) : undefined;
      const context = {
        transform: transforms[page] ?? null,
        cssPerPoint,
        canvas: element?.querySelector("canvas") ?? null,
        cssWidth: element?.clientWidth ?? 0,
        selection,
        annotations: latest.annotations.get(page)?.value.annotations ?? [],
        layout: latest.layouts.get(page)?.value ?? null,
        hint,
      };
      const ids = page ? previews.begin(page, previewsOf(operation, context)) : null;
      const before = selection;
      // The preview is painted before the editor's own state changes (busy, history) re-render it: the engine call
      // starts after that frame.
      if (ids) await afterPaint();
      const ok = await applyNow(operation);
      if (!ok) {
        previews.drop(ids);
        return false;
      }
      previews.settle(ids, revisionCounter.current ?? 0);
      if (PAGE_STRUCTURE_OPERATIONS.has(operation.op)) previews.clear();
      if (operation.op === "addAnnotation" && ok.annotation) setAdded({ page, ref: ok.annotation });
      if (before?.kind === "multi") {
        const { kinds, centers } = centersAfterOperation(before.items, operation);
        if (kinds.length) setMultiReselect({ page: before.page, kinds, centers });
      }
      return true;
    },
    [applyNow, previews, transforms, cssPerPoint, selection, latest, pageElements, revisionCounter],
  );

  const objectsOf = (page: number) => objects[`${page}:${revisionOf(page)}`] ?? null;
  /** QF-9044: the page's selectable things (page-sized backgrounds left out). */
  const itemsOf = (page: number) => {
    const key = `${page}:${revisionOf(page)}`;
    const found = objects[key] ?? null;
    return pageItems(page, found, annotations[key]?.annotations ?? [], { pageBox: found?.mediaBox });
  };

  return {
    textRange,
    setTextRange,
    highlightMode,
    setHighlightMode,
    brush,
    setBrush,
    eraser,
    setEraser,
    previews,
    apply,
    /** QF-9043: a signed signature keeps its place; QF-9044: several objects are deleted as one step. */
    async deleteSelection() {
      if (!isObjectSelection(selection)) return;
      if (selectionItems(selection).some((item) => item.kind === "annotation" && item.item.locked)) return;
      await apply(deleteOperation(selection));
    },
    /** QF-9044 (c): select the PDF's own group around the selected object. */
    selectGroup() {
      const first = selectionItems(selection)[0];
      if (!first) return;
      const group = containingGroup(objects[`${first.page}:${revisionOf(first.page)}`] ?? null, first);
      if (group) {
        ctx.setToolState("editObject");
        setSelection(group);
      } else {
        setFeedback({ tone: "info", title: "No group around this object", message: "It is drawn on its own. Drag a marquee or Shift+click to select several objects." });
      }
    },
    /** Ctrl+A: every object and comment on the page (Edit Object), or all of its text (Edit Text). */
    selectAll() {
      const page = ctx.currentPage;
      if (ctx.tool === "editText") {
        const layout = layouts[`${page}:${revisionOf(page)}`];
        const range = layout ? wholePage(layout, page) : null;
        if (range) {
          setSelection(null);
          setTextRange(range);
        }
        return;
      }
      ctx.setToolState("editObject");
      setSelection(asContentObjects(selectionOf(page, itemsOf(page)), objectsOf(page)));
    },
    /** QF-9045: copy the selected characters. */
    copyRange() {
      const layout = textRange ? layouts[`${textRange.page}:${revisionOf(textRange.page)}`] : null;
      if (!textRange || !layout) return;
      void navigator.clipboard?.writeText(rangeText(layout, textRange)).then(() => setFeedback({ tone: "success", title: "Copied", message: "The selected text is on the clipboard." })).catch(() => undefined);
    },
    /** A selection's name (context menu and Shift+F10). */
    selectionLabel(selected: ObjectSelection) {
      if (selected.kind === "multi") return `${selected.items.length} objects`;
      if (selected.kind === "annotation") return annotationLabel(selected.item);
      return selected.kind === "image" ? "Image" : selected.kind === "vector" ? "Shape" : contentObjectLabel(selected.item);
    },
    /** QF-9043: a comment written into the page's own list cannot be edited; a click on it says so. */
    explainFixedComment() {
      setFeedback({ tone: "info", title: "This comment is part of the page", message: "It is shown as it is and cannot be selected, moved or changed here. Comments you add can be." });
    },
    /** Whether the selection has an object a PDF group can hold (Select group). */
    canSelectGroup: isObjectSelection(selection) && selectionItems(selection).some((item) => item.kind !== "annotation"),
    /**
     * QF-9040: a page's maps for its tools: the newest of each, so its tools stay on screen while the maps of its new
     * revision are read. Only a tool that uses the page's text or objects waits for them (`stale`); a drawing tool
     * never does.
     */
    mapsOf(page: number) {
      const key = `${page}:${revisionOf(page)}`;
      const layout = layouts[key] ?? latest.layouts.get(page)?.value ?? null;
      const found = objects[key] ?? latest.objects.get(page)?.value ?? null;
      const pageAnnotations = annotations[key]?.annotations ?? latest.annotations.get(page)?.value.annotations ?? null;
      const tool = ctx.tool;
      const stale = tool === "editObject" || tool === "form" ? Boolean(found) && !objects[key] : tool === "editText" || MARKUP_TOOLS.has(tool) ? Boolean(layout) && !layouts[key] : false;
      return { layout, found, pageAnnotations, stale };
    },
    /** The overlay's selection callbacks: Shift/Ctrl+click toggles, a range of text, a marquee. */
    overlay: {
      onSelect(next: StudioSelection | null, options?: { toggle?: boolean }) {
        setTextRange(null);
        if (options?.toggle && next && next.kind !== "paragraph" && next.kind !== "multi") setSelection((current) => asContentObjects(toggleSelection(current, next), objectsOf(next.page)));
        else setSelection(next);
        ctx.setNudge(null);
      },
      onTextRange(range: TextRange | null) {
        setTextRange(range);
        if (range) setSelection(null);
      },
      onMarquee(page: number, box: [number, number, number, number], toggle: boolean) {
        const hits = marqueeItems(itemsOf(page), box);
        setSelection((current) => {
          const kept = toggle && current && current.page === page ? selectionItems(current) : [];
          return asContentObjects(selectionOf(page, [...kept, ...hits.filter((hit) => !kept.some((item) => JSON.stringify(item) === JSON.stringify(hit)))]), objectsOf(page));
        });
        ctx.setNudge(null);
      },
    },
  };
}
