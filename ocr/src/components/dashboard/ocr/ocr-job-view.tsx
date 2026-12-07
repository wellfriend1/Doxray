"use client";

import { CircleDollarSign, FileStack, Gauge } from "lucide-react";

import { OcrJobResults } from "@/components/dashboard/ocr/ocr-job-results";
import { OcrJobStatusBadge } from "@/components/dashboard/ocr/ocr-job-status";
import { OcrReadFailure } from "@/components/dashboard/ocr/ocr-states";
import { useOcrJob, type OcrJobController } from "@/components/dashboard/ocr/use-ocr-job";
import { SummaryMetric, SummaryStrip, WorkPanel } from "@/components/dashboard/primitives";
import { SectionContentSkeleton, SectionPageSection } from "@/components/dashboard/section-page";
import { Alert } from "@/components/ui/alert";
import { AlertDialog, AlertDialogActionButton, AlertDialogCancelButton, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle, AlertDialogTrigger } from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import { PendingAction } from "@/components/ui/pending-action";
import { ocrProcessingStatus } from "@/components/dashboard/ocr/ocr-upload-result";
import { ProcessingProgress } from "@/components/ui/transfer-progress";
import type { OcrJob } from "@/lib/ocr/api";
import { ocrCodeMessage, ocrPageFailureMessage } from "@/lib/ocr/errors";
import { ocrFormatLabel, ocrJobFinished, ocrModeLabel, ocrStatusLabel } from "@/lib/ocr/formats";

function pagesLabel(job: OcrJob) {
  return job.pages.total == null ? "Counting pages…" : `${job.pages.done.toLocaleString("en-US")} of ${job.pages.total.toLocaleString("en-US")}`;
}

/**
 * A running job's "Cancel job" (`POST /jobs/{id}/cancel`: pages already read stay charged and keep their results), or a
 * finished job's "Delete results" (`DELETE /jobs/{id}`: files and results go now).
 */
function JobAction({ job, control }: { job: OcrJob; control: OcrJobController }) {
  const running = !ocrJobFinished(job.status);
  if (job.deleted || job.result.expired || (!running && !job.result.available)) return null;
  const busy = control.canceling || control.removing;
  const label = running ? "Cancel job" : "Delete results";
  return (
    <AlertDialog>
      <AlertDialogTrigger asChild>
        <Button type="button" size="sm" variant="secondary" disabled={busy}>{label}</Button>
      </AlertDialogTrigger>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{running ? "Cancel this job?" : "Delete these results?"}</AlertDialogTitle>
          <AlertDialogDescription>
            {running
              ? "Pages not yet read are released and never charged. Pages already read stay charged, and their results stay available to download."
              : "The uploaded file and every result format are deleted now and can't be downloaded again."}
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancelButton>Keep it</AlertDialogCancelButton>
          <PendingAction pending={busy} pendingLabel={running ? "Cancelling the job" : "Deleting the results"}>
            <AlertDialogActionButton disabled={busy} onClick={() => void (running ? control.cancel() : control.remove())}>{label}</AlertDialogActionButton>
          </PendingAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}

/** The one line under the status badge. */
function progressLine(job: OcrJob, total: number) {
  if (job.status === "canceled") {
    if (job.result.pending) return "This job was cancelled. Preparing the results of the pages read before it stopped.";
    return job.result.available ? "This job was cancelled. The pages read before it stopped are below." : "This job was cancelled.";
  }
  if (ocrJobFinished(job.status)) return "This job has finished.";
  if (job.pages.total == null) return "Opening the file and counting its pages.";
  return `Reading page ${Math.min(job.pages.done + 1, total)} of ${total}. Pages appear below as soon as the job finishes.`;
}

function JobDetail({ job, control }: { job: OcrJob; control: OcrJobController }) {
  const total = job.pages.total ?? 0;
  const finished = ocrJobFinished(job.status);
  return (
    <>
      <SummaryStrip cols={3}>
        <SummaryMetric icon={Gauge} label="Status" value={ocrStatusLabel(job.status)} hint={ocrModeLabel(job.mode)} />
        <SummaryMetric icon={FileStack} label="Pages read" value={pagesLabel(job)} hint={job.pages.failed ? `${job.pages.failed} could not be read` : undefined} />
        <SummaryMetric icon={CircleDollarSign} label="Pages charged" value={job.pages.charged.toLocaleString("en-US")} hint={job.pages.free ? `${job.pages.free} not charged` : "Blank and failed pages are free"} />
      </SummaryStrip>

      <WorkPanel title="Progress" eyebrow={job.input.name} action={<JobAction job={job} control={control} />}>
        <div className="grid min-w-0 gap-3">
          <div className="flex min-w-0 flex-wrap items-center gap-2">
            <OcrJobStatusBadge status={job.status} />
            <span className="font-ui text-[13px] font-semibold text-[var(--text-secondary)]">{progressLine(job, total)}</span>
          </div>
          {/* QF-5400: pages read (real progress) and the time left from their rate, in the shared display. */}
          <ProcessingProgress status={ocrProcessingStatus(job.status)} label="Reading pages" fraction={!finished && total > 0 ? job.pages.done / total : null} detail={!finished && total > 0 ? { completed: job.pages.done, total, unit: "pages" } : null} startedAt={job.started_at} runKey={job.id} />
          <p className="font-ui text-[12px] font-semibold text-[var(--text-secondary)]">
            Formats: {(job.result.formats ?? []).map(ocrFormatLabel).join(", ")} · Quality: {job.quality}
          </p>
          {control.pollFailed ? <Alert tone="warning">We lost contact with OCR. The job keeps running; this page tries again every few seconds.</Alert> : null}
          {control.removeError ? <Alert tone="danger">{control.removeError}</Alert> : null}
          {job.error ? <Alert tone="danger">{ocrCodeMessage(job.error.code)}</Alert> : null}
          {job.failed_pages.length ? (
            <div className="grid min-w-0 gap-1.5">
              <Alert tone="warning">{job.failed_pages.length === 1 ? "1 page could not be read and was not charged." : `${job.failed_pages.length} pages could not be read and were not charged.`}</Alert>
              <ul className="list-disc pl-5 font-ui text-[13px] font-semibold leading-5 text-[var(--text-secondary)]">
                {job.failed_pages.slice(0, 20).map((page) => <li key={page.page_no}>Page {page.page_no}: {ocrPageFailureMessage(page.code)}</li>)}
              </ul>
            </div>
          ) : null}
          {job.deleted || job.result.expired ? <Alert tone="info">The uploaded file and the results of this job have been deleted.</Alert> : null}
        </div>
      </WorkPanel>

      {job.result.available ? <OcrJobResults job={job} /> : null}
    </>
  );
}

/** `/dashboard/ocr/jobs/[jobId]`: progress while the job runs, then downloads, page text and the Extract review. */
export function OcrJobView({ jobId }: { jobId: string }) {
  const control = useOcrJob(jobId);
  const { state } = control;
  return (
    <SectionPageSection title={state.status === "ready" ? state.job.input.name : "OCR job"} description={state.status === "ready" ? `${ocrModeLabel(state.job.mode)} job` : "Progress, results and downloads for one document."}>
      {state.status === "loading" ? (
        <SectionContentSkeleton heading={false} metrics={3} rows={5} label="Loading the job" />
      ) : state.status === "error" ? (
        <OcrReadFailure error={state.error} retry={control.retry} what="this job" />
      ) : (
        <JobDetail job={state.job} control={control} />
      )}
    </SectionPageSection>
  );
}
