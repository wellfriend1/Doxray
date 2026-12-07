"use client";

import * as React from "react";
import { FileUp, MapPin, Plus, Trash2 } from "lucide-react";

import { SIGNER_COLOURS } from "@/components/dashboard/signature-placement";
import { EdgeState, middleEllipsis, usePdfProbe, type EdgeCase } from "@/components/tool-workspace/edge-states";
import { usePdfDocument, usePdfPageCanvas, type PdfDocument } from "@/components/tool-workspace/media";
import { usePageSize } from "@/components/tool-workspace/page-stage";
import { PreviewViewport, previewScale } from "@/components/tool-workspace/preview-viewport";
import { RegionBox } from "@/components/tool-workspace/region-box";
import { PreciseNumber, PreciseSettings } from "@/components/tool-workspace/workspace-controls";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { ocrFieldLabel } from "@/lib/ocr/document";
import type { ZoomMode } from "@/lib/tool-workspace/session";
import { cn } from "@/lib/utils";

/**
 * QF-3422: an OCR template drawn on a real sample page. The person opens one
 * document like the ones they will upload, draws a box around each value
 * (drag to move, handles to resize, zoom, fit, pages and thumbnails), names
 * it and picks its kind. The template is an ordinary Extract schema
 * (`POST /api/ocr/v1/templates { name, schema }`): each field's description
 * says where it sits on the page, which the extractor reads with the field,
 * and `x-wellfriend-zone` keeps the box so the template opens on a sample
 * again. Typed box values and the plain-text forms live in Precise settings.
 */

export type OcrZoneType = "string" | "number" | "money" | "date" | "boolean";
export type OcrZone = { page: number; xPercent: number; yPercent: number; widthPercent: number; heightPercent: number };
export type OcrZoneField = { id: string; label: string; type: OcrZoneType; zone: OcrZone | null };

export const OCR_ZONE_TYPES: ReadonlyArray<{ value: OcrZoneType; label: string }> = [
  { value: "string", label: "Text" },
  { value: "number", label: "Number" },
  { value: "money", label: "Amount" },
  { value: "date", label: "Date" },
  { value: "boolean", label: "Yes / no" },
];

/** The API's field cap (`wf-ocr` `schema::MAX_FIELDS`) and the samples this page opens. */
export const OCR_ZONE_MAX_FIELDS = 60;
export const OCR_ZONE_SAMPLE_TYPES = ["application/pdf", "image/png", "image/jpeg", "image/webp"] as const;
export const OCR_ZONE_SAMPLE_MAX_BYTES = 50 * 1024 * 1024;

const clamp = (value: number, min: number, max: number) => Math.min(max, Math.max(min, value));
const round1 = (value: number) => Math.round(value * 10) / 10;

/** A field's name in the schema: snake_case from its label, starting with a letter, at most 64 characters. */
export function ocrZoneKey(label: string): string {
  const base = label.normalize("NFKD").replace(/[̀-ͯ]/g, "").toLowerCase().replace(/[^a-z0-9]+/g, "_").replace(/^_+|_+$/g, "");
  const key = /^[a-z]/.test(base) ? base : `field_${base}`.replace(/_+$/, "");
  return key.slice(0, 64).replace(/_+$/, "") || "field";
}

/** Where a box sits, in words the extractor reads with the field ("page 1, top right: 62–94 % across, 6–11 % down"). */
export function ocrZoneWhere(zone: OcrZone): string {
  const middleX = zone.xPercent + zone.widthPercent / 2;
  const middleY = zone.yPercent + zone.heightPercent / 2;
  const across = middleX < 34 ? "left" : middleX > 66 ? "right" : "centre";
  const down = middleY < 34 ? "top" : middleY > 66 ? "bottom" : "middle";
  const area = down === "middle" && across === "centre" ? "middle" : `${down} ${across}`.replace("middle ", "");
  const span = (from: number, size: number) => `${Math.round(from)}–${Math.round(from + size)} %`;
  return `It is on page ${zone.page}, ${area} of the page (${span(zone.xPercent, zone.widthPercent)} across, ${span(zone.yPercent, zone.heightPercent)} down).`;
}

