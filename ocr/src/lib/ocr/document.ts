/**
 * Reading the canonical OCR result in the browser: a page's text in reading
 * order (the same joining as ocr-core `Page::text`), and the Extract review
 * rows (architecture §12.1, §14.2) with their confidence tone.
 */
import type { OcrExtractedDocument, OcrFieldValue, OcrResultPage } from "@/lib/ocr/api";

/** Words joined by spaces, lines by newlines, paragraphs and blocks by blank lines. */
export function ocrPageText(page: OcrResultPage): string {
  const paragraphs: string[] = [];
  for (const block of page.blocks ?? []) {
    for (const paragraph of block.paragraphs ?? []) {
      paragraphs.push((paragraph.lines ?? []).map((line) => (line.words ?? []).map((word) => word.text).join(" ")).join("\n"));
    }
  }
  return paragraphs.join("\n\n");
}

export const OCR_PAGE_KIND_LABELS: Readonly<Record<string, string>> = {
  born_digital: "Digital text",
  scanned: "Scanned",
  blank: "Blank",
  cells: "Spreadsheet cells",
};

/** Review colours (§14.2): under 0.8 is yellow, under 0.5 is red. */
export type OcrConfidenceTone = "danger" | "warning" | "ok" | "none";

export function ocrConfidenceTone(confidence: number | null | undefined): OcrConfidenceTone {
  if (typeof confidence !== "number" || !Number.isFinite(confidence)) return "none";
  if (confidence < 0.5) return "danger";
  if (confidence < 0.8) return "warning";
  return "ok";
}

export function ocrConfidencePercent(confidence: number | null | undefined): string {
  return typeof confidence === "number" && Number.isFinite(confidence) ? `${Math.round(confidence * 100)}%` : "—";
}

/** A page-relative box `[x0, y0, x1, y1]` (0–1), as the result gives `box` and word `bbox`. */
export type OcrBox = readonly [number, number, number, number];

export type OcrReviewField = {
  name: string;
  /** The field's key when it can be corrected (top-level fields and line-item columns). */
  key: string | null;
  value: string;
  /** The value as it was read; it stays next to a correction and is shown with it. */
  original: string;
  edited: boolean;
  confidence: number | null;
  page: number | null;
  source: string | null;
  /** Where the value was read on its page (`box`), when the engine found it there. */
  box: OcrBox | null;
  /** The engine's flags; `review` marks a value named by a check that failed. */
  flags: string[];
};

function isRecord(value: unknown): value is Record<string, unknown> {
  return Boolean(value) && typeof value === "object" && !Array.isArray(value);
}

function display(value: unknown): string {
  if (value === null || value === undefined) return "";
  if (typeof value === "string") return value;
  if (typeof value === "number" || typeof value === "boolean") return String(value);
  return JSON.stringify(value);
}

/** A valid page-relative box, or null (four finite numbers in 0–1, each start ≤ its end). */
export function ocrBox(value: unknown): OcrBox | null {
  if (!Array.isArray(value) || value.length !== 4) return null;
  const [x0, y0, x1, y1] = value;
  const valid = [x0, y0, x1, y1].every((part) => typeof part === "number" && Number.isFinite(part) && part >= 0 && part <= 1);
  return valid && x0 <= x1 && y0 <= y1 ? [x0, y0, x1, y1] : null;
}

function leaf(name: string, raw: unknown, key: string | null = null): OcrReviewField {
  if (isRecord(raw) && ("value" in raw || "edited_value" in raw)) {
    const field = raw as OcrFieldValue;
    const edited = field.edited_value !== undefined && field.edited_value !== null;
    return {
      name,
      key,
      value: display(edited ? field.edited_value : field.value),
      original: display(field.value),
      edited,
      confidence: typeof field.confidence === "number" ? field.confidence : null,
      page: typeof field.page === "number" ? field.page : null,
      source: typeof field.source === "string" ? field.source : null,
      box: ocrBox(field.box),
      flags: Array.isArray(field.flags) ? field.flags.filter((flag): flag is string => typeof flag === "string") : [],
    };
  }
  return { name, key, value: display(raw), original: display(raw), edited: false, confidence: null, page: null, source: null, box: null, flags: [] };
}

/**
 * A value the reviewer should look at (architecture §14.2): read with under
 * 80% confidence, or named by a check that failed (the engine's `review`
 * flag). "Next flagged" and Tab in the editor move between these.
 */
export function ocrFieldFlagged(field: Pick<OcrReviewField, "confidence" | "flags">): boolean {
  const tone = ocrConfidenceTone(field.confidence);
  return tone === "danger" || tone === "warning" || field.flags.includes("review");
}

/** `snake_case` keys as words: `invoice_number` → "Invoice number". */
export function ocrFieldLabel(key: string): string {
  const words = key.replace(/[_.]+/g, " ").trim();
  return words ? words.charAt(0).toUpperCase() + words.slice(1) : key;
}

