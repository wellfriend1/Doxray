"use client";

import * as React from "react";
import {
  AlignCenter,
  AlignLeft,
  AlignRight,
  Bold,
  BringToFront,
  Circle,
  FileDown,
  FilePlus2,
  FileUp,
  FlipHorizontal2,
  FlipVertical2,
  Italic,
  Link2,
  Lock,
  Minus,
  PenLine,
  Replace,
  RotateCcw,
  RotateCw,
  SendToBack,
  Square,
  Trash2,
  Type,
  Underline,
  Unlock,
  X,
} from "lucide-react";

import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { PremiumSelect } from "@/components/ui/premium-select";
import { Segmented } from "@/components/ui/segmented";
import { Skeleton } from "@/components/ui/skeleton";
import { Slider } from "@/components/ui/slider";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { hexToRgb, rgbToHex, type PdfEngineClient } from "@/components/document-editor/pdf-studio/pdf-engine-client";
import { PdfStudioColorPicker } from "@/components/document-editor/pdf-studio/pdf-studio-color-picker";
import { describe, objectNotes, pageOf } from "@/components/document-editor/pdf-studio/pdf-studio-describe";
import { fontLabel, registerEngineFont } from "@/components/document-editor/pdf-studio/pdf-font-library";
import { PdfStudioFontPicker } from "@/components/document-editor/pdf-studio/pdf-studio-font-picker";
import {
  flipAbout,
  imageRotation,
  rotationAbout,
  selectionMoveOperation,
  selectionRect,
  selectionTransformOperation,
  type ObjectSelection,
  type StudioSelection,
} from "@/components/document-editor/pdf-studio/pdf-studio-geometry";
import { contentObjectLabel, editableObjectText, paragraphLogical, paragraphStyle } from "@/components/document-editor/pdf-studio/pdf-studio-overlay";
import { PdfStudioPrefillPanel, type PrefillField, type StudioSnippet, type useSnippets } from "@/components/document-editor/pdf-studio/pdf-studio-prefill-panel";
import { STUDIO_LAYOUT, STUDIO_OVERLAY_PANEL } from "@/components/document-editor/pdf-studio/pdf-studio-skeleton";
import { COMMENT_TOOLS, REDACT_REWRITE_NOTE, STAMPS, STUDIO_TOOLS } from "@/components/document-editor/pdf-studio/pdf-studio-tools";
import type { EditorOperation, EditorTool, FontCatalogEntry, PageContentObject, PageTextLayout, Rgb, RgbPaint } from "@/components/document-editor/pdf-studio/pdf-studio-types";
import { cropInsetsToRect } from "@/components/document-editor/pdf-studio/pdf-studio-types";
import { cn } from "@/lib/utils";

export type PropertiesTab = "properties" | "prefill" | "history";

const FILL_PAINTS = new Set(["f", "F", "f*", "B", "B*", "b", "b*"]);
const STROKE_PAINTS = new Set(["S", "s", "B", "B*", "b", "b*"]);
export const DEFAULT_FONT = "liberation-sans-regular";
/** QF-9040: a colour dragged in a picker applies once it has rested this long (one edit, not one per step). */
export const COLOR_SETTLE_MS = 350;
const chars = (value: string) => Array.from(value);

// ---- building blocks ----

export function Section({ title, children, action }: { title: string; children: React.ReactNode; action?: React.ReactNode }) {
  return (
    <section aria-label={title} className="border-b border-[var(--border-subtle)] px-3 py-3 last:border-b-0">
      <div className="mb-2 flex min-h-5 items-center justify-between gap-2">
        <h3 className="font-ui text-[12px] font-semibold text-[var(--text-primary)]">{title}</h3>
        {action}
      </div>
      <div className="space-y-2">{children}</div>
    </section>
  );
}

/** A labelled row; its controls carry their own accessible names, so the visible label is presentational. */
export function Row({ label, children, labelWidth = 68 }: { label: string; children: React.ReactNode; labelWidth?: number }) {
  return (
    <div className="grid items-center gap-2" style={{ gridTemplateColumns: `${labelWidth}px minmax(0, 1fr)` }}>
      <span aria-hidden="true" className="truncate font-ui text-[12px] text-[var(--text-secondary)]">
        {label}
      </span>
      <div className="flex min-w-0 items-center gap-2">{children}</div>
    </div>
  );
}

export function Note({ children, tone = "plain" }: { children: React.ReactNode; tone?: "plain" | "warning" }) {
  return (
    <p className={cn("font-ui text-[12px] leading-[18px]", tone === "warning" ? "rounded-md border border-[var(--status-warning-border)] bg-[var(--status-warning-bg)] px-2 py-1.5 text-[var(--text-primary)]" : "text-[var(--text-secondary)]")}>
      {children}
    </p>
  );
}

/**
 * A compact numeric field (28px, the toolbar density): it shows `value`,
 * takes a draft while focused, and commits on Enter or blur; Arrow Up/Down
 * step (Shift ×10). Decimals and negatives are allowed where the range does.
 */
