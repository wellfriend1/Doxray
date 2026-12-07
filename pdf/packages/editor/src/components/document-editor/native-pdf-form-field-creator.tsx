"use client";

import * as React from "react";

import type { PdfBox, PdfFormCreationSelector, PdfFormFieldKind } from "@/components/document-editor/native-pdf-editor-contracts";
import type { NativePdfEditablePage } from "@/components/document-editor/native-pdf-page-geometry";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { PremiumSelect } from "@/components/ui/premium-select";
import { Textarea } from "@/components/ui/textarea";

export type NativePdfFormFieldCreation = Readonly<{
  selector: PdfFormCreationSelector;
  name: string;
  label: string | null;
  kind: PdfFormFieldKind;
  value: string | null;
  options: string[];
  widgets: Array<{
    page: { pageNumber: number; pageObject: { number: number; generation: number } };
    rectangle: PdfBox;
    exportValue: string | null;
  }>;
  required: boolean;
}>;

type GeometryDraft = Readonly<{ left: string; bottom: string; right: string; top: string }>;

function defaultGeometry(page: NativePdfEditablePage, kind: PdfFormFieldKind): GeometryDraft {
  const left = page.mediaBox.left + 36;
  const top = page.mediaBox.top - 36;
  const width = kind === "CHECKBOX" || kind === "RADIO" ? 24 : 180;
  const height = kind === "SIGNATURE" ? 48 : 24;
  return { left: String(left), bottom: String(top - height), right: String(left + width), top: String(top) };
}

function parseBox(draft: GeometryDraft, page: NativePdfEditablePage, widgetCount: number): PdfBox[] | null {
  const number = (value: string) => value.trim() === "" ? Number.NaN : Number(value);
  const base = { left: number(draft.left), bottom: number(draft.bottom), right: number(draft.right), top: number(draft.top) };
  const width = base.right - base.left;
  const height = base.top - base.bottom;
  if (Object.values(base).some((value) => !Number.isFinite(value) || Math.abs(value) > 100_000)
    || width < 1 || width > 20_000 || height < 1 || height > 20_000) return null;
  const boxes = Array.from({ length: widgetCount }, (_, index) => ({
    left: base.left + index * (width + 12),
    bottom: base.bottom,
    right: base.right + index * (width + 12),
    top: base.top,
  }));
  return boxes.every((box) => box.left >= page.mediaBox.left
    && box.bottom >= page.mediaBox.bottom
    && box.right <= page.mediaBox.right
    && box.top <= page.mediaBox.top) ? boxes : null;
}

const kindOptions = [
  { value: "TEXT", label: "Text", description: "A box people type into." },
  { value: "CHECKBOX", label: "Checkbox", description: "A box people tick." },
  { value: "RADIO", label: "Radio group", description: "One choice from several options, placed side by side." },
  { value: "DROPDOWN", label: "Dropdown", description: "A list people choose one option from." },
  { value: "SIGNATURE", label: "Signature field", description: "An empty box where a signer signs." },
] satisfies Array<{ value: PdfFormFieldKind; label: string; description: string }>;

