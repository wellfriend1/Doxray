"use client";

import * as React from "react";

import type { PdfBox, PdfEditableFormField, PdfEditableFormWidget } from "@/components/document-editor/native-pdf-editor-contracts";
import { AlertDialog, AlertDialogActionButton, AlertDialogCancelButton, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle, AlertDialogTrigger } from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { PremiumSelect } from "@/components/ui/premium-select";
import { Textarea } from "@/components/ui/textarea";

function fieldKindLabel(kind: PdfEditableFormField["kind"]) {
  return kind === "TEXT" ? "Text"
    : kind === "CHECKBOX" ? "Checkbox"
      : kind === "RADIO" ? "Radio group"
        : kind === "DROPDOWN" ? "Dropdown"
          : "Signature";
}

type GeometryDraft = Readonly<{ left: string; bottom: string; right: string; top: string }>;

function geometryDraft(widget: PdfEditableFormWidget): GeometryDraft {
  return Object.fromEntries(Object.entries(widget.rectangle).map(([key, value]) => [key, String(value)])) as GeometryDraft;
}

function parseGeometry(draft: GeometryDraft): PdfBox | null {
  const number = (value: string) => value.trim() === "" ? Number.NaN : Number(value);
  const rectangle = { left: number(draft.left), bottom: number(draft.bottom), right: number(draft.right), top: number(draft.top) };
  const coordinates = Object.values(rectangle);
  if (coordinates.some((value) => !Number.isFinite(value) || Math.abs(value) > 100_000)) return null;
  const width = rectangle.right - rectangle.left;
  const height = rectangle.top - rectangle.bottom;
  return width >= 1 && width <= 20_000 && height >= 1 && height <= 20_000 ? rectangle : null;
}

function boxesEqual(left: PdfBox, right: PdfBox) {
  return left.left === right.left && left.bottom === right.bottom && left.right === right.right && left.top === right.top;
}