export function NumberField({
  label,
  value,
  onCommit,
  min = -100000,
  max = 100000,
  step = 1,
  suffix,
  disabled,
  decimals = 1,
  id,
}: {
  label: string;
  value: number;
  onCommit: (value: number) => void;
  min?: number;
  max?: number;
  step?: number;
  suffix?: string;
  disabled?: boolean;
  decimals?: number;
  id?: string;
}) {
  const [draft, setDraft] = React.useState<string | null>(null);
  const factor = 10 ** decimals;
  const format = (v: number) => String(Math.round(v * factor) / factor);
  const clamp = (v: number) => Math.min(max, Math.max(min, Math.round(v * factor) / factor));
  function commit() {
    if (draft === null) return;
    const parsed = Number(draft.replace(",", "."));
    setDraft(null);
    if (!Number.isFinite(parsed)) return;
    const next = clamp(parsed);
    if (next !== clamp(value)) onCommit(next);
  }
  return (
    <div className="relative min-w-0 flex-1">
      <Input
        id={id}
        density="toolbar"
        surface="elevated"
        inputMode="decimal"
        aria-label={label}
        disabled={disabled}
        className={cn("tabular-nums", suffix && "pr-7")}
        value={draft ?? format(value)}
        onFocus={(event) => event.currentTarget.select()}
        onChange={(event) => setDraft(event.target.value)}
        onBlur={commit}
        onKeyDown={(event) => {
          if (event.key === "Enter") {
            event.preventDefault();
            commit();
          } else if (event.key === "Escape") {
            event.stopPropagation();
            setDraft(null);
          } else if (event.key === "ArrowUp" || event.key === "ArrowDown") {
            event.preventDefault();
            const delta = (event.key === "ArrowUp" ? 1 : -1) * step * (event.shiftKey ? 10 : 1);
            setDraft(null);
            onCommit(clamp((draft !== null && Number.isFinite(Number(draft)) ? Number(draft) : value) + delta));
          }
        }}
      />
      {suffix ? <span aria-hidden="true" className="pointer-events-none absolute right-2 top-1/2 -translate-y-1/2 font-ui text-[11px] text-[var(--text-tertiary)]">{suffix}</span> : null}
    </div>
  );
}

export function IconToggle({ label, pressed, onClick, disabled, reason, children }: { label: string; pressed?: boolean; onClick?: () => void; disabled?: boolean; reason?: string; children: React.ReactNode }) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        {/* A disabled button gets no pointer events; the wrapper keeps its reason reachable. */}
        <span className="inline-flex" tabIndex={disabled ? 0 : -1} aria-label={disabled && reason ? `${label}: ${reason}` : undefined}>
          <Button
            type="button"
            variant="ghost"
            size="icon"
            aria-label={label}
            aria-pressed={pressed}
            disabled={disabled}
            onClick={onClick}
            className={cn("size-7 rounded-md border border-[var(--border-default)]", pressed && "border-[var(--border-brand)] bg-[color-mix(in_srgb,var(--brand)_14%,transparent)] text-[var(--text-brand)]")}
          >
            {children}
          </Button>
        </span>
      </TooltipTrigger>
      <TooltipContent>{disabled && reason ? reason : label}</TooltipContent>
    </Tooltip>
  );
}

export function ActionButton({ icon: Icon, children, onClick, disabled, tone }: { icon: React.ComponentType<{ className?: string }>; children: React.ReactNode; onClick: () => void; disabled?: boolean; tone?: "danger" }) {
  return (
    <Button
      type="button"
      variant="secondary"
      size="sm"
      onClick={onClick}
      disabled={disabled}
      className={cn("h-7 justify-start gap-1.5 px-2 font-ui text-[12px]", tone === "danger" && "text-[var(--text-danger)]")}
    >
      <Icon className="size-3.5 shrink-0" />
      <span className="truncate">{children}</span>
    </Button>
  );
}

/** The face of `font`'s family with the given weight and slant, if the library has it. */
function faceOf(fonts: FontCatalogEntry[], id: string, bold: boolean, italic: boolean) {
  const entry = fonts.find((candidate) => candidate.id === id);
  if (!entry) return null;
  const style = bold && italic ? "bold-italic" : bold ? "bold" : italic ? "italic" : "regular";
  return fonts.find((candidate) => candidate.familyId === entry.familyId && candidate.style === style) ?? null;
}

export const ALIGN_OPTIONS = [
  { value: "left" as const, label: <AlignLeft className="size-3.5" aria-label="Left" /> },
  { value: "center" as const, label: <AlignCenter className="size-3.5" aria-label="Centre" /> },
  { value: "right" as const, label: <AlignRight className="size-3.5" aria-label="Right" /> },
];

/** Font, size, bold/italic (library faces) and the two styles the engine cannot set yet. */
export function FontRows({ fonts, font, onFont, size, onSize, disabled }: { fonts: FontCatalogEntry[]; font: string; onFont: (id: string) => void; size: number; onSize: (size: number) => void; disabled?: boolean }) {
  const entry = fonts.find((candidate) => candidate.id === font);
  const bold = entry ? entry.weight >= 600 : false;
  const italic = entry?.italic ?? false;
  const boldFace = faceOf(fonts, font, !bold, italic);
  const italicFace = faceOf(fonts, font, bold, !italic);
  return (
    <>
      <PdfStudioFontPicker fonts={fonts} value={font} onChange={onFont} specimen={false} labelVisible={false} density="toolbar" disabled={disabled} />
      <Row label="Size">
        <NumberField label="Font size in points" value={size} min={4} max={200} step={0.5} suffix="pt" onCommit={onSize} disabled={disabled} />
        <IconToggle label="Bold" pressed={bold} disabled={disabled || !boldFace} reason={`${entry ? fontLabel(entry) : "This font"} has no ${bold ? "regular" : "bold"} face in the library.`} onClick={() => boldFace && onFont(boldFace.id)}>
          <Bold className="size-3.5" />
        </IconToggle>
        <IconToggle label="Italic" pressed={italic} disabled={disabled || !italicFace} reason={`${entry ? fontLabel(entry) : "This font"} has no ${italic ? "upright" : "italic"} face in the library.`} onClick={() => italicFace && onFont(italicFace.id)}>
          <Italic className="size-3.5" />
        </IconToggle>
        <IconToggle label="Underline" disabled reason="Underlined text isn't available yet. Use Comment › Underline to mark text.">
          <Underline className="size-3.5" />
        </IconToggle>
      </Row>
    </>
  );
}

