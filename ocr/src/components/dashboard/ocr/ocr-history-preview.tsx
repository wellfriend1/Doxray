"use client";

import * as React from "react";
import Link from "next/link";
import { Clock3, Eye, ImageOff } from "lucide-react";

import { EdgeNotice } from "@/components/tool-workspace/edge-states";
import { PreviewViewport, previewScale } from "@/components/tool-workspace/preview-viewport";
import { Alert } from "@/components/ui/alert";
import { Button, buttonVariants } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle, DialogTrigger } from "@/components/ui/dialog";
import { ProcessingProgress } from "@/components/ui/transfer-progress";
import { getOcrJob, getOcrResultBatch, ocrPageImageUrl, type OcrJob, type OcrResultPage } from "@/lib/ocr/api";
import { ocrConfidencePercent, ocrPageImageSize, ocrPageText } from "@/lib/ocr/document";
import { ocrCodeMessage, ocrErrorMessage } from "@/lib/ocr/errors";
import { ocrJobFinished, ocrModeLabel } from "@/lib/ocr/formats";
import type { ZoomMode } from "@/lib/tool-workspace/session";
import { cn } from "@/lib/utils";

/**
 * QF-3423: the OCR History's designed states and result preview. Each row
 * says, in words, where its job stands (waiting, reading page N of M with a
 * bar, failed and why, some pages unread, cancelled, results deleted), and
 * running jobs are read again until they finish. A finished job's result
 * opens in place: the page as it was read (zoom, fit, pages) beside the text
 * recognised on it, without leaving the list.
 */

const LIVE_POLL_MS = 4_000;

/** Images of the pages are kept 1 hour after the upload (`wf-ocr` input retention). */
const PAGE_IMAGE_MS = 24 * 3_600_000;

/** One line under a job's name: what happened, in words. */
export function OcrJobStateLine({ job }: { job: OcrJob }) {
  const total = job.pages.total ?? 0;
  if (job.deleted || job.result.expired) return <span className="font-ui text-[12px] font-semibold text-[var(--text-secondary)]" data-ui="ocr-job-state" data-state="deleted">Results deleted; the file and its results are gone.</span>;
  if (job.status === "queued") return <span className="inline-flex items-center gap-1 font-ui text-[12px] font-semibold text-[var(--text-secondary)]" data-ui="ocr-job-state" data-state="queued"><Clock3 size={12} aria-hidden="true" /> Waiting to start.</span>;
  if (job.status === "running") {
    return (
      <span className="grid min-w-0 max-w-[16rem] gap-1" data-ui="ocr-job-state" data-state="running">
        {/* QF-5400: the shared processing display (pages read, time left from their rate). */}
        <ProcessingProgress status="running" label={total ? `Reading page ${Math.min(job.pages.done + 1, total)} of ${total}` : "Opening the file and counting its pages"} fraction={total > 0 ? job.pages.done / total : null} startedAt={job.started_at} runKey={job.id} />
      </span>
    );
  }
  if (job.status === "failed") return <span className="font-ui text-[12px] font-semibold text-[var(--text-danger)]" data-ui="ocr-job-state" data-state="failed">{job.error ? ocrCodeMessage(job.error.code) : "The job failed. Pages that were not read are not charged."}</span>;
  if (job.status === "canceled") return <span className="font-ui text-[12px] font-semibold text-[var(--text-secondary)]" data-ui="ocr-job-state" data-state="canceled">{job.result.available ? "Cancelled. The pages read before it stopped are kept." : "Cancelled before any page was read."}</span>;
  if (job.status === "partially_completed" || job.pages.failed > 0) {
    const failed = job.pages.failed || job.failed_pages.length;
    return <span className="font-ui text-[12px] font-semibold text-[var(--text-warning)]" data-ui="ocr-job-state" data-state="partial">{failed === 1 ? "1 page could not be read" : `${failed} pages could not be read`} and {failed === 1 ? "was" : "were"} not charged.</span>;
  }
  return null;
}

/**
 * The page's jobs, kept current: every job that is not finished is read
 * again every few seconds (one request per running job) until it finishes.
 * `stale` is true while a re-read fails (the list shows the last answer).
 */