/** The Extract schema of the drawn fields: one property per field, its kind, where it is, and the box itself. */
export function ocrZonesSchema(fields: readonly OcrZoneField[]): { type: "object"; properties: Record<string, Record<string, unknown>> } {
  const properties: Record<string, Record<string, unknown>> = {};
  for (const field of fields) {
    const base = ocrZoneKey(field.label);
    let key = base;
    for (let n = 2; key in properties; n += 1) key = `${base.slice(0, 60)}_${n}`;
    const label = field.label.trim();
    properties[key] = {
      type: field.type,
      title: label,
      description: field.zone ? `${label}. ${ocrZoneWhere(field.zone)}` : label,
      ...(field.zone ? { "x-wellfriend-zone": { page: field.zone.page, x: field.zone.xPercent, y: field.zone.yPercent, width: field.zone.widthPercent, height: field.zone.heightPercent } } : {}),
    };
  }
  return { type: "object", properties };
}

const isRecord = (value: unknown): value is Record<string, unknown> => Boolean(value) && typeof value === "object" && !Array.isArray(value);

/**
 * The drawn fields of a saved schema, or null when it holds something boxes
 * can't show (a table, a list of choices): such a template is edited as text.
 */
export function ocrZoneFieldsFromSchema(schema: unknown): OcrZoneField[] | null {
  if (schema == null) return [];
  if (!isRecord(schema) || !isRecord(schema.properties)) return null;
  const fields: OcrZoneField[] = [];
  for (const [key, spec] of Object.entries(schema.properties)) {
    if (!isRecord(spec) || Array.isArray(spec.enum)) return null;
    const raw = spec.format === "date" ? "date" : typeof spec.type === "string" ? spec.type : "string";
    const type = raw === "integer" ? "number" : raw;
    if (!OCR_ZONE_TYPES.some((option) => option.value === type)) return null;
    const box = isRecord(spec["x-wellfriend-zone"]) ? spec["x-wellfriend-zone"] : null;
    const number = (value: unknown) => (typeof value === "number" && Number.isFinite(value) ? value : null);
    const zone = box && number(box.page) && number(box.x) !== null && number(box.y) !== null && number(box.width) && number(box.height)
      ? { page: Math.max(1, Math.round(number(box.page)!)), xPercent: clamp(number(box.x)!, 0, 99), yPercent: clamp(number(box.y)!, 0, 99), widthPercent: clamp(number(box.width)!, 1, 100), heightPercent: clamp(number(box.height)!, 1, 100) }
      : null;
    fields.push({ id: `zone-${key}`, label: typeof spec.title === "string" && spec.title.trim() ? spec.title.trim() : ocrFieldLabel(key), type: type as OcrZoneType, zone });
  }
  return fields;
}

/** What still stops the drawn template from being saved, in words, or null. */
export function ocrZonesProblem(fields: readonly OcrZoneField[]): string | null {
  if (!fields.length) return "Add a field: draw a box around a value on the sample.";
  if (fields.length > OCR_ZONE_MAX_FIELDS) return `A template takes at most ${OCR_ZONE_MAX_FIELDS} fields.`;
  const unnamed = fields.findIndex((field) => !field.label.trim());
  if (unnamed >= 0) return `Name field ${unnamed + 1}.`;
  const unplaced = fields.find((field) => !field.zone);
  if (unplaced) return `Place “${unplaced.label.trim()}” on the sample.`;
  return null;
}

/** A new field's box: stacked down the page so new boxes don't cover each other. */
export function defaultZone(index: number, page: number): OcrZone {
  return { page, xPercent: 8 + (index % 3) * 30, yPercent: clamp(8 + Math.floor(index / 3) * 10, 4, 88), widthPercent: 26, heightPercent: 5 };
}

type Sample = { file: File; url: string; kind: "pdf" | "image" };

function sampleProblem(file: File): EdgeCase | null {
  if (!OCR_ZONE_SAMPLE_TYPES.includes(file.type as (typeof OCR_ZONE_SAMPLE_TYPES)[number]) && !/\.(pdf|png|jpe?g|webp)$/i.test(file.name)) return "wrong-type";
  if (file.size === 0) return "empty";
  if (file.size > OCR_ZONE_SAMPLE_MAX_BYTES) return "too-large";
  return null;
}