// ---- objects ----

function TransformSections({ selection, busy, apply }: { selection: ObjectSelection; busy: boolean; apply: (operation: EditorOperation) => Promise<boolean> }) {
  const rect = selectionRect(selection);
  const [lockRatio, setLockRatio] = React.useState(selection.kind === "image");
  const [angle, setAngle] = React.useState(15);
  const move = (next: Partial<typeof rect>) => {
    const after = { ...rect, ...next };
    if (after.width <= 0 || after.height <= 0) return;
    void apply(selectionMoveOperation(selection, rect, after));
  };
  const resize = (dimension: "width" | "height", value: number) => {
    if (!lockRatio) return move({ [dimension]: value });
    const ratio = rect.width / Math.max(0.01, rect.height);
    return move(dimension === "width" ? { width: value, height: Math.round((value / ratio) * 100) / 100 } : { height: value, width: Math.round(value * ratio * 100) / 100 });
  };
  const rotate = (degrees: number) => void apply(selectionTransformOperation(selection, rotationAbout(rect, degrees)));
  return (
    <>
      <Section title="Position and size" action={<span className="font-ui text-[11px] text-[var(--text-tertiary)]">points</span>}>
        <div className="grid grid-cols-2 gap-2">
          <Row label="X" labelWidth={14}>
            <NumberField label="Left edge in points" value={rect.x} onCommit={(x) => move({ x })} disabled={busy} />
          </Row>
          <Row label="Y" labelWidth={14}>
            <NumberField label="Bottom edge in points" value={rect.y} onCommit={(y) => move({ y })} disabled={busy} />
          </Row>
          <Row label="W" labelWidth={14}>
            <NumberField label="Width in points" value={rect.width} min={1} onCommit={(value) => resize("width", value)} disabled={busy} />
          </Row>
          <Row label="H" labelWidth={14}>
            <NumberField label="Height in points" value={rect.height} min={1} onCommit={(value) => resize("height", value)} disabled={busy} />
          </Row>
        </div>
        <IconToggle label={lockRatio ? "Keep the aspect ratio (on)" : "Keep the aspect ratio (off)"} pressed={lockRatio} onClick={() => setLockRatio(!lockRatio)}>
          {lockRatio ? <Lock className="size-3.5" /> : <Unlock className="size-3.5" />}
        </IconToggle>
        <Note>Drag on the page to move; drag a handle to resize. Objects snap to the page and to each other (hold Alt to place freely). Arrow keys nudge 1 pt, Shift+arrows 10 pt.</Note>
      </Section>
      <Section title="Rotate and flip" action={selection.kind === "image" ? <span className="font-ui text-[11px] tabular-nums text-[var(--text-tertiary)]">{imageRotation(selection.item)}°</span> : undefined}>
        <div className="grid grid-cols-2 gap-2">
          <ActionButton icon={RotateCcw} onClick={() => rotate(90)} disabled={busy}>Rotate left</ActionButton>
          <ActionButton icon={RotateCw} onClick={() => rotate(-90)} disabled={busy}>Rotate right</ActionButton>
          <ActionButton icon={FlipHorizontal2} onClick={() => void apply(selectionTransformOperation(selection, flipAbout(rect, "horizontal")))} disabled={busy}>Flip across</ActionButton>
          <ActionButton icon={FlipVertical2} onClick={() => void apply(selectionTransformOperation(selection, flipAbout(rect, "vertical")))} disabled={busy}>Flip down</ActionButton>
        </div>
        <Row label="Angle">
          <NumberField label="Rotation angle in degrees, anticlockwise" value={angle} min={-360} max={360} step={5} suffix="°" onCommit={setAngle} disabled={busy} />
          <Button type="button" variant="secondary" size="sm" className="h-7 px-2 text-[12px]" onClick={() => rotate(angle)} disabled={busy || !angle}>
            Rotate
          </Button>
        </Row>
      </Section>
    </>
  );
}

function ImageProperties({ selection, busy, apply, onReplace, onDelete }: { selection: Extract<StudioSelection, { kind: "image" }>; busy: boolean; apply: (operation: EditorOperation) => Promise<boolean>; onReplace: () => void; onDelete: () => void }) {
  const [crop, setCrop] = React.useState({ left: 0, bottom: 0, right: 0, top: 0 });
  const [opacity, setOpacity] = React.useState<number | null>(null);
  const shownOpacity = Math.round((opacity ?? selection.item.opacity ?? 1) * 100);
  return (
    <>
      <Section title="Image" action={<span className="font-ui text-[11px] tabular-nums text-[var(--text-tertiary)]">{selection.item.image ? `${selection.item.image.width} × ${selection.item.image.height} px` : ""}</span>}>
        <div className="grid grid-cols-2 gap-2">
          <ActionButton icon={Replace} onClick={onReplace} disabled={busy || !selection.item.image}>Replace</ActionButton>
          <ActionButton icon={Trash2} onClick={onDelete} disabled={busy} tone="danger">Delete</ActionButton>
        </div>
      </Section>
      <TransformSections selection={selection} busy={busy} apply={apply} />
      <Section title="Opacity" action={<span className="font-ui text-[11px] tabular-nums text-[var(--text-secondary)]">{shownOpacity}%</span>}>
        <Slider
          aria-label="Image opacity"
          min={5}
          max={100}
          step={5}
          value={[shownOpacity]}
          onValueChange={([value]) => setOpacity(value / 100)}
          onValueCommit={([value]) => void apply({ op: "setImageOpacity", selector: selection.item.selector, opacity: value / 100 })}
          disabled={busy}
        />
      </Section>
      <Section title="Crop" action={<span className="font-ui text-[11px] text-[var(--text-tertiary)]">% trimmed</span>}>
        <div className="grid grid-cols-2 gap-2">
          {(["left", "right", "top", "bottom"] as const).map((side) => (
            <Row key={side} label={side[0].toUpperCase() + side.slice(1)} labelWidth={44}>
              <NumberField label={`Crop ${side} percent`} value={Math.round(crop[side] * 100)} min={0} max={45} decimals={0} suffix="%" onCommit={(value) => setCrop({ ...crop, [side]: value / 100 })} disabled={busy} />
            </Row>
          ))}
        </div>
        <Button type="button" variant="secondary" size="sm" className="h-7 w-full text-[12px]" disabled={busy || (!crop.left && !crop.right && !crop.top && !crop.bottom)} onClick={() => void apply({ op: "cropImage", selector: selection.item.selector, crop: cropInsetsToRect(crop) })}>
          Apply crop
        </Button>
      </Section>
    </>
  );
}

