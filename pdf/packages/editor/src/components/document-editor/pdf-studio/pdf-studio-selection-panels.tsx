"use client";

import * as React from "react";
import {
  AlignCenterHorizontal,
  AlignCenterVertical,
  AlignEndHorizontal,
  AlignEndVertical,
  AlignStartHorizontal,
  AlignStartVertical,
  Bold,
  Copy,
  Group,
  Highlighter,
  Italic,
  Lock,
  Paintbrush,
  Trash2,
  Underline,
} from "lucide-react";

import { Input } from "@/components/ui/input";
import { Segmented } from "@/components/ui/segmented";
import { Slider } from "@/components/ui/slider";
import { Textarea } from "@/components/ui/textarea";
import { hexToRgb, rgbToHex, type PdfEngineClient } from "@/components/document-editor/pdf-studio/pdf-engine-client";
import { fontLabel, registerEngineFont } from "@/components/document-editor/pdf-studio/pdf-font-library";
import { PdfStudioColorPicker } from "@/components/document-editor/pdf-studio/pdf-studio-color-picker";
import { PdfStudioFontPicker } from "@/components/document-editor/pdf-studio/pdf-studio-font-picker";
import { laterFirst, selectionMoveOperation, selectionRect, type ObjectSelection, type StudioSelection } from "@/components/document-editor/pdf-studio/pdf-studio-geometry";
import type { BrushSettings, EraserSettings } from "@/components/document-editor/pdf-studio/pdf-studio-markup-layer";
import { ActionButton, COLOR_SETTLE_MS, ColorField, IconToggle, Note, NumberField, Row, Section } from "@/components/document-editor/pdf-studio/pdf-studio-properties";
import { alignOperation, batchOf, recolorOperation, selectionItems, sharedColor, type Alignment } from "@/components/document-editor/pdf-studio/pdf-studio-selection";
import { rangeStyle, rangeText, type TextRange } from "@/components/document-editor/pdf-studio/pdf-studio-text-range";
import type { EditorOperation, FontCatalogEntry, PageAnnotation, PageTextLayout, Rgb, RgbPaint } from "@/components/document-editor/pdf-studio/pdf-studio-types";

type Apply = (operation: EditorOperation) => Promise<boolean>;

const ANNOTATION_NAMES: Record<PageAnnotation["kind"], string> = {
  highlight: "Highlight",
  underline: "Underline",
  strikeout: "Strike-out",
  note: "Note",
  ink: "Drawing",
  highlightInk: "Brush highlight",
  stamp: "Stamp",
  signature: "Signature",
  link: "Link",
  widget: "Form field",
  other: "Comment",
};

/** A short name for an annotation (selection label, context menu). */
export function annotationLabel(annotation: PageAnnotation) {
  return ANNOTATION_NAMES[annotation.kind] ?? "Comment";
}

function PositionRows({ selection, busy, apply }: { selection: ObjectSelection; busy: boolean; apply: Apply }) {
  const rect = selectionRect(selection);
  const set = (field: "x" | "y" | "width" | "height", value: number) => {
    const next = { ...rect, [field]: field === "width" || field === "height" ? Math.max(1, value) : value };
    void apply(selectionMoveOperation(selection, rect, next));
  };
  return (
    <Section title="Position and size" action={<span className="font-ui text-[11px] text-[var(--text-tertiary)]">pt</span>}>
      <div className="grid grid-cols-2 gap-2">
        <Row label="X" labelWidth={16}>
          <NumberField label="X position in points" value={rect.x} onCommit={(value) => set("x", value)} disabled={busy} />
        </Row>
        <Row label="Y" labelWidth={16}>
          <NumberField label="Y position in points" value={rect.y} onCommit={(value) => set("y", value)} disabled={busy} />
        </Row>
        <Row label="W" labelWidth={16}>
          <NumberField label="Width in points" value={rect.width} min={1} onCommit={(value) => set("width", value)} disabled={busy} />
        </Row>
        <Row label="H" labelWidth={16}>
          <NumberField label="Height in points" value={rect.height} min={1} onCommit={(value) => set("height", value)} disabled={busy} />
        </Row>
      </div>
    </Section>
  );
}

