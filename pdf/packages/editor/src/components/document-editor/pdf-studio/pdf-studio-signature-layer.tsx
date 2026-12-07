"use client";

import * as React from "react";
import { PenLine } from "lucide-react";

import { boxToCss } from "@/components/document-editor/pdf-studio/pdf-engine-client";
import { selectionMoveOperation, userRect, type CssBox, type StudioSelection } from "@/components/document-editor/pdf-studio/pdf-studio-geometry";
import { STATUS_STYLE } from "@/components/document-editor/pdf-studio/pdf-studio-signature-panel";
import { STATUS_LABELS } from "@/components/document-editor/pdf-studio/pdf-studio-signatures";
import type { EditorOperation, EditorTool, PageContentObject, PageImage, PageObjects, PdfRect, Transform } from "@/components/document-editor/pdf-studio/pdf-studio-types";
import { placedCandidates, placedKey, type PlacedSignature, type StudioSignatures } from "@/components/document-editor/pdf-studio/use-studio-signatures";
import { cn } from "@/lib/utils";

/* ------------------------------------------------------------------------------------------------------------------
 * The page layer: a status badge on every signature field, empty fields to sign, the box drawn for a certificate
 * signature, and the handles of a signature placed with the Sign tool.
 * ---------------------------------------------------------------------------------------------------------------- */

type Drag = { mode: "move" | "resize"; handle?: string; x: number; y: number; box: CssBox; current: CssBox };

