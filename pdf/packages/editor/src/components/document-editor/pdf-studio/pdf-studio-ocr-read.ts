/**
 * Reading text from a page image (docs/pdf-editor/README.md, scanned pages). Wellfriend OCR (`/api/ocr/v1`, crate
 * `wf-ocr`) reads one page image per job in AI mode; the job's files and result are deleted as soon as they are
 * read. Boxes come back page-relative on the uploaded image and are mapped to PDF user space through the page's
 * `transform72`. Shared by the page reader (QF-9080) and the outlined-text reader (QF-9084).
 *
 * QF-9223: a whole document is read as a few jobs of up to 15 pages (the OCR price's base unit), each a PDF of
 * those pages as they are now (`extractPages`), run side by side; a page's boxes are page-relative on the page as
 * displayed, so they map through the same `transform72` at 72 dpi.
 */
import {
  OcrRequestError,
  cancelOcrJob,
  createOcrJob,
  deleteOcrJob,
  getOcrConsent,
  getOcrJob,
  getOcrResultBatch,
  ocrIdempotencyKey,
  type OcrJob,
  type OcrResultPage,
} from "@/lib/ocr/api";
import { ocrConsentNeeded } from "@/lib/ocr/consent";
import { ocrCodeMessage } from "@/lib/ocr/errors";
import { OCR_JOB_INCLUDED_PAGES } from "@/lib/ocr/price";
import { boxToCss, invertTransform, transformPoint, type PdfEngineClient } from "@/components/document-editor/pdf-studio/pdf-engine-client";
import type { OcrTextLine, PageInfo, PdfRect, Transform } from "@/components/document-editor/pdf-studio/pdf-studio-types";

export const OCR_DPI = 200;
/** Longest side of the uploaded page image, in pixels. */
export const OCR_MAX_SIDE = 3000;
/** QF-9224: the JPEG quality of a whole page sent for reading. */
export const PAGE_JPEG_QUALITY = 0.92;
const POLL_MS = 1000;
/** QF-9223: pages per whole-document job: the OCR price's base unit, so a job costs the base price. */
export const DOCUMENT_JOB_PAGES = OCR_JOB_INCLUDED_PAGES;
/** QF-9223: the most bytes one whole-document job uploads; a larger group of pages is split. */
export const DOCUMENT_JOB_BYTES = 40 * 1024 * 1024;
/** QF-9223: whole-document jobs read at once (the server reads each job's pages side by side as well). */
export const DOCUMENT_JOBS_AT_ONCE = 3;
/** QF-9223: the most pages one "Read all pages" run reads. */
export const DOCUMENT_MAX_PAGES = 500;
const TERMINAL = new Set<OcrJob["status"]>(["completed", "partially_completed", "failed", "canceled"]);

function round(value: number) {
  return Math.round(value * 100) / 100;
}

/** A page-relative OCR box `[x0, y0, x1, y1]` (top-left origin, on an image of `width` x `height` px at `dpi`) in user space. */
export function ocrBoxToUser(box: number[], transform72: readonly number[], image: { width: number; height: number; dpi: number; left?: number; top?: number }): PdfRect | null {
  if (box.length !== 4 || box.some((value) => !Number.isFinite(value))) return null;
  const inverse = invertTransform(transform72);
  const scale = 72 / image.dpi;
  const corners = [
    [box[0], box[1]],
    [box[2], box[1]],
    [box[0], box[3]],
    [box[2], box[3]],
  ].map(([x, y]) => transformPoint(inverse, ((image.left ?? 0) + x * image.width) * scale, ((image.top ?? 0) + y * image.height) * scale));
  const xs = corners.map((point) => point[0]);
  const ys = corners.map((point) => point[1]);
  const rect = { x: round(Math.min(...xs)), y: round(Math.min(...ys)), width: round(Math.max(...xs) - Math.min(...xs)), height: round(Math.max(...ys) - Math.min(...ys)) };
  return rect.width > 0 && rect.height > 0 ? rect : null;
}

