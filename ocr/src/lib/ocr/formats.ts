/**
 * The OCR job choices the browser offers: modes, the twelve output formats
 * (`wf-ocr` `options::OUTPUTS`, plan §7), quality levels, and the defaults per
 * mode. Labels describe what a file is for and never name a provider.
 */
import type { OcrMode, OcrQuality } from "@/lib/ocr/api";

export type OcrOutputFormat = {
  value: string;
  label: string;
  description: string;
  /** The extension of the downloaded file (`wf-ocr` `store::output`). */
  extension: string;
};

/** Every format the API accepts, in the order the picker lists them. */
export const OCR_OUTPUT_FORMATS: readonly OcrOutputFormat[] = [
  { value: "searchable_pdf", label: "Searchable PDF", description: "Your pages with an invisible text layer you can select and search.", extension: "pdf" },
  { value: "txt", label: "Text (TXT)", description: "Plain text in reading order, pages separated by page breaks.", extension: "txt" },
  { value: "markdown", label: "Markdown", description: "Headings, lists and tables as Markdown.", extension: "md" },
  { value: "docx", label: "Word (DOCX)", description: "An editable document with the layout kept.", extension: "docx" },
  { value: "html", label: "HTML", description: "A web page of the text and tables.", extension: "html" },
  { value: "json", label: "JSON", description: "The full result: pages, words with positions, tables and fields.", extension: "json" },
  { value: "xlsx", label: "Excel (XLSX)", description: "Tables and extracted fields as a workbook.", extension: "xlsx" },
  { value: "csv", label: "CSV", description: "Tables and line items as comma-separated values.", extension: "csv" },
  { value: "hocr", label: "hOCR", description: "Words and boxes in the open hOCR format.", extension: "hocr.html" },
  { value: "alto", label: "ALTO XML", description: "Words and boxes in the ALTO XML library standard.", extension: "alto.xml" },
  { value: "textract_json", label: "Block JSON", description: "Page, line and word blocks with geometry, for tools that read block-style OCR output.", extension: "textract.json" },
  { value: "vision_json", label: "Annotation JSON", description: "Page, block, paragraph and word annotations, for tools that read full-text annotation output.", extension: "vision.json" },
];

/** The formats a finished job can always be downloaded in, requested or not. */
export const OCR_ALWAYS_AVAILABLE_FORMATS = ["json", "txt"] as const;

export const OCR_DEFAULT_OUTPUTS: Readonly<Record<OcrMode, readonly string[]>> = {
  read: ["searchable_pdf", "txt"],
  extract: ["json", "xlsx"],
};

export const OCR_MODES: ReadonlyArray<{ value: OcrMode; label: string; description: string }> = [
  { value: "read", label: "Read", description: "The full text of every page in reading order, with the layout kept." },
  { value: "extract", label: "Extract", description: "Fields, tables and line items as checked data you can review." },
];

export const OCR_QUALITY_OPTIONS: ReadonlyArray<{ value: OcrQuality; label: string; description: string }> = [
  { value: "fast", label: "Fast", description: "Quickest; best for clean, born-digital pages." },
  { value: "standard", label: "Standard", description: "The default balance of speed and accuracy." },
  { value: "high", label: "High", description: "Extra checks for hard scans, handwriting and small print." },
];

/**
 * Every file type intake reads, which the API admits (`ocr_core::file_types::UPLOAD_TYPES`;
 * `pnpm test:ocr-pages` keeps the extensions equal to that list): PDF, images, Office files,
 * CSV, e-mail (.eml and Outlook .msg) and ZIP.
 */
export const OCR_ACCEPT = ".pdf,.png,.jpg,.jpeg,.tif,.tiff,.webp,.gif,.bmp,.avif,.docx,.pptx,.xlsx,.zip,.csv,.tsv,.eml,.msg,application/pdf,image/*,application/zip,application/vnd.ms-outlook,text/csv,message/rfc822";

