"use client";

import * as React from "react";
import { ArrowDown, ArrowUp, X } from "lucide-react";

import type { OcrTemplatesController } from "@/components/dashboard/ocr/use-ocr-templates";
import { Alert } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { PendingAction } from "@/components/ui/pending-action";
import { PremiumSelect } from "@/components/ui/premium-select";
import { Segmented } from "@/components/ui/segmented";
import type { OcrTemplate } from "@/lib/ocr/api";
import {
  OCR_SHAPING_LIMITS,
  OCR_SHAPING_PSEUDO_KEYS,
  ocrShapingFieldKeys,
  ocrShapingForSave,
  ocrShapingHeader,
  ocrShapingKeyLabel,
  ocrShapingOf,
  ocrShapingProblem,
  type OcrShaping,
  type OcrShapingCurrency,
  type OcrShapingDateStyle,
  type OcrShapingDecimal,
  type OcrShapingGrain,
  type OcrShapingThousands,
} from "@/lib/ocr/shaping";

const GRAINS: Array<{ value: OcrShapingGrain; label: string }> = [
  { value: "document", label: "One row per document" },
  { value: "line_item", label: "One row per line item" },
];
const DATE_STYLES: Array<{ value: OcrShapingDateStyle; label: string }> = [
  { value: "iso", label: "2026-03-31" },
  { value: "dd/mm/yyyy", label: "31/03/2026" },
  { value: "mm/dd/yyyy", label: "03/31/2026" },
];
const DECIMALS: Array<{ value: OcrShapingDecimal; label: string }> = [
  { value: ".", label: "1.50" },
  { value: ",", label: "1,50" },
];
/** Each separator shown as the number it writes (short enough for a phone row). */
const THOUSANDS: Array<{ value: OcrShapingThousands; label: string }> = [
  { value: "", label: "1000" },
  { value: ",", label: "1,000" },
  { value: ".", label: "1.000" },
  { value: " ", label: "1 000" },
  { value: "'", label: "1'000" },
];
const CURRENCIES: Array<{ value: OcrShapingCurrency; label: string }> = [
  { value: "none", label: "11,800" },
  { value: "symbol", label: "₹11,800" },
  { value: "code", label: "11,800 INR" },
];

function Choice<T extends string>({ id, label, help, options, value, onChange, disabled }: {
  id: string; label: string; help?: string; options: Array<{ value: T; label: string; disabled?: boolean }>; value: T; onChange: (value: T) => void; disabled?: boolean;
}) {
  return (
    <div className="grid min-w-0 content-start gap-1.5">
      <span id={`${id}-label`} className="wf-field-label">{label}</span>
      <Segmented<T>
        semantics="radio"
        ariaLabel={label}
        ariaDescribedBy={help ? `${id}-help` : undefined}
        options={options.map((option) => ({ ...option, disabled: disabled || option.disabled }))}
        value={value}
        onChange={onChange}
      />
      {help ? <p id={`${id}-help`} className="font-ui text-[12px] font-semibold text-[var(--text-secondary)]">{help}</p> : null}
    </div>
  );
}

/**
 * A template's output shaping (architecture §9.5): the columns of its XLSX
 * and CSV downloads in order with display names, one row per document or
 * per line item, the date style, separators, currency and whether each value
 * brings its confidence and page. Saved through `PATCH /templates/{id}`
 * (`shaping`); the API checks every column against the template's fields.
 * The canonical JSON result never changes shape.
 */