/** The OCR page's lines in reading order as editor lines (words without spaces, boxes in user space). */
export function ocrLines(page: OcrResultPage, transform72: readonly number[], image: { width: number; height: number; dpi: number; left?: number; top?: number }): OcrTextLine[] {
  const lines: OcrTextLine[] = [];
  for (const block of page.blocks ?? []) {
    for (const paragraph of block.paragraphs ?? []) {
      for (const line of paragraph.lines ?? []) {
        const words: { text: string; rect: PdfRect }[] = [];
        for (const word of line.words ?? []) {
          const rect = ocrBoxToUser(word.geometry?.bbox ?? [], transform72, image);
          const text = word.text.replace(/[\u0000-\u001f\u007f]/g, "").trim();
          if (!rect || !text) continue;
          // A word with an inner space becomes several words sharing its box.
          const parts = text.split(/\s+/);
          const step = rect.width / parts.length;
          parts.forEach((part, index) => words.push({ text: part, rect: { ...rect, x: round(rect.x + step * index), width: round(step) } }));
        }
        if (!words.length) continue;
        const x0 = Math.min(...words.map((word) => word.rect.x));
        const y0 = Math.min(...words.map((word) => word.rect.y));
        const x1 = Math.max(...words.map((word) => word.rect.x + word.rect.width));
        const y1 = Math.max(...words.map((word) => word.rect.y + word.rect.height));
        lines.push({ text: words.map((word) => word.text).join(" "), rect: { x: round(x0), y: round(y0), width: round(x1 - x0), height: round(y1 - y0) }, words });
      }
    }
  }
  return lines;
}

/**
 * The page (or the part of it under `crop`, user space) for reading: rendered by the editor's engine at up to
 * 200 dpi, the longest side at most 3000 px. QF-9224: a whole page goes as a JPEG (a scan's PNG was several MB and
 * its upload the slowest step before the read; the reader works on a greyscale JPEG of at most 1568 px anyway); a
 * small region stays a PNG.
 */
export async function pageImage(engine: PdfEngineClient, page: number, transform72: Transform, size: [number, number], crop: [number, number, number, number] | null = null) {
  const span = crop ? Math.max(crop[2] - crop[0], crop[3] - crop[1]) : Math.max(size[0], size[1]);
  // A small region is read at a higher density, so a logo's letters are big enough to read.
  const dpi = Math.max(72, Math.min(crop ? 400 : OCR_DPI, Math.floor((OCR_MAX_SIDE * 72) / Math.max(1, span))));
  const { bitmap, width, height } = await engine.render(page, dpi);
  const box = crop ? boxToCss(transform72, crop, dpi / 72) : { left: 0, top: 0, width, height };
  const pad = crop ? Math.round(dpi / 12) : 0;
  const left = Math.max(0, Math.floor(box.left) - pad);
  const top = Math.max(0, Math.floor(box.top) - pad);
  const cropWidth = Math.max(1, Math.min(width - left, Math.ceil(box.width) + pad * 2));
  const cropHeight = Math.max(1, Math.min(height - top, Math.ceil(box.height) + pad * 2));
  const canvas = document.createElement("canvas");
  canvas.width = cropWidth;
  canvas.height = cropHeight;
  canvas.getContext("2d")?.drawImage(bitmap, left, top, cropWidth, cropHeight, 0, 0, cropWidth, cropHeight);
  bitmap.close();
  const type = crop ? "image/png" : "image/jpeg";
  const blob = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, type, PAGE_JPEG_QUALITY));
  if (!blob) throw new Error("The page could not be prepared for reading.");
  return { file: new File([blob], `page-${page}.${crop ? "png" : "jpg"}`, { type }), width: cropWidth, height: cropHeight, dpi, left, top };
}

/** QF-8640: OCR refusals by code, so a bare code (`insufficient_credits`) is never shown as the message. */
const OCR_CODE_TEXT: Record<string, string> = {
  insufficient_credits: "Your credits do not cover this page. Buy credits in Billing to continue. Nothing was charged.",
  INSUFFICIENT_CREDITS: "Your credits do not cover this page. Buy credits in Billing to continue. Nothing was charged.",
};