/** The sample's pages: a PDF through pdf.js (its probe gives the designed states), an image as one page. */
function useSample(sample: Sample | null) {
  const pdfBlob = sample?.kind === "pdf" ? sample.file : null;
  const probe = usePdfProbe(pdfBlob);
  const { doc, pages, error } = usePdfDocument(probe?.state === "ok" ? pdfBlob : null);
  const [image, setImage] = React.useState<{ url: string; width: number; height: number } | null>(null);
  const [imageFailed, setImageFailed] = React.useState(false);
  React.useEffect(() => {
    setImage(null);
    setImageFailed(false);
    if (sample?.kind !== "image") return;
    const element = new Image();
    element.onload = () => setImage({ url: sample.url, width: element.naturalWidth, height: element.naturalHeight });
    element.onerror = () => setImageFailed(true);
    element.src = sample.url;
  }, [sample]);
  const blocked: EdgeCase | null = !sample ? null
    : sample.kind === "image" ? (imageFailed ? "corrupted" : null)
    : probe?.state === "encrypted" || probe?.state === "corrupted" || probe?.state === "empty" || probe?.state === "reader-unavailable" ? probe.state
    : probe?.state === "not-pdf" ? "wrong-type"
    : error ? (/password/i.test(error) ? "encrypted" : "corrupted") : null;
  return { doc, pages: sample?.kind === "image" ? (image ? 1 : 0) : pages, image, blocked, reading: Boolean(sample) && !blocked && (sample?.kind === "image" ? !image : !doc) };
}