/** QF-9043: a selected annotation: colour, opacity, stroke width, note text, position and size, delete. */
export function AnnotationPanel({ selection, busy, apply, onDelete }: { selection: Extract<StudioSelection, { kind: "annotation" }>; busy: boolean; apply: Apply; onDelete: () => void }) {
  const annotation = selection.item;
  const edit = (change: Extract<EditorOperation, { op: "editAnnotation" }>["edit"]) => void apply({ op: "editAnnotation", page: selection.page, annotation: annotation.ref, edit: change });
  const [opacity, setOpacity] = React.useState<number | null>(null);
  const [contents, setContents] = React.useState(annotation.contents ?? "");
  const shownOpacity = Math.round((opacity ?? annotation.opacity ?? 1) * 100);
  const locked = annotation.locked;
  const stroked = annotation.kind === "ink" || annotation.kind === "highlightInk" || annotation.kind === "underline" || annotation.kind === "strikeout";
  const colored = annotation.kind !== "link" && annotation.kind !== "signature" && annotation.kind !== "widget";
  return (
    <>
      <Section title={annotationLabel(annotation)} action={<span className="font-ui text-[11px] text-[var(--text-tertiary)]">Page {selection.page}</span>}>
        <div data-testid="selected-annotation" data-annotation-kind={annotation.kind} className="space-y-2">
          {locked ? (
            <Note tone="warning">
              <Lock className="mr-1 inline size-3.5 align-[-2px]" aria-hidden="true" />
              This signature is signed. It keeps its place so the signature stays valid.
            </Note>
          ) : null}
          {colored && !locked ? <ColorField key={`color:${rgbToHex(annotation.color)}`} label="Colour" value={rgbToHex(annotation.color)} disabled={busy} onCommit={(hex) => edit({ kind: "style", color: hexToRgb(hex) })} /> : null}
          {colored && !locked ? (
            <Row label="Opacity">
              <Slider
                aria-label="Comment opacity"
                min={5}
                max={100}
                step={5}
                value={[shownOpacity]}
                onValueChange={([value]) => setOpacity(value / 100)}
                onValueCommit={([value]) => edit({ kind: "style", opacity: value / 100 })}
                disabled={busy}
              />
              <span className="w-9 shrink-0 text-right font-ui text-[11px] tabular-nums text-[var(--text-secondary)]">{shownOpacity}%</span>
            </Row>
          ) : null}
          {stroked && !locked ? (
            <Row label="Width">
              <NumberField label="Stroke width in points" value={annotation.lineWidth ?? 1} min={0.25} max={72} step={0.5} suffix="pt" onCommit={(value) => edit({ kind: "style", lineWidth: value })} disabled={busy} />
            </Row>
          ) : null}
          {annotation.kind === "note" || annotation.kind === "highlight" || annotation.kind === "stamp" ? (
            <label className="block space-y-1 font-ui text-[12px] text-[var(--text-secondary)]">
              {annotation.kind === "note" ? "Note text" : "Comment"}
              <Textarea
                value={contents}
                rows={3}
                disabled={busy || locked}
                onChange={(event) => setContents(event.target.value)}
                onBlur={() => {
                  if (contents !== (annotation.contents ?? "")) edit({ kind: "contents", text: contents });
                }}
              />
            </label>
          ) : null}
          {annotation.author ? <Note>By {annotation.author}</Note> : null}
          <ActionButton icon={Trash2} onClick={onDelete} disabled={busy || locked} tone="danger">
            Delete
          </ActionButton>
        </div>
      </Section>
      {!locked ? <PositionRows selection={selection} busy={busy} apply={apply} /> : null}
    </>
  );
}

const ALIGNMENTS: { how: Alignment; label: string; icon: React.ComponentType<{ className?: string }> }[] = [
  { how: "left", label: "Align left edges", icon: AlignStartVertical },
  { how: "centerX", label: "Align centres across", icon: AlignCenterVertical },
  { how: "right", label: "Align right edges", icon: AlignEndVertical },
  { how: "top", label: "Align top edges", icon: AlignStartHorizontal },
  { how: "centerY", label: "Align centres down", icon: AlignCenterHorizontal },
  { how: "bottom", label: "Align bottom edges", icon: AlignEndHorizontal },
];