/** The document's fields as review rows; a nested group (at most two levels) becomes "Group · Field". */
export function ocrReviewFields(document: OcrExtractedDocument): OcrReviewField[] {
  const rows: OcrReviewField[] = [];
  const walk = (prefix: string, value: Record<string, unknown>, depth: number) => {
    for (const [key, raw] of Object.entries(value)) {
      const name = prefix ? `${prefix} · ${ocrFieldLabel(key)}` : ocrFieldLabel(key);
      if (isRecord(raw) && !("value" in raw) && !("edited_value" in raw) && depth < 2) walk(name, raw, depth + 1);
      else rows.push(leaf(name, raw, depth === 0 ? key : null));
    }
  };
  walk("", document.fields ?? {}, 0);
  return rows;
}

/** Line items as a table: the union of their columns, each cell a review value. */
export function ocrLineItems(document: OcrExtractedDocument): { columns: string[]; rows: OcrReviewField[][] } {
  const items = document.line_items ?? [];
  const columns: string[] = [];
  for (const item of items) for (const key of Object.keys(item)) if (!columns.includes(key)) columns.push(key);
  return {
    columns,
    rows: items.map((item) => columns.map((column) => leaf(ocrFieldLabel(column), item[column], column in item ? column : null))),
  };
}

/** One correctable value of the review: its document, its line item (if any) and its key. */
export type OcrReviewSlot = { document: number; lineItem: number | null; key: string; field: OcrReviewField };

/** The element id of a correctable value (`ocr-value-{document}-{item or f}-{key}`). */
export function ocrSlotId(slot: { document: number; lineItem: number | null; key: string }): string {
  return `ocr-value-${slot.document}-${slot.lineItem ?? "f"}-${slot.key.replace(/[^A-Za-z0-9_-]/g, "_")}`;
}

/**
 * Every correctable value of the job, in reading order: each document's
 * fields, then its line items row by row. The review moves through the
 * flagged ones in this order.
 */
export function ocrReviewSlots(documents: readonly OcrExtractedDocument[]): OcrReviewSlot[] {
  return documents.flatMap((document, index) => {
    const fields = ocrReviewFields(document).flatMap((field) => (field.key ? [{ document: index, lineItem: null, key: field.key, field }] : []));
    const items = ocrLineItems(document).rows.flatMap((row, rowIndex) => row.flatMap((cell) => (cell.key ? [{ document: index, lineItem: rowIndex, key: cell.key, field: cell }] : [])));
    return [...fields, ...items];
  });
}

/** The next (or previous) flagged value after `currentId`, wrapping around; null when nothing is flagged. */
export function ocrNextFlagged(slots: readonly OcrReviewSlot[], currentId: string | null, direction: 1 | -1): OcrReviewSlot | null {
  const flagged = slots.filter((slot) => ocrFieldFlagged(slot.field));
  if (!flagged.length) return null;
  const position = currentId === null ? -1 : slots.findIndex((slot) => ocrSlotId(slot) === currentId);
  if (position < 0) return direction === 1 ? flagged[0] : flagged[flagged.length - 1];
  const ordered = direction === 1 ? [...slots.slice(position + 1), ...slots.slice(0, position + 1)] : [...slots.slice(0, position).reverse(), ...slots.slice(position).reverse()];
  return ordered.find((slot) => ocrFieldFlagged(slot.field)) ?? null;
}

/** One word of a page as the page view draws it. */
export type OcrPageWord = { text: string; box: OcrBox };

/**
 * A page's words with their boxes, and its shape (height ÷ width), for the
 * review's page view. Pages without a size are drawn US Letter-shaped.
 */
export function ocrPageLayout(page: OcrResultPage): { ratio: number; words: OcrPageWord[] } {
  const width = page.size?.width_px ?? 0;
  const height = page.size?.height_px ?? 0;
  const ratio = width > 0 && height > 0 ? height / width : 11 / 8.5;
  const words: OcrPageWord[] = [];
  for (const block of page.blocks ?? []) {
    for (const paragraph of block.paragraphs ?? []) {
      for (const line of paragraph.lines ?? []) {
        for (const word of line.words ?? []) {
          const box = ocrBox(word.geometry?.bbox);
          if (box && word.text) words.push({ text: word.text, box });
        }
      }
    }
  }
  return { ratio, words };
}

/**
 * The pixel size of a page's image (`size`), for laying it out before it has
 * loaded; null when the page has none to show: spreadsheet cells, or no size.
 */
export function ocrPageImageSize(page: OcrResultPage): { width: number; height: number } | null {
  const width = page.size?.width_px ?? 0;
  const height = page.size?.height_px ?? 0;
  if (page.kind === "cells" || !(width > 0 && height > 0)) return null;
  return { width, height };
}