/**
 * QF-9040: a colour applies the moment it is chosen (the picker's `change`, when it closes or Enter is pressed),
 * not when the field later loses focus; a blur still commits a colour typed another way. One colour is one edit.
 */
export function ColorField({ label, value, onCommit, disabled }: { label: string; value: string; onCommit: (hex: string) => void; disabled?: boolean }) {
  const input = React.useRef<HTMLInputElement>(null);
  const committed = React.useRef(value);
  const commit = React.useEffectEvent((hex: string) => {
    if (hex.toLowerCase() === committed.current.toLowerCase()) return;
    committed.current = hex;
    onCommit(hex);
  });
  React.useEffect(() => {
    const element = input.current;
    if (!element) return;
    const onChange = () => commit(element.value);
    element.addEventListener("change", onChange);
    return () => element.removeEventListener("change", onChange);
  }, []);
  return (
    <Row label={label}>
      <Input ref={input} type="color" density="toolbar" surface="elevated" aria-label={`${label} colour`} defaultValue={value} disabled={disabled} className="w-16 cursor-pointer p-0.5" onBlur={(event) => commit(event.target.value)} />
      <span className="font-mono text-[11px] text-[var(--text-tertiary)]">{value}</span>
    </Row>
  );
}

function VectorProperties({ selection, busy, apply, onDelete }: { selection: Extract<StudioSelection, { kind: "vector" }>; busy: boolean; apply: (operation: EditorOperation) => Promise<boolean>; onDelete: () => void }) {
  return (
    <>
      <Section title="Shape">
        {selection.item.supportsFill ? (
          <ColorField
            label="Fill"
            value={rgbToHex(selection.item.fillColor)}
            disabled={busy}
            onCommit={(hex) => {
              const c = hexToRgb(hex);
              void apply({ op: "editVector", selector: selection.item.selector, mutation: { kind: "RECOLOR", destination_fill_color: { red: c.r, green: c.g, blue: c.b }, destination_stroke_color: null } });
            }}
          />
        ) : null}
        {selection.item.supportsStroke ? (
          <ColorField
            label="Stroke"
            value={rgbToHex(selection.item.strokeColor)}
            disabled={busy}
            onCommit={(hex) => {
              const c = hexToRgb(hex);
              void apply({ op: "editVector", selector: selection.item.selector, mutation: { kind: "RECOLOR", destination_fill_color: null, destination_stroke_color: { red: c.r, green: c.g, blue: c.b } } });
            }}
          />
        ) : null}
        <ActionButton icon={Trash2} onClick={onDelete} disabled={busy} tone="danger">Delete shape</ActionButton>
      </Section>
      <TransformSections selection={selection} busy={busy} apply={apply} />
    </>
  );
}

/** Render modes that fill and that stroke the glyphs (`Tr`). */
const TEXT_FILLS = new Set([0, 2, 4, 6]);
const TEXT_STROKES = new Set([1, 2, 5, 6]);

/** The base font's name without its subset tag (`ABCDEF+Lato-Black` → `Lato-Black`). */
function fontName(baseFont: string) {
  return /^[A-Z]{6}\+/.test(baseFont) ? baseFont.slice(7) : baseFont || "Unnamed font";
}

/** The library face replacement text starts in: the object's own match, else a bold or regular sans. */
function replacementFont(object: PageContentObject, fonts: FontCatalogEntry[]) {
  const match = object.font?.libraryMatch?.font;
  if (match && fonts.some((entry) => entry.id === match)) return match;
  const bold = object.font?.bold || object.traits.includes("type3") || object.selector.kind !== "text";
  return bold && fonts.some((entry) => entry.id === "liberation-sans-bold") ? "liberation-sans-bold" : DEFAULT_FONT;
}