/** QF-9044: several selected objects: what they share, alignment, one colour, position and size, delete, as one step each. */
export function MultiPanel({ selection, busy, apply, onDelete, onSelectGroup }: { selection: Extract<StudioSelection, { kind: "multi" }>; busy: boolean; apply: Apply; onDelete: () => void; onSelectGroup: (() => void) | null }) {
  const items = selectionItems(selection);
  const kinds = new Map<string, number>();
  for (const item of items) {
    const name = item.kind === "annotation" ? "comment" : item.kind === "image" ? "image" : item.kind === "vector" ? "shape" : item.item.selector.kind === "text" ? "text object" : item.item.selector.kind === "image" || item.item.selector.kind === "inlineImage" ? "image" : "shape";
    kinds.set(name, (kinds.get(name) ?? 0) + 1);
  }
  const summary = [...kinds.entries()].map(([name, count]) => `${count} ${name}${count === 1 ? "" : "s"}`).join(", ");
  const color = sharedColor(items);
  const recolorable = items.every((item) => recolorOperation(item, { r: 0, g: 0, b: 0 }) !== null);
  return (
    <>
      <Section title={`${items.length} selected`} action={<span className="font-ui text-[11px] text-[var(--text-tertiary)]">Page {selection.page}</span>}>
        <div data-testid="selected-multi" data-count={items.length} className="space-y-2">
          <Note>{summary}. Moving, resizing, aligning, recolouring or deleting them is one step (one Undo).</Note>
          <div role="group" aria-label="Align" className="flex flex-wrap gap-1">
            {ALIGNMENTS.map(({ how, label, icon: Icon }) => {
              // An alignment that would move nothing is off, and says why (QF-9044).
              const operation = alignOperation(selection, how);
              return (
                <IconToggle key={how} label={label} disabled={busy || !operation} reason="They are already aligned this way." onClick={() => operation && void apply(operation)}>
                  <Icon className="size-3.5" />
                </IconToggle>
              );
            })}
          </div>
          {recolorable ? (
            <ColorField
              key={`multi-color:${color ? rgbToHex(color) : "mixed"}`}
              label="Colour"
              value={rgbToHex(color)}
              disabled={busy}
              onCommit={(hex) => {
                const operation = batchOf(laterFirst(items).map((item) => recolorOperation(item, hexToRgb(hex))));
                if (operation) void apply(operation);
              }}
            />
          ) : null}
          {onSelectGroup ? (
            <ActionButton icon={Group} onClick={onSelectGroup} disabled={busy}>
              Select group
            </ActionButton>
          ) : null}
          <ActionButton icon={Trash2} onClick={onDelete} disabled={busy} tone="danger">
            Delete all {items.length}
          </ActionButton>
        </div>
      </Section>
      <PositionRows selection={selection} busy={busy} apply={apply} />
    </>
  );
}

/** The library face a styled range is set in: the face's family (its style suffix replaced) with the given style. */
export function rangeFaceId(font: string, bold: boolean, italic: boolean) {
  const family = font.replace(/-(regular|bold|italic|bold-italic)$/, "");
  return `${family}-${bold && italic ? "bold-italic" : bold ? "bold" : italic ? "italic" : "regular"}`;
}

/** QF-9045: part of a paragraph selected with Edit Text: font, size, colour, bold, italic and underline of that range only. */
export function TextRangePanel({
  range,
  layout,
  fonts,
  engine,
  busy,
  apply,
  onCopy,
}: {
  range: TextRange;
  layout: PageTextLayout;
  fonts: FontCatalogEntry[];
  engine: PdfEngineClient | null;
  busy: boolean;
  apply: Apply;
  onCopy: () => void;
}) {
  const text = rangeText(layout, range);
  const style = rangeStyle(layout, range);
  const [font, setFont] = React.useState(style.font?.libraryMatch?.font ?? "liberation-sans-regular");
  const [size, setSize] = React.useState(Math.round(style.size * 10) / 10);
  const [color, setColor] = React.useState<Rgb>({ r: 0, g: 0, b: 0 });
  const [bold, setBold] = React.useState(Boolean(style.font?.bold));
  const [italic, setItalic] = React.useState(Boolean(style.font?.italic));
  const [underline, setUnderline] = React.useState(false);
  const colorTimer = React.useRef<number | null>(null);
  React.useEffect(() => () => {
    if (colorTimer.current) window.clearTimeout(colorTimer.current);
  }, []);
  const entry = fonts.find((candidate) => candidate.id === font);

  /** Each change applies at once to the range only (`restyleTextRange`), setting just what changed. */
  async function restyle(change: { font?: string; size?: number; color?: Rgb; bold?: boolean; italic?: boolean; underline?: boolean }) {
    // A new face, bold or italic sets the run in the library face `<base>-<style>`: the engine needs it registered.
    if (change.font !== undefined || change.bold !== undefined || change.italic !== undefined) {
      const id = rangeFaceId(change.font ?? font, change.bold ?? bold, change.italic ?? italic);
      const face = fonts.find((candidate) => candidate.id === id);
      if (face && engine) await registerEngineFont(engine, face);
    }
    await apply({ op: "restyleTextRange", page: range.page, start: range.start, end: range.end, expected: text, ...change });
  }

  return (
    <>
      <Section title="Selected text" action={<span className="font-ui text-[11px] tabular-nums text-[var(--text-tertiary)]">{Array.from(text).length} characters</span>}>
        <p data-testid="selected-text-range" className="line-clamp-4 whitespace-pre-wrap rounded-md bg-[var(--bg-surface)] px-2 py-1.5 font-ui text-[12px] leading-[18px] text-[var(--text-primary)]">
          {text || "(spaces)"}
        </p>
        <ActionButton icon={Copy} onClick={onCopy}>
          Copy
        </ActionButton>
      </Section>
      <Section title="Style of the selection">
        <PdfStudioFontPicker
          fonts={fonts}
          value={font}
          onChange={(next) => {
            setFont(next);
            void restyle({ font: next });
          }}
          specimen={false}
          labelVisible={false}
          density="toolbar"
          disabled={busy}
        />
        <Row label="Size">
          <NumberField
            label="Selected text size in points"
            value={size}
            min={4}
            max={200}
            step={0.5}
            suffix="pt"
            disabled={busy}
            onCommit={(next) => {
              setSize(next);
              void restyle({ size: next });
            }}
          />
        </Row>
        <Row label="Style">
          <IconToggle label="Bold" pressed={bold} disabled={busy} onClick={() => { setBold(!bold); void restyle({ bold: !bold }); }}>
            <Bold className="size-3.5" />
          </IconToggle>
          <IconToggle label="Italic" pressed={italic} disabled={busy} onClick={() => { setItalic(!italic); void restyle({ italic: !italic }); }}>
            <Italic className="size-3.5" />
          </IconToggle>
          <IconToggle label="Underline" pressed={underline} disabled={busy} onClick={() => { setUnderline(!underline); void restyle({ underline: !underline }); }}>
            <Underline className="size-3.5" />
          </IconToggle>
        </Row>
        <PdfStudioColorPicker
          density="toolbar"
          label="Colour"
          value={color}
          onChange={(next) => {
            setColor(next);
            if (colorTimer.current) window.clearTimeout(colorTimer.current);
            colorTimer.current = window.setTimeout(() => {
              colorTimer.current = null;
              void restyle({ color: next });
            }, COLOR_SETTLE_MS);
          }}
        />
        <Note>
          Only the selected characters change; the rest of the line stays exactly in place.
          {entry ? ` New letters use ${fontLabel(entry)}.` : ""}
        </Note>
      </Section>
    </>
  );
}