export function NativePdfFormFieldEditor({
  field,
  saving,
  disabled,
  requiresSignatureConfirmation,
  signatureConfirmed,
  onSignatureConfirmed,
  onSubmit,
  onGeometrySubmit,
  onLabelSubmit,
  onOptionsSubmit,
  onAppearanceRepair,
  onDelete,
}: {
  field: PdfEditableFormField;
  saving: boolean;
  disabled: boolean;
  requiresSignatureConfirmation: boolean;
  signatureConfirmed: boolean;
  onSignatureConfirmed: (confirmed: boolean) => void;
  onSubmit: (value: string | null) => void;
  onGeometrySubmit: (widget: PdfEditableFormWidget, rectangle: PdfBox) => void;
  onLabelSubmit: (label: string | null) => void;
  onOptionsSubmit: (options: string[], value: string) => void;
  onAppearanceRepair: () => void;
  onDelete: () => void;
}) {
  const textFieldId = React.useId();
  const textFieldHelpId = `${textFieldId}-help`;
  const [value, setValue] = React.useState(field.value ?? "");
  const [widgetIndex, setWidgetIndex] = React.useState(0);
  const [geometry, setGeometry] = React.useState(() => geometryDraft(field.widgets[0]!));
  const [label, setLabel] = React.useState(field.label ?? "");
  const [optionDraft, setOptionDraft] = React.useState(() => field.options.join("\n"));
  const [optionValue, setOptionValue] = React.useState(() => field.value ?? field.options[0] ?? "");
  const isText = field.kind === "TEXT";
  const options = field.kind === "CHECKBOX" || field.kind === "RADIO"
    ? [
        { value: "Off", label: "Off", description: "Clear the selected button state." },
        ...field.options.map((option) => ({ value: option, label: option, description: `Use the PDF appearance state /${option}.` })),
      ]
    : field.options.map((option) => ({ value: option, label: option }));
  const resultValue = isText && value.length === 0 ? null : value;
  const changed = resultValue !== field.value;
  const textValid = !isText || (/^[\x20-\x7e]*$/.test(value) && new TextEncoder().encode(value).byteLength <= 4_096);
  const signatureBlocked = requiresSignatureConfirmation && !signatureConfirmed;
  const canSubmit = field.valueEditable && changed && textValid && !saving && !disabled && !signatureBlocked;
  const selectedWidget = field.widgets[widgetIndex] ?? field.widgets[0]!;
  const parsedGeometry = parseGeometry(geometry);
  const geometryChanged = Boolean(parsedGeometry && !boxesEqual(parsedGeometry, selectedWidget.rectangle));
  const geometryCanSubmit = Boolean(parsedGeometry && geometryChanged && !saving && !disabled && !signatureBlocked);
  const resultLabel = label === "" ? null : label;
  const labelValid = label === "" || (label.trim() === label
    && label.length <= 512
    && new TextEncoder().encode(label).byteLength <= 2_048
    && !/[\u0000-\u001f\u007f]/.test(label));
  const labelCanSubmit = resultLabel !== field.label && labelValid && !saving && !disabled && !signatureBlocked;
  const rawOptionValues = optionDraft.split(/\r?\n/);
  const optionValues = rawOptionValues.at(-1) === "" ? rawOptionValues.slice(0, -1) : rawOptionValues;
  const optionsValid = optionValues.length > 0
    && optionValues.length <= 1_024
    && new Set(optionValues).size === optionValues.length
    && optionValues.every((option) => option.length > 0
      && option.trim() === option
      && /^[\x20-\x7e]+$/.test(option)
      && new TextEncoder().encode(option).byteLength <= 256)
    && optionValues.includes(optionValue);
  const optionsChanged = JSON.stringify(optionValues) !== JSON.stringify(field.options) || optionValue !== field.value;
  const optionsCanSubmit = field.kind === "DROPDOWN"
    && field.optionsEditable
    && optionsValid
    && optionsChanged
    && !saving
    && !disabled
    && !signatureBlocked;

  return <div className="grid gap-4 rounded-[var(--wf-control-radius)] border-2 border-[var(--border-default)] bg-[var(--bg-elevated)] p-4">
    <div className="flex flex-wrap items-start justify-between gap-3">
      <div>
        <p className="text-label">Form field</p>
        <h3 className="mt-1 break-words font-display text-[18px] font-bold">{field.label ?? field.name}</h3>
        <p className="mt-1 break-all font-mono text-[11px] font-semibold text-[var(--text-secondary)]">{field.name}</p>
      </div>
      <span className="rounded-full border border-[var(--border-default)] px-2 py-1 font-ui text-[10px] font-bold">{fieldKindLabel(field.kind)}</span>
    </div>

    <dl className="grid gap-2 rounded-[var(--wf-control-radius)] border border-[var(--border-default)] bg-[var(--bg-page)] p-3 font-ui text-[11px] sm:grid-cols-3">
      <div><dt className="text-label">Page</dt><dd className="mt-1 font-mono font-bold">{field.pageNumber}</dd></div>
      <div><dt className="text-label">Required</dt><dd className="mt-1 font-bold">{field.required ? "Yes" : "No"}</dd></div>
      <div><dt className="text-label">Widgets</dt><dd className="mt-1 font-mono font-bold">{field.widgetObjects.length}</dd></div>
    </dl>

    {field.kind === "SIGNATURE" ? <p className="rounded-[var(--wf-control-radius)] border border-[var(--status-warning-border)] bg-[var(--status-warning-bg)] p-3 text-body-sm font-semibold">Signature fields are filled when someone signs. Send the document for signature from the document page.</p>
      : field.readOnly ? <p className="rounded-[var(--wf-control-radius)] border border-[var(--status-warning-border)] bg-[var(--status-warning-bg)] p-3 text-body-sm font-semibold">This field is read-only in the PDF, so it can't be changed here.</p>
        : isText ? <div className="grid gap-1.5"><label htmlFor={textFieldId} className="text-label">Field value</label><Input id={textFieldId} value={value} maxLength={4_096} onChange={(event) => setValue(event.target.value)} disabled={saving || disabled} aria-describedby={textFieldHelpId} /><span id={textFieldHelpId} className="text-xs font-semibold text-[var(--text-secondary)]">Use letters, digits and punctuation without accents. Leave it empty to clear the field.</span></div>
          : <PremiumSelect label="Field value" value={value || "Off"} onChange={setValue} options={options} searchable="auto" disabled={saving || disabled || !field.valueEditable} />}

    {!textValid ? <p role="alert" className="text-xs font-bold text-[var(--text-danger)]">Use up to 4,096 characters, without accents or non-Latin letters.</p> : null}
    {requiresSignatureConfirmation ? <label className="flex min-h-11 items-start gap-2 rounded-[var(--wf-control-radius)] border-2 border-[var(--status-danger-border)] bg-[var(--status-danger-bg)] p-3 font-ui text-[12px] font-bold"><Checkbox checked={signatureConfirmed} onCheckedChange={(checked) => onSignatureConfirmed(checked === true)} className="mt-0.5" /><span>I understand that this creates a new version, on which the existing signature is no longer valid.</span></label> : null}

    <div className="flex flex-wrap gap-2 border-t border-[var(--border-default)] pt-4">
      <Button type="button" variant="documentPrimary" disabled={!canSubmit} onClick={() => onSubmit(resultValue)}>{saving ? "Validating AcroForm…" : "Save value"}</Button>
    </div>

    {field.kind === "DROPDOWN" ? <fieldset className="grid gap-3 border-t border-[var(--border-default)] pt-4">
      <legend className="text-label">Dropdown options</legend>
      {field.optionsEditable ? <>
        <label className="grid gap-1.5"><span className="text-label">Options · one per line</span><Textarea value={optionDraft} rows={Math.min(8, Math.max(3, optionValues.length + 1))} maxLength={263_168} disabled={saving || disabled} onChange={(event) => setOptionDraft(event.target.value)} /></label>
        <PremiumSelect label="Selected value" value={optionValue} onChange={setOptionValue} options={optionValues.filter((option) => option.length > 0).map((option) => ({ value: option, label: option }))} searchable="auto" disabled={saving || disabled || optionValues.length === 0} />
        <p className={`text-xs font-semibold ${optionsValid ? "text-[var(--text-secondary)]" : "text-[var(--status-danger-text)]"}`}>{optionsValid ? "The options are saved in this order, with the selected value." : "Enter 1 to 1,024 different options of up to 256 characters each, without accents, and select one of them."}</p>
        <Button type="button" variant="secondary" disabled={!optionsCanSubmit} onClick={() => onOptionsSubmit(optionValues, optionValue)}>{saving ? "Saving…" : "Save options"}</Button>
      </> : <p className="rounded-[var(--wf-control-radius)] border border-[var(--status-warning-border)] bg-[var(--status-warning-bg)] p-3 text-body-sm font-semibold">This dropdown stores a separate value for each option, so it can't be edited here.</p>}
    </fieldset> : null}

    <fieldset className="grid gap-3 border-t border-[var(--border-default)] pt-4">
      <legend className="text-label">Appearance</legend>
      {field.appearanceValid ? <p className="rounded-[var(--wf-control-radius)] border border-[var(--status-success-border)] bg-[var(--status-success-bg)] p-3 text-body-sm font-semibold">The field displays its saved value.</p>
        : field.appearanceRepairable ? <>
          <p className="rounded-[var(--wf-control-radius)] border border-[var(--status-warning-border)] bg-[var(--status-warning-bg)] p-3 text-body-sm font-semibold">The field doesn't display its saved value. Repair redraws it in a new version.</p>
          <Button type="button" variant="secondary" disabled={saving || disabled || signatureBlocked} onClick={onAppearanceRepair}>{saving ? "Saving…" : "Repair appearance"}</Button>
        </> : <p className="rounded-[var(--wf-control-radius)] border border-[var(--status-warning-border)] bg-[var(--status-warning-bg)] p-3 text-body-sm font-semibold">This field's appearance can't be repaired here. Read-only fields, signature fields and values with non-Latin characters are left as they are.</p>}
    </fieldset>

    <fieldset className="grid gap-3 border-t border-[var(--border-default)] pt-4">
      <legend className="text-label">Accessible field label</legend>
      <label className="grid gap-1.5"><span className="text-label">Field label</span><Input value={label} maxLength={512} disabled={saving || disabled} onChange={(event) => setLabel(event.target.value)} placeholder={field.name} /></label>
      <p className={`text-xs font-semibold ${labelValid ? "text-[var(--text-secondary)]" : "text-[var(--status-danger-text)]"}`}>{labelValid ? "The label people and screen readers see. Leave it empty to remove it. The field name and value are unchanged." : "Use up to 512 characters, without spaces at either end."}</p>
      <Button type="button" variant="secondary" disabled={!labelCanSubmit} onClick={() => onLabelSubmit(resultLabel)}>{saving ? "Saving…" : "Save label"}</Button>
    </fieldset>

    <fieldset className="grid gap-3 border-t border-[var(--border-default)] pt-4">
      <legend className="text-label">Position and size</legend>
      {field.widgets.length > 1 ? <PremiumSelect
        label="Placement"
        value={String(widgetIndex)}
        onChange={(next) => {
          const index = Number(next);
          const widget = field.widgets[index];
          if (!widget) return;
          setWidgetIndex(index);
          setGeometry(geometryDraft(widget));
        }}
        options={field.widgets.map((widget, index) => ({ value: String(index), label: `Placement ${index + 1}`, description: `Page ${widget.selector.expectedPageNumber}` }))}
        searchable="auto"
        disabled={saving || disabled}
      /> : <p className="font-mono text-[11px] font-semibold text-[var(--text-secondary)]">Page {selectedWidget.selector.expectedPageNumber}</p>}
      <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
        {(["left", "bottom", "right", "top"] as const).map((coordinate) => <label key={coordinate} className="grid gap-1"><span className="font-ui text-[10px] font-bold capitalize text-[var(--text-secondary)]">Widget {coordinate}</span><Input value={geometry[coordinate]} inputMode="decimal" disabled={saving || disabled} onChange={(event) => setGeometry({ ...geometry, [coordinate]: event.target.value })} /></label>)}
      </div>
      <p className={`text-xs font-semibold ${parsedGeometry ? "text-[var(--text-secondary)]" : "text-[var(--status-danger-text)]"}`}>{parsedGeometry ? "The field must stay inside its page." : "Enter a position, and a width and height from 1 to 20,000 points."}</p>
      <Button type="button" variant="secondary" disabled={!geometryCanSubmit} onClick={() => parsedGeometry && onGeometrySubmit(selectedWidget, parsedGeometry)}>{saving ? "Saving…" : "Save position"}</Button>
    </fieldset>

    <div className="grid gap-3 border-t-2 border-[var(--status-danger-border)] pt-4">
      <div><p className="text-label text-[var(--status-danger-text)]">Delete field</p><p className="mt-1 text-body-sm text-[var(--text-secondary)]">Deleting removes the field from every page it is on, in a new version.</p></div>
      <AlertDialog>
        <AlertDialogTrigger asChild><Button type="button" variant="danger" disabled={saving || disabled || signatureBlocked}>Delete field</Button></AlertDialogTrigger>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Delete /{field.name} from this PDF?</AlertDialogTitle>
            <AlertDialogDescription>This removes the field and {field.widgetObjects.length} placement{field.widgetObjects.length === 1 ? "" : "s"} in a new version. The current version stays in the version history.</AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancelButton>Keep field</AlertDialogCancelButton>
            <AlertDialogActionButton disabled={saving || disabled || signatureBlocked} onClick={onDelete}>Delete field</AlertDialogActionButton>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </div>
  </div>;
}
