/**
 * Saving an OCR result in the browser. JSON is assembled from every page
 * batch of `GET …/result?format=json` (the API pages it); every other format
 * is a signed link when storage offers one, or the bytes otherwise.
 */
import { fetchOcrResultFile, getOcrResultBatch, type OcrResultBatch, type OcrResultPage } from "@/lib/ocr/api";
import { ocrFormat } from "@/lib/ocr/formats";

function saveBlob(blob: Blob, fileName: string) {
  const href = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = href;
  link.download = fileName;
  link.rel = "noopener";
  document.body.append(link);
  link.click();
  link.remove();
  window.setTimeout(() => URL.revokeObjectURL(href), 30_000);
}

async function fullJson(jobId: string): Promise<Blob> {
  let token: string | null = null;
  let first: OcrResultBatch | null = null;
  const pages: OcrResultPage[] = [];
  do {
    const batch: OcrResultBatch = await getOcrResultBatch(jobId, token, { pageSize: 100 });
    first ??= batch;
    pages.push(...batch.pages);
    token = batch.next_page_token;
  } while (token);
  const head = first as OcrResultBatch;
  const result = { job_id: head.job_id, engine: head.engine, pages, documents: head.documents, failed_pages: head.failed_pages, usage: head.usage };
  return new Blob([JSON.stringify(result, null, 2)], { type: "application/json" });
}

/** Downloads one format of a finished job. */
export async function downloadOcrResult(jobId: string, format: string): Promise<void> {
  const fileName = `${jobId}.${ocrFormat(format)?.extension ?? format}`;
  if (format === "json") {
    saveBlob(await fullJson(jobId), fileName);
    return;
  }
  // QF-2921: the bytes come through this origin; the page never leaves for a storage link.
  saveBlob(await fetchOcrResultFile(jobId, format), fileName);
}