/**
 * The fields of one document that take the same correction elsewhere ("Apply
 * to all", architecture §14.2): every other document of the job with a
 * correctable field under the same key, whose value differs.
 */
export function ocrApplyToAllTargets(documents: readonly OcrExtractedDocument[], from: number, key: string, value: string): Array<{ document: number; field: OcrReviewField }> {
  return documents.flatMap((document, index) => {
    if (index === from) return [];
    const field = ocrReviewFields(document).find((candidate) => candidate.key === key);
    return field && field.value !== value ? [{ document: index, field }] : [];
  });
}

/** The checks that failed, as plain sentences ("Total doesn't match line items"). */
export function ocrFailedChecks(document: OcrExtractedDocument): string[] {
  return (document.checks ?? []).filter((check) => !check.passed).map((check) => {
    const label = ocrFieldLabel(check.name);
    return check.detail ? `${label}: ${check.detail}` : label;
  });
}

/** One field of a saved template, as the templates page lists it. */
export type OcrTemplateField = {
  /** The field's key (snake_case), as it appears in results and downloads. */
  key: string;
  label: string;
  type: string;
  description: string | null;
  /** The columns of a repeating table (line items); empty for a plain field. */
  columns: OcrTemplateField[];
};

const TEMPLATE_TYPE_LABELS: Readonly<Record<string, string>> = {
  string: "Text",
  number: "Number",
  integer: "Whole number",
  money: "Amount",
  date: "Date",
  boolean: "Yes or no",
  array: "Table",
  object: "Table",
};

/** One level of a template schema: JSON Schema `properties`, or the builder's `fields` list. */
function templateLevel(value: unknown): Array<[string, Record<string, unknown>]> {
  if (Array.isArray(value)) return templateLevel({ fields: value });
  if (!isRecord(value)) return [];
  if (isRecord(value.properties)) return Object.entries(value.properties).map(([key, spec]) => [key, isRecord(spec) ? spec : {}]);
  if (Array.isArray(value.fields)) return value.fields.filter(isRecord).flatMap((spec) => (typeof spec.name === "string" ? [[spec.name, spec] as [string, Record<string, unknown>]] : []));
  return [];
}

function templateField(key: string, spec: Record<string, unknown>, top: boolean): OcrTemplateField {
  let type = typeof spec.type === "string" ? spec.type : "string";
  if (spec.format === "date") type = "date";
  const values = (Array.isArray(spec.enum) ? spec.enum : Array.isArray(spec.enum_values) ? spec.enum_values : []).filter((value): value is string => typeof value === "string");
  if (values.length) type = "enum";
  const table = top && (type === "array" || type === "object");
  return {
    key,
    label: ocrFieldLabel(key),
    type: values.length ? `One of: ${values.join(", ")}` : TEMPLATE_TYPE_LABELS[type] ?? ocrFieldLabel(type),
    description: typeof spec.description === "string" && spec.description.trim() ? spec.description.trim() : null,
    columns: table ? templateLevel(spec.items).map(([column, columnSpec]) => templateField(column, columnSpec, false)) : [],
  };
}

/** The fields a template's schema asks for (the same two shapes the API's schema rules accept). */
export function ocrTemplateFields(schema: unknown): OcrTemplateField[] {
  return templateLevel(schema).map(([key, spec]) => templateField(key, spec, true));
}

/** How many values a template asks for: its fields (table columns included) or its questions. */
export function ocrTemplateFieldCount(template: { schema: unknown; queries: string[] }): number {
  if (!template.schema) return template.queries.length;
  return ocrTemplateFields(template.schema).reduce((count, field) => count + (field.columns.length || 1), 0);
}

/** Every line-item column of the job's documents, in the order first seen (the remap's choices). */
export function ocrLineItemColumns(documents: readonly OcrExtractedDocument[]): string[] {
  const columns: string[] = [];
  for (const document of documents) for (const column of ocrLineItems(document).columns) if (!columns.includes(column)) columns.push(column);
  return columns;
}

/**
 * What a column remap would move (architecture §14.2): the line items, and
 * the documents they are in, whose column `from` shows a value (text, a
 * number or true/false; an empty value has nothing to move).
 */
export function ocrRemapReach(documents: readonly OcrExtractedDocument[], from: string): { rows: number; documents: number } {
  let rows = 0;
  let reached = 0;
  for (const document of documents) {
    const moved = (document.line_items ?? []).filter((item) => {
      if (!(from in item)) return false;
      const slot = item[from];
      const shown = slot && typeof slot === "object" && !Array.isArray(slot) ? ("edited_value" in slot ? (slot as Record<string, unknown>).edited_value : (slot as Record<string, unknown>).value) : slot;
      return typeof shown === "string" || typeof shown === "number" || typeof shown === "boolean";
    }).length;
    rows += moved;
    if (moved) reached += 1;
  }
  return { rows, documents: reached };
}