export function PdfStudioSignatureLayer({
  page,
  revision,
  tool,
  transform,
  cssPerPoint,
  signatures,
  objects,
  selection,
  onSelect,
  onApply,
  onSignBox,
  busy,
}: {
  page: number;
  revision: number;
  tool: EditorTool;
  transform: Transform | null;
  cssPerPoint: number;
  signatures: StudioSignatures;
  objects: PageObjects | null;
  selection: StudioSelection | null;
  onSelect: (selection: StudioSelection | null) => void;
  onApply: (operation: EditorOperation) => Promise<boolean>;
  /** A box for a certificate signature: drawn with the Sign with a certificate tool, or an empty signature field. */
  onSignBox: (page: number, rect: PdfRect, fieldName?: string) => void;
  busy: boolean;
}) {
  const [draft, setDraft] = React.useState<{ ox: number; oy: number; box: CssBox } | null>(null);
  const [drag, setDragState] = React.useState<Drag | null>(null);
  const dragRef = React.useRef<Drag | null>(null);
  const setDrag = (next: Drag | null) => {
    dragRef.current = next;
    setDragState(next);
  };
  const layer = React.useRef<HTMLDivElement>(null);
  const { resolvePlaced, signed } = signatures;
  const wantsFields = signed || tool === "sign" || tool === "signDigital";

  React.useEffect(() => {
    // The signature the Sign tool just placed is selected at once (QF-9127).
    const found = resolvePlaced(page, objects);
    if (found) onSelect(found as StudioSelection);
    // onSelect is the editor's setter wrapper; the effect follows the page's object map.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [resolvePlaced, page, objects]);

  // A move or resize follows the pointer anywhere on screen until it is released; Escape cancels it.
  const dragging = Boolean(drag);
  const finishRef = React.useRef<() => void>(() => undefined);
  const moveRef = React.useRef<(x: number, y: number) => void>(() => undefined);
  React.useEffect(() => {
    if (!dragging) return;
    const move = (event: PointerEvent) => moveRef.current(event.clientX, event.clientY);
    const up = () => finishRef.current();
    const key = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.stopPropagation();
        dragRef.current = null;
        setDragState(null);
      }
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
    window.addEventListener("keydown", key, true);
    return () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("keydown", key, true);
    };
  }, [dragging]);

  if (!transform) return null;
  const boxOf = (box: readonly number[]) => boxToCss(transform, box, cssPerPoint);
  const at = (clientX: number, clientY: number) => {
    const rect = layer.current?.getBoundingClientRect();
    return { x: clientX - (rect?.left ?? 0), y: clientY - (rect?.top ?? 0) };
  };
  const point = (event: React.PointerEvent) => at(event.clientX, event.clientY);
  const fields = wantsFields ? signatures.fieldsOf(page) : [];

  // Signatures placed with the Sign tool, selectable here while the tool is on (QF-9127).
  const placed: PlacedSignature[] = tool === "sign" && objects
    ? placedCandidates(objects).filter((item) => signatures.isPlacedSignature(item)).map((item) => ("matrix" in item && "image" in item && !("kind" in item.selector) ? { kind: "image", page, item: item as PageImage } : { kind: "object", page, item: item as PageContentObject }) as PlacedSignature)
    : [];
  const selectedKey = selection && selection.page === page && (selection.kind === "image" || selection.kind === "object") ? placedKey(selection.item) : null;
  const selected = selectedKey ? placed.find((item) => placedKey(item.item) === selectedKey) ?? null : null;
  const selectedBox = selected ? boxOf(selected.item.bounds) : null;
  const shown = drag?.current ?? selectedBox;

  async function finishDrag() {
    const drag = dragRef.current;
    if (!drag || !selected || !transform) return;
    const { box, current } = drag;
    setDrag(null);
    if (Math.abs(box.left - current.left) < 1 && Math.abs(box.top - current.top) < 1 && Math.abs(box.width - current.width) < 1 && Math.abs(box.height - current.height) < 1) return;
    await onApply(selectionMoveOperation(selected as StudioSelection & { kind: "image" | "object" }, userRect(transform, box, cssPerPoint), userRect(transform, current, cssPerPoint)));
  }

  function moveDrag(clientX: number, clientY: number) {
    const drag = dragRef.current;
    if (!drag) return;
    const now = at(clientX, clientY);
    const dx = now.x - drag.x;
    const dy = now.y - drag.y;
    const { box } = drag;
    if (drag.mode === "move") {
      setDrag({ ...drag, current: { ...box, left: box.left + dx, top: box.top + dy } });
      return;
    }
    // A signature keeps its proportions; the opposite corner stays put.
    const h = drag.handle ?? "se";
    const ratio = box.height / Math.max(1, box.width);
    const width = Math.max(16, h.includes("e") ? box.width + dx : box.width - dx);
    const height = width * ratio;
    setDrag({ ...drag, current: { left: h.includes("w") ? box.left + box.width - width : box.left, top: h.includes("n") ? box.top + box.height - height : box.top, width, height } });
  }

  finishRef.current = () => void finishDrag();
  moveRef.current = moveDrag;

  return (
    <div ref={layer} className="pointer-events-none absolute inset-0" data-signature-layer="">
      {/* The box being drawn sits under the field targets, so an empty field can still be clicked to sign in it. */}
      {tool === "signDigital" ? (
        <div
          className="pointer-events-auto absolute inset-0 cursor-crosshair touch-none"
          aria-label="Draw the box where your certificate signature goes"
          onPointerDown={(event) => {
            if (event.button !== 0 || busy) return;
            event.stopPropagation();
            (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
            const start = point(event);
            setDraft({ ox: start.x, oy: start.y, box: { left: start.x, top: start.y, width: 0, height: 0 } });
          }}
          onPointerMove={(event) => {
            if (!draft) return;
            const now = point(event);
            setDraft({ ...draft, box: { left: Math.min(draft.ox, now.x), top: Math.min(draft.oy, now.y), width: Math.abs(now.x - draft.ox), height: Math.abs(now.y - draft.oy) } });
          }}
          onPointerUp={() => {
            if (!draft) return;
            const small = draft.box.width < 12 || draft.box.height < 8;
            const box = small ? { left: draft.box.left, top: draft.box.top, width: 180 * cssPerPoint, height: 60 * cssPerPoint } : draft.box;
            setDraft(null);
            onSignBox(page, userRect(transform, box, cssPerPoint));
          }}
          data-ui="signature-box-draw"
        >
          {draft ? <div className="pointer-events-none absolute border-2 border-dashed border-[var(--border-brand)] bg-[color-mix(in_srgb,var(--brand)_8%,transparent)]" style={draft.box} /> : null}
        </div>
      ) : null}
      {fields.map((field, index) => {
        const box = boxOf(field.box);
        const entry = field.entry;
        if (entry) {
          const { icon: Icon, badge } = STATUS_STYLE[entry.status];
          return (
            <button
              key={`${field.name}:${index}`}
              type="button"
              className="pointer-events-auto absolute rounded-sm outline-none ring-[var(--border-brand)] hover:ring-1 focus-visible:ring-2"
              style={{ left: box.left, top: box.top, width: Math.max(12, box.width), height: Math.max(12, box.height) }}
              aria-label={`Signature${entry.signer ? ` by ${entry.signer}` : ""}: ${STATUS_LABELS[entry.status]}. Validate and show details`}
              onPointerDown={(event) => event.stopPropagation()}
              onClick={() => signatures.showDetails(entry.key)}
              data-ui="signature-field-badge"
              data-status={entry.status}
            >
              <span className={cn("absolute -left-2 -top-2 flex size-5 items-center justify-center rounded-full border shadow-sm", badge)}>
                <Icon size={13} aria-hidden="true" />
              </span>
            </button>
          );
        }
        // An empty signature field: sign here with a certificate (Fill & Sign tools only).
        if (field.signed || (tool !== "sign" && tool !== "signDigital")) return null;
        return (
          <button
            key={`${field.name}:${index}`}
            type="button"
            className="pointer-events-auto absolute flex items-center justify-center rounded-sm border-2 border-dashed border-[var(--border-brand)] bg-[color-mix(in_srgb,var(--brand)_8%,transparent)] font-ui text-[11px] font-semibold text-[var(--text-brand)] outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-brand)]"
            style={{ left: box.left, top: box.top, width: Math.max(24, box.width), height: Math.max(16, box.height) }}
            aria-label={`Empty signature field ${field.name}: sign here with a certificate`}
            disabled={busy}
            onPointerDown={(event) => event.stopPropagation()}
            onClick={() => onSignBox(page, { x: field.box[0], y: field.box[1], width: field.box[2] - field.box[0], height: field.box[3] - field.box[1] }, field.name)}
            data-ui="signature-field-empty"
          >
            <PenLine size={12} aria-hidden="true" className="mr-1" /> Sign here
          </button>
        );
      })}


      {selected ? (
        // A click beside the selected signature only deselects it (the next click places a new one).
        <div className="pointer-events-auto absolute inset-0" onPointerDown={(event) => { event.stopPropagation(); if (!drag) onSelect(null); }} aria-hidden="true" />
      ) : null}
      {placed.map((signature) => {
        const box = boxOf(signature.item.bounds);
        const isSelected = Boolean(selected && placedKey(selected.item) === placedKey(signature.item));
        return (
          <button
            key={placedKey(signature.item)}
            type="button"
            aria-label="Placed signature: drag to move, use the corners to resize, Delete to remove"
            aria-pressed={isSelected}
            className="pointer-events-auto absolute cursor-move outline-none hover:ring-1 hover:ring-[var(--border-brand)] focus-visible:ring-2 focus-visible:ring-[var(--border-brand)]"
            style={{ left: box.left, top: box.top, width: Math.max(8, box.width), height: Math.max(8, box.height), visibility: drag && isSelected ? "hidden" : undefined }}
            onPointerDown={(event) => {
              if (event.button !== 0 || busy) return;
              event.stopPropagation();
              event.preventDefault();
              onSelect(signature as StudioSelection);
              const start = point(event);
              setDrag({ mode: "move", x: start.x, y: start.y, box, current: box });
            }}
            data-ui="placed-signature"
          />
        );
      })}
      {shown && selected ? (
        <div className="pointer-events-none absolute border border-[var(--border-brand)]" style={shown} data-ui="placed-signature-selection">
          {["nw", "ne", "se", "sw"].map((handle) => (
            <span
              key={handle}
              role="presentation"
              className="pointer-events-auto absolute size-3 -translate-x-1/2 -translate-y-1/2 rounded-sm border border-[var(--border-brand)] bg-white"
              style={{ left: handle.includes("w") ? "0%" : "100%", top: handle.includes("n") ? "0%" : "100%", cursor: `${handle}-resize` }}
              onPointerDown={(event) => {
                if (event.button !== 0 || busy || !selectedBox) return;
                event.stopPropagation();
                event.preventDefault();
                const start = point(event);
                setDrag({ mode: "resize", handle, x: start.x, y: start.y, box: selectedBox, current: selectedBox });
              }}
              data-ui={`placed-signature-handle-${handle}`}
            />
          ))}
          {!drag ? (
            <div className="pointer-events-auto absolute left-0 top-full mt-1 flex gap-1 rounded-md border border-[var(--border-default)] bg-[var(--bg-elevated)] p-0.5 shadow-[var(--shadow-md)]">
              <button
                type="button"
                className="rounded px-2 py-0.5 font-ui text-[11px] font-semibold text-[var(--text-danger)] hover:bg-[var(--bg-hover)]"
                onPointerDown={(event) => event.stopPropagation()}
                onClick={() => void onApply(selected.kind === "image" ? { op: "deleteImage", selector: selected.item.selector } : { op: "editObject", selector: selected.item.selector, edit: { kind: "delete" } })}
                data-ui="placed-signature-delete"
              >
                Delete
              </button>
            </div>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}
