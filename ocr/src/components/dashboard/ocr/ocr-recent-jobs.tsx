"use client";

import Link from "next/link";
import { History } from "lucide-react";

import { ListFilterBar } from "@/components/dashboard/list-filter-bar";
import { OcrJobStatusBadge } from "@/components/dashboard/ocr/ocr-job-status";
import { OCR_RECENT_PAGE_SIZE, OCR_RECENT_STATUS_FILTERS, useOcrRecentJobs } from "@/components/dashboard/ocr/use-ocr-recent-jobs";
import { EmptyState, WorkPanel } from "@/components/dashboard/primitives";
import { Alert } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { LocalDateTime } from "@/components/ui/local-date-time";
import { PendingAction } from "@/components/ui/pending-action";
import { ResponsiveDataSurface } from "@/components/ui/responsive-data-surface";
import { Skeleton } from "@/components/ui/skeleton";
import { ocrModeLabel } from "@/lib/ocr/formats";

/** This account's OCR jobs, newest first, from the API's job list. */
export function OcrRecentJobs() {
  const recent = useOcrRecentJobs();
  return (
    <WorkPanel title="Your jobs" eyebrow={`Newest first, ${OCR_RECENT_PAGE_SIZE} at a time`}>
      {recent.rows === null ? (
        <div className="grid gap-2" aria-hidden="true">
          <Skeleton className="h-11 w-full" />
          <Skeleton className="h-14 w-full" />
        </div>
      ) : recent.rows.length === 0 ? (
        recent.failure ? (
          <Alert tone="danger">{recent.failure}</Alert>
        ) : (
          <EmptyState icon={History}>
            Jobs you start appear here, from this browser or the API. Results are kept for 1 hour, or 30 days when you keep them.
          </EmptyState>
        )
      ) : (
        <div className="grid min-w-0 gap-3">
          <ListFilterBar
            search={{ label: "Search jobs", placeholder: "File name", value: recent.query, onChange: recent.setQuery }}
            filters={[{ label: "Status", value: recent.status, onChange: recent.setStatus, options: OCR_RECENT_STATUS_FILTERS.map((item) => ({ value: item.value, label: item.label })) }]}
            summary={`${recent.visible.length} of ${recent.rows.length} shown`}
          />
          {recent.visible.length === 0 ? (
            <EmptyState>No loaded job matches the search or status.</EmptyState>
          ) : (
            <ResponsiveDataSurface
              columns={["File", "Mode", "Status", "Pages", "Started"]}
              rowLabels={recent.visible.map((row) => row.name)}
              rows={recent.visible.map((row) => [
                <Link key="file" href={`/dashboard/ocr/jobs/${encodeURIComponent(row.id)}`} className="break-all font-ui text-[13px] font-bold text-[var(--text-brand)] underline-offset-2 hover:underline">{row.name}</Link>,
                <span key="mode">{ocrModeLabel(row.mode)}</span>,
                <OcrJobStatusBadge key="status" status={row.job.status} />,
                <span key="pages">{row.job.pages.total != null ? `${row.job.pages.done} of ${row.job.pages.total}` : "Counting…"}</span>,
                <LocalDateTime key="created" value={row.createdAt} />,
              ])}
            />
          )}
          {recent.failure ? <Alert tone="danger">{recent.failure}</Alert> : null}
          {recent.hasMore ? (
            <div>
              <PendingAction pending={recent.loadingMore} pendingLabel="Loading more jobs">
                <Button type="button" variant="outline" onClick={() => void recent.loadMore()} disabled={recent.loadingMore}>
                  {recent.loadingMore ? "Loading…" : "Load more jobs"}
                </Button>
              </PendingAction>
            </div>
          ) : null}
        </div>
      )}
    </WorkPanel>
  );
}
