/**
 * A template's output shaping (docs/ocr/architecture.md §9.5, §12): how the
 * XLSX and CSV downloads of an Extract job lay out its fields. The API checks
 * it with the one validator (`ocr_core::shaping::Shaping::parse`, through
 * `wf_ocr::schema::check_shaping` against the template's fields); the checks
 * here only say what the API would say, before the request.
 */

/**
 * A key as words (`invoice_number` → "Invoice number"), as `ocrFieldLabel`
 * of `@/lib/ocr/document` writes it. Kept here so this module imports
 * nothing and `pnpm test:ocr-pages` can run it as it is.
 */
function fieldLabel(key: string): string {
  const words = key.replace(/[_.]+/g, " ").trim();
  return words ? words.charAt(0).toUpperCase() + words.slice(1) : key;
}

export type OcrShapingGrain = "document" | "line_item";
export type OcrShapingDateStyle = "iso" | "dd/mm/yyyy" | "mm/dd/yyyy";
export type OcrShapingDecimal = "." | ",";
export type OcrShapingThousands = "" | "," | "." | " " | "'";
export type OcrShapingCurrency = "none" | "symbol" | "code";

export type OcrShapingColumn = { key: string; name?: string };

/** The shaping object `PATCH /templates/{id}` takes (`shaping`), every option present. */
export type OcrShaping = {
  columns: OcrShapingColumn[];
  grain: OcrShapingGrain;
  date_style: OcrShapingDateStyle;
  decimal: OcrShapingDecimal;
  thousands: OcrShapingThousands;
  currency: OcrShapingCurrency;
  metadata: boolean;
};

/** `ocr_core::shaping` limits. */
export const OCR_SHAPING_LIMITS = { columns: 100, name: 80 } as const;
export const OCR_LINE_ITEMS_PREFIX = "line_items.";
/** The columns that are not fields: the document's number in the result, its type and its pages. */
export const OCR_SHAPING_PSEUDO_KEYS = ["$document", "$type", "$pages"] as const;

/** The unshaped layout (`Shaping::default`). */
export const OCR_DEFAULT_SHAPING: OcrShaping = { columns: [], grain: "document", date_style: "iso", decimal: ".", thousands: "", currency: "none", metadata: false };

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function oneOf<T extends string>(value: unknown, allowed: readonly T[], fallback: T): T {
  return typeof value === "string" && (allowed as readonly string[]).includes(value) ? value as T : fallback;
}

/** A stored shaping as the editor holds it (absent options at their defaults). */
export function ocrShapingOf(value: unknown): OcrShaping {
  if (!isRecord(value)) return { ...OCR_DEFAULT_SHAPING, columns: [] };
  const columns = Array.isArray(value.columns)
    ? value.columns.filter(isRecord).flatMap((column) => (typeof column.key === "string" ? [{ key: column.key, ...(typeof column.name === "string" ? { name: column.name } : {}) }] : []))
    : [];
  return {
    columns,
    grain: oneOf(value.grain, ["document", "line_item"] as const, "document"),
    date_style: oneOf(value.date_style, ["iso", "dd/mm/yyyy", "mm/dd/yyyy"] as const, "iso"),
    decimal: oneOf(value.decimal, [".", ","] as const, "."),
    thousands: oneOf(value.thousands, ["", ",", ".", " ", "'"] as const, ""),
    currency: oneOf(value.currency, ["none", "symbol", "code"] as const, "none"),
    metadata: value.metadata === true,
  };
}

/** One level of a schema: `properties`, or the builder's `fields` list; each with its table's items. */
function level(value: unknown): Array<[string, unknown]> | null {
  if (isRecord(value) && isRecord(value.properties)) {
    return Object.entries(value.properties).map(([name, spec]) => [name, isRecord(spec) && spec.type === "array" ? spec.items ?? null : null]);
  }
  if (isRecord(value) && Array.isArray(value.fields)) {
    return value.fields.filter(isRecord).flatMap((spec) => (typeof spec.name === "string" ? [[spec.name, Array.isArray(spec.items) ? { fields: spec.items } : null] as [string, unknown]] : []));
  }
  return null;
}

/**
 * The field keys a template's columns may name, in schema order
 * (`ocr_core::shaping::schema_field_keys`): each field, and each column of a
 * repeating table as `line_items.<column>`; `q1`, `q2`, … for questions.
 * `null` when the schema's shape is not one the API reads keys from (it then
 * checks no column against the fields).
 */