/** The upload types in words, for the dropzone and the unsupported-type message. */
export const OCR_UPLOAD_TYPES_TEXT = "a PDF, an image (PNG, JPEG, TIFF, WebP, GIF, BMP or AVIF), a Word, Excel or PowerPoint file, a CSV, an e-mail (.eml or Outlook .msg) or a ZIP of them";

/** `text` with its first letter capitalised. */
export function ocrSentence(text: string): string {
  return text.charAt(0).toUpperCase() + text.slice(1);
}

export function ocrFormat(value: string): OcrOutputFormat | undefined {
  return OCR_OUTPUT_FORMATS.find((format) => format.value === value);
}

export function ocrFormatLabel(value: string): string {
  return ocrFormat(value)?.label ?? value;
}

export function ocrModeLabel(mode: string): string {
  return OCR_MODES.find((item) => item.value === mode)?.label ?? mode;
}

/** The download buttons of a finished job: its requested formats plus JSON and TXT, in picker order. */
export function ocrDownloadFormats(requested: readonly string[]): OcrOutputFormat[] {
  const wanted = new Set([...requested, ...OCR_ALWAYS_AVAILABLE_FORMATS]);
  return OCR_OUTPUT_FORMATS.filter((format) => wanted.has(format.value));
}

/**
 * QF-9603: how a finished job's preview shows one format: the file itself as it downloads (a searchable PDF as its
 * pages with the selectable text layer marked, Markdown and HTML rendered, JSON and CSV parsed, hOCR as a page,
 * ALTO as its XML), never the plain text in its place. Word and Excel files are named for what they are: browsers
 * can't draw them.
 */
export type OcrPreviewKind = "pdf" | "text" | "xml" | "markdown" | "html" | "json" | "csv" | "office";

export const OCR_PREVIEW_KINDS: Readonly<Record<string, OcrPreviewKind>> = {
  searchable_pdf: "pdf",
  txt: "text",
  markdown: "markdown",
  docx: "office",
  html: "html",
  json: "json",
  xlsx: "office",
  csv: "csv",
  hocr: "html",
  alto: "xml",
  textract_json: "json",
  vision_json: "json",
};

/** The formats a finished job previews: the requested ones in the order asked (the first is the job's result file), then JSON and TXT. */
export function ocrPreviewFormats(requested: readonly string[]): string[] {
  const known = requested.filter((format) => OCR_PREVIEW_KINDS[format] !== undefined);
  return [...new Set([...known, ...OCR_ALWAYS_AVAILABLE_FORMATS])];
}

/** What an Office result is and how to open it (a preview card says it instead of drawing the file). */
export function ocrOfficeNote(name: string): string {
  return /\.xlsx$/i.test(name)
    ? "A workbook of the tables and fields read. Browsers can't draw Excel files: download it to open it in Excel, LibreOffice or Google Sheets."
    : "A Word document of the text read, with its layout kept. Browsers can't draw Word files: download it to open it in Word, LibreOffice or Google Docs.";
}

/**
 * A page range the API accepts: `1-5,8,10-` (1-based, each start ≤ end, at
 * most 100 ranges). The API checks again; this only catches typos early.
 */
export function validOcrPageRange(text: string): boolean {
  const value = text.trim();
  if (!value) return true;
  if (value.length > 256) return false;
  const parts = value.split(",").map((part) => part.trim());
  if (parts.length > 100) return false;
  return parts.every((part) => {
    const match = /^(\d{1,6})(?:\s*-\s*(\d{0,6}))?$/.exec(part);
    if (!match) return false;
    const start = Number(match[1]);
    if (start < 1) return false;
    if (match[2] === undefined || match[2] === "") return true;
    return Number(match[2]) >= start;
  });
}

export const OCR_STATUS_LABELS: Readonly<Record<string, string>> = {
  queued: "Queued",
  running: "Reading",
  completed: "Completed",
  partially_completed: "Partly completed",
  failed: "Failed",
  canceled: "Cancelled",
};

export function ocrStatusLabel(status: string): string {
  return OCR_STATUS_LABELS[status] ?? status;
}

export function ocrJobFinished(status: string): boolean {
  return status === "completed" || status === "partially_completed" || status === "failed" || status === "canceled";
}
