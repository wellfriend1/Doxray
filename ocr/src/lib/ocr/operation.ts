/**
 * QF-3760: the `ocr-pdf` operation's parameters as the dashboard OCR's choices. The public OCR page (`/tools/ocr`),
 * `/tools/pdf/ocr-pdf` and Studio run `ocr-pdf` on the OCR service the dashboard uses (`wf_ocr::bridge`), so every
 * dashboard option has an operation parameter: `mode`, `outputMode` (the result file) plus `outputs` (further
 * formats), `features`, `languages` (`auto` detects them), `quality`, `pageRange`, `templateId`, `queries`, `schema`,
 * `shaping`, `password`, `saveHistory`, `webhookUrl` and `priority` (`batch`). This module turns the workspace's
 * values into the dashboard's terms and back; `wf-ocr/src/bridge.rs` maps the parameters onto the OCR options.
 */
import { OCR_OUTPUT_FORMATS } from "@/lib/ocr/formats";

/** Every OCR format (the dashboard's names) with the operation's `outputMode` value for it (bridge `OUTPUT_MODES`). */
export const OCR_OPERATION_MODES: Readonly<Record<string, string>> = {
  searchable_pdf: "searchable-pdf",
  txt: "text",
  markdown: "markdown",
  json: "json",
  docx: "docx",
  html: "html",
  xlsx: "xlsx",
  csv: "csv",
  hocr: "hocr",
  alto: "alto",
  textract_json: "block-json",
  vision_json: "annotation-json",
};

/** The dashboard's features a person picks (`queries` is added by itself when questions are given). */
export const OCR_OPERATION_FEATURES = ["text", "layout", "tables", "forms", "signatures"] as const;
/** The operation's default features: text and layout, as it always read. */
export const OCR_OPERATION_DEFAULT_FEATURES = "text,layout";

/** The formats each mode starts with on the dashboard (`OCR_DEFAULT_OUTPUTS`), as the operation's values. */
export const OCR_MODE_DEFAULTS: Readonly<Record<"read" | "extract", { outputMode: string; outputs: string }>> = {
  read: { outputMode: "searchable-pdf", outputs: "text" },
  extract: { outputMode: "json", outputs: "xlsx" },
};

/** The limits the OCR service checks (wf-ocr `options`): the picker and the boxes say them before a run. */
export const OCR_OPERATION_LIMITS = { languages: 10, queries: 30, query: 200, schemaBytes: 64 * 1024 } as const;

/** The OCR format of an operation value (`searchable-pdf` → `searchable_pdf`), or the format itself. */
export function ocrFormatOfMode(value: string): string | null {
  const name = value.trim();
  if (OCR_OPERATION_MODES[name]) return name;
  const found = Object.entries(OCR_OPERATION_MODES).find(([, mode]) => mode === name);
  return found ? found[0] : null;
}

function text(value: unknown): string {
  return typeof value === "string" ? value : "";
}

/** The chosen formats, the result file first: `outputMode` then `outputs`, as OCR format names. */
export function ocrSelectedFormats(values: Record<string, unknown>): string[] {
  const primary = ocrFormatOfMode(text(values.outputMode) || "searchable-pdf") ?? "searchable_pdf";
  const rest = text(values.outputs).split(",").map((item) => ocrFormatOfMode(item)).filter((item): item is string => Boolean(item));
  return [...new Set([primary, ...rest])];
}

/**
 * The values for a new choice of formats: the result file stays when it is still chosen (else the first chosen in
 * the picker's order), the rest become `outputs`. An empty choice keeps the current result file: one format is
 * always made.
 */
export function ocrFormatsPatch(selected: readonly string[], current: Record<string, unknown>, primary?: string): { outputMode: string; outputs: string } {
  const ordered = OCR_OUTPUT_FORMATS.map((format) => format.value).filter((format) => selected.includes(format));
  const now = ocrSelectedFormats(current)[0];
  const chosen = ordered.length ? ordered : [now];
  const main = primary && chosen.includes(primary) ? primary : chosen.includes(now) ? now : chosen[0];
  return {
    outputMode: OCR_OPERATION_MODES[main] ?? "searchable-pdf",
    outputs: chosen.filter((format) => format !== main).map((format) => OCR_OPERATION_MODES[format]).join(","),
  };
}

/** The chosen features (never empty: the operation's default when nothing is set). */
export function ocrSelectedFeatures(values: Record<string, unknown>): string[] {
  const list = (text(values.features) || OCR_OPERATION_DEFAULT_FEATURES).split(",").map((item) => item.trim()).filter((item) => (OCR_OPERATION_FEATURES as readonly string[]).includes(item));
  return list.length ? [...new Set(list)] : OCR_OPERATION_DEFAULT_FEATURES.split(",");
}

/** The questions, one per line, without blanks. */
export function ocrQuestionList(value: unknown): string[] {
  return [...new Set(text(value).split("\n").map((line) => line.trim()).filter(Boolean))];
}

/** Why a JSON box (schema, spreadsheet layout) can't be sent, or `null`. */
export function ocrJsonProblem(value: unknown, label: string): string | null {
  const raw = text(value);
  if (!raw.trim()) return null;
  if (new TextEncoder().encode(raw).length > OCR_OPERATION_LIMITS.schemaBytes) return `${label} is larger than 64 KB.`;
  try {
    const parsed: unknown = JSON.parse(raw);
    return parsed && typeof parsed === "object" && !Array.isArray(parsed) ? null : `${label} must be a JSON object, such as {"type": "object"}.`;
  } catch {
    return `${label} is not valid JSON.`;
  }
}

/**
 * Every reason the OCR options can't run as they are, by parameter (the same rules the OCR service applies at
 * admission, said before the run): questions within the limits, one of template, questions or schema, JSON boxes.
 */
export function ocrOptionProblems(values: Record<string, unknown>): Record<string, string> {
  const problems: Record<string, string> = {};
  const extract = values.mode === "extract";
  const questions = ocrQuestionList(values.queries);
  if (questions.length > OCR_OPERATION_LIMITS.queries) problems.queries = `Use up to ${OCR_OPERATION_LIMITS.queries} questions.`;
  else if (questions.some((question) => question.length > OCR_OPERATION_LIMITS.query)) problems.queries = `Each question can be up to ${OCR_OPERATION_LIMITS.query} characters.`;
  const schema = extract ? ocrJsonProblem(values.schema, "The schema") : null;
  if (schema) problems.schema = schema;
  const shaping = extract ? ocrJsonProblem(values.shaping, "The spreadsheet layout") : null;
  if (shaping) problems.shaping = shaping;
  const template = extract && text(values.templateId).trim() !== "";
  if (template && (questions.length || text(values.schema).trim())) problems.templateId = "Use a template, questions or a schema, not more than one.";
  else if (extract && questions.length && text(values.schema).trim()) problems.schema = "Send questions or a schema, not both.";
  return problems;
}