export function OcrTemplateShaping({ template, control, onDone }: { template: OcrTemplate; control: OcrTemplatesController; onDone: () => void }) {
  const [shaping, setShaping] = React.useState<OcrShaping>(() => ocrShapingOf(template.shaping));
  const [adding, setAdding] = React.useState("");
  const [error, setError] = React.useState<string | null>(null);
  const pending = control.pending === `update:${template.id}`;
  const fieldKeys = ocrShapingFieldKeys(template);
  const label = (key: string) => ocrShapingKeyLabel(key, template.queries);
  const chosen = new Set(shaping.columns.map((column) => column.key));
  const available = [...(fieldKeys ?? []), ...OCR_SHAPING_PSEUDO_KEYS].filter((key) => !chosen.has(key));
  const problem = ocrShapingProblem(shaping, fieldKeys);
  const idBase = `ocr-shaping-${template.id}`;

  const change = (next: (current: OcrShaping) => OcrShaping) => {
    control.editChanged(template.id);
    setError(null);
    setShaping(next);
  };
  const setColumns = (columns: OcrShaping["columns"]) => change((current) => ({ ...current, columns }));
  const move = (index: number, by: -1 | 1) => {
    const columns = [...shaping.columns];
    const [column] = columns.splice(index, 1);
    columns.splice(index + by, 0, column);
    setColumns(columns);
  };

  async function save(next: OcrShaping | null) {
    const refused = await control.update(template.id, { shaping: next ? ocrShapingForSave(next) : null });
    if (refused) setError(refused);
    else onDone();
  }

  return (
    <form
      onSubmit={(event) => { event.preventDefault(); if (!problem && !pending) void save(shaping); }}
      className="grid min-w-0 gap-5"
      aria-label={`Download layout of ${template.name}`}
    >
      <p className="font-ui text-[13px] font-semibold leading-5 text-[var(--text-secondary)]">
        How this template&apos;s Excel and CSV downloads are laid out. The JSON result keeps every field as read.
      </p>
      <fieldset className="grid min-w-0 gap-3" disabled={pending}>
        <legend className="wf-field-label">Columns, in order</legend>
        {shaping.columns.length ? (
          <ol className="grid min-w-0 gap-2" aria-label="Columns">
            {shaping.columns.map((column, index) => (
              <li key={column.key} className="grid min-w-0 gap-2 rounded-[var(--wf-control-radius)] border border-[var(--border-default)] p-3 sm:grid-cols-[minmax(0,1fr)_minmax(0,1fr)_auto] sm:items-center">
                <span className="grid min-w-0 gap-0.5">
                  <span className="break-words font-ui text-[13px] font-bold text-[var(--text-primary)]">{index + 1}. {label(column.key)}</span>
                  <code className="break-all font-mono text-[11px] text-[var(--text-secondary)]">{column.key}</code>
                </span>
                <Input
                  density="compact"
                  aria-label={`Column name for ${label(column.key)}`}
                  placeholder={ocrShapingHeader({ key: column.key })}
                  value={column.name ?? ""}
                  maxLength={OCR_SHAPING_LIMITS.name + 20}
                  onChange={(event) => setColumns(shaping.columns.map((item, at) => (at === index ? { key: item.key, name: event.target.value } : item)))}
                />
                <span className="flex gap-1">
                  <Button type="button" size="icon" variant="ghost" aria-label={`Move ${label(column.key)} up`} disabled={index === 0} onClick={() => move(index, -1)}><ArrowUp aria-hidden="true" /></Button>
                  <Button type="button" size="icon" variant="ghost" aria-label={`Move ${label(column.key)} down`} disabled={index === shaping.columns.length - 1} onClick={() => move(index, 1)}><ArrowDown aria-hidden="true" /></Button>
                  <Button type="button" size="icon" variant="ghost" aria-label={`Remove ${label(column.key)}`} onClick={() => setColumns(shaping.columns.filter((_, at) => at !== index))}><X aria-hidden="true" /></Button>
                </span>
              </li>
            ))}
          </ol>
        ) : (
          <p className="font-ui text-[13px] font-semibold text-[var(--text-secondary)]">No columns chosen: every field is a column, in the order it is first found, under its own name.</p>
        )}
        <div className="grid min-w-0 gap-2 sm:grid-cols-[minmax(0,1fr)_auto_auto] sm:items-end">
          <PremiumSelect
            id={`${idBase}-add`}
            label="Add a column"
            value={adding}
            onChange={setAdding}
            placeholder={available.length ? "Choose a field" : "Every field is a column"}
            disabled={!available.length || shaping.columns.length >= OCR_SHAPING_LIMITS.columns}
            searchable="auto"
            options={available.map((key) => ({ value: key, label: label(key), description: key }))}
          />
          <Button type="button" size="field" variant="secondary" disabled={!adding || !available.includes(adding)} onClick={() => { setColumns([...shaping.columns, { key: adding }]); setAdding(""); }}>Add</Button>
          <Button type="button" size="field" variant="ghost" disabled={!fieldKeys?.some((key) => !chosen.has(key))} onClick={() => setColumns([...shaping.columns, ...(fieldKeys ?? []).filter((key) => !chosen.has(key)).map((key) => ({ key }))])}>Add every field</Button>
        </div>
      </fieldset>
      <div className="grid min-w-0 gap-4 lg:grid-cols-2">
        <Choice id={`${idBase}-grain`} label="Rows" help="The Summary sheet always has one row per document; this sets the Line items sheet and the CSV." options={GRAINS} value={shaping.grain} onChange={(grain) => change((current) => ({ ...current, grain }))} disabled={pending} />
        <Choice id={`${idBase}-dates`} label="Dates" options={DATE_STYLES} value={shaping.date_style} onChange={(date_style) => change((current) => ({ ...current, date_style }))} disabled={pending} />
        <Choice id={`${idBase}-decimal`} label="Decimal separator" options={DECIMALS} value={shaping.decimal} onChange={(decimal) => change((current) => ({ ...current, decimal, thousands: current.thousands === decimal ? "" : current.thousands }))} disabled={pending} />
        <Choice
          id={`${idBase}-thousands`}
          label="Thousands separator"
          help={`It cannot be the decimal separator (${shaping.decimal === "." ? "a point" : "a comma"}). Excel shows numbers with its own separators; this sets the CSV.`}
          options={THOUSANDS.map((option) => ({ ...option, disabled: option.value === shaping.decimal }))}
          value={shaping.thousands}
          onChange={(thousands) => change((current) => ({ ...current, thousands }))}
          disabled={pending}
        />
        <Choice id={`${idBase}-currency`} label="Amounts" help="The number alone, or with the document's currency symbol or code." options={CURRENCIES} value={shaping.currency} onChange={(currency) => change((current) => ({ ...current, currency }))} disabled={pending} />
        <label className="flex min-w-0 cursor-pointer items-start gap-1 self-end pb-1">
          <Checkbox checked={shaping.metadata} onCheckedChange={(checked) => change((current) => ({ ...current, metadata: checked === true }))} disabled={pending} aria-describedby={`${idBase}-metadata-help`} />
          <span className="grid min-w-0 gap-0.5 pt-2">
            <span className="font-ui text-[13px] font-bold text-[var(--text-primary)]">Add confidence and page</span>
            <span id={`${idBase}-metadata-help`} className="font-ui text-[12px] font-medium leading-4 text-[var(--text-secondary)]">Each value gets two more columns: how sure the reading is, and the page it is on.</span>
          </span>
        </label>
      </div>
      {problem ? <Alert tone="danger">{problem}</Alert> : null}
      {error ? <Alert tone="danger">{error}</Alert> : null}
      <div className="flex flex-wrap gap-2">
        <PendingAction pending={pending} pendingLabel="Saving the download layout">
          <Button type="submit" disabled={pending || problem !== null}>{pending ? "Saving…" : "Save layout"}</Button>
        </PendingAction>
        {template.shaping ? <Button type="button" variant="secondary" disabled={pending} onClick={() => void save(null)}>Remove layout</Button> : null}
        <Button type="button" variant="ghost" disabled={pending} onClick={onDone}>Cancel</Button>
      </div>
    </form>
  );
}
