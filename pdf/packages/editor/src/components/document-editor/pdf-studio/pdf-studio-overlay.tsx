"use client";

import { createFrameCoalescer, snapshotPointer } from "@/components/document-editor/pdf-studio/pdf-studio-wheel";
import * as React from "react";
import { InlineEditContext } from "./pdf-studio-inline-edit";

import { PremiumSelect } from "@/components/ui/premium-select";
import { boxToCss, cssToUser, paintToCss } from "@/components/document-editor/pdf-studio/pdf-engine-client";
import { isObjectSelection, selectionBounds, selectionMoveOperation, userRect, type CssBox, type StudioSelection } from "@/components/document-editor/pdf-studio/pdf-studio-geometry";
import type { PagePreview } from "@/components/document-editor/pdf-studio/pdf-studio-previews";
import { selects } from "@/components/document-editor/pdf-studio/pdf-studio-selection";
import { SelectionMarks } from "@/components/document-editor/pdf-studio/pdf-studio-selection-marks";
import type { TextRange } from "@/components/document-editor/pdf-studio/pdf-studio-text-range";
import { annotationTargets, caretAt, editableObjectText, markupQuads, paragraphDisplay, paragraphLogical, paragraphReplacement, paragraphStyle, textHint, useCancelDrawing, useRangePress, vectorBox } from "@/components/document-editor/pdf-studio/pdf-studio-overlay-logic";
export { editableObjectText, minimalReplacement, paragraphLogical, paragraphQuads, paragraphStyle } from "@/components/document-editor/pdf-studio/pdf-studio-overlay-logic";
import { snapMove, snapResize, snapTargets, type SnapGuide, type SnapTargets } from "@/components/document-editor/pdf-studio/pdf-studio-snap";
import { MARKUP_TOOLS } from "@/components/document-editor/pdf-studio/pdf-studio-tools";
import type {
  EditorOperation,
  EditorTool,
  ImageData64,
  PageAnnotation,
  PageContentObject,
  PageFormField,
  PageObjects,
  PageTextLayout,
  RgbPaint,
  PageVector,
  Rgb,
  Transform,
} from "@/components/document-editor/pdf-studio/pdf-studio-types";

export type { StudioSelection } from "@/components/document-editor/pdf-studio/pdf-studio-geometry";

export type TextSettings = { font: string; size: number; color: Rgb; align: "left" | "center" | "right"; cssFamily: string; weight: number; italic: boolean };

/** Comment, stamp and signature settings chosen in the properties panel. */
export type MarkupSettings = {
  color: RgbPaint;
  stampLabel: string;
  author: string | null;
  /** The signature to place with the Sign tool (a transparent PNG). */
  signature: { base64: string; width: number; height: number } | null;
};

/** What a right-click on the page landed on. */
export type OverlayContextTarget =
  | { kind: "paragraph"; index: number }
  | { kind: "object"; selection: StudioSelection }
  | { kind: "page" };

export type OverlayContextEvent = { page: number; clientX: number; clientY: number; target: OverlayContextTarget; css: { x: number; y: number } };

/** A command for one page's overlay from outside it (a context menu): open a paragraph, or a text box at a point. */
export type OverlayRequestInput = { page: number } & ({ kind: "editParagraph"; index: number } | { kind: "addText"; at: { x: number; y: number } });
export type OverlayRequest = OverlayRequestInput & { nonce: number };

/** One search match drawn on the page: its glyph boxes in user space. */
export type OverlayFindMatch = { rects: [number, number, number, number][]; current: boolean };

/** One AcroForm widget filled in place. */
function FormWidget({ field, box, busy, onCommit }: { field: PageFormField; box: CssBox; busy: boolean; onCommit: (value: string) => void }) {
  const [value, setValue] = React.useState(field.value ?? "");
  const disabled = busy || field.readOnly || !field.valueEditable;
  const style = { left: box.left, top: box.top, width: Math.max(12, box.width), height: Math.max(12, box.height) };
  const label = field.label || field.name;
  if (field.kind === "CHECKBOX") {
    const checked = (field.value ?? "").toLowerCase() !== "off" && (field.value ?? "") !== "" && (field.value ?? "").toLowerCase() !== "false";
    return (
      <button
        type="button"
        role="checkbox"
        aria-checked={checked}
        aria-label={label}
        disabled={disabled}
        className="absolute flex items-center justify-center rounded-[2px] border border-[var(--border-brand)] bg-[color-mix(in_srgb,var(--brand)_10%,white)] font-ui text-xs font-bold text-[#111]"
        style={style}
        onClick={() => onCommit(checked ? "false" : "true")}
      >
        {checked ? "✓" : ""}
      </button>
    );
  }
  if (field.kind === "SIGNATURE" || field.kind === "RADIO") return null;
  if (field.kind === "DROPDOWN") {
    return (
      <div className="absolute" style={style}>
        <PremiumSelect
          ariaLabel={label}
          density="compact"
          disabled={disabled}
          value={field.value ?? ""}
          options={field.options.map((option) => ({ value: option, label: option }))}
          placeholder="Choose"
          onChange={(next) => onCommit(next)}
          className="size-full"
          triggerClassName="!h-full !min-h-0 bg-[color-mix(in_srgb,var(--brand)_8%,white)] text-[#111]"
        />
      </div>
    );
  }
  return (
    <input
      aria-label={label}
      disabled={disabled}
      value={value}
      className="absolute rounded-[2px] border border-[var(--border-brand)] bg-[color-mix(in_srgb,var(--brand)_8%,white)] px-1 font-ui text-[#111] outline-none focus:ring-2 focus:ring-[var(--border-brand)]"
      style={{ ...style, fontSize: Math.max(9, Math.min(16, box.height * 0.6)) }}
      onChange={(event) => setValue(event.target.value)}
      onBlur={() => {
        if (value !== (field.value ?? "")) onCommit(value);
      }}
      onKeyDown={(event) => {
        if (event.key === "Enter" && !event.nativeEvent.isComposing) (event.target as HTMLInputElement).blur();
      }}
    />
  );
}

