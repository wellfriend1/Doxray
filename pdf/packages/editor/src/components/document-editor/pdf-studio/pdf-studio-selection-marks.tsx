"use client";

import { selectionBounds, type StudioSelection } from "@/components/document-editor/pdf-studio/pdf-studio-geometry";
import { selectionId, selectionItems } from "@/components/document-editor/pdf-studio/pdf-studio-selection";
import { rangeBoxes, type TextRange } from "@/components/document-editor/pdf-studio/pdf-studio-text-range";
import type { PageTextLayout } from "@/components/document-editor/pdf-studio/pdf-studio-types";

type CssRect = { left: number; top: number; width: number; height: number };

/**
 * What a page shows of a selection being made (QF-9044, QF-9045): the selected characters of a text range, the
 * marquee being dragged, and each member of a multi-selection.
 */
export function SelectionMarks({
  textRange,
  layout,
  marquee,
  multi,
  boxOf,
}: {
  textRange: TextRange | null;
  layout: PageTextLayout | null;
  marquee: CssRect | null;
  multi: Extract<StudioSelection, { kind: "multi" }> | null;
  boxOf: (box: [number, number, number, number]) => CssRect | null;
}) {
  return (
    <>
      {textRange && layout
        ? rangeBoxes(layout, textRange).map((range, index) => {
            const box = boxOf(range);
            return box ? <span key={`range:${index}`} aria-hidden="true" data-testid="text-range" className="pointer-events-none absolute z-[1] bg-[color-mix(in_srgb,var(--brand)_28%,transparent)] mix-blend-multiply" style={box} /> : null;
          })
        : null}
      {marquee ? <div aria-hidden="true" data-testid="marquee" className="pointer-events-none absolute z-[2] border border-dashed border-[var(--border-brand)] bg-[color-mix(in_srgb,var(--brand)_8%,transparent)]" style={marquee} /> : null}
      {multi
        ? selectionItems(multi).map((item) => {
            const box = boxOf(selectionBounds(item));
            return box ? <span key={selectionId(item)} aria-hidden="true" data-testid="multi-member" className="pointer-events-none absolute z-[1] outline outline-1 outline-dashed outline-[var(--border-brand)]" style={box} /> : null;
          })
        : null}
    </>
  );
}