export function OcrTemplateZones({ fields, onFields, disabled = false, preciseExtra }: { fields: OcrZoneField[]; onFields: (fields: OcrZoneField[]) => void; disabled?: boolean; /** More precise settings (the template written as text) below the box values. */ preciseExtra?: React.ReactNode }) {
  const [sample, setSample] = React.useState<Sample | null>(null);
  const [problem, setProblem] = React.useState<EdgeCase | null>(null);
  const [page, setPage] = React.useState(1);
  const [zoom, setZoom] = React.useState<ZoomMode>("fit");
  const [active, setActive] = React.useState<string | null>(fields[0]?.id ?? null);
  const [dragOver, setDragOver] = React.useState(false);
  const input = React.useRef<HTMLInputElement | null>(null);
  const labels = React.useRef(new Map<string, HTMLInputElement>());
  const view = useSample(sample);
  const pages = Math.max(1, view.pages);
  const current = clamp(page, 1, pages);
  const measured = usePageSize(view.doc, current);
  const size = sample?.kind === "image" ? (view.image ? { width: view.image.width, height: view.image.height } : null) : measured?.size ?? null;
  const selected = fields.find((field) => field.id === active) ?? null;

  React.useEffect(() => () => { if (sample) URL.revokeObjectURL(sample.url); }, [sample]);

  function open(file: File | undefined) {
    if (!file) return;
    const refused = sampleProblem(file);
    setProblem(refused);
    if (refused) return;
    setSample({ file, url: URL.createObjectURL(file), kind: file.type === "application/pdf" || /\.pdf$/i.test(file.name) ? "pdf" : "image" });
    setPage(1);
    setZoom("fit");
  }

  function change(id: string, patch: Partial<OcrZoneField>) {
    onFields(fields.map((field) => (field.id === id ? { ...field, ...patch } : field)));
  }

  function add() {
    if (fields.length >= OCR_ZONE_MAX_FIELDS) return;
    const id = `zone-${Date.now().toString(36)}-${fields.length}`;
    onFields([...fields, { id, label: "", type: "string", zone: sample && !view.blocked ? defaultZone(fields.length, current) : null }]);
    setActive(id);
    window.requestAnimationFrame(() => labels.current.get(id)?.focus());
  }

  const placedOnPage = (pageNo: number) => fields.some((field) => field.zone?.page === pageNo);
  const blocked = problem ?? view.blocked;
  const chooseAnother = () => { setProblem(null); setSample(null); input.current?.click(); };

  return (
    <div className="grid min-w-0 gap-3" data-ui="ocr-template-zones">
      <Input ref={input} type="file" accept={`${OCR_ZONE_SAMPLE_TYPES.join(",")},.pdf,.png,.jpg,.jpeg,.webp`} className="sr-only" tabIndex={-1} aria-label="Choose a sample document" onChange={(event) => { open(event.target.files?.[0]); event.target.value = ""; }} />
      <div className="grid min-w-0 gap-3 lg:grid-cols-[minmax(0,1fr)_320px]">
        <div
          className={cn("relative h-[520px] min-w-0 overflow-hidden rounded-lg border bg-[var(--bg-hover)] max-md:h-[420px]", dragOver ? "border-[var(--border-brand)] ring-2 ring-[var(--border-brand)]" : "border-[var(--border-default)]")}
          onDragOver={(event) => { event.preventDefault(); setDragOver(true); }}
          onDragLeave={() => setDragOver(false)}
          onDrop={(event) => { event.preventDefault(); setDragOver(false); open(event.dataTransfer.files?.[0]); }}
          data-ui="ocr-zone-stage"
        >
          {blocked ? (
            <EdgeState kind={blocked} detail={sample ? middleEllipsis(sample.file.name, 48) : null} onRetry={chooseAnother} retryLabel="Choose another sample" />
          ) : !sample ? (
            <div className="flex h-full flex-col items-center justify-center gap-3 p-6 text-center" data-ui="ocr-zone-empty">
              <span className="flex h-14 w-14 items-center justify-center rounded-full bg-[var(--bg-elevated)] text-[var(--text-brand)] shadow-[var(--shadow-xs)]"><FileUp size={24} aria-hidden="true" /></span>
              <p className="font-display text-[17px] font-semibold text-[var(--text-primary)]">Open a sample document</p>
              <p className="max-w-sm font-ui text-[13px] leading-5 text-[var(--text-secondary)]">One invoice, form or receipt like the ones you will upload. Drop it here or choose it; it stays in this browser and is not uploaded or charged.</p>
              <Button type="button" onClick={() => input.current?.click()} disabled={disabled}><FileUp size={15} aria-hidden="true" /> Choose a sample</Button>
              <p className="font-ui text-[12px] text-[var(--text-tertiary)]">PDF, PNG, JPEG or WebP, up to {OCR_ZONE_SAMPLE_MAX_BYTES / (1024 * 1024)} MB</p>
            </div>
          ) : (
            <PreviewViewport label="The sample document: drag each field's box onto its value" zoom={zoom} onZoom={setZoom} pager={pages > 1 ? { page: current, total: pages, onPage: setPage } : null}>
              {(zone) => {
                const scale = previewScale(zoom, size, zone);
                if (!size || !scale || view.reading) return <span className="h-[360px] w-[260px] animate-pulse bg-[var(--bg-page)]" aria-busy="true" aria-label="Opening the sample" />;
                return <ZonePage doc={view.doc} image={view.image?.url ?? null} page={current} width={size.width * scale} height={size.height * scale} fields={fields} selected={selected?.id ?? null} onSelect={setActive} onZone={(id, next) => change(id, { zone: next })} disabled={disabled} />;
              }}
            </PreviewViewport>
          )}
        </div>
        <div className="grid min-w-0 content-start gap-2" data-ui="ocr-zone-fields">
          <div className="flex min-w-0 flex-wrap items-center justify-between gap-2">
            <p className="wf-field-label">Fields <span className="font-semibold text-[var(--text-tertiary)]">{fields.length} of {OCR_ZONE_MAX_FIELDS}</span></p>
            <span className="flex gap-1.5">
              {sample ? <Button type="button" size="sm" variant="ghost" onClick={() => input.current?.click()} disabled={disabled} title={sample.file.name}>Change sample</Button> : null}
              <Button type="button" size="sm" variant="secondary" onClick={add} disabled={disabled || fields.length >= OCR_ZONE_MAX_FIELDS}><Plus size={14} aria-hidden="true" /> Add field</Button>
            </span>
          </div>
          {fields.length ? (
            <ol className="grid min-w-0 gap-2" aria-label="Fields to read">
              {fields.map((field, index) => {
                const colour = SIGNER_COLOURS[index % SIGNER_COLOURS.length];
                const isActive = selected?.id === field.id;
                return (
                  <li key={field.id} className={cn("grid min-w-0 gap-2 rounded-lg border p-2.5", isActive ? "border-[var(--border-brand)] bg-[var(--brand-subtle)]/50" : "border-[var(--border-default)] bg-[var(--bg-page)]")} onFocusCapture={() => setActive(field.id)} onPointerDown={() => setActive(field.id)} data-ui="ocr-zone-field">
                    <div className="flex min-w-0 items-center gap-2">
                      <span aria-hidden="true" className="h-3 w-3 shrink-0 rounded-full" style={{ background: colour }} />
                      <Input ref={(node) => { if (node) labels.current.set(field.id, node); else labels.current.delete(field.id); }} value={field.label} onChange={(event) => change(field.id, { label: event.target.value.slice(0, 80) })} placeholder="Name, such as Invoice number" aria-label={`Name of field ${index + 1}`} disabled={disabled} className="min-w-0 flex-1" />
                      <Button type="button" size="icon" variant="ghost" aria-label={`Remove ${field.label.trim() || `field ${index + 1}`}`} disabled={disabled} onClick={() => onFields(fields.filter((item) => item.id !== field.id))}><Trash2 size={15} aria-hidden="true" /></Button>
                    </div>
                    <div role="radiogroup" aria-label={`Kind of ${field.label.trim() || `field ${index + 1}`}`} className="flex flex-wrap gap-1">
                      {OCR_ZONE_TYPES.map((option) => (
                        <Button key={option.value} type="button" variant="ghost" size="sm" role="radio" aria-checked={field.type === option.value} disabled={disabled} onClick={() => change(field.id, { type: option.value })} className={cn("h-auto min-h-8 rounded-full border px-2.5 font-ui text-[12px] font-semibold", field.type === option.value ? "border-[var(--border-brand)] bg-[var(--brand-subtle)] text-[var(--text-brand)]" : "border-[var(--border-default)] bg-[var(--bg-page)] text-[var(--text-secondary)] hover:bg-[var(--bg-hover)]")}>{option.label}</Button>
                      ))}
                    </div>
                    <div className="flex min-w-0 flex-wrap items-center gap-2 font-ui text-[12px] font-semibold text-[var(--text-secondary)]">
                      {field.zone ? <Button type="button" variant="ghost" size="sm" className="h-auto min-h-8 px-1 font-ui text-[12px] font-semibold underline-offset-2 hover:underline" onClick={() => { setActive(field.id); setPage(field.zone!.page); }}>On page {field.zone.page}</Button> : <span className="text-[var(--text-danger)]">Not on the sample yet</span>}
                      {sample && !blocked && (!field.zone || field.zone.page !== current) ? (
                        <Button type="button" size="sm" variant="ghost" disabled={disabled} onClick={() => change(field.id, { zone: field.zone ? { ...field.zone, page: current } : defaultZone(index, current) })}><MapPin size={13} aria-hidden="true" /> Place on page {current}</Button>
                      ) : null}
                    </div>
                  </li>
                );
              })}
            </ol>
          ) : (
            <p className="rounded-lg border border-dashed border-[var(--border-default)] p-3 font-ui text-[13px] leading-5 text-[var(--text-secondary)]">Add a field for each value you want, such as the invoice number, the date and the total, then drag its box onto the value on the sample.</p>
          )}
          {view.pages > 1 && view.doc ? <Thumbnails doc={view.doc} pages={view.pages} current={current} marked={placedOnPage} onPage={setPage} /> : null}
        </div>
      </div>
      <PreciseSettings summary={selected?.zone ? `${selected.label.trim() || "Field"}: page ${selected.zone.page}` : "Box values, or write it as text"}>
        {selected?.zone ? (
          <div className="grid grid-cols-2 gap-3 sm:grid-cols-5" data-ui="ocr-zone-precise">
            <PreciseNumber label="Page" unit="page" value={selected.zone.page} min={1} max={pages} disabled={disabled} onChange={(value) => change(selected.id, { zone: { ...selected.zone!, page: value } })} />
            <PreciseNumber measure="percent" label="Left" unit="%" value={selected.zone.xPercent} min={0} max={100 - selected.zone.widthPercent} step={0.1} disabled={disabled} onChange={(value) => change(selected.id, { zone: { ...selected.zone!, xPercent: value } })} />
            <PreciseNumber measure="percent" label="Top" unit="%" value={selected.zone.yPercent} min={0} max={100 - selected.zone.heightPercent} step={0.1} disabled={disabled} onChange={(value) => change(selected.id, { zone: { ...selected.zone!, yPercent: value } })} />
            <PreciseNumber measure="percent" label="Width" unit="%" value={selected.zone.widthPercent} min={1} max={100 - selected.zone.xPercent} step={0.1} disabled={disabled} onChange={(value) => change(selected.id, { zone: { ...selected.zone!, widthPercent: value } })} />
            <PreciseNumber measure="percent" label="Height" unit="%" value={selected.zone.heightPercent} min={1} max={100 - selected.zone.yPercent} step={0.1} disabled={disabled} onChange={(value) => change(selected.id, { zone: { ...selected.zone!, heightPercent: value } })} />
          </div>
        ) : null}
        {preciseExtra}
      </PreciseSettings>
    </div>
  );
}

