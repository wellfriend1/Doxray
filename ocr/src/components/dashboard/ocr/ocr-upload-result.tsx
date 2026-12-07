"use client";

import * as React from "react";
import Link from "next/link";
import { ArrowRight, CircleSlash, Download, FileOutput } from "lucide-react";

import { OcrJobStatusBadge } from "@/components/dashboard/ocr/ocr-job-status";
import { OcrReadFailure } from "@/components/dashboard/ocr/ocr-states";
import { OcrUploadFailure } from "@/components/dashboard/ocr/ocr-upload-form";
import type { OcrUploadController } from "@/components/dashboard/ocr/use-ocr-upload";
import { useOcrJob } from "@/components/dashboard/ocr/use-ocr-job";
import { StudioResultEmpty } from "@/components/studio/studio-workspace-layout";
import { Alert } from "@/components/ui/alert";
import { Button, buttonVariants } from "@/components/ui/button";
import { PendingAction } from "@/components/ui/pending-action";
import { ProcessingProgress, type ProcessingStatus, UploadProgress } from "@/components/ui/transfer-progress";
import { Skeleton } from "@/components/ui/skeleton";
import { downloadOcrResult } from "@/lib/ocr/downloads";
import { ocrCodeMessage, ocrErrorMessage } from "@/lib/ocr/errors";
import { ocrDownloadFormats, ocrJobFinished, ocrModeLabel } from "@/lib/ocr/formats";

function count(value: number, word: string) {
  return `${value.toLocaleString("en-US")} ${word}${value === 1 ? "" : "s"}`;
}

/**
 * The job this upload started, followed until it finishes: progress, then its downloads and a link to the full
 * results. QF-3760: the public OCR page follows an `ocr-pdf` run's OCR job with it too (`compact` while the run is
 * on: progress and pages only, the workspace's own Cancel stops it).
 */
/** QF-5400: an OCR job's status as the shared processing display says it. */
export function ocrProcessingStatus(status: string): ProcessingStatus {
  if (status === "completed" || status === "partially_completed") return "succeeded";
  if (status === "failed" || status === "canceled") return status;
  if (status === "queued") return "queued";
  return "running";
}

