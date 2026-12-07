"use client";

import * as React from "react";

import { cancelOcrJob, deleteOcrJob, listOcrJobs, ocrIdempotencyKey, type OcrJob, type OcrJobList } from "@/lib/ocr/api";
import { downloadOcrResult } from "@/lib/ocr/downloads";
import { isOcrUnavailable, ocrErrorMessage } from "@/lib/ocr/errors";
import { ocrJobFinished } from "@/lib/ocr/formats";

export const OCR_HISTORY_PAGE_SIZE = 20;

/** The History URL for a search and a keyset cursor (`null`: the newest jobs). */
export function ocrHistoryHref(query: string, cursor: string | null): string {
  const search = new URLSearchParams();
  if (query.trim()) search.set("q", query.trim());
  if (cursor) search.set("cursor", cursor);
  const text = search.toString();
  return text ? `/dashboard/ocr/history?${text}` : "/dashboard/ocr/history";
}

/** One keyset page of `GET /jobs`, searched by name on the server (`q`). */
export async function ocrHistoryRead(query: string, cursor: string | null, signal: AbortSignal): Promise<{ list: OcrJobList } | { unavailable: true }> {
  try {
    return { list: await listOcrJobs(cursor, { signal, limit: OCR_HISTORY_PAGE_SIZE, q: query }) };
  } catch (error) {
    if (isOcrUnavailable(error)) return { unavailable: true };
    throw error;
  }
}

/**
 * One History row's writes: download a format again, and delete (or cancel)
 * the job. The delete's Idempotency-Key belongs to the intent, so a retry
 * after a lost answer never deletes twice; the row shows the job the API
 * answers with.
 */
export function useOcrHistoryRow(initial: OcrJob) {
  const [job, setJob] = React.useState(initial);
  // QF-3423: the live list's newer read of the job, unless this row already deleted it.
  React.useEffect(() => setJob((current) => (current.deleted ? current : initial)), [initial]);
  const [downloading, setDownloading] = React.useState<string | null>(null);
  const [removing, setRemoving] = React.useState(false);
  const [failure, setFailure] = React.useState<string | null>(null);
  const intent = React.useRef<string | null>(null);

  async function download(format: string) {
    if (downloading) return;
    setDownloading(format);
    setFailure(null);
    try {
      await downloadOcrResult(job.id, format);
    } catch (error) {
      setFailure(ocrErrorMessage(error));
    } finally {
      setDownloading(null);
    }
  }

  async function remove() {
    if (removing) return;
    intent.current ??= ocrIdempotencyKey();
    setRemoving(true);
    setFailure(null);
    try {
      // A running job is cancelled (`POST /jobs/{id}/cancel`: pages already read keep their results); a finished one's
      // files and results are deleted (`DELETE /jobs/{id}`).
      if (!ocrJobFinished(job.status)) {
        const canceled = await cancelOcrJob(job.id, intent.current);
        intent.current = null;
        setJob(canceled);
        return;
      }
      const removed = await deleteOcrJob(job.id, intent.current);
      intent.current = null;
      setJob({ ...removed, deleted: true });
    } catch (error) {
      setFailure(ocrErrorMessage(error));
    } finally {
      setRemoving(false);
    }
  }

  return { job, download, downloading, remove, removing, failure };
}