/** QF-8640: a refusal as a sentence: a known code's text, and a bare machine code replaced by a sentence. */
export function readableOcrMessage(message: string | undefined | null): string {
  if (!message) return "The text on this page could not be read right now.";
  if (OCR_CODE_TEXT[message]) return OCR_CODE_TEXT[message];
  return /^[A-Za-z_]+$/.test(message) ? "The text on this page could not be read. Nothing was charged." : message;
}

export type ReadStep = "preparing" | "sending" | "queued" | "reading" | "placing";

/** Thrown when reading was stopped; nothing is shown for it. */
export class ReadCancelled extends Error {}

/** How far a job has got: its pages read so far and its page count (once intake counted them). */
export type JobProgress = { done: number; total: number | null };

/**
 * A file read by Wellfriend OCR as one job: every page of its result, in page order. The job is deleted as soon as
 * its result is read (its files and result are not kept), and cancelled when `cancelled()` turns true.
 */
export async function readJob(file: File, onStep: (step: ReadStep) => void, cancelled: () => boolean, onProgress?: (progress: JobProgress) => void): Promise<OcrResultPage[]> {
  let jobId: string | null = null;
  try {
    onStep("sending");
    let job = await createOcrJob(file, { mode: "read", outputs: ["json"], quality: "standard" }, ocrIdempotencyKey());
    jobId = job.id;
    while (!TERMINAL.has(job.status)) {
      if (cancelled()) {
        void cancelOcrJob(job.id, ocrIdempotencyKey()).catch(() => undefined);
        throw new ReadCancelled();
      }
      onStep(job.status === "queued" ? "queued" : "reading");
      onProgress?.({ done: job.pages?.done ?? 0, total: job.pages?.total ?? null });
      await new Promise((resolve) => window.setTimeout(resolve, POLL_MS));
      job = await getOcrJob(job.id);
    }
    if (job.status !== "completed" && job.status !== "partially_completed") {
      throw new Error(readableOcrMessage(job.error?.code && OCR_CODE_TEXT[job.error.code] ? job.error.code : job.error?.message ?? "The text on this page could not be read."));
    }
    onStep("placing");
    const pages: OcrResultPage[] = [];
    let token: string | null = null;
    do {
      const result = await getOcrResultBatch(job.id, token, { pageSize: 100 });
      pages.push(...result.pages);
      token = result.next_page_token;
    } while (token);
    return pages;
  } finally {
    // The uploaded file and the result are not kept once read.
    if (jobId) void deleteOcrJob(jobId, ocrIdempotencyKey()).catch(() => undefined);
  }
}

/** One page image read by Wellfriend OCR: one job (one page), deleted as soon as its result is read. */
export async function readImage(file: File, onStep: (step: ReadStep) => void, cancelled: () => boolean): Promise<OcrResultPage | null> {
  return (await readJob(file, onStep, cancelled))[0] ?? null;
}

/**
 * QF-9223: the jobs a whole-document read sends: the pages in document order, up to `DOCUMENT_JOB_PAGES` a job, and
 * a group whose PDF is over `DOCUMENT_JOB_BYTES` split in halves (a single page always goes alone). `bytesOf`
 * measures a group's PDF (the engine's `extractPages`), so the plan, and with it the price, is exact before anything
 * is sent.
 */
export async function planDocumentJobs<T>(pages: readonly T[], bytesOf: (group: T[]) => Promise<number>, limits: { pages: number; bytes: number } = { pages: DOCUMENT_JOB_PAGES, bytes: DOCUMENT_JOB_BYTES }): Promise<T[][]> {
  const jobs: T[][] = [];
  const place = async (group: T[]): Promise<void> => {
    if (group.length > 1 && (await bytesOf(group)) > limits.bytes) {
      const half = Math.ceil(group.length / 2);
      await place(group.slice(0, half));
      await place(group.slice(half));
      return;
    }
    jobs.push(group);
  };
  for (let start = 0; start < pages.length; start += limits.pages) await place(pages.slice(start, start + limits.pages));
  return jobs;
}

