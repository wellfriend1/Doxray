"use client";

import * as React from "react";

import { listOcrJobs, type OcrJob } from "@/lib/ocr/api";
import { ocrErrorMessage } from "@/lib/ocr/errors";

export type OcrRecentRow = { id: string; name: string; mode: string; createdAt: string; job: OcrJob };

export const OCR_RECENT_PAGE_SIZE = 20;

export const OCR_RECENT_STATUS_FILTERS = [
  { value: "all", label: "All jobs" },
  { value: "active", label: "In progress" },
  { value: "done", label: "Completed" },
  { value: "failed", label: "Failed or cancelled" },
] as const;

function matchesStatus(row: OcrRecentRow, filter: string) {
  const status = row.job.status;
  if (filter === "active") return status === "queued" || status === "running";
  if (filter === "done") return status === "completed" || status === "partially_completed";
  if (filter === "failed") return status === "failed" || status === "canceled";
  return true;
}

function row(job: OcrJob): OcrRecentRow {
  return { id: job.id, name: job.input.name, mode: job.mode, createdAt: job.created_at, job };
}

/**
 * This account's OCR jobs from `GET /jobs` (newest first), one page of
 * {@link OCR_RECENT_PAGE_SIZE} at a time: the list is the API's, so it is the
 * same in every browser and on every device. Search and the status filter
 * apply to the jobs loaded so far; "Load more" follows the API's cursor.
 */
export function useOcrRecentJobs() {
  const [rows, setRows] = React.useState<OcrRecentRow[] | null>(null);
  const [cursor, setCursor] = React.useState<string | null>(null);
  const [loadingMore, setLoadingMore] = React.useState(false);
  const [failure, setFailure] = React.useState<string | null>(null);
  const [query, setQuery] = React.useState("");
  const [status, setStatus] = React.useState("all");

  React.useEffect(() => {
    const controller = new AbortController();
    listOcrJobs(null, { signal: controller.signal, limit: OCR_RECENT_PAGE_SIZE })
      .then((page) => {
        setRows(page.data.map(row));
        setCursor(page.next_cursor);
      })
      .catch((error: unknown) => {
        if (controller.signal.aborted) return;
        setFailure(ocrErrorMessage(error));
        setRows([]);
      });
    return () => controller.abort();
  }, []);

  async function loadMore() {
    if (!cursor || loadingMore) return;
    setLoadingMore(true);
    setFailure(null);
    try {
      const page = await listOcrJobs(cursor, { limit: OCR_RECENT_PAGE_SIZE });
      setRows((current) => {
        const seen = new Set((current ?? []).map((item) => item.id));
        return [...(current ?? []), ...page.data.filter((job) => !seen.has(job.id)).map(row)];
      });
      setCursor(page.next_cursor);
    } catch (error) {
      setFailure(ocrErrorMessage(error));
    } finally {
      setLoadingMore(false);
    }
  }

  const needle = query.trim().toLowerCase();
  const visible = (rows ?? []).filter((item) => (!needle || item.name.toLowerCase().includes(needle)) && matchesStatus(item, status));
  return { rows, visible, query, setQuery, status, setStatus, hasMore: cursor !== null, loadMore, loadingMore, failure };
}
