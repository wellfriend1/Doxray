"use client";

import * as React from "react";
import { PenLine } from "lucide-react";

import { Segmented } from "@/components/ui/segmented";
import type { PdfEngineClient } from "@/components/document-editor/pdf-studio/pdf-engine-client";
import { PdfStudioColorPicker } from "@/components/document-editor/pdf-studio/pdf-studio-color-picker";
import { fontLabel, registerEngineFont } from "@/components/document-editor/pdf-studio/pdf-font-library";
import { paragraphLogical, paragraphStyle } from "@/components/document-editor/pdf-studio/pdf-studio-overlay";
import { ALIGN_OPTIONS, ActionButton, COLOR_SETTLE_MS, DEFAULT_FONT, FontRows, Note, NumberField, Row, Section } from "@/components/document-editor/pdf-studio/pdf-studio-properties";
import type { EditorOperation, FontCatalogEntry, PageTextLayout, Rgb } from "@/components/document-editor/pdf-studio/pdf-studio-types";

const chars = (value: string) => Array.from(value);

/** The selected paragraph: its source fonts and the restyle form (restyleText). */
export function ParagraphProperties({
  page,
  index,
  layout,
  fonts,
  engine,
  busy,
  apply,
  onEditText,
}: {
  page: number;
  index: number;
  layout: PageTextLayout;
  fonts: FontCatalogEntry[];
  engine: PdfEngineClient | null;
  busy: boolean;
  apply: (operation: EditorOperation) => Promise<boolean>;
  onEditText: () => void;
}) {
  const paragraph = layout.paragraphs[index];
  const sources = React.useMemo(() => {
    const resources = new Map<string, number>();
    for (const glyph of layout.glyphs) {
      if (glyph.range[0] >= paragraph.range[0] && glyph.range[1] <= paragraph.range[1] && glyph.text.trim()) resources.set(glyph.font_resource, glyph.font_size);
    }
    return [...resources.entries()].map(([resource, size]) => ({ resource, size, font: layout.fonts.find((candidate) => candidate.resource === resource) ?? null }));
  }, [layout, paragraph]);
  const style = paragraphStyle(layout, index);
  const dominant = layout.fonts.find((candidate) => candidate.resource === style.resource);
  const [font, setFontState] = React.useState(dominant?.libraryMatch?.font ?? DEFAULT_FONT);
  const [size, setSizeState] = React.useState(Math.round(style.size * 10) / 10);
  const [color, setColorState] = React.useState<Rgb>({ r: 0, g: 0, b: 0 });
  const [align, setAlignState] = React.useState<"left" | "center" | "right">("left");
  const [lineHeight, setLineHeightState] = React.useState(1.2);

  /**
   * QF-9040: every change applies at once, as its own edit that sets only what changed (the paragraph keeps its
   * other styles), instead of waiting for an Apply button.
   */
  async function restyle(change: { font?: string; size?: number; color?: Rgb; align?: "left" | "center" | "right"; lineHeight?: number }) {
    const face = change.font ?? font;
    const entry = fonts.find((candidate) => candidate.id === face);
    if (entry && engine) await registerEngineFont(engine, entry);
    await apply({
      op: "restyleText",
      page,
      start: paragraph.range[0],
      end: paragraph.range[1],
      expected: chars(layout.text).slice(paragraph.range[0], paragraph.range[1]).join(""),
      font: face,
      ...("size" in change ? { size: change.size } : {}),
      ...("color" in change ? { color: change.color } : {}),
      ...("align" in change ? { align: change.align } : {}),
      ...("lineHeight" in change ? { lineHeight: change.lineHeight } : {}),
    });
  }
  const setFont = (next: string) => {
    setFontState(next);
    void restyle({ font: next });
  };
  const setSize = (next: number) => {
    setSizeState(next);
    void restyle({ size: next });
  };
  const setAlign = (next: "left" | "center" | "right") => {
    setAlignState(next);
    void restyle({ align: next });
  };
  const setLineHeight = (next: number) => {
    setLineHeightState(next);
    void restyle({ lineHeight: next });
  };
  // A colour dragged in the picker applies once it rests, as one edit.
  const colorTimer = React.useRef<number | null>(null);
  React.useEffect(() => () => {
    if (colorTimer.current) window.clearTimeout(colorTimer.current);
  }, []);
  const setColor = (next: Rgb) => {
    setColorState(next);
    if (colorTimer.current) window.clearTimeout(colorTimer.current);
    colorTimer.current = window.setTimeout(() => {
      colorTimer.current = null;
      void restyle({ color: next });
    }, COLOR_SETTLE_MS);
  };

  return (
    <>
      <Section title="Text" action={<span className="truncate font-ui text-[11px] text-[var(--text-tertiary)]">Page {page}</span>}>
        <p className="line-clamp-3 rounded-md bg-[var(--bg-surface)] px-2 py-1.5 font-ui text-[12px] leading-[18px] text-[var(--text-secondary)]">{paragraphLogical(layout, index) || "(empty paragraph)"}</p>
        <ActionButton icon={PenLine} onClick={onEditText} disabled={busy || !layout.editable}>
          Edit this text
        </ActionButton>
      </Section>
      <Section title="Font">
        <FontRows fonts={fonts} font={font} onFont={setFont} size={size} onSize={setSize} disabled={busy} />
        <PdfStudioColorPicker density="toolbar" label="Colour" value={color} onChange={setColor} />
      </Section>
      <Section title="Paragraph">
        <Row label="Align">
          <Segmented density="toolbar" ariaLabel="Paragraph alignment" semantics="radio" value={align} onChange={setAlign} options={ALIGN_OPTIONS} />
        </Row>
        <Row label="Line">
          <NumberField label="Line spacing percent" value={Math.round(lineHeight * 100)} min={80} max={300} step={5} decimals={0} suffix="%" onCommit={(value) => setLineHeight(value / 100)} disabled={busy} />
        </Row>
        <Row label="Character">
          <NumberField label="Character spacing (not supported yet)" value={0} suffix="pt" disabled onCommit={() => undefined} />
        </Row>
        <Note>Changes apply to the whole paragraph at once. To style a few words, drag across them with Edit Text.</Note>
      </Section>
      <Section title="Fonts in this paragraph">
        {sources.map(({ resource, size: sourceSize, font: source }) => {
          const match = source?.libraryMatch ? fonts.find((entry) => entry.id === source.libraryMatch?.font) : null;
          return (
            <div key={resource} className="font-ui text-[12px] leading-[18px]">
              <p className="font-semibold text-[var(--text-primary)]">
                {source?.family || resource} · {Math.round(sourceSize * 10) / 10} pt
              </p>
              <p className="text-[var(--text-secondary)]">
                {source ? `${source.subtype}${source.embedded ? ", embedded" : ", not embedded"}${source.subset ? " subset" : ""}` : "Font"} · kept when you edit
              </p>
              {source?.libraryMatch ? (
                <p className="text-[var(--text-tertiary)]">
                  Missing characters use {match ? fontLabel(match) : source.libraryMatch.font}
                  {source.libraryMatch.kind === "metric" ? " (metric-compatible)" : source.libraryMatch.kind === "exact" ? " (same family)" : " (closest style)"}
                </p>
              ) : null}
            </div>
          );
        })}
      </Section>
    </>
  );
}