function UploadedJob({ jobId, guest, compact = false, estimateSeconds = null }: { jobId: string; guest: boolean; compact?: boolean; estimateSeconds?: number | null }) {
  const control = useOcrJob(jobId);
  const [downloading, setDownloading] = React.useState<string | null>(null);
  const [downloadError, setDownloadError] = React.useState<string | null>(null);
  const { state } = control;
  if (state.status === "loading") {
    return (
      <div className="grid gap-3" aria-hidden="true">
        <Skeleton className="h-7 w-40" />
        <Skeleton className="h-2 w-full" />
        <Skeleton className="h-24 w-full" />
      </div>
    );
  }
  if (state.status === "error") return <OcrReadFailure error={state.error} retry={control.retry} what="this job" />;

  const { job } = state;
  const finished = ocrJobFinished(job.status);
  const total = job.pages.total ?? 0;
  const pagesRead = job.pages.total == null ? "Counting pages…" : `${job.pages.done.toLocaleString("en-US")} of ${job.pages.total.toLocaleString("en-US")} pages read`;

  async function download(format: string) {
    setDownloading(format);
    setDownloadError(null);
    try {
      await downloadOcrResult(job.id, format);
    } catch (error) {
      setDownloadError(ocrErrorMessage(error));
    } finally {
      setDownloading(null);
    }
  }

  return (
    <div className="grid min-w-0 gap-4" data-ui="ocr-upload-job">
      <div role="status" aria-live="polite" className="flex min-w-0 flex-wrap items-center gap-2">
        <OcrJobStatusBadge status={job.status} />
        <span className="min-w-0 break-words font-ui text-[13px] font-semibold text-[var(--text-secondary)] [overflow-wrap:anywhere]">{job.input.name} · {ocrModeLabel(job.mode)}</span>
      </div>
      {/* QF-5400: the pages read (real progress), the time left from their rate or the run's estimate. */}
      <ProcessingProgress
        status={ocrProcessingStatus(job.status)}
        label="Reading pages"
        fraction={!finished && total > 0 ? job.pages.done / total : null}
        detail={!finished && total > 0 ? { completed: job.pages.done, total, unit: "pages" } : null}
        estimateSeconds={estimateSeconds}
        startedAt={job.started_at}
        runKey={job.id}
      />
      <dl className="grid min-w-0 gap-2 rounded-[var(--wf-control-radius)] border border-[var(--border-default)] bg-[var(--bg-page)] p-4 sm:grid-cols-[auto_minmax(0,1fr)] sm:gap-x-6">
        <dt className="font-ui text-[13px] font-semibold text-[var(--text-secondary)]">Pages</dt>
        <dd className="font-ui text-[14px] font-bold text-[var(--text-primary)]">{pagesRead}</dd>
        <dt className="font-ui text-[13px] font-semibold text-[var(--text-secondary)]">Charged</dt>
        <dd className="font-ui text-[14px] font-bold text-[var(--text-primary)]">{job.pages.charged ? `${count(job.pages.charged, "page")}, in plan credits` : "Nothing yet"}{job.pages.free ? ` · ${count(job.pages.free, "page")} not charged` : ""}</dd>
      </dl>
      {control.pollFailed ? <Alert tone="warning">We lost contact with OCR. The job keeps running; this panel tries again every few seconds.</Alert> : null}
      {control.removeError ? <Alert tone="danger">{control.removeError}</Alert> : null}
      {job.error ? <Alert tone="danger">{ocrCodeMessage(job.error.code)}</Alert> : null}
      {job.failed_pages.length ? <Alert tone="warning">{job.failed_pages.length === 1 ? "1 page could not be read and was not charged." : `${job.failed_pages.length} pages could not be read and were not charged.`}</Alert> : null}

      {!finished && !compact ? (
        <div>
          <PendingAction pending={control.canceling} pendingLabel="Cancelling the job">
            <Button type="button" variant="secondary" size="sm" disabled={control.canceling} onClick={() => void control.cancel()}>
              <CircleSlash size={14} aria-hidden="true" /> Cancel job
            </Button>
          </PendingAction>
        </div>
      ) : null}

      {job.result.available && !job.result.pending && !compact ? (
        <div className="grid min-w-0 gap-2">
          <span className="wf-field-label">Downloads</span>
          <div className="flex min-w-0 flex-wrap gap-2">
            {ocrDownloadFormats(job.result.formats).map((format) => (
              <PendingAction key={format.value} pending={downloading === format.value} pendingLabel={`Preparing ${format.label}`}>
                <Button type="button" size="sm" variant="secondary" disabled={downloading !== null} onClick={() => void download(format.value)}>
                  <Download size={14} aria-hidden="true" /> {format.label}
                </Button>
              </PendingAction>
            ))}
          </div>
          {downloadError ? <Alert tone="danger">{downloadError}</Alert> : null}
        </div>
      ) : null}

      {/* The job page is part of the signed-in OCR pages; a guest downloads the results here. */}
      {guest || compact ? null : (
        <div>
          <Link href={`/dashboard/ocr/jobs/${encodeURIComponent(job.id)}`} className={buttonVariants({ variant: "outline", size: "sm" })}>
            {job.mode === "extract" && finished ? "Review the extracted data" : "Open the job"} <ArrowRight size={14} aria-hidden="true" />
          </Link>
        </div>
      )}
    </div>
  );
}

/** QF-3760: one OCR job followed by id (the public OCR page's run, the dashboard's upload). */
export const OcrJobFollow = UploadedJob;

/** The OCR workspace's result column: a refused upload, the job it started, or what will appear here. */
export function OcrUploadResult({ upload, signUpHref = null }: { upload: OcrUploadController; signUpHref?: string | null }) {
  return (
    <>
      {upload.uploadProgress && !upload.jobId ? (
        <UploadProgress loaded={upload.uploadProgress.sent} total={upload.uploadProgress.total} state={upload.uploadProgress.sent >= upload.uploadProgress.total ? "verifying" : "uploading"} fileName={upload.file?.name ?? null} uploadKey={upload.uploadProgress.key} onCancel={upload.cancelUpload} />
      ) : null}
      <OcrUploadFailure upload={upload} signUpHref={signUpHref} />
      {upload.jobId ? (
        <UploadedJob key={upload.jobId} jobId={upload.jobId} guest={upload.guest} />
      ) : upload.failure || upload.uploadProgress ? null : (
        <StudioResultEmpty icon={FileOutput} title="No result yet">
          {upload.guest
            ? "Add a document and choose Run OCR. Its progress and downloads appear here."
            : "Add a document and choose Run OCR. Its progress and downloads appear here, and Extract results open for review."}
        </StudioResultEmpty>
      )}
    </>
  );
}