export function useLiveOcrJobs(initial: OcrJob[]) {
  const [jobs, setJobs] = React.useState(initial);
  const [stale, setStale] = React.useState(false);
  React.useEffect(() => setJobs(initial), [initial]);
  const running = jobs.filter((job) => !ocrJobFinished(job.status) && !job.deleted).map((job) => job.id).join(",");
  React.useEffect(() => {
    if (!running) return;
    const controller = new AbortController();
    const timer = window.setInterval(async () => {
      if (typeof navigator !== "undefined" && !navigator.onLine) return;
      try {
        const reads = await Promise.all(running.split(",").map((jobId) => getOcrJob(jobId, { signal: controller.signal })));
        if (controller.signal.aborted) return;
        setStale(false);
        setJobs((current) => current.map((job) => reads.find((read) => read.id === job.id) ?? job));
      } catch {
        if (!controller.signal.aborted) setStale(true);
      }
    }, LIVE_POLL_MS);
    return () => {
      controller.abort();
      window.clearInterval(timer);
    };
  }, [running]);
  return { jobs, stale };
}

function PageImage({ jobId, page, alt }: { jobId: string; page: OcrResultPage; alt: string }) {
  const [zoom, setZoom] = React.useState<ZoomMode>("fit");
  const [failed, setFailed] = React.useState(false);
  const size = ocrPageImageSize(page);
  React.useEffect(() => setFailed(false), [jobId, page.page_no]);
  if (!size || failed) {
    return (
      <div className="flex h-full flex-col items-center justify-center gap-2 p-6 text-center" data-ui="ocr-preview-no-image">
        <ImageOff size={22} aria-hidden="true" className="text-[var(--text-tertiary)]" />
        <p className="max-w-xs font-ui text-[13px] leading-5 text-[var(--text-secondary)]">{size ? "The page image is no longer kept (images are deleted 1 hour after the upload). The text read from it is beside it." : "This page has no image (a spreadsheet or office page). Its text is beside it."}</p>
      </div>
    );
  }
  return (
    <PreviewViewport label={`Page ${page.page_no} as it was read`} zoom={zoom} onZoom={setZoom}>
      {(zone) => {
        const scale = previewScale(zoom, size, zone);
        if (!scale) return <span className="h-[300px] w-[220px] animate-pulse bg-[var(--bg-hover)]" aria-busy="true" />;
        // eslint-disable-next-line @next/next/no-img-element
        return <img src={ocrPageImageUrl(jobId, page.page_no)} alt={alt} width={Math.round(size.width * scale)} height={Math.round(size.height * scale)} onError={() => setFailed(true)} className="block shrink-0 bg-white shadow-[var(--shadow-sm)]" data-ui="ocr-preview-image" />;
      }}
    </PreviewViewport>
  );
}