function Thumbnail({ doc, page, active, marked, onPage }: { doc: PdfDocument; page: number; active: boolean; marked: boolean; onPage: (page: number) => void }) {
  const { ref } = usePdfPageCanvas(doc, page, 52);
  return (
    <Button type="button" variant="ghost" onClick={() => onPage(page)} aria-label={`Page ${page}${marked ? ", has fields" : ""}`} aria-pressed={active} className={cn("relative h-auto shrink-0 overflow-hidden rounded-md border-2 bg-white p-0", active ? "border-[var(--border-brand)]" : "border-[var(--border-default)]")}>
      <canvas ref={ref} aria-hidden="true" className="block w-[52px]" />
      <span className="absolute bottom-0 right-0 rounded-tl bg-[var(--bg-elevated)] px-1 font-mono text-[11px] font-bold">{page}</span>
      {marked ? <span aria-hidden="true" className="absolute right-1 top-1 h-2 w-2 rounded-full bg-[var(--brand)]" /> : null}
    </Button>
  );
}

function Thumbnails({ doc, pages, current, marked, onPage }: { doc: PdfDocument; pages: number; current: number; marked: (page: number) => boolean; onPage: (page: number) => void }) {
  return (
    <div className="grid min-w-0 gap-1.5">
      <p className="wf-field-label">Pages</p>
      <div className="flex min-w-0 gap-1.5 overflow-x-auto pb-1" role="group" aria-label="Sample pages" data-ui="ocr-zone-thumbnails">
        {Array.from({ length: Math.min(pages, 60) }, (_, index) => <Thumbnail key={index} doc={doc} page={index + 1} active={current === index + 1} marked={marked(index + 1)} onPage={onPage} />)}
      </div>
    </div>
  );
}