/** QF-9041: the highlighter: Text (over the text you drag across) or Brush (paint freehand), colour, size and opacity. */
export function HighlightToolPanel({
  mode,
  onMode,
  color,
  onColor,
  brush,
  onBrush,
}: {
  mode: "text" | "brush";
  onMode: (mode: "text" | "brush") => void;
  color: RgbPaint;
  onColor: (color: RgbPaint) => void;
  brush: BrushSettings;
  onBrush: (brush: BrushSettings) => void;
}) {
  return (
    <Section title="Highlight">
      <Row label="Mode">
        <Segmented
          density="toolbar"
          ariaLabel="Highlight mode"
          semantics="radio"
          value={mode}
          onChange={onMode}
          options={[
            { value: "text", label: <span className="inline-flex items-center gap-1"><Highlighter className="size-3.5" aria-hidden="true" />Text</span> },
            { value: "brush", label: <span className="inline-flex items-center gap-1"><Paintbrush className="size-3.5" aria-hidden="true" />Brush</span> },
          ]}
        />
      </Row>
      <Row label="Colour">
        <Input type="color" density="toolbar" surface="elevated" aria-label="Highlight colour" className="w-16 cursor-pointer p-0.5" value={rgbToHex(color)} onChange={(event) => onColor(hexToRgb(event.target.value))} />
        <span className="font-mono text-[11px] text-[var(--text-tertiary)]">{rgbToHex(color)}</span>
      </Row>
      {mode === "brush" ? (
        <>
          <Row label="Size">
            <NumberField label="Brush size in points" value={brush.size} min={2} max={72} step={1} decimals={0} suffix="pt" onCommit={(size) => onBrush({ ...brush, size })} />
          </Row>
          <Row label="Opacity">
            <Slider aria-label="Brush opacity" min={10} max={100} step={5} value={[Math.round(brush.opacity * 100)]} onValueChange={([value]) => onBrush({ ...brush, opacity: value / 100 })} />
            <span className="w-9 shrink-0 text-right font-ui text-[11px] tabular-nums text-[var(--text-secondary)]">{Math.round(brush.opacity * 100)}%</span>
          </Row>
          <Note>Paint over any area to highlight it. Each stroke is one comment you can select, move, recolour, erase in part or delete.</Note>
        </>
      ) : (
        <Note>Drag across text to highlight it. Switch to Brush to paint any area, such as a picture or a scanned page.</Note>
      )}
    </Section>
  );
}

/** QF-9042: the eraser: its size. */
export function EraserToolPanel({ eraser, onEraser, available }: { eraser: EraserSettings; onEraser: (eraser: EraserSettings) => void; available: boolean }) {
  return (
    <Section title="Eraser">
      <Row label="Size">
        <NumberField label="Eraser size in points" value={eraser.size} min={2} max={96} step={1} decimals={0} suffix="pt" onCommit={(size) => onEraser({ size })} />
      </Row>
      <Note>
        {available
          ? "Drag over a highlight, brush highlight, drawing, underline or strike-out to erase that part of it. Undo brings it back. To remove a whole comment, select it with Edit Object and delete it."
          : "Loading this page's comments…"}
      </Note>
    </Section>
  );
}
