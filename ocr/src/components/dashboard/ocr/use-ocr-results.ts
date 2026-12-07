"use client";

import * as React from "react";

import { getOcrResultBatch, type OcrExtractedDocument, type OcrResultPage } from "@/lib/ocr/api";
import { downloadOcrResult } from "@/lib/ocr/downloads";
import { ocrErrorMessage } from "@/lib/ocr/errors";

const PREVIEW_BATCH = 10;

/**
 * A finished job's results (mounted only once they exist): page previews read in batches from the JSON
 * result (the API pages it), the Extract documents that come with the first
 * batch, and one download at a time per format.
 */
export function useOcrResults(jobId: string) {
  const [pages, setPages] = React.useState<OcrResultPage[]>([]);
  const [documents, setDocuments] = React.useState<OcrExtractedDocument[]>([]);
  const [next, setNext] = React.useState<string | null>(null);
  // Mounted once the results exist: the first batch loads at once.
  const [loading, setLoading] = React.useState(true);
  const [error, setError] = React.useState<string | null>(null);
  const [downloading, setDownloading] = React.useState<string | null>(null);
  const [downloadError, setDownloadError] = React.useState<string | null>(null);

  const load = React.useCallback(async (token: string | null, signal?: AbortSignal) => {
    setLoading(true);
    setError(null);
    try {
      const batch = await getOcrResultBatch(jobId, token, { signal, pageSize: PREVIEW_BATCH });
      if (signal?.aborted) return;
      setPages((current) => (token ? [...current, ...batch.pages] : batch.pages));
      if (!token) setDocuments(batch.documents ?? []);
      setNext(batch.next_page_token);
    } catch (caught) {
      if (signal?.aborted) return;
      setError(ocrErrorMessage(caught));
    } finally {
      if (!signal?.aborted) setLoading(false);
    }
  }, [jobId]);

  React.useEffect(() => {
    const controller = new AbortController();
    getOcrResultBatch(jobId, null, { signal: controller.signal, pageSize: PREVIEW_BATCH }).then(
      (batch) => {
        setPages(batch.pages);
        setDocuments(batch.documents ?? []);
        setNext(batch.next_page_token);
        setError(null);
        setLoading(false);
      },
      (caught: unknown) => {
        if (controller.signal.aborted) return;
        setError(ocrErrorMessage(caught));
        setLoading(false);
      },
    );
    return () => controller.abort();
  }, [jobId]);

  async function download(format: string) {
    setDownloading(format);
    setDownloadError(null);
    try {
      await downloadOcrResult(jobId, format);
    } catch (caught) {
      setDownloadError(ocrErrorMessage(caught));
    } finally {
      setDownloading(null);
    }
  }

  return {
    pages,
    documents,
    hasMore: Boolean(next),
    loadMore: () => void load(next),
    loading,
    error,
    retry: () => void load(null),
    download,
    downloading,
    downloadError,
  };
}

export type OcrResultsController = ReturnType<typeof useOcrResults>;