function PdfLayer({ doc, page, width }: { doc: PdfDocument; page: number; width: number }) {
  const { ref } = usePdfPageCanvas(doc, page, width);
  return <canvas ref={ref} aria-hidden="true" className="block h-full w-full" />;
}

function ZonePage({ doc, image, page, width, height, fields, selected, onSelect, onZone, disabled }: { doc: PdfDocument | null; image: string | null; page: number; width: number; height: number; fields: OcrZoneField[]; selected: string | null; onSelect: (id: string) => void; onZone: (id: string, zone: OcrZone) => void; disabled: boolean }) {
  return (
    <div className="relative shrink-0 bg-white shadow-[0_2px_8px_color-mix(in_srgb,var(--text-primary)_16%,transparent)]" style={{ width, height }} data-ui="ocr-zone-page">
      {/* eslint-disable-next-line @next/next/no-img-element */}
      {image ? <img src={image} alt="" aria-hidden="true" draggable={false} className="block h-full w-full select-none" /> : doc ? <PdfLayer doc={doc} page={page} width={width} /> : null}
      {fields.map((field, index) => {
        if (!field.zone || field.zone.page !== page) return null;
        const colour = SIGNER_COLOURS[index % SIGNER_COLOURS.length];
        const region = { x: (field.zone.xPercent / 100) * width, y: (field.zone.yPercent / 100) * height, width: (field.zone.widthPercent / 100) * width, height: (field.zone.heightPercent / 100) * height };
        const name = field.label.trim() || `Field ${index + 1}`;
        return (
          <div key={field.id} className="pointer-events-none absolute inset-0" onPointerDownCapture={() => onSelect(field.id)}>
            <span aria-hidden="true" className={cn("pointer-events-none absolute flex items-start overflow-hidden rounded-[2px] px-1 font-ui text-[11px] font-bold", selected === field.id && "shadow-[0_0_0_3px_color-mix(in_srgb,var(--brand)_25%,transparent)]")} style={{ left: region.x, top: region.y, width: region.width, height: region.height, background: `color-mix(in srgb, ${colour} 14%, transparent)`, color: colour, outline: `2px solid ${colour}` }} data-ui="ocr-zone-box">
              <span className="truncate">{name}</span>
            </span>
            <RegionBox
              region={region}
              bounds={{ width, height }}
              label={`${name} box`}
              readout={`${name} · page ${page}`}
              disabled={disabled}
              allowDraw={false}
              dim={false}
              layered
              onChange={(next, phase) => {
                if (phase === "start") return;
                const zone = { page, xPercent: round1((next.x / width) * 100), yPercent: round1((next.y / height) * 100), widthPercent: round1((next.width / width) * 100), heightPercent: round1((next.height / height) * 100) };
                zone.widthPercent = clamp(zone.widthPercent, 1, 100 - zone.xPercent);
                zone.heightPercent = clamp(zone.heightPercent, 1, 100 - zone.yPercent);
                onZone(field.id, zone);
              }}
            />
          </div>
        );
      })}
    </div>
  );
}