/** A short name for a content object (the selection target's label). */
export function contentObjectLabel(object: PageContentObject): string {
  const where = object.traits.includes("inForm") ? " in a form" : "";
  switch (object.selector.kind) {
    case "inlineImage":
      return `Inline image${where}`;
    case "image":
      return `Image${where}`;
    case "shading":
      return `Gradient${where}`;
    case "text": {
      const kind = object.traits.includes("type3") ? "Type 3 text" : object.text === undefined ? "Text drawing" : "Text";
      const shown = object.text ? ` “${object.text.length > 32 ? `${object.text.slice(0, 32)}…` : object.text}”` : "";
      return `${kind}${shown}${where}`;
    }
    case "group":
      return object.layer ? `Layer “${object.layer}”${where}` : `Group${where}`;
    default:
      return object.traits.includes("pattern") ? `Pattern shape${where}` : `Shape${where}`;
  }
}

type Drag = { mode: "move" | "resize"; handle?: string; startX: number; startY: number; box: CssBox; current: CssBox; targets: SnapTargets; guides: SnapGuide[] };

/**
 * IME-safe text entry: Enter and Escape during a composition belong to the
 * input method, and a blur in the middle of one waits for the composition to
 * end, so half-composed text is never committed (QF-2611).
 */
function useComposition(commit: (value: string) => void) {
  const composing = React.useRef(false);
  const blurred = React.useRef(false);
  return {
    isComposing: (event: React.KeyboardEvent) => composing.current || event.nativeEvent.isComposing || event.key === "Process",
    handlers: {
      onCompositionStart: (event: React.CompositionEvent<HTMLTextAreaElement>) => {
        composing.current = true;
        event.currentTarget.dataset.pdfInlineEdit = "composing";
      },
      onCompositionEnd: (event: React.CompositionEvent<HTMLTextAreaElement>) => {
        composing.current = false;
        event.currentTarget.dataset.pdfInlineEdit = "";
        if (blurred.current) {
          blurred.current = false;
          commit(event.currentTarget.value);
        }
      },
      onBlur: (event: React.FocusEvent<HTMLTextAreaElement>) => {
        if (composing.current) {
          blurred.current = true;
          return;
        }
        commit(event.currentTarget.value);
      },
    },
  };
}

