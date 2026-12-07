"use client";

import * as React from "react";

import { createOcrJob, getOcrJob, getOcrResultBatch, ocrIdempotencyKey, OcrRequestError, type OcrExtractedDocument, type OcrJob, type OcrJobOptions } from "@/lib/ocr/api";
import { ocrCodeMessage, ocrErrorMessage } from "@/lib/ocr/errors";
import { ocrJobFinished } from "@/lib/ocr/formats";

/** The most pages a template test reads: the first pages of the file, nothing more. */
export const OCR_SAMPLE_PAGES = 2;

/**
 * The job a template test starts: an ordinary Extract job through
 * `POST /jobs` with the template, JSON only and the first
 * `OCR_SAMPLE_PAGES` pages. A browser session is never a test key, so its
 * pages are charged exactly like any upload's.
 */
export function ocrSampleOptions(templateId: string): OcrJobOptions {
  return { mode: "extract", outputs: ["json"], quality: "standard", template_id: templateId, pages: `1-${OCR_SAMPLE_PAGES}`, save_history: false };
}

export type OcrSampleState =
  | { status: "idle" }
  | { status: "uploading"; sent: number; total: number }
  | { status: "running"; job: OcrJob }
  | { status: "done"; job: OcrJob; documents: OcrExtractedDocument[] }
  | { status: "failed"; message: string; code: string | null; job: OcrJob | null };

/**
 * "Test on a sample" (architecture §14.1 item 6): run one template on the
 * first pages of a chosen file and show what it extracted. The job is
 * followed until it finishes (every 2 seconds), then its first result batch
 * is read; leaving the page stops following it, and the job stays in the
 * account's job list. It is billed in plan credits like any OCR job
 * (QF-3244: there is no OCR page balance or free run to read first).
 */
export function useOcrTemplateSample(templateId: string) {
  const [file, setFileState] = React.useState<File | null>(null);
  const [state, setState] = React.useState<OcrSampleState>({ status: "idle" });
  const intent = React.useRef<string | null>(null);
  const following = React.useRef<AbortController | null>(null);

  React.useEffect(() => {
    return () => {
      following.current?.abort();
    };
  }, []);

  const follow = React.useCallback(async (job: OcrJob, signal: AbortSignal) => {
    let current = job;
    while (!ocrJobFinished(current.status)) {
      await new Promise((resolve) => setTimeout(resolve, 2_000));
      if (signal.aborted) return;
      current = await getOcrJob(current.id, { signal });
      if (signal.aborted) return;
      setState({ status: "running", job: current });
    }
    if (!current.result.available) {
      setState({ status: "failed", message: current.error ? ocrCodeMessage(current.error.code) : "The test did not produce a result.", code: current.error?.code ?? null, job: current });
      return;
    }
    const batch = await getOcrResultBatch(current.id, null, { signal, pageSize: OCR_SAMPLE_PAGES });
    if (signal.aborted) return;
    setState({ status: "done", job: current, documents: batch.documents ?? [] });
  }, []);

  async function run() {
    if (!file || state.status === "uploading" || state.status === "running") return;
    intent.current ??= ocrIdempotencyKey();
    following.current?.abort();
    const controller = new AbortController();
    following.current = controller;
    setState({ status: "uploading", sent: 0, total: file.size });
    try {
      // QF-5400: the sample's upload in real bytes, at most once an animation frame.
      let frame = 0;
      const onUploadProgress = (sent: number, total: number) => {
        if (frame) return;
        frame = window.requestAnimationFrame(() => { frame = 0; setState((now) => (now.status === "uploading" ? { status: "uploading", sent, total } : now)); });
      };
      const job = await createOcrJob(file, ocrSampleOptions(templateId), intent.current, null, { signal: controller.signal, onUploadProgress });
      if (frame) window.cancelAnimationFrame(frame);
      intent.current = null;
      if (controller.signal.aborted) return;
      setState({ status: "running", job });
      await follow(job, controller.signal);
    } catch (error) {
      if (controller.signal.aborted) return;
      // A refused request released its key; a lost response retries with the same one.
      if (error instanceof OcrRequestError) intent.current = null;
      setState((now) => ({ status: "failed", message: ocrErrorMessage(error), code: error instanceof OcrRequestError ? error.code : null, job: now.status === "running" ? now.job : null }));
    }
  }

  return {
    file,
    setFile: (next: File | null) => {
      intent.current = null;
      if (state.status !== "uploading" && state.status !== "running") setState({ status: "idle" });
      setFileState(next);
    },
    state,
    busy: state.status === "uploading" || state.status === "running",
    run,
    reset: () => {
      following.current?.abort();
      intent.current = null;
      setState({ status: "idle" });
    },
  };
}

export type OcrTemplateSampleController = ReturnType<typeof useOcrTemplateSample>;