/** QF-5213: a text object's own text, typed over in its font (or the closest library face for missing letters). */
function ObjectTextSection({ object, fonts, busy, apply }: { object: PageContentObject; fonts: FontCatalogEntry[]; busy: boolean; apply: (operation: EditorOperation) => Promise<boolean> }) {
  const [value, setValue] = React.useState(object.text ?? "");
  const font = object.font;
  const match = font?.libraryMatch ? fonts.find((entry) => entry.id === font.libraryMatch?.font) : null;
  const commit = () => {
    if (value === object.text || !value.trim()) return;
    void apply({ op: "editObjectText", selector: object.selector, text: value.replace(/[\r\n]+/g, " "), expected: object.text ?? null, fallbackFont: font?.libraryMatch?.font ?? null });
  };
  return (
    <Section title="Text" action={<span className="font-ui text-[11px] text-[var(--text-tertiary)]">Double-click to type on the page</span>}>
      <Input
        density="toolbar"
        surface="elevated"
        aria-label="Text of this text object"
        data-testid="object-text-input"
        value={value}
        disabled={busy}
        onChange={(event) => setValue(event.target.value)}
        onKeyDown={(event) => {
          if (event.key === "Enter" && !event.nativeEvent.isComposing) {
            event.preventDefault();
            commit();
          }
        }}
      />
      <Button type="button" size="sm" className="h-8 w-full" onClick={commit} disabled={busy || value === object.text || !value.trim()}>
        Apply text
      </Button>
      {font ? (
        <div className="font-ui text-[12px] leading-[18px]" data-testid="object-font">
          <p className="font-semibold text-[var(--text-primary)]">
            {fontName(font.baseFont)} · {Math.round(font.size * 10) / 10} pt
          </p>
          <p className="text-[var(--text-secondary)]">
            {font.subtype}
            {font.embedded ? ", embedded" : ", not embedded"}
            {font.subset ? " subset" : ""} · kept when it has every letter you type
          </p>
          {font.libraryMatch ? (
            <p className="text-[var(--text-tertiary)]">
              Letters it lacks use {match ? fontLabel(match) : font.libraryMatch.font}
              {font.libraryMatch.kind === "metric" ? " (metric-compatible)" : font.libraryMatch.kind === "exact" ? " (same family)" : " (closest weight and style)"}, at the same size, colour and position. You are told when this happens.
            </p>
          ) : null}
        </div>
      ) : null}
    </Section>
  );
}

/** QF-5213: Type 3 text, outlined text, images and groups become editable text in a library face at the same place. */
function ReplaceWithTextSection({ object, fonts, busy, apply }: { object: PageContentObject; fonts: FontCatalogEntry[]; busy: boolean; apply: (operation: EditorOperation) => Promise<boolean> }) {
  const [text, setText] = React.useState(object.text ?? "");
  const [font, setFont] = React.useState(() => replacementFont(object, fonts));
  const run = object.selector.kind === "text";
  return (
    <Section title="Replace with editable text">
      <Note>
        {run
          ? "The text is drawn again in the font you choose, at the same position, size, colour and rotation."
          : "The object is removed and the text is set in the font you choose on its place, sized to its height and width."}
      </Note>
      <Input density="toolbar" surface="elevated" aria-label="Replacement text" data-testid="replacement-text" placeholder="Type the text" value={text} disabled={busy} onChange={(event) => setText(event.target.value)} />
      <PdfStudioFontPicker fonts={fonts} value={font} onChange={setFont} specimen={false} labelVisible={false} density="toolbar" disabled={busy} />
      <ActionButton icon={Type} onClick={() => void apply({ op: "replaceObjectWithText", selector: object.selector, text: text.replace(/[\r\n]+/g, " ").trim(), font })} disabled={busy || !text.trim()}>
        Replace with this text
      </ActionButton>
    </Section>
  );
}

function ObjectProperties({
  selection,
  fonts,
  busy,
  apply,
  onDelete,
}: {
  selection: Extract<StudioSelection, { kind: "object" }>;
  fonts: FontCatalogEntry[];
  busy: boolean;
  apply: (operation: EditorOperation) => Promise<boolean>;
  onDelete: () => void;
}) {
  const object = selection.item;
  const kind = object.selector.kind;
  const recolor = (edit: { fill?: Rgb; stroke?: Rgb }) => void apply({ op: "editObject", selector: object.selector, edit: { kind: "recolor", ...edit } });
  const fills = kind === "text" ? TEXT_FILLS.has(object.renderMode ?? 0) : kind === "group" || Boolean(object.paint && FILL_PAINTS.has(object.paint));
  const strokes = kind === "text" ? TEXT_STROKES.has(object.renderMode ?? 0) : kind === "group" || Boolean(object.paint && STROKE_PAINTS.has(object.paint));
  const reorderReason = "This object is drawn under a clip that cannot be repeated elsewhere, so it keeps its place in the stacking order.";
  return (
    <>
      <Section title={contentObjectLabel(object)}>
        <div data-testid="selected-object" data-object-kind={kind} className="space-y-2">
          {objectNotes(object).map((note) => (
            <Note key={note}>{note}</Note>
          ))}
          {object.canRecolor && fills ? (
            <ColorField key={`fill:${object.fill?.join(",") ?? ""}`} label="Fill" value={rgbToHex(object.fill ? { r: object.fill[0], g: object.fill[1], b: object.fill[2] } : null)} disabled={busy} onCommit={(hex) => recolor({ fill: hexToRgb(hex) })} />
          ) : null}
          {object.canRecolor && strokes ? (
            <ColorField key={`stroke:${object.stroke?.join(",") ?? ""}`} label={kind === "text" ? "Outline" : "Stroke"} value={rgbToHex(object.stroke ? { r: object.stroke[0], g: object.stroke[1], b: object.stroke[2] } : null)} disabled={busy} onCommit={(hex) => recolor({ stroke: hexToRgb(hex) })} />
          ) : null}
          <div className="grid gap-2">
            <ActionButton icon={BringToFront} onClick={() => void apply({ op: "editObject", selector: object.selector, edit: { kind: "bringToFront" } })} disabled={busy || object.canReorder === false}>
              Bring to front
            </ActionButton>
            <ActionButton icon={SendToBack} onClick={() => void apply({ op: "editObject", selector: object.selector, edit: { kind: "sendToBack" } })} disabled={busy || object.canReorder === false}>
              Send to back
            </ActionButton>
          </div>
          {object.canReorder === false ? <Note>{reorderReason}</Note> : null}
          <ActionButton icon={Trash2} onClick={onDelete} disabled={busy} tone="danger">
            Delete
          </ActionButton>
        </div>
      </Section>
      {editableObjectText(object) ? <ObjectTextSection object={object} fonts={fonts} busy={busy} apply={apply} /> : null}
      {!object.traits.includes("textClip") ? <ReplaceWithTextSection object={object} fonts={fonts} busy={busy} apply={apply} /> : null}
      <TransformSections selection={selection} busy={busy} apply={apply} />
    </>
  );
}

