"use client";

import * as React from "react";

import { Button } from "@/components/ui/button";
import { boxToCss, type PdfEngineClient } from "@/components/document-editor/pdf-studio/pdf-engine-client";
import type { StudioSelection } from "@/components/document-editor/pdf-studio/pdf-studio-geometry";
import { PdfStudioMarkupLayer } from "@/components/document-editor/pdf-studio/pdf-studio-markup-layer";
import { ParagraphProperties } from "@/components/document-editor/pdf-studio/pdf-studio-paragraph-panel";
import { PdfStudioPreviewLayer } from "@/components/document-editor/pdf-studio/pdf-studio-previews";
import { selectionItems } from "@/components/document-editor/pdf-studio/pdf-studio-selection";
import { AnnotationPanel, EraserToolPanel, HighlightToolPanel, MultiPanel, TextRangePanel } from "@/components/document-editor/pdf-studio/pdf-studio-selection-panels";
import type { EditorTool, FontCatalogEntry, PageAnnotation, PageTextLayout, RgbPaint, Transform } from "@/components/document-editor/pdf-studio/pdf-studio-types";
import type { usePdfStudioInteraction } from "@/components/document-editor/pdf-studio/use-pdf-studio-interaction";

type Interaction = ReturnType<typeof usePdfStudioInteraction>;

/**
 * QF-9041 to QF-9045: what the properties panel shows for a paragraph, a range of text, an annotation or several
 * objects, or for the highlighter and the eraser (null: the panel's own body).
 */
export function interactionPanel({
  interaction,
  selection,
  tool,
  layouts,
  revisionOf,
  fonts,
  engine,
  busy,
  markupColor,
  setMarkupColor,
  annotationsUnavailable,
  onEditParagraph,
}: {
  interaction: Interaction;
  selection: StudioSelection | null;
  tool: EditorTool;
  layouts: Record<string, PageTextLayout>;
  revisionOf: (page: number) => number;
  fonts: FontCatalogEntry[];
  engine: PdfEngineClient | null;
  busy: boolean;
  markupColor: RgbPaint;
  setMarkupColor: (color: RgbPaint) => void;
  annotationsUnavailable: boolean;
  onEditParagraph: () => void;
}): React.ReactNode {
  const { textRange, apply } = interaction;
  const layoutOf = (page: number) => layouts[`${page}:${revisionOf(page)}`] ?? null;
  const rangeLayout = textRange ? layoutOf(textRange.page) : null;
  if (textRange && rangeLayout && tool === "editText") {
    return <TextRangePanel key={`${textRange.page}:${textRange.start}:${textRange.end}:${rangeLayout.text.length}`} range={textRange} layout={rangeLayout} fonts={fonts} engine={engine} busy={busy} apply={apply} onCopy={interaction.copyRange} />;
  }
  const paragraphLayout = selection?.kind === "paragraph" ? layoutOf(selection.page) : null;
  if (selection?.kind === "paragraph" && paragraphLayout?.paragraphs[selection.index]) {
    return <ParagraphProperties key={`p:${selection.page}:${selection.index}:${paragraphLayout.text.length}`} page={selection.page} index={selection.index} layout={paragraphLayout} fonts={fonts} engine={engine} busy={busy} apply={apply} onEditText={onEditParagraph} />;
  }
  const remove = () => void interaction.deleteSelection();
  if (selection?.kind === "annotation") return <AnnotationPanel selection={selection} busy={busy} apply={apply} onDelete={remove} />;
  if (selection?.kind === "multi") {
    return <MultiPanel selection={selection} busy={busy} apply={apply} onDelete={remove} onSelectGroup={selectionItems(selection).some((item) => item.kind !== "annotation") ? interaction.selectGroup : null} />;
  }
  if (!selection && tool === "highlight") {
    return <HighlightToolPanel mode={interaction.highlightMode} onMode={interaction.setHighlightMode} color={markupColor} onColor={setMarkupColor} brush={interaction.brush} onBrush={interaction.setBrush} />;
  }
  if (!selection && tool === "eraser") return <EraserToolPanel eraser={interaction.eraser} onEraser={interaction.setEraser} available={!annotationsUnavailable} />;
  return null;
}

/** QF-9040, QF-9041, QF-9042: a page's optimistic previews, and the brush or eraser layer while one is in use. */
export function PageInteractionLayers({
  interaction,
  page,
  tool,
  transform,
  cssPerPoint,
  markupColor,
  annotations,
  author,
  busy,
  onNeedTransform,
}: {
  interaction: Interaction;
  page: number;
  tool: EditorTool;
  transform: Transform | null;
  cssPerPoint: number;
  markupColor: RgbPaint;
  annotations: PageAnnotation[] | null;
  author: string | null;
  busy: boolean;
  onNeedTransform: (page: number) => Promise<Transform | null>;
}) {
  const brushing = tool === "highlight" && interaction.highlightMode === "brush";
  // QF-9043: a comment without its own object (written inline in the page) is marked, and a click says why it stays.
  const fixed = tool === "editObject" && transform ? (annotations ?? []).filter((annotation) => !annotation.ref && annotation.kind !== "widget") : [];
  return (
    <>
      <PdfStudioPreviewLayer store={interaction.previews} page={page} transform={transform} cssPerPoint={cssPerPoint} />
      {fixed.map((annotation, index) => {
        const box = boxToCss(transform as Transform, [annotation.rect.x, annotation.rect.y, annotation.rect.x + annotation.rect.width, annotation.rect.y + annotation.rect.height], cssPerPoint);
        return (
          <Button key={index} type="button" variant="ghost" data-testid="fixed-comment" aria-label="A comment that is part of the page: it cannot be selected or changed" onClick={interaction.explainFixedComment} className="absolute z-[4] h-auto min-h-0 rounded-none border border-dashed border-[var(--border-strong)] p-0 hover:bg-transparent" style={box}>
            <span className="absolute -top-4 left-0 whitespace-nowrap rounded-sm bg-[var(--bg-elevated)] px-1 font-ui text-[10px] text-[var(--text-secondary)]">Part of the page</span>
          </Button>
        );
      })}
      {brushing || tool === "eraser" ? (
        <PdfStudioMarkupLayer
          page={page}
          mode={brushing ? "brush" : "eraser"}
          transform={transform}
          cssPerPoint={cssPerPoint}
          brush={{ ...interaction.brush, color: markupColor }}
          eraser={interaction.eraser}
          annotations={annotations}
          author={author}
          busy={busy}
          onApply={interaction.apply}
          onNeedTransform={onNeedTransform}
        />
      ) : null}
    </>
  );
}