export function PdfStudioOverlay({
  page,
  tool,
  shape,
  transform,
  cssPerPoint,
  pageCss,
  layout,
  objects,
  selection,
  onSelect,
  textSettings,
  libraryCssFamily,
  pendingText,
  onApply,
  onRequestImage,
  onNeedTransform,
  onRequestLink,
  onRequestNote,
  onContextMenu,
  request,
  onRequestDone,
  nudge,
  findMatches,
  markup,
  busy,
  annotations = null,
  textRange = null,
  onTextRange,
  onMarquee,
}: {
  page: number;
  tool: EditorTool;
  shape: "rectangle" | "ellipse" | "line";
  transform: Transform | null;
  cssPerPoint: number;
  /** The page's size on screen (CSS px). */
  pageCss: { width: number; height: number };
  layout: PageTextLayout | null;
  objects: PageObjects | null;
  selection: StudioSelection | null;
  /** `toggle` (Shift, Ctrl or Cmd + click): add the object to the selection or take it out (QF-9044). */
  onSelect: (selection: StudioSelection | null, options?: { toggle?: boolean }) => void;
  textSettings: TextSettings;
  /** The CSS family that previews a page font resource while it is edited. */
  libraryCssFamily: (resource: string) => string | null;
  pendingText: string | null;
  /** `hint`: what the page should show until its raster has the edit (QF-9040). */
  onApply: (operation: EditorOperation, hint?: PagePreview[]) => Promise<boolean>;
  onRequestImage: () => Promise<(ImageData64 & { width: number; height: number }) | null>;
  /** The page's geometry when it has not arrived yet (QF-4403). */
  onNeedTransform: (page: number) => Promise<Transform | null>;
  onRequestLink: () => Promise<{ url?: string; targetPage?: number } | null>;
  onRequestNote: () => Promise<string | null>;
  onContextMenu: (event: OverlayContextEvent) => void;
  request: OverlayRequest | null;
  /** Called once this page has taken `request`, so a remounted page never takes it again. */
  onRequestDone: (nonce: number) => void;
  /** Arrow-key nudge not yet applied (CSS px), shown on the selected object. */
  nudge: { dx: number; dy: number } | null;
  findMatches: OverlayFindMatch[];
  markup: MarkupSettings;
  busy: boolean;
  /** QF-9043: the page's annotations, selectable as objects with Edit Object (null: not read yet). */
  annotations?: PageAnnotation[] | null;
  /** QF-9045: the part of the page's text selected with Edit Text. */
  textRange?: TextRange | null;
  onTextRange?: (range: TextRange | null) => void;
  /** QF-9044: a marquee dragged on the empty page with Edit Object (user space); `toggle` adds to the selection. */
  onMarquee?: (page: number, box: [number, number, number, number], toggle: boolean) => void;
}) {
  const host = React.useRef<HTMLDivElement>(null);
  const [draft, setDraft] = React.useState<CssBox | null>(null);
  // An inline editor belongs to the tool and text layout it was opened on;
  // switching tools or repainting the page closes it.
  // `grow`: a clicked (not drawn) box has no height the user chose, so its
  // text may continue below it.
  const [newTextState, setNewText] = React.useState<{ box: CssBox; value: string; tool: EditorTool; grow?: boolean } | null>(null);
  const [editingState, setEditing] = React.useState<{ index: number; value: string; original: string; layout: PageTextLayout; caret?: number } | null>(null);
  // QF-5213: one text object (a logo line, a subset-font run) typed over in place.
  const [objectTextState, setObjectText] = React.useState<{ object: PageContentObject; value: string; objects: PageObjects | null } | null>(null);
  // The pointer is captured by the page while an object is dragged, so the browser's dblclick lands on the page, not
  // the object: a second press on the same object soon after the first is the double-click.
  const lastPress = React.useRef<{ key: string; at: number } | null>(null);
  const [ink, setInk] = React.useState<[number, number][][]>([]);
  const inking = React.useRef(false);
  const [drag, setDrag] = React.useState<Drag | null>(null);
  const [handled, setHandled] = React.useState(0);
  // QF-9044: a marquee being dragged on the empty page (CSS box from its start point).
  const [marquee, setMarquee] = React.useState<{ x: number; y: number; current: CssBox; toggle: boolean } | null>(null);
  const newText = newTextState && newTextState.tool === tool ? newTextState : null;
  const editing = editingState && editingState.layout === layout && tool === "editText" ? editingState : null;
  const objectText = objectTextState && objectTextState.objects === objects && tool === "editObject" ? objectTextState : null;

  // A context-menu command for this page opens its editor (state follows the prop).
  if (request && request.page === page && request.nonce !== handled) {
    setHandled(request.nonce);
    if (request.kind === "editParagraph" && layout && layout.paragraphs[request.index]) {
      const display = paragraphDisplay(layout, request.index);
      setEditing({ index: request.index, value: display, original: display, layout, caret: display.length });
    } else if (request.kind === "addText") {
      setNewText({ box: { left: request.at.x, top: request.at.y, width: 240 * (cssPerPoint / 1.333), height: textSettings.size * cssPerPoint * 2.4 }, value: pendingText ?? "", tool: "addText", grow: true });
    }
  }

  React.useEffect(() => {
    if (request && request.page === page) onRequestDone(request.nonce);
  }, [request, page, onRequestDone]);

  // QF-9043: Escape cancels a drawing in progress (a box, ink strokes, a marquee) before the editor's own Escape.
  useCancelDrawing(Boolean(draft || marquee || ink.length), () => {
    inking.current = false;
    setDraft(null);
    setMarquee(null);
    setInk([]);
  });
  // Escape cancels a move or resize in progress.
  React.useEffect(() => {
    if (!drag) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") setDrag(null);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [drag]);

  /** The pointer position relative to the page overlay (the `data-tool` element). */
  const moveRef = React.useRef<(event: React.PointerEvent) => void>(() => undefined);
  moveRef.current = movePointer;
  const moveFrame = React.useMemo(() => createFrameCoalescer<React.PointerEvent>((event) => moveRef.current(event)), []);
  React.useEffect(() => () => moveFrame.cancel(), [moveFrame]);
  const point = (event: React.PointerEvent | React.MouseEvent) => {
    const overlay = (event.currentTarget as HTMLElement).closest("[data-tool]") as HTMLElement;
    const rect = overlay.getBoundingClientRect();
    return { x: event.clientX - rect.left, y: event.clientY - rect.top };
  };
  // QF-9045: a drag across characters (or Shift+click) selects part of the text.
  const rangePress = useRangePress({ page, cssPerPoint, busy, textRange, onTextRange, point });
  const capture = (event: React.PointerEvent) => {
    ((event.currentTarget as HTMLElement).closest("[data-tool]") as HTMLElement | null)?.setPointerCapture?.(event.pointerId);
  };

  const creating =
    tool === "addText" || tool === "image" || tool === "shape" || tool === "link" || tool === "redact" || tool === "whiteout" ||
    MARKUP_TOOLS.has(tool) || tool === "note" || tool === "stamp" || tool === "sign";

  async function commitInk() {
    const strokes = ink.filter((stroke) => stroke.length > 1);
    setInk([]);
    if (!strokes.length || !transform) return;
    const user = strokes.map((stroke) => stroke.map(([x, y]) => cssToUser(transform, x, y, cssPerPoint).map((v) => Math.round(v * 100) / 100) as [number, number]));
    const xs = user.flat().map((p) => p[0]);
    const ys = user.flat().map((p) => p[1]);
    const rect = { x: Math.min(...xs), y: Math.min(...ys), width: Math.max(1, Math.max(...xs) - Math.min(...xs)), height: Math.max(1, Math.max(...ys) - Math.min(...ys)) };
    await onApply({ op: "addAnnotation", page, kind: "ink", rect, ink: user, color: markup.color, author: markup.author });
  }

  async function finishCreate(box: CssBox) {
    // QF-4403: a page whose geometry has not arrived yet (it just scrolled into view) waits for it, instead of the
    // click doing nothing at all.
    const matrix = transform ?? (await onNeedTransform(page));
    if (!matrix) return;
    const small = box.width < 6 && box.height < 6;
    if (tool === "addText") {
      const sized = small ? { ...box, width: 240 * (cssPerPoint / 1.333), height: textSettings.size * cssPerPoint * 2.4 } : box;
      setNewText({ box: sized, value: pendingText ?? "", tool, grow: small });
      return;
    }
    if (tool === "image") {
      const image = await onRequestImage();
      if (!image) return;
      let target = box;
      if (small) {
        const width = Math.min(220, image.width) * cssPerPoint * 0.75;
        target = { left: box.left, top: box.top, width, height: (width * image.height) / Math.max(1, image.width) };
      }
      await onApply({ op: "addImage", page, rect: userRect(matrix, target, cssPerPoint), image: { mimeType: image.mimeType, base64: image.base64 } });
      return;
    }
    if (tool === "note") {
      const contents = await onRequestNote();
      if (!contents) return;
      const at = userRect(matrix, { left: box.left, top: box.top, width: 0, height: 0 }, cssPerPoint);
      await onApply({ op: "addAnnotation", page, kind: "note", rect: { x: at.x, y: at.y - 24, width: 24, height: 24 }, contents, color: markup.color, author: markup.author });
      return;
    }
    if (tool === "stamp") {
      const sized = small ? { left: box.left, top: box.top, width: 150 * (cssPerPoint / 1.333), height: 44 * (cssPerPoint / 1.333) } : box;
      await onApply({ op: "addAnnotation", page, kind: "stamp", rect: userRect(matrix, sized, cssPerPoint), label: markup.stampLabel, color: markup.color, author: markup.author });
      return;
    }
    if (tool === "sign") {
      const signature = markup.signature;
      if (!signature) return;
      let target = box;
      if (small) {
        const width = 160 * (cssPerPoint / 1.333);
        target = { left: box.left, top: box.top, width, height: (width * signature.height) / Math.max(1, signature.width) };
      }
      await onApply({ op: "addImage", page, rect: userRect(matrix, target, cssPerPoint), image: { mimeType: "image/png", base64: signature.base64 } });
      return;
    }
    if (small) return;
    const rect = userRect(matrix, box, cssPerPoint);
    if (MARKUP_TOOLS.has(tool)) {
      const quads = markupQuads(layout, [rect.x, rect.y, rect.x + rect.width, rect.y + rect.height]);
      const kind = tool as "highlight" | "underline" | "strikeout";
      const used = quads.length ? quads : [[rect.x, rect.y, rect.x + rect.width, rect.y + rect.height] as [number, number, number, number]];
      const xs = used.flatMap((q) => [q[0], q[2]]);
      const ys = used.flatMap((q) => [q[1], q[3]]);
      const bounds = { x: Math.min(...xs), y: Math.min(...ys), width: Math.max(...xs) - Math.min(...xs), height: Math.max(...ys) - Math.min(...ys) };
      await onApply({ op: "addAnnotation", page, kind, rect: bounds, quads: used, color: markup.color, author: markup.author });
      return;
    }
    if (tool === "shape") {
      if (shape === "line") {
        const from = cssToUser(matrix, box.left, box.top + box.height, cssPerPoint);
        const to = cssToUser(matrix, box.left + box.width, box.top, cssPerPoint);
        await onApply({ op: "addLine", page, from: [from[0], from[1]], to: [to[0], to[1]], color: textSettings.color, lineWidth: 1.5 });
      } else {
        await onApply({ op: "addShape", page, shape, rect, stroke: textSettings.color, fill: null, lineWidth: 1.5 });
      }
    } else if (tool === "link") {
      const target = await onRequestLink();
      if (target) await onApply({ op: "addLink", page, rect, url: target.url ?? null, targetPage: target.targetPage ?? null });
    } else if (tool === "redact") {
      await onApply({ op: "redact", page, rect, fill: { r: 0, g: 0, b: 0 } });
    } else if (tool === "whiteout") {
      await onApply({ op: "addWhiteout", page, rect, color: { r: 1, g: 1, b: 1 } });
    }
  }

  async function commitNewText(typed: string) {
    if (!newText || !transform) return false;
    const value = typed.replace(/\r/g, "");
    const opened = newText;
    setNewText(null);
    if (!value.trim()) return true;
    const applied = await onApply({
      op: "addText",
      page,
      rect: userRect(transform, newText.box, cssPerPoint),
      text: value,
      font: textSettings.font,
      size: textSettings.size,
      color: textSettings.color,
      align: textSettings.align,
      lineHeight: 1.2,
      ...(newText.grow ? { overflow: "continue" as const } : {}),
    });
    // Not applied: the typed text stays in its box (QF-2576).
    if (!applied) setNewText({ ...opened, value });
    return applied;
  }

  async function commitParagraph(typed: string) {
    if (!editing) return false;
    const { index, original, layout } = editing;
    const value = typed;
    setEditing(null);
    // Use the same map the person typed into. The engine validates its expected text.
    const change = paragraphReplacement(layout, index, value);
    if (!change) return true;
    const paragraph = layout.paragraphs[index];
    const style = paragraphStyle(layout, index);
    const font = layout.fonts.find((candidate) => candidate.resource === style.resource);
    const applied = await onApply(
      {
      op: "replaceText",
      page,
      start: paragraph.range[0] + change.start,
      end: paragraph.range[0] + change.end,
      expected: change.expected,
      text: change.text,
      fallbackFont: font?.libraryMatch?.font ?? null,
      },
      textHint(host.current, transform, pageCss.width, cssPerPoint, paragraph.bbox, value.replace(/\r/g, ""), libraryCssFamily(style.resource), style.size),
    );
    // Not applied (the user cancelled an overflow, or the engine refused):
    // the paragraph editor opens again with what they typed (QF-2576).
    if (!applied) setEditing({ index, value, original, layout });
    return applied;
  }

  async function commitObjectText(typed: string) {
    if (!objectText) return false;
    const { object } = objectText;
    const value = typed.replace(/[\r\n]+/g, " ");
    setObjectText(null);
    if (value === object.text) return true;
    const applied = await onApply({
      op: "editObjectText",
      selector: object.selector,
      text: value,
      expected: object.text ?? null,
      fallbackFont: object.font?.libraryMatch?.font ?? null,
    });
    // Not applied: the typed text stays in its box (QF-2576).
    if (!applied) setObjectText({ object, value, objects });
    return applied;
  }

  const trackInlineEdit = React.useContext(InlineEditContext);
  const paragraphIme = useComposition((value) => trackInlineEdit(() => commitParagraph(value)));
  const objectTextIme = useComposition((value) => trackInlineEdit(() => commitObjectText(value)));
  const newTextIme = useComposition((value) => trackInlineEdit(() => commitNewText(value)));

  function onPointerDown(event: React.PointerEvent) {
    // QF-9043: drawing never waits for an edit or undo in flight (the engine applies edits in order); selection does.
    if ((busy && !creating && tool !== "ink") || event.button !== 0) return;
    if (tool === "ink") {
      inking.current = true;
      capture(event);
      const start = point(event);
      setInk((current) => [...current, [[start.x, start.y]]]);
      event.preventDefault();
      return;
    }
    if (creating && !newText) {
      const start = point(event);
      capture(event);
      setDraft({ left: start.x, top: start.y, width: 0, height: 0 });
      event.preventDefault();
    } else if (tool === "editObject" && event.target === event.currentTarget) {
      // QF-9044: a drag on the empty page is a marquee; a plain click clears the selection.
      const start = point(event);
      capture(event);
      setMarquee({ x: start.x, y: start.y, current: { left: start.x, top: start.y, width: 0, height: 0 }, toggle: event.shiftKey || event.ctrlKey || event.metaKey });
    }
  }

  // QF-9403: a drag, a resize, a marquee or ink handles the last pointer position of each frame, not every event
  // (a fast mouse sends many per frame, each one re-rendered the page's overlay).
  function onPointerMove(event: React.PointerEvent) {
    moveFrame.push(snapshotPointer(event));
  }

  function movePointer(event: React.PointerEvent) {
    if (marquee) {
      const now = point(event);
      setMarquee({ ...marquee, current: { left: Math.min(marquee.x, now.x), top: Math.min(marquee.y, now.y), width: Math.abs(now.x - marquee.x), height: Math.abs(now.y - marquee.y) } });
      return;
    }
    if (inking.current) {
      const now = point(event);
      setInk((current) => [...current.slice(0, -1), [...(current[current.length - 1] ?? []), [now.x, now.y]]]);
      return;
    }
    if (draft) {
      const now = point(event);
      setDraft((current) => {
        if (!current) return current;
        const originX = (current as CssBox & { ox?: number }).ox ?? current.left;
        const originY = (current as CssBox & { oy?: number }).oy ?? current.top;
        return { left: Math.min(originX, now.x), top: Math.min(originY, now.y), width: Math.abs(now.x - originX), height: Math.abs(now.y - originY), ox: originX, oy: originY } as CssBox;
      });
    } else if (drag) {
      const now = point(event);
      const dx = now.x - drag.startX;
      const dy = now.y - drag.startY;
      const box = drag.box;
      // Alt places freely, without snapping (as in desktop editors).
      const snap = !event.altKey;
      if (drag.mode === "move") {
        const moved = { ...box, left: box.left + dx, top: box.top + dy };
        const snapped = snap ? snapMove(moved, drag.targets) : { box: moved, guides: [] };
        setDrag({ ...drag, current: snapped.box, guides: snapped.guides });
        return;
      }
      const h = drag.handle ?? "se";
      let { left, top, width, height } = box;
      if (h.includes("e")) width = Math.max(8, box.width + dx);
      if (h.includes("s")) height = Math.max(8, box.height + dy);
      if (h.includes("w")) {
        width = Math.max(8, box.width - dx);
        left = box.left + box.width - width;
      }
      if (h.includes("n")) {
        height = Math.max(8, box.height - dy);
        top = box.top + box.height - height;
      }
      const keepRatio = event.shiftKey && h.length === 2;
      let next = { left, top, width, height };
      let guides: SnapGuide[] = [];
      if (snap && !keepRatio) ({ box: next, guides } = snapResize(next, h, drag.targets));
      if (keepRatio) {
        const ratio = box.width / Math.max(1, box.height);
        next = { ...next, height: next.width / ratio, top: h.includes("n") ? box.top + box.height - next.width / ratio : next.top };
      }
      setDrag({ ...drag, current: next, guides });
    }
  }

  async function onPointerUp() {
    moveFrame.flush(); // the release reads the last position the pointer reached
    if (marquee) {
      const box = marquee.current;
      setMarquee(null);
      if (box.width < 4 && box.height < 4) {
        if (!marquee.toggle) onSelect(null);
        return;
      }
      const matrix = transform ?? (await onNeedTransform(page));
      if (!matrix) return;
      const rect = userRect(matrix, box, cssPerPoint);
      onMarquee?.(page, [rect.x, rect.y, rect.x + rect.width, rect.y + rect.height], marquee.toggle);
      return;
    }
    if (inking.current) {
      inking.current = false;
      return;
    }
    if (draft) {
      const box = { left: draft.left, top: draft.top, width: draft.width, height: draft.height };
      setDraft(null);
      await finishCreate(box);
    } else if (drag && transform && isObjectSelection(selection)) {
      const { box, current } = drag;
      setDrag(null);
      if (Math.abs(box.left - current.left) < 1 && Math.abs(box.top - current.top) < 1 && Math.abs(box.width - current.width) < 1 && Math.abs(box.height - current.height) < 1) return;
      await onApply(selectionMoveOperation(selection, userRect(transform, box, cssPerPoint), userRect(transform, current, cssPerPoint)));
    }
  }

  const boxOf = (box: [number, number, number, number]) => (transform ? boxToCss(transform, box, cssPerPoint) : null);
  const selected = selection && selection.page === page ? selection : null;
  const selectedBox = isObjectSelection(selected) ? boxOf(selectionBounds(selected)) : null;
  const nudged = selectedBox && nudge ? { ...selectedBox, left: selectedBox.left + nudge.dx, top: selectedBox.top + nudge.dy } : selectedBox;
  const shownBox = drag?.current ?? nudged;
  const cursor = tool === "hand" ? "grab" : creating || tool === "ink" ? "crosshair" : tool === "editText" ? "text" : "default";
  const markupDraft = MARKUP_TOOLS.has(tool);

  const targets =
    tool === "editObject" && objects && transform
      ? [
          ...objects.images.map((image, index) => ({ key: `i${index}`, box: boxOf(image.bounds), select: { kind: "image" as const, page, item: image } as StudioSelection, label: `Image ${index + 1}`, parts: null, object: null })),
          ...objects.vectors.map((vector, index) => ({ key: `v${index}`, box: boxOf(vectorBox(vector)), select: { kind: "vector" as const, page, item: vector } as StudioSelection, label: `Shape ${index + 1}`, parts: null, object: null })),
          ...(objects.objects ?? []).map((object, index) => ({
            key: `o${index}`,
            box: boxOf(object.bounds),
            select: { kind: "object" as const, page, item: object } as StudioSelection,
            label: `${contentObjectLabel(object)} ${index + 1}`,
            // QF-5211: hit by what is drawn (glyphs, subpaths, members), not the empty space of its bounds.
            parts: object.parts && object.parts.length > 1 ? object.parts : null,
            object,
          })),
        ]
          // Larger targets first, so a small object drawn over a large one
          // (a logo on a background panel) stays reachable on top.
          .sort((a, b) => (b.box ? b.box.width * b.box.height : 0) - (a.box ? a.box.width * a.box.height : 0))
          // QF-9043: annotations lie over the page content, so they are reached first.
          .concat(annotationTargets(annotations, page, boxOf))
      : [];

  /** Page edges and centres plus the other objects' edges and centres. */
  function targetsExcept(key: string) {
    return snapTargets(pageCss, targets.filter((target) => target.key !== key && target.box).map((target) => target.box as CssBox));
  }

  function context(event: React.MouseEvent, target: OverlayContextTarget) {
    event.preventDefault();
    event.stopPropagation();
    if (busy) return;
    onContextMenu({ page, clientX: event.clientX, clientY: event.clientY, target, css: point(event) });
  }

  return (
    <div
      ref={host}
      className="absolute inset-0 select-none"
      // QF-4400: a finger draws with a drawing tool; with the Hand tool the canvas moves the pages itself.
      style={{ cursor, touchAction: creating || tool === "ink" ? "none" : undefined }}
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={() => void onPointerUp()}
      onContextMenu={(event) => context(event, { kind: "page" })}
      data-tool={tool}
    >
      {findMatches.flatMap((match, matchIndex) =>
        match.rects.map((rect, rectIndex) => {
          const box = boxOf(rect);
          if (!box) return null;
          return (
            <span
              key={`${matchIndex}:${rectIndex}`}
              aria-hidden="true"
              data-find-current={match.current ? "" : undefined}
              className={`pointer-events-none absolute rounded-[1px] mix-blend-multiply ${match.current ? "bg-[color-mix(in_srgb,var(--pdf-highlight-orange)_70%,transparent)] outline outline-2 outline-[var(--pdf-highlight-orange)]" : "bg-[color-mix(in_srgb,var(--pdf-highlight-yellow)_60%,transparent)]"}`}
              style={{ left: box.left - 1, top: box.top - 1, width: box.width + 2, height: box.height + 2 }}
            />
          );
        }),
      )}
      {tool === "editText" && layout && transform
        ? layout.paragraphs.map((paragraph, index) => {
            const box = boxOf(paragraph.bbox);
            if (!box || editing?.index === index) return null;
            const isSelected = selected?.kind === "paragraph" && selected.index === index;
            return (
              <button
                key={index}
                type="button"
                aria-label={`Edit text: ${paragraphLogical(layout, index).slice(0, 60)}`}
                aria-pressed={isSelected}
                className={`absolute rounded-[2px] outline-none ring-[var(--border-brand)] hover:bg-[color-mix(in_srgb,var(--brand)_8%,transparent)] hover:ring-1 focus-visible:ring-2 ${isSelected ? "ring-1 ring-dashed" : ""}`}
                style={{ left: box.left - 2, top: box.top - 2, width: box.width + 4, height: box.height + 4 }}
                disabled={busy}
                onContextMenu={(event) => {
                  onSelect({ kind: "paragraph", page, index });
                  context(event, { kind: "paragraph", index });
                }}
                {...rangePress.handlers(layout, transform)}
                onClick={(event) => {
                  if (rangePress.click(event, layout, transform, paragraph.range[0])) return;
                  onSelect({ kind: "paragraph", page, index });
                  const display = paragraphDisplay(layout, index);
                  const at = point(event);
                  const caret = transform ? caretAt(layout, index, cssToUser(transform, at.x, at.y, cssPerPoint)) : display.length;
                  setEditing({ index, value: display, original: display, layout, caret: Math.min(display.length, caret) });
                }}
              />
            );
          })
        : null}
      <SelectionMarks textRange={tool === "editText" && textRange?.page === page ? textRange : null} layout={layout} marquee={marquee?.current ?? null} multi={tool === "editObject" && selected?.kind === "multi" && !drag ? selected : null} boxOf={boxOf} />
      {tool === "editText" && layout && !layout.editable ? (
        <span className="absolute left-2 top-2 rounded bg-[var(--status-warning-bg)] px-2 py-1 font-ui text-[11px] text-[var(--text-warning)]">
          Some fonts on this page do not map to exact text, so edits are made one line at a time, in the text that draws the line.
        </span>
      ) : null}
      {editing && layout && transform
        ? (() => {
            const paragraph = layout.paragraphs[editing.index];
            const box = boxOf(paragraph.bbox)!;
            const style = paragraphStyle(layout, editing.index);
            const family = libraryCssFamily(style.resource);
            const rows = Math.max(1, editing.value.split("\n").length);
            const pitch = rows > 1 ? box.height / rows : style.size * cssPerPoint * 1.18;
            return (
              <textarea
                autoFocus
                aria-label="Edit paragraph text"
                data-pdf-inline-edit=""
                className="absolute z-10 resize-none overflow-hidden whitespace-pre border-0 bg-white p-0 text-[#111] caret-[var(--brand)] shadow-[0_0_0_2px_var(--border-brand)] outline-none"
                style={{
                  left: box.left,
                  top: box.top,
                  width: Math.max(box.width + style.size * cssPerPoint * 2, 80),
                  height: Math.max(box.height, pitch) + 2,
                  fontSize: style.size * cssPerPoint,
                  lineHeight: `${pitch}px`,
                  fontFamily: family ? `"${family}", serif` : "serif",
                }}
                value={editing.value}
                onFocus={(event) => {
                  const caret = editing.caret ?? editing.value.length;
                  event.currentTarget.setSelectionRange(caret, caret);
                }}
                onChange={(event) => setEditing({ ...editing, value: event.target.value, caret: undefined })}
                onKeyDown={(event) => {
                  if (paragraphIme.isComposing(event)) return;
                  if (event.key === "Escape") {
                    event.stopPropagation();
                    setEditing(null);
                  }
                  if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) (event.target as HTMLTextAreaElement).blur();
                }}
                {...paragraphIme.handlers}
              />
            );
          })()
        : null}
      {targets.map(({ key, box, select, label, parts, object }) =>
        box && !(objectText && object && objectText.object === object) ? (
          <button
            key={key}
            type="button"
            aria-label={`Select ${label}`}
            data-object-kind={object?.selector.kind}
            className={`absolute outline-none ring-[var(--border-brand)] focus-visible:ring-2 ${parts ? "pointer-events-none" : "hover:ring-1"}`}
            style={{ left: box.left, top: box.top, width: Math.max(4, box.width), height: Math.max(4, box.height) }}
            onContextMenu={(event) => {
              onSelect(select);
              context(event, { kind: "object", selection: select });
            }}
            onDoubleClick={(event) => {
              // QF-5213: a text object's own text is typed over in place.
              if (!object || !editableObjectText(object) || busy) return;
              event.stopPropagation();
              setDrag(null);
              setObjectText({ object, value: object.text ?? "", objects });
            }}
            onPointerDown={(event) => {
              if (event.button !== 0) return;
              event.stopPropagation();
              if (busy) return;
              const now = event.timeStamp;
              // A Shift, Ctrl or Cmd press adds or removes the object (QF-9044): never half of a double-click.
              const modified = event.shiftKey || event.ctrlKey || event.metaKey;
              const again = !modified && lastPress.current && lastPress.current.key === key && now - lastPress.current.at < 450;
              lastPress.current = again ? null : { key, at: now };
              if (again && object && editableObjectText(object)) {
                // QF-5213: a double-click types over a text object in place. The press must not move the focus
                // (its target is replaced by the editor), or the new editor closes as soon as it opens.
                event.preventDefault();
                setDrag(null);
                setObjectText({ object, value: object.text ?? "", objects });
                return;
              }
              // QF-9044: Shift, Ctrl or Cmd + click adds the object to the selection or takes it out.
              if (event.shiftKey || event.ctrlKey || event.metaKey) {
                onSelect(select, { toggle: true });
                return;
              }
              // A press on a member of a multi-selection moves the whole selection.
              const inMulti = selection?.kind === "multi" && select.kind !== "paragraph" && select.kind !== "multi" && selects(selection, select);
              if (!inMulti) onSelect(select);
              if (select.kind === "annotation" && select.item.locked) return;
              const start = point(event);
              capture(event);
              const moving = inMulti && selectedBox ? selectedBox : box;
              setDrag({ mode: "move", startX: start.x, startY: start.y, box: moving, current: moving, targets: targetsExcept(key), guides: [] });
            }}
          >
            {parts
              ? parts.map((part, index) => {
                  const partBox = boxOf(part);
                  if (!partBox) return null;
                  return (
                    <span
                      key={index}
                      aria-hidden="true"
                      data-object-part=""
                      className="pointer-events-auto absolute hover:bg-[color-mix(in_srgb,var(--brand)_10%,transparent)]"
                      style={{ left: partBox.left - box.left, top: partBox.top - box.top, width: Math.max(3, partBox.width), height: Math.max(3, partBox.height) }}
                    />
                  );
                })
              : null}
          </button>
        ) : null,
      )}
      {objectText && transform
        ? (() => {
            const box = boxOf(objectText.object.bounds)!;
            const size = Math.max(6, (objectText.object.font?.size ?? 12) * cssPerPoint);
            const fill = objectText.object.fill;
            return (
              <textarea
                autoFocus
                rows={1}
                aria-label="Edit text object"
                data-pdf-inline-edit=""
                data-testid="object-text-editor"
                className="absolute z-10 resize-none overflow-hidden whitespace-pre border-0 bg-white p-0 caret-[var(--brand)] shadow-[0_0_0_2px_var(--border-brand)] outline-none"
                style={{
                  left: box.left,
                  top: box.top,
                  width: Math.max(box.width + size * 2, 80),
                  height: Math.max(box.height, size * 1.25) + 2,
                  fontSize: size,
                  lineHeight: `${Math.max(box.height, size * 1.2)}px`,
                  fontWeight: objectText.object.font?.bold ? 700 : 400,
                  fontStyle: objectText.object.font?.italic ? "italic" : "normal",
                  color: fill ? paintToCss({ r: fill[0], g: fill[1], b: fill[2] }) : "#111",
                }}
                value={objectText.value}
                onPointerDown={(event) => event.stopPropagation()}
                onFocus={(event) => event.currentTarget.select()}
                onChange={(event) => setObjectText({ ...objectText, value: event.target.value.replace(/[\r\n]+/g, " ") })}
                onKeyDown={(event) => {
                  if (objectTextIme.isComposing(event)) return;
                  if (event.key === "Escape") {
                    event.stopPropagation();
                    setObjectText(null);
                  }
                  if (event.key === "Enter") {
                    event.preventDefault();
                    (event.target as HTMLTextAreaElement).blur();
                  }
                }}
                {...objectTextIme.handlers}
              />
            );
          })()
        : null}
      {shownBox && tool === "editObject" ? (
        <div className="pointer-events-none absolute border border-[var(--border-brand)] bg-[color-mix(in_srgb,var(--brand)_6%,transparent)]" style={shownBox} data-testid="object-selection">
          {["nw", "n", "ne", "e", "se", "s", "sw", "w"].map((handle) => {
            const x = handle.includes("w") ? 0 : handle.includes("e") ? 100 : 50;
            const y = handle.includes("n") ? 0 : handle.includes("s") ? 100 : 50;
            return (
              <span
                key={handle}
                role="presentation"
                className="pointer-events-auto absolute size-2.5 -translate-x-1/2 -translate-y-1/2 rounded-[2px] border border-[var(--border-brand)] bg-white"
                style={{ left: `${x}%`, top: `${y}%`, cursor: `${handle}-resize` }}
                onPointerDown={(event) => {
                  if (event.button !== 0) return;
                  event.stopPropagation();
                  if (busy || !selectedBox) return;
                  const start = point(event);
                  capture(event);
                  const own = targets.find((target) => target.select.kind !== "paragraph" && target.select.kind !== "multi" && selected && selected.kind !== "paragraph" && selected.kind !== "multi" && target.select.item === selected.item);
                  setDrag({ mode: "resize", handle, startX: start.x, startY: start.y, box: selectedBox, current: selectedBox, targets: targetsExcept(own?.key ?? ""), guides: [] });
                }}
              />
            );
          })}
          {drag ? (
            <span className="absolute left-0 top-full mt-1 whitespace-nowrap rounded bg-[var(--text-primary)] px-1.5 py-0.5 font-ui text-[10px] font-semibold tabular-nums text-[var(--bg-page)]">
              {Math.round(drag.current.width / cssPerPoint)} × {Math.round(drag.current.height / cssPerPoint)} pt
            </span>
          ) : null}
        </div>
      ) : null}
      {drag?.guides.map((guide, index) => (
        <span
          key={index}
          aria-hidden="true"
          data-testid="snap-guide"
          className="pointer-events-none absolute bg-[var(--brand)]"
          style={guide.axis === "x" ? { left: guide.at - 0.5, top: 0, width: 1, height: pageCss.height } : { top: guide.at - 0.5, left: 0, height: 1, width: pageCss.width }}
        />
      ))}
      {draft ? (
        <div
          className={`pointer-events-none absolute border ${tool === "redact" ? "border-[var(--text-danger)] bg-[color-mix(in_srgb,var(--text-danger)_15%,transparent)]" : "border-dashed border-[var(--border-brand)] bg-[color-mix(in_srgb,var(--brand)_6%,transparent)]"}`}
          style={markupDraft ? { ...draft, background: `color-mix(in srgb, ${paintToCss(markup.color)} 30%, transparent)` } : draft}
        />
      ) : null}
      {tool === "ink" ? (
        <svg className="pointer-events-none absolute inset-0 size-full" aria-hidden="true">
          {ink.map((stroke, index) => (
            <polyline key={index} points={stroke.map(([x, y]) => `${x},${y}`).join(" ")} fill="none" stroke={paintToCss(markup.color)} strokeWidth={2} strokeLinecap="round" strokeLinejoin="round" />
          ))}
        </svg>
      ) : null}
      {tool === "ink" && ink.length ? (
        <div className="absolute right-2 top-2 z-20 flex gap-1 rounded-lg border border-[var(--border-default)] bg-[var(--bg-elevated)] p-1 shadow">
          <button type="button" className="rounded px-2 py-1 font-ui text-xs font-semibold text-[var(--text-brand)] hover:bg-[var(--bg-hover)]" onPointerDown={(event) => event.stopPropagation()} onClick={() => void commitInk()}>
            Add ink
          </button>
          <button type="button" className="rounded px-2 py-1 font-ui text-xs text-[var(--text-secondary)] hover:bg-[var(--bg-hover)]" onPointerDown={(event) => event.stopPropagation()} onClick={() => setInk([])}>
            Clear
          </button>
        </div>
      ) : null}
      {tool === "form" && objects && transform
        ? (objects.forms ?? []).flatMap((field) =>
            (field.widgets.length ? field.widgets.map((widget) => widget.rectangle) : [field.rectangle]).map((rectangle, index) => {
              const box = boxOf([rectangle.left, rectangle.bottom, rectangle.right, rectangle.top]);
              if (!box) return null;
              return (
                <FormWidget
                  key={`${field.name}:${index}:${field.value ?? ""}`}
                  field={field}
                  box={box}
                  busy={busy}
                  onCommit={(value) =>
                    void onApply({ op: "setFormField", name: field.name, value, kind: field.kind === "CHECKBOX" ? "checkbox" : field.kind === "DROPDOWN" ? "choice" : "text", page })
                  }
                />
              );
            }),
          )
        : null}
      {tool === "form" && objects && !(objects.forms ?? []).length ? (
        <span className="absolute left-2 top-2 rounded bg-[var(--status-info-bg)] px-2 py-1 font-ui text-[11px] text-[var(--text-info)]">This page has no fillable form fields. Use Add Text to type on it.</span>
      ) : null}
      {tool === "sign" && !markup.signature ? (
        <span className="absolute left-2 top-2 rounded bg-[var(--status-info-bg)] px-2 py-1 font-ui text-[11px] text-[var(--text-info)]">Choose or create a signature in the properties panel first.</span>
      ) : null}
      {newText ? (
        <textarea
          autoFocus
          aria-label="New text"
          data-pdf-inline-edit=""
          placeholder="Type text"
          className="absolute z-10 resize-none border-0 bg-transparent p-0 shadow-[0_0_0_1px_var(--border-brand)] outline-none"
          style={{
            left: newText.box.left,
            top: newText.box.top,
            width: newText.box.width,
            height: Math.max(newText.box.height, textSettings.size * cssPerPoint * 1.4),
            fontSize: textSettings.size * cssPerPoint,
            lineHeight: 1.2,
            fontFamily: `"${textSettings.cssFamily}", sans-serif`,
            fontWeight: textSettings.weight,
            fontStyle: textSettings.italic ? "italic" : "normal",
            textAlign: textSettings.align,
            color: paintToCss(textSettings.color),
          }}
          value={newText.value}
          onChange={(event) => setNewText({ ...newText, value: event.target.value })}
          onKeyDown={(event) => {
            if (newTextIme.isComposing(event)) return;
            if (event.key === "Escape") {
              event.stopPropagation();
              setNewText(null);
            }
            if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) (event.target as HTMLTextAreaElement).blur();
          }}
          {...newTextIme.handlers}
        />
      ) : null}
    </div>
  );
}