/** A finished job's result, previewed in place: the page beside its text, page by page. */
function ResultPreview({ job }: { job: OcrJob }) {
  const [pages, setPages] = React.useState<OcrResultPage[] | null>(null);
  const [documents, setDocuments] = React.useState(0);
  const [error, setError] = React.useState<string | null>(null);
  const [index, setIndex] = React.useState(0);
  const [attempt, setAttempt] = React.useState(0);
  React.useEffect(() => {
    const controller = new AbortController();
    setError(null);
    getOcrResultBatch(job.id, null, { signal: controller.signal, pageSize: 10 }).then(
      (batch) => { setPages(batch.pages); setDocuments(batch.documents?.length ?? 0); },
      (caught: unknown) => { if (!controller.signal.aborted) setError(ocrErrorMessage(caught)); },
    );
    return () => controller.abort();
  }, [job.id, attempt]);
  if (error) return <div data-ui="ocr-preview-error"><Alert tone="danger">{error} <Button type="button" size="sm" variant="secondary" className="ml-2" onClick={() => { setPages(null); setAttempt((value) => value + 1); }}>Try again</Button></Alert></div>;
  if (!pages) return <div className="h-[420px] animate-pulse rounded-lg bg-[var(--bg-hover)]" aria-busy="true" aria-label="Loading the result" />;
  if (!pages.length) return <Alert tone="info">This job has no pages to show.</Alert>;
  const page = pages[Math.min(index, pages.length - 1)];
  const text = ocrPageText(page);
  const imagesGone = Date.now() - new Date(job.created_at).getTime() > PAGE_IMAGE_MS;
  return (
    <div className="grid min-w-0 gap-3" data-ui="ocr-result-preview">
      <div className="flex min-w-0 flex-wrap items-center gap-1.5" role="group" aria-label="Result pages">
        {pages.map((item, position) => (
          <Button key={item.page_no} type="button" variant="ghost" aria-pressed={position === index} onClick={() => setIndex(position)} className={cn("h-9 min-w-9 rounded-md border px-2 font-mono text-[12px] font-bold", position === index ? "border-[var(--border-brand)] bg-[var(--brand-subtle)] text-[var(--text-brand)]" : "border-[var(--border-default)] text-[var(--text-secondary)]")}>{item.page_no}</Button>
        ))}
        {job.pages.total && job.pages.total > pages.length ? <span className="font-ui text-[12px] text-[var(--text-tertiary)]">First {pages.length} of {job.pages.total} pages</span> : null}
      </div>
      <div className="grid min-w-0 gap-3 md:grid-cols-2">
        <div className="relative h-[440px] min-w-0 overflow-hidden rounded-lg border border-[var(--border-default)] bg-[var(--bg-hover)] max-md:h-[320px]">
          {imagesGone ? <PageImage jobId={job.id} page={{ ...page, size: undefined }} alt="" /> : <PageImage jobId={job.id} page={page} alt={`Page ${page.page_no} of ${job.input.name}`} />}
        </div>
        <div className="grid min-h-0 min-w-0 content-start gap-2">
          <p className="font-ui text-[12px] font-semibold text-[var(--text-secondary)]">Page {page.page_no} · confidence {ocrConfidencePercent(page.confidence)}{page.charged ? "" : " · not charged"}</p>
          {text ? (
            <div className="max-h-[400px] min-w-0 overflow-auto whitespace-pre-wrap break-words rounded-md border border-[var(--border-default)] bg-[var(--bg-elevated)] p-3 font-ui text-[13px] leading-6 text-[var(--text-primary)] max-md:max-h-[260px]" tabIndex={0} aria-label={`Text of page ${page.page_no}`} data-ui="ocr-preview-text">{text}</div>
          ) : (
            <EdgeNotice kind="unsupported-script" detail={page.kind === "blank" ? "This page is blank; it was not charged." : undefined} />
          )}
          {job.mode === "extract" ? <p className="font-ui text-[12px] font-semibold text-[var(--text-secondary)]">{documents === 1 ? "1 document found." : `${documents} documents found.`} Review the values on the job page.</p> : null}
        </div>
      </div>
    </div>
  );
}

/** "Preview" on a History row: the result opens in a dialog, with the way on to the full job page. */
export function OcrResultPreviewButton({ job }: { job: OcrJob }) {
  const [open, setOpen] = React.useState(false);
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogTrigger asChild>
        <Button type="button" size="sm" variant="secondary" aria-label={`Preview the result of ${job.input.name}`}><Eye size={14} aria-hidden="true" /> Preview</Button>
      </DialogTrigger>
      <DialogContent className="max-w-5xl">
        <div className="grid min-w-0 gap-3 pr-8">
          <div className="min-w-0">
            <DialogTitle className="break-all">{job.input.name}</DialogTitle>
            <DialogDescription className="mt-1">{ocrModeLabel(job.mode)} result · {job.pages.done} {job.pages.done === 1 ? "page" : "pages"} read</DialogDescription>
          </div>
          {open ? <ResultPreview job={job} /> : null}
          <div className="flex justify-end"><Link href={`/dashboard/ocr/jobs/${encodeURIComponent(job.id)}`} className={buttonVariants({ size: "sm" })}>Open the job</Link></div>
        </div>
      </DialogContent>
    </Dialog>
  );
}
