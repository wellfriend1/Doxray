"use client";

import Link from "next/link";
import * as React from "react";
import { ChevronDown, Download, History, Trash2 } from "lucide-react";

import { ListFilterBar } from "@/components/dashboard/list-filter-bar";
import { OcrJobStatusBadge } from "@/components/dashboard/ocr/ocr-job-status";
import { OcrJobStateLine, OcrResultPreviewButton, useLiveOcrJobs } from "@/components/dashboard/ocr/ocr-history-preview";
import { EdgeNotice, useOnline } from "@/components/tool-workspace/edge-states";
import { OcrReadFailure, OcrUnavailable } from "@/components/dashboard/ocr/ocr-states";
import { OCR_HISTORY_PAGE_SIZE, ocrHistoryHref, ocrHistoryRead, useOcrHistoryRow } from "@/components/dashboard/ocr/use-ocr-history";
import { EmptyState, WorkPanel } from "@/components/dashboard/primitives";
import { SectionContentSkeleton, SectionPageSection } from "@/components/dashboard/section-page";
import { AlertDialog, AlertDialogActionButton, AlertDialogCancelButton, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle, AlertDialogTrigger } from "@/components/ui/alert-dialog";
import { Alert } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Dropdown, DropdownContent, DropdownItem, DropdownTrigger } from "@/components/ui/dropdown";
import { LocalDateTime } from "@/components/ui/local-date-time";
import { usePageData } from "@/components/ui/page-data";
import { PendingAction } from "@/components/ui/pending-action";
import { RecordCursorPager } from "@/components/ui/record-pager";
import { ResponsiveDataSurface } from "@/components/ui/responsive-data-surface";
import type { OcrJob, OcrJobList } from "@/lib/ocr/api";
import { ocrDownloadFormats, ocrJobFinished, ocrModeLabel } from "@/lib/ocr/formats";

/** Download one format of a job's results again, from a menu of its formats. */
function Redownload({ job, row }: { job: OcrJob; row: ReturnType<typeof useOcrHistoryRow> }) {
  const formats = ocrDownloadFormats(job.result.formats);
  return (
    <PendingAction pending={row.downloading !== null} pendingLabel="Preparing the download">
      <Dropdown>
        <DropdownTrigger asChild>
          <Button type="button" size="sm" variant="secondary" disabled={row.downloading !== null} aria-label={`Download the results of ${job.input.name}`}>
            <Download size={14} aria-hidden="true" /> {row.downloading ? "Preparing…" : "Download"} <ChevronDown size={13} aria-hidden="true" />
          </Button>
        </DropdownTrigger>
        <DropdownContent align="end">
          {formats.map((format) => (
            <DropdownItem key={format.value} onSelect={() => void row.download(format.value)}>
              {format.label}
            </DropdownItem>
          ))}
        </DropdownContent>
      </Dropdown>
    </PendingAction>
  );
}