// ---- tools and page ----

export type NewTextSettings = {
  font: string;
  setFont: (id: string) => void;
  size: number;
  setSize: (size: number) => void;
  color: Rgb;
  setColor: (color: Rgb) => void;
  align: "left" | "center" | "right";
  setAlign: (align: "left" | "center" | "right") => void;
};

export type MarkupControls = { color: RgbPaint; setColor: (color: RgbPaint) => void; stampLabel: string; setStampLabel: (label: string) => void; author: string | null };

export type PageTools = {
  page: number;
  pageCount: number;
  size: [number, number] | null;
  rotation: number | null;
  rotate: (delta: 90 | -90) => void;
  /** QF-9082: the page commands are absent for an image, which has one page (its size is then in pixels). */
  insertBlank?: () => void; insertPdf?: () => void; extract?: () => void; remove?: () => void; pixels?: boolean;
};

function PageProperties({ tools, busy, versionNumber, windowed }: { tools: PageTools; busy: boolean; versionNumber: number; windowed: boolean }) {
  const [w, h] = tools.size ?? [0, 0];
  return (
    <>
      <Section title={`Page ${tools.page}`} action={<span className="font-ui text-[11px] tabular-nums text-[var(--text-tertiary)]">of {tools.pageCount}</span>}>
        <dl className="grid grid-cols-[68px_minmax(0,1fr)] gap-x-2 gap-y-1 font-ui text-[12px]">
          <dt className="text-[var(--text-secondary)]">Size</dt>
          <dd className="tabular-nums text-[var(--text-primary)]">
            {tools.pixels ? `${Math.round(w)} × ${Math.round(h)} px` : `${Math.round(w)} × ${Math.round(h)} pt · ${Math.round((w / 72) * 25.4)} × ${Math.round((h / 72) * 25.4)} mm`}
          </dd>
          <dt className="text-[var(--text-secondary)]">Rotation</dt>
          <dd className="tabular-nums text-[var(--text-primary)]">{tools.rotation === null ? "…" : `${tools.rotation}°`}</dd>
        </dl>
        <div className="grid grid-cols-2 gap-2">
          <ActionButton icon={RotateCcw} onClick={() => tools.rotate(-90)} disabled={busy}>Rotate left</ActionButton>
          <ActionButton icon={RotateCw} onClick={() => tools.rotate(90)} disabled={busy}>Rotate right</ActionButton>
          {tools.insertBlank ? <ActionButton icon={FilePlus2} onClick={tools.insertBlank} disabled={busy}>Blank after</ActionButton> : null}
          {tools.insertPdf ? <ActionButton icon={FileUp} onClick={tools.insertPdf} disabled={busy}>Insert PDF</ActionButton> : null}
          {tools.extract ? <ActionButton icon={FileDown} onClick={tools.extract} disabled={busy}>Extract</ActionButton> : null}
          {tools.remove ? <ActionButton icon={Trash2} onClick={tools.remove} disabled={busy || tools.pageCount <= 1} tone="danger">Delete</ActionButton> : null}
        </div>
      </Section>
      <Section title="Document">
        <dl className="grid grid-cols-[68px_minmax(0,1fr)] gap-x-2 gap-y-1 font-ui text-[12px]">
          <dt className="text-[var(--text-secondary)]">Version</dt>
          <dd className="text-[var(--text-primary)]">{versionNumber}</dd>
          <dt className="text-[var(--text-secondary)]">Pages</dt>
          <dd className="tabular-nums text-[var(--text-primary)]">{tools.pageCount}</dd>
          <dt className="text-[var(--text-secondary)]">Opened</dt>
          <dd className="text-[var(--text-primary)]">{windowed ? "Page by page (large file)" : "Whole document"}</dd>
        </dl>
        <Note>Select text (Edit Text) or an object (Edit Object) to see its properties here. Edits show at once and are kept when you save.</Note>
      </Section>
    </>
  );
}

/**
 * The contextual properties panel: what is selected (a paragraph, an image,
 * a shape, another object), else the active tool's settings, else the
 * current page; plus Prefill (your details, snippets, signatures) and the
 * edit history.
 */