export function ocrShapingFieldKeys(template: { schema: unknown; queries: string[] }): string[] | null {
  if (!template.schema) return template.queries.length ? template.queries.map((_, index) => `q${index + 1}`) : null;
  const fields = level(template.schema);
  if (!fields) return null;
  const keys: string[] = [];
  for (const [name, items] of fields) {
    if (items === null || items === undefined) {
      keys.push(name);
      continue;
    }
    const columns = level(items);
    if (!columns) return null;
    for (const [column] of columns) keys.push(`${OCR_LINE_ITEMS_PREFIX}${column}`);
  }
  return keys;
}

/** A column's plain label, for the editor's list and choices. */
export function ocrShapingKeyLabel(key: string, queries: readonly string[] = []): string {
  if (key === "$document") return "Document number";
  if (key === "$type") return "Document type";
  if (key === "$pages") return "Pages";
  const question = /^q(\d+)$/.exec(key);
  if (question && queries[Number(question[1]) - 1]) return queries[Number(question[1]) - 1];
  if (key.startsWith(OCR_LINE_ITEMS_PREFIX)) return `Line item · ${fieldLabel(key.slice(OCR_LINE_ITEMS_PREFIX.length))}`;
  return fieldLabel(key);
}

/** The header a column gets (`ShapingColumn::header`): its display name, else its key. */
export function ocrShapingHeader(column: OcrShapingColumn): string {
  if (column.name) return column.name;
  if (column.key === "$document") return "Document";
  if (column.key === "$type") return "Type";
  if (column.key === "$pages") return "Pages";
  return column.key.startsWith(OCR_LINE_ITEMS_PREFIX) ? column.key.slice(OCR_LINE_ITEMS_PREFIX.length) : column.key;
}

/** The shaping the API stores: blank display names dropped, names trimmed. */
export function ocrShapingForSave(shaping: OcrShaping): OcrShaping {
  return {
    ...shaping,
    columns: shaping.columns.map(({ key, name }) => (name?.trim() ? { key, name: name.trim() } : { key })),
  };
}

/** Why the API would refuse this shaping (`Shaping::parse` and the field check), or null. */
export function ocrShapingProblem(shaping: OcrShaping, fieldKeys: readonly string[] | null): string | null {
  const saved = ocrShapingForSave(shaping);
  if (saved.columns.length > OCR_SHAPING_LIMITS.columns) return `Use at most ${OCR_SHAPING_LIMITS.columns} columns.`;
  if (saved.thousands === saved.decimal) return "The thousands separator must differ from the decimal separator.";
  const keys = new Set<string>();
  const headers = new Set<string>();
  for (const column of saved.columns) {
    if (column.name && [...column.name].length > OCR_SHAPING_LIMITS.name) return `Keep each column name under ${OCR_SHAPING_LIMITS.name} characters.`;
    if (keys.has(column.key)) return `${ocrShapingKeyLabel(column.key)} is listed twice.`;
    keys.add(column.key);
    const header = ocrShapingHeader(column);
    if (headers.has(header)) return `Two columns are named “${header}”. Give one of them another name.`;
    headers.add(header);
    if (fieldKeys && !(OCR_SHAPING_PSEUDO_KEYS as readonly string[]).includes(column.key) && !fieldKeys.includes(column.key)) return `${column.key} is not a field of this template.`;
  }
  return null;
}

/** A stored shaping in a few words, for the template's page. */
export function ocrShapingSummary(value: unknown): string {
  const shaping = ocrShapingOf(value);
  const parts = [
    shaping.columns.length ? `${shaping.columns.length} column${shaping.columns.length === 1 ? "" : "s"} (${shaping.columns.map(ocrShapingHeader).slice(0, 4).join(", ")}${shaping.columns.length > 4 ? ", …" : ""})` : "every field",
    shaping.grain === "line_item" ? "one row per line item" : "one row per document",
    `dates as ${{ iso: "2026-03-31", "dd/mm/yyyy": "31/03/2026", "mm/dd/yyyy": "03/31/2026" }[shaping.date_style]}`,
  ];
  if (shaping.currency !== "none") parts.push(`amounts with their currency ${shaping.currency === "symbol" ? "symbol" : "code"}`);
  if (shaping.metadata) parts.push("with confidence and page");
  return parts.join(", ");
}