/**
 * QF-9223: the lines of each page of `pages` (displayed page numbers), read as ONE job: a PDF of those pages as they
 * are now. A page the reader returned nothing for gets no lines.
 */
export async function readPagesJob(engine: PdfEngineClient, pages: readonly number[], onStep: (step: ReadStep) => void, cancelled: () => boolean, onProgress: (progress: JobProgress) => void): Promise<Map<number, OcrTextLine[]>> {
  onStep("preparing");
  // Each page's geometry as it is sent, so a page moved while the job runs still maps onto the page that was read.
  const infos = new Map<number, PageInfo>();
  for (const target of pages) infos.set(target, await engine.pageInfo(target));
  const pdf = await engine.extractPages([...pages]);
  if (cancelled()) throw new ReadCancelled();
  const file = new File([pdf as BlobPart], `pages-${pages[0]}-${pages[pages.length - 1]}.pdf`, { type: "application/pdf" });
  const results = await readJob(file, onStep, cancelled, onProgress);
  const lines = new Map<number, OcrTextLine[]>();
  for (const result of results) {
    const target = pages[result.page_no - 1];
    const info = target === undefined ? undefined : infos.get(target);
    if (target === undefined || !info) continue;
    // Boxes are page-relative on the page as displayed: at 72 dpi that is the page's size in points.
    lines.set(target, ocrLines(result, info.transform72, { width: info.width, height: info.height, dpi: 72 }));
  }
  for (const target of pages) if (!lines.has(target)) lines.set(target, []);
  return lines;
}

/** Every line of a page, read from its rendered image. */
export async function readPageLines(engine: PdfEngineClient, page: number, onStep: (step: ReadStep) => void, cancelled: () => boolean): Promise<OcrTextLine[]> {
  onStep("preparing");
  const info = await engine.pageInfo(page);
  const image = await pageImage(engine, page, info.transform72, [info.width, info.height]);
  if (cancelled()) throw new ReadCancelled();
  const result = await readImage(image.file, onStep, cancelled);
  return result ? ocrLines(result, info.transform72, { width: image.width, height: image.height, dpi: image.dpi }) : [];
}

/** The text drawn inside `bounds` (outlined letters, a logo), read from the rendered page. */
export async function readRegionText(engine: PdfEngineClient, page: number, bounds: [number, number, number, number], onStep: (step: ReadStep) => void, cancelled: () => boolean): Promise<string> {
  onStep("preparing");
  const info = await engine.pageInfo(page);
  const image = await pageImage(engine, page, info.transform72, [info.width, info.height], bounds);
  const result = await readImage(image.file, onStep, cancelled);
  const lines = result ? ocrLines(result, info.transform72, image) : [];
  return lines.map((line) => line.text).join(" ").trim();
}

/** Where the account stands before anything is sent: both agreements accepted, or which one is missing. */
export async function readingAgreement(): Promise<"ok" | "ai" | "ocr"> {
  const response = await fetch("/api/user/ai-processing", { credentials: "same-origin", cache: "no-store" });
  const state = response.ok ? ((await response.json()) as { aiProcessingAllowed?: boolean }) : null;
  if (state?.aiProcessingAllowed !== true) return "ai";
  if (ocrConsentNeeded(await getOcrConsent())) return "ocr";
  return "ok";
}

/** A reading failure in words; `agreement` when the server says the AI processing agreement is missing (QF-2591). */
export function readFailure(error: unknown): { agreement: boolean; message: string } {
  if (error instanceof OcrRequestError) {
    if (error.code === "AI_PROCESSING_NOT_ENABLED") return { agreement: true, message: "" };
    return { agreement: false, message: OCR_CODE_TEXT[error.code] ?? readableOcrMessage(ocrCodeMessage(error.code, error) || error.message) };
  }
  return { agreement: false, message: readableOcrMessage((error as Error)?.message) };
}