/** Cancel a running job (`POST /jobs/{id}/cancel`), or delete a finished job's files and results now (`DELETE /jobs/{id}`). */
function Remove({ job, row }: { job: OcrJob; row: ReturnType<typeof useOcrHistoryRow> }) {
  const running = !ocrJobFinished(job.status);
  const label = running ? "Cancel job" : "Delete";
  return (
    <AlertDialog>
      <AlertDialogTrigger asChild>
        <Button type="button" size="sm" variant="ghost" disabled={row.removing} aria-label={`${label}: ${job.input.name}`}>
          <Trash2 size={14} aria-hidden="true" /> {label}
        </Button>
      </AlertDialogTrigger>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{running ? "Cancel this job?" : "Delete these results?"}</AlertDialogTitle>
          <AlertDialogDescription>
            {running
              ? `Pages of ${job.input.name} not yet read are released and never charged. Pages already read stay charged, and their results stay available to download.`
              : `The uploaded file and every result format of ${job.input.name} are deleted now and can't be downloaded again.`}
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancelButton>Keep it</AlertDialogCancelButton>
          <PendingAction pending={row.removing} pendingLabel={running ? "Cancelling the job" : "Deleting the results"}>
            <AlertDialogActionButton disabled={row.removing} onClick={() => void row.remove()}>{label}</AlertDialogActionButton>
          </PendingAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}

/** What can still be done with a job: its results until they are deleted, or why not. */
function Actions({ initial }: { initial: OcrJob }) {
  const row = useOcrHistoryRow(initial);
  const job = row.job;
  const gone = Boolean(job.deleted) || job.result.expired;
  return (
    <span className="grid min-w-0 gap-1">
      <span className="flex flex-wrap items-center gap-1">
        {job.result.available && !gone ? <OcrResultPreviewButton job={job} /> : null}
        {job.result.available && !gone ? <Redownload job={job} row={row} /> : null}
        {!gone && (job.result.available || !ocrJobFinished(job.status)) ? <Remove job={job} row={row} /> : null}
        {gone ? <span className="font-ui text-[13px] font-semibold text-[var(--text-secondary)]">Deleted</span> : null}
        {!gone && !job.result.available && ocrJobFinished(job.status) ? <span className="font-ui text-[13px] font-semibold text-[var(--text-secondary)]">No results</span> : null}
      </span>
      {row.failure ? <span role="alert" className="font-ui text-[12px] font-semibold text-[var(--text-danger)]">{row.failure}</span> : null}
    </span>
  );
}

function Kept({ job }: { job: OcrJob }) {
  if (job.deleted || job.result.expired) return <span>Deleted</span>;
  return <span>Until <LocalDateTime value={job.result.expires_at} /></span>;
}

function HistoryList({ list, query, cursor }: { list: OcrJobList; query: string; cursor: string | null }) {
  const [search, setSearch] = React.useState(query);
  // QF-3423: running jobs are read again until they finish; offline and a failed re-read are said.
  const live = useLiveOcrJobs(list.data);
  const jobs = live.jobs;
  const online = useOnline();
  const summary = query ? `${jobs.length} ${jobs.length === 1 ? "job" : "jobs"} named like “${query}” on this page` : `${jobs.length} ${jobs.length === 1 ? "job" : "jobs"} on this page`;
  return (
    <WorkPanel title="Past jobs" eyebrow={`Newest first, ${OCR_HISTORY_PAGE_SIZE} at a time`}>
      <div className="grid min-w-0 gap-3">
        <ListFilterBar
          action="/dashboard/ocr/history"
          submitLabel="Search"
          search={{ label: "Search by file name", name: "q", placeholder: "File name", value: search, onChange: setSearch, maxLength: 200 }}
          summary={summary}
        />
        {!online ? <EdgeNotice kind="offline" detail="The list shows what was last read; running jobs update again when you are back online." /> : live.stale ? <Alert tone="warning">We lost contact with OCR. Running jobs keep running; this list tries again every few seconds.</Alert> : null}
        {jobs.length === 0 ? (
          query ? (
            <EmptyState icon={History}>
              No job has a file name containing “{query}”. <Link href={ocrHistoryHref("", null)} className="font-bold text-[var(--text-brand)] underline underline-offset-2">Show every job</Link>
            </EmptyState>
          ) : (
            <EmptyState icon={History}>
              Jobs you start, from this browser or the API, are listed here while their results are kept: 1 hour, or 30 days when you keep them.
            </EmptyState>
          )
        ) : (
          <ResponsiveDataSurface
            columns={["File", "Mode", "Status", "Pages", "Started", "Results kept", "Actions"]}
            rowLabels={jobs.map((job) => job.input.name)}
            rows={jobs.map((job) => [
              <span key="file" className="grid min-w-0 gap-1">
                <Link href={`/dashboard/ocr/jobs/${encodeURIComponent(job.id)}`} className="break-all font-ui text-[13px] font-bold text-[var(--text-brand)] underline-offset-2 hover:underline">{job.input.name}</Link>
                <OcrJobStateLine job={job} />
              </span>,
              <span key="mode">{ocrModeLabel(job.mode)}{job.channel === "api" ? " · API" : ""}</span>,
              <OcrJobStatusBadge key="status" status={job.status} />,
              <span key="pages">{job.pages.total != null ? `${job.pages.done.toLocaleString("en-US")} of ${job.pages.total.toLocaleString("en-US")}` : "Counting…"}</span>,
              <LocalDateTime key="created" value={job.created_at} />,
              <Kept key="kept" job={job} />,
              <Actions key={`actions-${job.id}`} initial={job} />,
            ])}
          />
        )}
        <RecordCursorPager
          ariaLabel="More jobs"
          firstHref={ocrHistoryHref(query, null)}
          nextHref={ocrHistoryHref(query, list.next_cursor)}
          hasCursor={cursor !== null}
          hasMore={list.next_cursor !== null}
          summary={cursor ? "Older jobs" : "Newest jobs"}
          className="flex min-w-0 flex-wrap items-center justify-between gap-2 font-ui text-[13px] font-semibold text-[var(--text-secondary)]"
          linkClassName="inline-flex min-h-9 items-center font-bold text-[var(--text-brand)] underline-offset-2 hover:underline"
        />
      </div>
    </WorkPanel>
  );
}

/** `/dashboard/ocr/history`: every past job, searched by file name, with re-download and delete. */
export function OcrHistoryView({ refreshKey, query, cursor }: { refreshKey: string; query: string; cursor: string | null }) {
  const result = usePageData((signal) => ocrHistoryRead(query, cursor, signal), `ocr-history:${query}:${cursor ?? ""}`, refreshKey);
  return (
    <SectionPageSection title="History" description="Every job you started, from this browser or the API, while its results are kept. Download a result again or delete it now.">
      {result.status === "loading" ? (
        <SectionContentSkeleton heading={false} metrics={0} rows={6} label="Loading your jobs" />
      ) : result.status === "error" ? (
        <OcrReadFailure error={result.error} retry={result.retry} what="your OCR jobs" />
      ) : "unavailable" in result.data ? (
        <OcrUnavailable />
      ) : (
        <HistoryList list={result.data.list} query={query} cursor={cursor} />
      )}
    </SectionPageSection>
  );
}