export function NativePdfFormFieldCreator({
  selector,
  pages,
  saving,
  disabled,
  requiresSignatureConfirmation,
  signatureConfirmed,
  onSignatureConfirmed,
  onSubmit,
}: {
  selector: PdfFormCreationSelector;
  pages: readonly NativePdfEditablePage[];
  saving: boolean;
  disabled: boolean;
  requiresSignatureConfirmation: boolean;
  signatureConfirmed: boolean;
  onSignatureConfirmed: (confirmed: boolean) => void;
  onSubmit: (creation: NativePdfFormFieldCreation) => void;
}) {
  const [name, setName] = React.useState("");
  const [label, setLabel] = React.useState("");
  const [kind, setKind] = React.useState<PdfFormFieldKind>("TEXT");
  const [pageIndex, setPageIndex] = React.useState(0);
  const [value, setValue] = React.useState("");
  const [optionsText, setOptionsText] = React.useState("");
  const [required, setRequired] = React.useState(false);
  const page = pages[pageIndex] ?? pages[0]!;
  const [geometry, setGeometry] = React.useState<GeometryDraft>(() => defaultGeometry(page, "TEXT"));
  const options = optionsText.split(/\r?\n/).map((option) => option.trim()).filter(Boolean);
  const buttonKind = kind === "CHECKBOX" || kind === "RADIO";
  const widgetCount = kind === "RADIO" ? options.length : 1;
  const boxes = parseBox(geometry, page, widgetCount);
  const nameValid = name.trim() === name && name.length > 0 && name.length <= 1_024
    && new TextEncoder().encode(name).byteLength <= 1_024
    && !name.includes(".") && !/[\u0000-\u001f\u007f]/.test(name);
  const labelValid = label === "" || (label.trim() === label && label.length <= 512
    && new TextEncoder().encode(label).byteLength <= 2_048
    && !/[\u0000-\u001f\u007f]/.test(label));
  const optionsValid = new Set(options).size === options.length
    && options.length <= 64
    && options.every((option) => /^[\x20-\x7e]+$/.test(option) && new TextEncoder().encode(option).byteLength <= 256);
  const kindValid = kind === "TEXT" || kind === "SIGNATURE"
    ? options.length === 0
    : kind === "CHECKBOX"
      ? options.length === 1 && options[0] !== "Off" && /^[\x21-\x7e]+$/.test(options[0]!) && !/[#/%()<>[\]{}]/.test(options[0]!)
      : kind === "RADIO"
        ? options.length >= 2 && options.every((option) => option !== "Off" && /^[\x21-\x7e]+$/.test(option) && !/[#/%()<>[\]{}]/.test(option))
        : options.length > 0;
  const valueValid = kind === "SIGNATURE"
    ? value === ""
    : kind === "TEXT"
      ? /^[\x20-\x7e]*$/.test(value) && new TextEncoder().encode(value).byteLength <= 4_096
      : value === "" || options.includes(value);
  const signatureBlocked = requiresSignatureConfirmation && !signatureConfirmed;
  const canSubmit = nameValid && labelValid && optionsValid && kindValid && valueValid && boxes !== null
    && !saving && !disabled && !signatureBlocked;

  function changeKind(next: string) {
    const selected = next as PdfFormFieldKind;
    setKind(selected);
    setOptionsText(selected === "CHECKBOX" ? "Yes" : selected === "RADIO" ? "OptionA\nOptionB" : selected === "DROPDOWN" ? "Option A\nOption B" : "");
    setValue("");
    setGeometry(defaultGeometry(page, selected));
  }

  function submit() {
    if (!canSubmit || !boxes) return;
    onSubmit({
      selector,
      name,
      label: label || null,
      kind,
      value: value || null,
      options,
      widgets: boxes.map((rectangle, index) => ({
        page: { pageNumber: page.selector.pageNumber, pageObject: page.selector.pageObject },
        rectangle,
        exportValue: buttonKind ? options[index] ?? null : null,
      })),
      required,
    });
  }

  return <fieldset className="grid gap-4 rounded-[var(--wf-control-radius)] border-2 border-[var(--border-default)] bg-[var(--bg-elevated)] p-4">
    <legend className="px-1 text-label">Add a field</legend>
    <p className="text-body-sm text-[var(--text-secondary)]">The field is saved in a new version. Radio options are placed from left to right.</p>
    <div className="grid gap-3 sm:grid-cols-2">
      <label className="grid gap-1.5"><span className="text-label">Field name</span><Input value={name} maxLength={1_024} onChange={(event) => setName(event.target.value)} disabled={saving || disabled} placeholder="customer_reference" /></label>
      <label className="grid gap-1.5"><span className="text-label">Accessible label</span><Input value={label} maxLength={512} onChange={(event) => setLabel(event.target.value)} disabled={saving || disabled} placeholder="Customer reference" /></label>
    </div>
    <div className="grid gap-3 sm:grid-cols-2">
      <PremiumSelect label="Field type" value={kind} onChange={changeKind} options={kindOptions} disabled={saving || disabled} />
      <PremiumSelect label="Page" value={String(pageIndex)} onChange={(next) => { const index = Number(next); const selected = pages[index]; if (!selected) return; setPageIndex(index); setGeometry(defaultGeometry(selected, kind)); }} options={pages.map((candidate, index) => ({ value: String(index), label: `Page ${candidate.selector.pageNumber}` }))} disabled={saving || disabled} />
    </div>
    {kind === "CHECKBOX" || kind === "RADIO" || kind === "DROPDOWN" ? <label className="grid gap-1.5"><span className="text-label">Options (one per line)</span><Textarea value={optionsText} rows={kind === "RADIO" ? 3 : 2} maxLength={16_448} onChange={(event) => { setOptionsText(event.target.value); setValue(""); }} disabled={saving || disabled} /></label> : null}
    {kind !== "SIGNATURE" ? kind === "TEXT" ? <label className="grid gap-1.5"><span className="text-label">Initial value (optional)</span><Input value={value} maxLength={4_096} onChange={(event) => setValue(event.target.value)} disabled={saving || disabled} /></label>
      : <PremiumSelect label="Initial value" value={value} onChange={setValue} options={[{ value: "", label: "No selection" }, ...options.map((option) => ({ value: option, label: option }))]} disabled={saving || disabled || !kindValid} /> : null}
    <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
      {(["left", "bottom", "right", "top"] as const).map((coordinate) => <label key={coordinate} className="grid gap-1"><span className="font-ui text-[10px] font-bold capitalize text-[var(--text-secondary)]">Base {coordinate}</span><Input value={geometry[coordinate]} inputMode="decimal" onChange={(event) => setGeometry({ ...geometry, [coordinate]: event.target.value })} disabled={saving || disabled} /></label>)}
    </div>
    <label className="flex min-h-11 items-center gap-2 font-ui text-[12px] font-bold"><Checkbox checked={required} onCheckedChange={(checked) => setRequired(checked === true)} disabled={saving || disabled} /><span>Required field</span></label>
    {!nameValid && name.length > 0 ? <p role="alert" className="text-xs font-bold text-[var(--status-danger-text)]">Use a name no other field has, without dots or spaces at either end.</p> : null}
    {!kindValid || !optionsValid || !valueValid || !boxes ? <p role="alert" className="text-xs font-bold text-[var(--status-danger-text)]">Check the options, the value and that the field fits on the page.</p> : null}
    {requiresSignatureConfirmation ? <label className="flex min-h-11 items-start gap-2 rounded-[var(--wf-control-radius)] border-2 border-[var(--status-danger-border)] bg-[var(--status-danger-bg)] p-3 font-ui text-[12px] font-bold"><Checkbox checked={signatureConfirmed} onCheckedChange={(checked) => onSignatureConfirmed(checked === true)} className="mt-0.5" /><span>I understand that this creates a new version, on which the existing signature is no longer valid.</span></label> : null}
    <Button type="button" variant="documentPrimary" disabled={!canSubmit} onClick={submit}>{saving ? "Creating native field…" : "Add field"}</Button>
  </fieldset>;
}