export function PdfStudioProperties({
  tab,
  onTab,
  onClose,
  tool,
  shape,
  setShape,
  selection,
  selectionLayout,
  fonts,
  engine,
  busy,
  ready,
  windowed,
  versionNumber,
  apply,
  newText,
  markup,
  signature,
  setSignature,
  snippets,
  onNewSignature,
  prefillFields,
  prefillFailed,
  onInsertPrefill,
  onPlaceSignature,
  operations,
  step,
  goTo,
  onReplaceImage,
  onDeleteSelection,
  onEditParagraph,
  pageTools,
  override = null,
}: {
  tab: PropertiesTab;
  onTab: (tab: PropertiesTab) => void;
  onClose: () => void;
  tool: EditorTool;
  shape: "rectangle" | "ellipse" | "line";
  setShape: (shape: "rectangle" | "ellipse" | "line") => void;
  selection: StudioSelection | null;
  /** The text layout of the selected paragraph's page. */
  selectionLayout: PageTextLayout | null;
  fonts: FontCatalogEntry[];
  engine: PdfEngineClient | null;
  busy: boolean;
  /** The document is open (before that the panel shows its loading frame). */
  ready: boolean;
  windowed: boolean;
  versionNumber: number;
  apply: (operation: EditorOperation) => Promise<boolean>;
  newText: NewTextSettings;
  markup: MarkupControls;
  signature: StudioSnippet | null;
  setSignature: (snippet: StudioSnippet) => void;
  snippets: ReturnType<typeof useSnippets>;
  onNewSignature: () => void;
  prefillFields: PrefillField[] | null;
  prefillFailed: boolean;
  onInsertPrefill: (field: PrefillField) => void;
  onPlaceSignature: (snippet: StudioSnippet) => void;
  operations: EditorOperation[];
  step: number;
  goTo: (step: number) => void;
  onReplaceImage: () => void;
  onDeleteSelection: () => void;
  onEditParagraph: () => void;
  pageTools: PageTools;
  /** What the panel shows instead of its own body (the selection or tool panels of pdf-studio-selection-panels). */
  override?: React.ReactNode;
}) {
  const selectionKey = selection
    ? selection.kind === "paragraph"
      ? `p:${selection.page}:${selection.index}:${selectionLayout ? selectionLayout.text.length : 0}`
      : selection.kind === "multi" || selection.kind === "annotation"
        ? `${selection.kind}:${selection.page}:${selectionBounds(selection)}`
        : `${selection.kind}:${selection.page}:${JSON.stringify(selection.kind === "vector" ? selection.item.selector.startOperationIndex : selection.kind === "image" ? selection.item.selector.drawOperationIndex : selection.item.selector.start)}:${selectionBounds(selection)}`
    : "";
  let body: React.ReactNode;
  if (!ready) {
    body = (
      <div className="space-y-3 px-3 py-3" aria-hidden="true">
        <Skeleton className="h-4 w-20" />
        {Array.from({ length: 3 }, (_, index) => <Skeleton key={index} className="h-4 w-full" />)}
        <div className="grid grid-cols-2 gap-2">{Array.from({ length: 6 }, (_, index) => <Skeleton key={index} className="h-7" />)}</div>
      </div>
    );
  } else if (override) {
    // QF-9041 to QF-9045: a text range, an annotation, several objects, or the highlighter and eraser settings.
    body = <React.Fragment key={selectionKey}>{override}</React.Fragment>;
  } else if (selection?.kind === "image") {
    body = <ImageProperties key={selectionKey} selection={selection} busy={busy} apply={apply} onReplace={onReplaceImage} onDelete={onDeleteSelection} />;
  } else if (selection?.kind === "vector") {
    body = <VectorProperties key={selectionKey} selection={selection} busy={busy} apply={apply} onDelete={onDeleteSelection} />;
  } else if (selection?.kind === "object") {
    body = <ObjectProperties key={selectionKey} selection={selection} fonts={fonts} busy={busy} apply={apply} onDelete={onDeleteSelection} />;
  } else if (tool === "addText" || tool === "shape") {
    body = (
      <>
        {tool === "shape" ? (
          <Section title="Shape">
            <Row label="Draw">
              <Segmented
                density="toolbar"
                ariaLabel="Shape"
                semantics="radio"
                value={shape}
                onChange={setShape}
                options={[
                  { value: "rectangle", label: <Square className="size-4" aria-label="Rectangle" /> },
                  { value: "ellipse", label: <Circle className="size-4" aria-label="Ellipse" /> },
                  { value: "line", label: <Minus className="size-4" aria-label="Line" /> },
                ]}
              />
            </Row>
            <PdfStudioColorPicker density="toolbar" label="Stroke colour" value={newText.color} onChange={newText.setColor} />
          </Section>
        ) : (
          <>
            <Section title="New text" action={<span className="font-ui text-[11px] text-[var(--text-tertiary)]">Click or drag on the page</span>}>
              <FontRows fonts={fonts} font={newText.font} onFont={newText.setFont} size={newText.size} onSize={newText.setSize} />
              <PdfStudioColorPicker density="toolbar" label="Colour" value={newText.color} onChange={newText.setColor} />
              <Row label="Align">
                <Segmented density="toolbar" ariaLabel="Alignment" semantics="radio" value={newText.align} onChange={newText.setAlign} options={ALIGN_OPTIONS} />
              </Row>
            </Section>
          </>
        )}
      </>
    );
  } else if (tool === "redact") {
    body = (
      <Section title="Redact">
        <Note>Drag over content: text, images and drawings under the area are removed from the page, not covered.</Note>
        {windowed ? (
          <p data-testid="redact-rewrite-note" className="rounded-md border border-[var(--status-warning-border)] bg-[var(--status-warning-bg)] px-2 py-1.5 font-ui text-[12px] leading-[18px] text-[var(--text-primary)]">
            {REDACT_REWRITE_NOTE}
          </p>
        ) : null}
      </Section>
    );
  } else if (COMMENT_TOOLS.has(tool)) {
    body = (
      <Section title={STUDIO_TOOLS[tool].label}>
        <Row label="Colour">
          <Input type="color" density="toolbar" surface="elevated" aria-label="Comment colour" className="w-16 cursor-pointer p-0.5" value={rgbToHex(markup.color)} onChange={(event) => markup.setColor(hexToRgb(event.target.value))} />
          <span className="font-mono text-[11px] text-[var(--text-tertiary)]">{rgbToHex(markup.color)}</span>
        </Row>
        {tool === "stamp" ? <PremiumSelect label="Stamp" density="toolbar" value={markup.stampLabel} onChange={markup.setStampLabel} options={STAMPS.map((value) => ({ value, label: value }))} /> : null}
        <Note>{STUDIO_TOOLS[tool].hint} Comments are PDF annotations{markup.author ? ` by ${markup.author}` : ""}: they show in every PDF viewer and do not change the page content.</Note>
      </Section>
    );
  } else if (tool === "sign") {
    body = (
      <Section title="Signature">
        <ul className="grid grid-cols-2 gap-2">
          {(snippets.items ?? []).filter((item) => item.kind === "SIGNATURE").map((item) => (
            <li key={item.id}>
              <button
                type="button"
                aria-pressed={signature?.id === item.id}
                aria-label={item.label}
                onClick={() => setSignature(item)}
                className={cn("w-full rounded-md border bg-white p-1 outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-brand)]", signature?.id === item.id ? "border-[var(--border-brand)] ring-2 ring-[var(--border-brand)]" : "border-[var(--border-default)]")}
              >
                {/* eslint-disable-next-line @next/next/no-img-element -- a data URL of the user's own signature */}
                <img src={`data:image/png;base64,${item.value}`} alt="" className="mx-auto h-9 object-contain" />
              </button>
            </li>
          ))}
        </ul>
        <ActionButton icon={PenLine} onClick={onNewSignature}>New signature</ActionButton>
        <Note>The signature is placed as a picture you can move, resize or delete. For a certificate signature that shows any change, use Sign digitally in Fill &amp; Sign.</Note>
      </Section>
    );
  } else if (tool === "link" || tool === "whiteout" || tool === "image" || tool === "form" || tool === "hand") {
    const Icon = tool === "link" ? Link2 : STUDIO_TOOLS[tool].icon;
    body = (
      <>
        <Section title={STUDIO_TOOLS[tool].label} action={<Icon className="size-4 text-[var(--text-tertiary)]" />}>
          <Note>{STUDIO_TOOLS[tool].hint}</Note>
        </Section>
        <PageProperties tools={pageTools} busy={busy} versionNumber={versionNumber} windowed={windowed} />
      </>
    );
  } else {
    body = <PageProperties tools={pageTools} busy={busy} versionNumber={versionNumber} windowed={windowed} />;
  }

  return (
    // QF-4402: one width whatever a control shows: the panel's content never sizes it (inline-size containment), the
    // scroll areas keep their scrollbar gutter, so a list growing or a scrollbar appearing never reflows the controls.
    <aside aria-label="Properties" className={cn("flex min-h-0 shrink-0 flex-col overflow-hidden border-l border-[var(--border-default)] bg-[var(--bg-elevated)] [contain:inline-size]", STUDIO_LAYOUT.properties, STUDIO_OVERLAY_PANEL.properties)} data-ui="pdf-studio-properties">
      <Tabs value={tab} onValueChange={(value) => onTab(value as PropertiesTab)} className="flex min-h-0 flex-1 flex-col">
        <div className="flex h-9 shrink-0 items-stretch border-b border-[var(--border-default)] pl-1 pr-1">
          <TabsList aria-label="Panel" className="h-full gap-0">
            <TabsTrigger value="properties" variant="underline">Properties</TabsTrigger>
            <TabsTrigger value="prefill" variant="underline">Prefill</TabsTrigger>
            <TabsTrigger value="history" variant="underline">
              History{operations.length ? <span className="ml-1 tabular-nums text-[var(--text-tertiary)]">{step}</span> : null}
            </TabsTrigger>
          </TabsList>
          <Button type="button" variant="ghost" size="icon" className="my-auto ml-auto size-7" aria-label="Hide the properties panel" onClick={onClose}>
            <X className="size-4" />
          </Button>
        </div>
        <TabsContent value="properties" className="min-h-0 flex-1 overflow-y-auto overscroll-contain outline-none [scrollbar-gutter:stable]">
          {body}
        </TabsContent>
        <TabsContent value="prefill" className="min-h-0 flex-1 overflow-y-auto overscroll-contain p-3 outline-none [scrollbar-gutter:stable]">
          <PdfStudioPrefillPanel fields={prefillFields} failed={prefillFailed} snippets={snippets} onPlaceSignature={onPlaceSignature} onNewSignature={onNewSignature} onInsert={onInsertPrefill} />
        </TabsContent>
        <TabsContent value="history" className="min-h-0 flex-1 overflow-y-auto overscroll-contain p-3 outline-none [scrollbar-gutter:stable]">
          {operations.length === 0 ? <Note>No edits yet. Edits show at once and are kept when you save.</Note> : null}
          <ol className="space-y-0.5">
            {operations.map((operation, index) => (
              <li key={index}>
                <button
                  type="button"
                  onClick={() => goTo(index + 1)}
                  aria-current={index + 1 === step ? "step" : undefined}
                  className={cn(
                    "flex w-full items-baseline gap-2 rounded-md px-2 py-1.5 text-left font-ui text-[12px] leading-[18px] outline-none hover:bg-[var(--bg-hover)] focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[var(--border-brand)]",
                    index < step ? "text-[var(--text-primary)]" : "text-[var(--text-tertiary)] line-through",
                    index + 1 === step && "bg-[color-mix(in_srgb,var(--brand)_10%,transparent)]",
                  )}
                >
                  <span className="w-7 shrink-0 font-ui text-[11px] tabular-nums text-[var(--text-tertiary)]">p{pageOf(operation) || "–"}</span>
                  <span className="min-w-0 flex-1">{describe(operation)}</span>
                </button>
              </li>
            ))}
          </ol>
        </TabsContent>
      </Tabs>
    </aside>
  );
}

function selectionBounds(selection: ObjectSelection) {
  const rect = selectionRect(selection);
  return `${rect.x},${rect.y},${rect.width},${rect.height}`;
}
