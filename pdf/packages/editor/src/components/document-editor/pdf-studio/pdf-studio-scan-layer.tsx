"use client";

import * as React from "react";
import { InlineEditContext } from "./pdf-studio-inline-edit";
import { Copy, ScanText, Trash2 } from "lucide-react";

import { Button } from "@/components/ui/button";
import { ProcessingProgress } from "@/components/ui/transfer-progress";
import { boxToCss } from "@/components/document-editor/pdf-studio/pdf-engine-client";
import { rectMatrix, userRect, type CssBox, type StudioSelection } from "@/components/document-editor/pdf-studio/pdf-studio-geometry";
import type { ReadStep } from "@/components/document-editor/pdf-studio/pdf-studio-ocr-read";
import type { EditorOperation, EditorTool, OcrTextLine, PageContentObject, PageObjects, PageRegion, PageRegions, PageTextLayout, Transform } from "@/components/document-editor/pdf-studio/pdf-studio-types";

/**
 * QF-9080/QF-9081/QF-9084: what a scanned page shows over the editor's own overlay. In Edit Text, the lines read
 * from the page are real text on screen (selectable, copyable, clickable to edit), placed at their exact boxes; in
 * Edit Object, the pictures found on the scan are objects to move, resize or delete, and an outlined logo can be
 * read. The page itself changes only through the editor's operations.
 */

/** What a page is: real text, a scan to read, or text that is only an invisible layer. */
export type ScanKind = "text" | "scan" | "layer";

export type ReadState =
  | { status: "waiting" }
  | { status: "reading"; step: ReadStep }
  | { status: "ready"; lines: OcrTextLine[]; source: "ocr" | "layer" }
  | { status: "failed"; message: string };

/** An outlined or glyph-less object whose letters can be read and set as real text. */
export function readableOutline(object: PageContentObject): boolean {
  const kind = object.selector.kind;
  return (kind === "path" || kind === "group" || (kind === "text" && !object.text)) && (object.parts?.length ?? 0) > 1;
}

/** Read lines the page does not draw as real text yet (a converted line hides its read line). */
export function visibleReadLines(lines: OcrTextLine[], layout: PageTextLayout | null, pending: number[]): OcrTextLine[] {
  const drawn = (layout?.glyphs ?? []).filter((glyph) => glyph.text.trim() && !glyph.invisible).map((glyph) => [(glyph.bbox[0] + glyph.bbox[2]) / 2, (glyph.bbox[1] + glyph.bbox[3]) / 2]);
  return lines.filter((line, index) => {
    if (pending.includes(index)) return false;
    const { x, y, width, height } = line.rect;
    return !drawn.some(([cx, cy]) => cx >= x - 1 && cx <= x + width + 1 && cy >= y - 1 && cy <= y + height + 1);
  });
}

function area(box: [number, number, number, number]) {
  return Math.max(0, box[2] - box[0]) * Math.max(0, box[3] - box[1]);
}

function overlap(a: [number, number, number, number], b: [number, number, number, number]) {
  return area([Math.max(a[0], b[0]), Math.max(a[1], b[1]), Math.min(a[2], b[2]), Math.min(a[3], b[3])]);
}

const boundsOf = (region: PageRegion): [number, number, number, number] => [region.box.x, region.box.y, region.box.x + region.box.width, region.box.y + region.box.height];

/** Picture regions that are not already their own image object (a lifted picture is edited as an image). */
function pictureRegions(regions: PageRegions | null, objects: PageObjects | null): PageRegion[] {
  if (!regions) return [];
  const page = objects ? area(objects.mediaBox) : Number.POSITIVE_INFINITY;
  const images = [
    ...(objects?.images ?? []).map((image) => image.bounds),
    ...(objects?.objects ?? []).filter((object) => object.selector.kind === "image" || object.selector.kind === "inlineImage").map((object) => object.bounds),
  ].filter((bounds) => area(bounds) < page * 0.85);
  return regions.regions.filter((region) => region.kind === "picture" && region.box.width > 4 && region.box.height > 4 && !images.some((bounds) => overlap(bounds, boundsOf(region)) > area(boundsOf(region)) * 0.5));
}

type Drag = { id: string; mode: "move" | "resize"; startX: number; startY: number; box: CssBox; current: CssBox };

export function PdfStudioScanLayer({
  page,
  kind,
  tool,
  busy,
  transform,
  cssPerPoint,
  read,
  layout,
  converting,
  regions,
  objects,
  selection,
  guest,
  credits,
  onRead,
  onEditLine,
  onLift,
  onClearSelection,
  onReadOutline,
  onCopied,
}: {
  page: number;
  kind: ScanKind;
  tool: EditorTool;
  busy: boolean;
  transform: Transform;
  cssPerPoint: number;
  read: ReadState | null;
  layout: PageTextLayout | null;
  converting: number[];
  regions: PageRegions | null;
  objects: PageObjects | null;
  selection: StudioSelection | null;
  guest: boolean;
  credits: number;
  onRead: () => void;
  onEditLine: (index: number, text: string) => Promise<boolean>;
  onLift: (operation: EditorOperation, center: [number, number] | null) => void;
  onClearSelection: () => void;
  onReadOutline: (object: PageContentObject) => void;
  onCopied: (lines: number) => void;
}) {
  const [editing, setEditing] = React.useState<{ index: number; value: string } | null>(null);
  const [picked, setPicked] = React.useState<string | null>(null);
  const [drag, setDrag] = React.useState<Drag | null>(null);
  const trackInlineEdit = React.useContext(InlineEditContext);
  const composing = React.useRef(false);
  const blurred = React.useRef(false);
  const box = (bounds: [number, number, number, number]) => boxToCss(transform, bounds, cssPerPoint);

  // Another selection (an object of the page, another tool) ends this layer's own.
  React.useEffect(() => {
    if (selection) setPicked(null);
  }, [selection]);
  React.useEffect(() => {
    setEditing(null);
    setPicked(null);
    setDrag(null);
  }, [tool]);

  const lines = read?.status === "ready" ? read.lines : [];
  const shown = React.useMemo(() => {
    const visible = new Set(visibleReadLines(lines, layout, converting));
    return lines.map((line, index) => ({ line, index })).filter(({ line }) => visible.has(line));
  }, [lines, layout, converting]);
  const pictures = React.useMemo(() => (tool === "editObject" && kind === "scan" ? pictureRegions(regions, objects) : []), [tool, kind, regions, objects]);

  if (tool !== "editText" && tool !== "editObject") return null;

  async function commit(index: number, value: string) {
    setEditing(null);
    const applied = await onEditLine(index, value);
    if (!applied) setEditing({ index, value });
    return applied;
  }

  function copy(list: OcrTextLine[]) {
    if (!list.length) return;
    void navigator.clipboard?.writeText(list.map((line) => line.text).join("\n")).then(() => onCopied(list.length)).catch(() => undefined);
  }

  // ---- Edit Text ----
  // A mixed page keeps its native text targets reachable. Its OCR button is still available.
  const offerPageClick = kind === "scan" && layout && !layout.glyphs.some((glyph) => !glyph.invisible && glyph.text.trim()) && (!read || read.status === "waiting");
  const textLayer = tool === "editText" ? (
    <>
      {offerPageClick ? (
        <div className="pointer-events-auto absolute inset-0 cursor-text" aria-hidden="true" data-ui="pdf-studio-scan-page" onClick={() => !busy && onRead()} />
      ) : null}
      {kind === "scan" && read?.status !== "ready" ? (
        <div className="pointer-events-none absolute inset-x-0 top-3 z-20 flex justify-center px-3" data-ui="pdf-studio-scan-status" data-status={read?.status ?? "new"}>
          {/* QF-5400: the page image sent to OCR is followed with the shared processing display (it has its own live region). */}
          <div className="pointer-events-auto flex max-w-full items-center gap-2 rounded-[var(--wf-control-radius)] border border-[var(--border-default)] bg-[var(--bg-elevated)] px-3 py-1.5 font-ui text-[12px] text-[var(--text-primary)] shadow-[var(--shadow-md)]" role={read?.status === "reading" ? undefined : "status"} aria-live={read?.status === "reading" ? undefined : "polite"}>
            {read?.status === "reading" ? (
              <ProcessingProgress status={read.step === "queued" ? "queued" : read.step === "placing" ? "finishing" : "running"} label="Reading the text on this page" runKey={`scan-${page}`} className="w-64 max-w-full" />
            ) : read?.status === "failed" ? (
              <>
                <span className="min-w-0">{read.message}</span>
                <Button type="button" size="toolbar" variant="secondary" disabled={busy} onClick={onRead}>Try again</Button>
              </>
            ) : (
              <>
                <ScanText className="size-3.5 shrink-0 text-[var(--text-brand)]" aria-hidden="true" />
                <span className="min-w-0">This page is a scan.</span>
                <Button type="button" size="toolbar" variant="secondary" disabled={busy} onClick={onRead} data-ui="pdf-studio-scan-read-page">
                  {guest ? "Edit its text" : `Read its text · ${credits} credits`}
                </Button>
              </>
            )}
          </div>
        </div>
      ) : null}
      {read?.status === "ready" && kind === "scan" && !lines.length ? (
        <div className="pointer-events-none absolute inset-x-0 top-3 z-20 flex justify-center px-3">
          <span className="rounded-[var(--wf-control-radius)] border border-[var(--border-default)] bg-[var(--bg-elevated)] px-3 py-1.5 font-ui text-[12px] text-[var(--text-secondary)] shadow-[var(--shadow-md)]" role="status">No text was found on this page.</span>
        </div>
      ) : null}
      {shown.length ? (
        <div className="pointer-events-none absolute right-2 top-2 z-20">
          <Button type="button" size="toolbar" variant="secondary" className="pointer-events-auto shadow-[var(--shadow-md)]" onClick={() => copy(shown.map(({ line }) => line))} aria-label={`Copy the text of page ${page}`} data-ui="pdf-studio-scan-copy">
            <Copy className="size-3.5" aria-hidden="true" /> Copy text
          </Button>
        </div>
      ) : null}
      {shown.map(({ line, index }) => {
        const css = box([line.rect.x, line.rect.y, line.rect.x + line.rect.width, line.rect.y + line.rect.height]);
        if (editing?.index === index) {
          return (
            <span
              key={`edit-${index}`}
              role="textbox"
              aria-label="Edit this line"
              contentEditable="plaintext-only"
              suppressContentEditableWarning
              data-ui="pdf-studio-scan-line-editor"
              data-pdf-inline-edit=""
              className="absolute z-30 whitespace-pre bg-white p-0 font-serif leading-none text-black caret-[var(--brand)] shadow-[0_0_0_2px_var(--border-brand)] outline-none"
              style={{ left: css.left, top: css.top, minWidth: Math.max(css.width + css.height * 2, 80), height: css.height + 2, fontSize: Math.max(8, css.height * 0.78), lineHeight: `${css.height + 2}px` }}
              ref={(node) => {
                // The line's text, selected, once the editor opens (the typed text then lives in the element).
                if (!node || node.dataset.opened) return;
                node.dataset.opened = "1";
                node.textContent = editing.value;
                node.focus();
                const range = document.createRange();
                range.selectNodeContents(node);
                window.getSelection()?.removeAllRanges();
                window.getSelection()?.addRange(range);
              }}
              onCompositionStart={(event) => {
                composing.current = true;
                event.currentTarget.dataset.pdfInlineEdit = "composing";
              }}
              onCompositionEnd={(event) => {
                composing.current = false;
                event.currentTarget.dataset.pdfInlineEdit = "";
                if (blurred.current) {
                  blurred.current = false;
                  const value = event.currentTarget.textContent ?? "";
                  trackInlineEdit(() => commit(index, value));
                }
              }}
              onKeyDown={(event) => {
                if (composing.current || event.nativeEvent.isComposing) return;
                if (event.key === "Escape") {
                  event.stopPropagation();
                  setEditing(null);
                } else if (event.key === "Enter") {
                  event.preventDefault();
                  event.currentTarget.blur();
                }
              }}
              onBlur={(event) => {
                if (composing.current) {
                  blurred.current = true;
                  return;
                }
                const value = event.currentTarget.textContent ?? "";
                trackInlineEdit(() => commit(index, value));
              }}
            />
          );
        }
        return (
          <div
            key={index}
            role="button"
            tabIndex={0}
            aria-label={`Edit text: ${line.text.slice(0, 60)}`}
            data-ui="pdf-studio-scan-line"
            className="group pointer-events-auto absolute cursor-text select-text rounded-[1px] outline-none ring-[var(--border-brand)] hover:bg-[color-mix(in_srgb,var(--brand)_7%,transparent)] hover:ring-1 focus-visible:ring-2"
            style={{ left: css.left, top: css.top, width: Math.max(4, css.width), height: Math.max(4, css.height) }}
            onPointerUp={(event) => {
              if (busy || event.button !== 0) return;
              // Dragging across the text selects it for copying; a plain click edits the line.
              const selected = window.getSelection();
              if (selected && !selected.isCollapsed && selected.toString().trim()) return;
              setEditing({ index, value: line.text });
            }}
            onKeyDown={(event) => {
              if (event.key === "Enter" && !busy) {
                event.preventDefault();
                setEditing({ index, value: line.text });
              } else if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "c" && !window.getSelection()?.toString()) {
                copy([line]);
              }
            }}
          >
            <svg className="block size-full overflow-visible" viewBox={`0 0 ${Math.max(1, css.width)} ${Math.max(1, css.height)}`} preserveAspectRatio="none" aria-hidden="false">
              <text x={0} y={css.height * 0.8} fontSize={css.height * 0.9} textLength={Math.max(1, css.width)} lengthAdjust="spacingAndGlyphs" fill="transparent" className="selection:bg-[color-mix(in_srgb,var(--brand)_35%,transparent)]">
                {line.text}
              </text>
            </svg>
          </div>
        );
      })}
    </>
  ) : null;

  // ---- Edit Object ----
  const pickedRegion = pictures.find((region) => region.id === picked) ?? null;

  function liftOperation(region: PageRegion, edit: { kind: "delete" } | { kind: "transform"; to: CssBox }): { operation: EditorOperation; center: [number, number] | null } {
    if (edit.kind === "delete") return { operation: { op: "liftRegion", page, rect: region.box, fill: "auto", edit: { kind: "delete" } }, center: null };
    const to = userRect(transform, edit.to, cssPerPoint);
    return { operation: { op: "liftRegion", page, rect: region.box, fill: "auto", edit: { kind: "transform", matrix: rectMatrix(region.box, to) } }, center: [to.x + to.width / 2, to.y + to.height / 2] };
  }

  function remove(region: PageRegion) {
    setPicked(null);
    const { operation, center } = liftOperation(region, { kind: "delete" });
    onLift(operation, center);
  }

  function endDrag() {
    if (!drag) return;
    const region = pictures.find((candidate) => candidate.id === drag.id);
    const { box: from, current } = drag;
    setDrag(null);
    if (!region || (Math.abs(from.left - current.left) < 1 && Math.abs(from.top - current.top) < 1 && Math.abs(from.width - current.width) < 1 && Math.abs(from.height - current.height) < 1)) return;
    setPicked(null);
    const { operation, center } = liftOperation(region, { kind: "transform", to: current });
    onLift(operation, center);
  }

  function moveDrag(event: React.PointerEvent) {
    if (!drag) return;
    const dx = event.clientX - drag.startX;
    const dy = event.clientY - drag.startY;
    if (drag.mode === "move") setDrag({ ...drag, current: { ...drag.box, left: drag.box.left + dx, top: drag.box.top + dy } });
    else {
      const ratio = drag.box.width / Math.max(1, drag.box.height);
      const width = Math.max(8, drag.box.width + dx);
      setDrag({ ...drag, current: { ...drag.box, width, height: event.shiftKey ? drag.box.height + dy : width / ratio } });
    }
  }

  const selectedObject = selection?.kind === "object" && selection.page === page && readableOutline(selection.item) ? selection.item : null;
  const objectLayer = tool === "editObject" ? (
    <>
      {pictures.map((region, position) => {
        const css = drag?.id === region.id ? drag.current : box(boundsOf(region));
        const isPicked = picked === region.id;
        return (
          <div
            key={region.id}
            role="button"
            tabIndex={0}
            aria-label={`Select picture ${position + 1}`}
            aria-pressed={isPicked}
            data-ui="pdf-studio-scan-picture"
            className={`pointer-events-auto absolute touch-none outline-none ring-[var(--border-brand)] focus-visible:ring-2 ${isPicked || drag?.id === region.id ? "border border-[var(--border-brand)] bg-[color-mix(in_srgb,var(--brand)_6%,transparent)]" : "hover:ring-1"}`}
            style={{ ...css, cursor: busy ? "default" : "move" }}
            onPointerDown={(event) => {
              if (busy || event.button !== 0) return;
              event.stopPropagation();
              onClearSelection();
              setPicked(region.id);
              event.currentTarget.setPointerCapture(event.pointerId);
              setDrag({ id: region.id, mode: "move", startX: event.clientX, startY: event.clientY, box: css, current: css });
            }}
            onPointerMove={moveDrag}
            onPointerUp={endDrag}
            onKeyDown={(event) => {
              if ((event.key === "Delete" || event.key === "Backspace") && !busy) {
                event.preventDefault();
                event.stopPropagation();
                remove(region);
              } else if (event.key === "Escape") {
                event.stopPropagation();
                setPicked(null);
              }
            }}
          >
            {isPicked ? (
              <span
                role="presentation"
                className="absolute -bottom-1.5 -right-1.5 size-2.5 cursor-se-resize rounded-[2px] border border-[var(--border-brand)] bg-white"
                onPointerDown={(event) => {
                  if (busy || event.button !== 0) return;
                  event.stopPropagation();
                  (event.currentTarget.parentElement as HTMLElement).setPointerCapture(event.pointerId);
                  setDrag({ id: region.id, mode: "resize", startX: event.clientX, startY: event.clientY, box: css, current: css });
                }}
              />
            ) : null}
            {drag?.id === region.id ? (
              <span className="absolute left-0 top-full mt-1 whitespace-nowrap rounded-[var(--wf-control-radius)] bg-[var(--text-primary)] px-1.5 py-0.5 font-ui text-[10px] font-semibold tabular-nums text-[var(--bg-page)]">
                {Math.round(drag.current.width / cssPerPoint)} × {Math.round(drag.current.height / cssPerPoint)} pt
              </span>
            ) : null}
          </div>
        );
      })}
      {pickedRegion && !drag ? (
        (() => {
          const css = box(boundsOf(pickedRegion));
          return (
            <div className="pointer-events-auto absolute z-20 flex gap-1" style={{ left: css.left, top: Math.max(0, css.top - 40) }}>
              <Button type="button" size="toolbar" variant="secondary" className="shadow-[var(--shadow-md)]" disabled={busy} onClick={() => remove(pickedRegion)} data-ui="pdf-studio-scan-picture-delete">
                <Trash2 className="size-3.5" aria-hidden="true" /> Delete
              </Button>
            </div>
          );
        })()
      ) : null}
      {selectedObject ? (
        (() => {
          const css = box(selectedObject.bounds);
          return (
            <div className="pointer-events-auto absolute z-20" style={{ left: css.left + css.width, top: Math.max(0, css.top - 40), transform: "translateX(-100%)" }}>
              <Button type="button" size="toolbar" variant="secondary" className="shadow-[var(--shadow-md)]" disabled={busy} onClick={() => onReadOutline(selectedObject)} data-ui="pdf-studio-read-outline">
                <ScanText className="size-3.5" aria-hidden="true" /> Read as text
              </Button>
            </div>
          );
        })()
      ) : null}
    </>
  ) : null;

  return (
    <div className="pointer-events-none absolute inset-0" data-ui="pdf-studio-scan-layer" data-page={page} data-kind={kind}>
      {textLayer}
      {objectLayer}
    </div>
  );
}
