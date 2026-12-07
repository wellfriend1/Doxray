"use client";

import * as React from "react";
import { Download, FileText } from "lucide-react";

import { OcrFormatPreview } from "@/components/dashboard/ocr/ocr-format-preview";
import { OcrReview } from "@/components/dashboard/ocr/ocr-review";
import { OcrReviewPage } from "@/components/dashboard/ocr/ocr-review-page";
import { useOcrResults, type OcrResultsController } from "@/components/dashboard/ocr/use-ocr-results";
import { CopyButton } from "@/components/dashboard/webhooks/webhook-ui";
import { EmptyState, WorkPanel } from "@/components/dashboard/primitives";
import { Alert } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { LocalDateTime } from "@/components/ui/local-date-time";
import { PendingAction } from "@/components/ui/pending-action";
import { Skeleton } from "@/components/ui/skeleton";
import type { OcrJob, OcrResultPage } from "@/lib/ocr/api";
import { OCR_PAGE_KIND_LABELS, ocrConfidencePercent, ocrPageText } from "@/lib/ocr/document";
import { ocrDownloadFormats } from "@/lib/ocr/formats";

/** How long page images are kept after upload (`wf-ocr` `INPUT_RETENTION_HOURS`, `sweepers::retention`): the tool file keep time, `retention.toolFileSeconds` (QF-5950 guards the value; OCR modules import no tool module). */
const OCR_PAGE_IMAGE_HOURS = 1;

function Downloads({ job, results }: { job: OcrJob; results: OcrResultsController }) {
  return (
    <WorkPanel title="Downloads" eyebrow="Every format is built from the same result">
      <div className="flex min-w-0 flex-wrap gap-2">
        {ocrDownloadFormats(job.result.formats).map((format) => (
          <PendingAction key={format.value} pending={results.downloading === format.value} pendingLabel={`Preparing ${format.label}`}>
            <Button type="button" size="sm" variant="secondary" disabled={results.downloading !== null} onClick={() => void results.download(format.value)} aria-describedby="ocr-download-expiry">
              <Download size={14} aria-hidden="true" /> {format.label}
            </Button>
          </PendingAction>
        ))}
      </div>
      <p id="ocr-download-expiry" className="mt-3 font-ui text-[12px] font-semibold text-[var(--text-secondary)]">
        Results can be downloaded until <LocalDateTime value={job.result.expires_at} />.
      </p>
      {results.downloadError ? <Alert tone="danger" className="mt-3">{results.downloadError}</Alert> : null}
    </WorkPanel>
  );
}

/** One page's text; `fill` lets it run the height of the Read pane instead of a short scroller. */
function PagePreview({ page, fill = false }: { page: OcrResultPage; fill?: boolean }) {
  const text = ocrPageText(page);
  return (
    <article id={`ocr-page-${page.page_no}`} className="grid min-w-0 scroll-mt-24 gap-2 rounded-none border-2 border-[var(--border-default)] bg-[var(--bg-page)] p-3" aria-label={`Page ${page.page_no}`}>
      <div className="flex min-w-0 flex-wrap items-center justify-between gap-2">
        <div className="flex min-w-0 flex-wrap items-center gap-2">
          <h3 className="font-display text-[14px] font-bold text-[var(--text-primary)]">Page {page.page_no}</h3>
          <Badge variant="neutral">{OCR_PAGE_KIND_LABELS[page.kind] ?? page.kind}</Badge>
          <span className="font-ui text-[12px] font-semibold text-[var(--text-secondary)]">Confidence {ocrConfidencePercent(page.confidence)}</span>
          {page.charged ? null : <span className="font-ui text-[12px] font-semibold text-[var(--text-secondary)]">Not charged</span>}
        </div>
        {text ? <CopyButton value={text} label={`page ${page.page_no} text`} /> : null}
      </div>
      {text ? (
        <div className={`${fill ? "" : "max-h-80 overflow-auto "}min-w-0 whitespace-pre-wrap break-words rounded-[var(--wf-control-radius)] border border-[var(--border-default)] bg-[var(--bg-elevated)] p-3 font-ui text-[13px] leading-6 text-[var(--text-primary)]`} tabIndex={0} aria-label={`Text of page ${page.page_no}`}>
          {text}
        </div>
      ) : (
        <p className="font-ui text-[13px] font-semibold text-[var(--text-secondary)]">No text was found on this page.</p>
      )}
    </article>
  );
}

/**
 * Read results (architecture §14.1 item 4, "original and text side by
 * side"): the review's page pane on the left (the scan from
 * `GET …/pages/{page}/image` with each word read outlined, or the page drawn
 * from its text once the image is deleted), and the same page's text on the
 * right with its copy button. Paging the left pane pages the text.
 */
function ReadPages({ job, results, imagesDeleted, imagesExpireAt }: { job: OcrJob; results: OcrResultsController; imagesDeleted: boolean; imagesExpireAt: number }) {
  const [pageNo, setPageNo] = React.useState<number | null>(results.pages[0]?.page_no ?? null);
  const [pageOpen, setPageOpen] = React.useState(true);
  const shown = pageNo ?? results.pages[0]?.page_no ?? null;
  const page = shown === null ? null : results.pages.find((candidate) => candidate.page_no === shown) ?? null;
  return (
    <div
      data-ocr-read-frame
      className={`grid h-[calc(100dvh-8rem)] max-h-[60rem] min-h-[32rem] min-w-0 overflow-hidden rounded-none border-2 border-[var(--border-default)] xl:grid-cols-2 xl:grid-rows-1 ${pageOpen ? "grid-rows-[minmax(0,1fr)_minmax(0,1fr)]" : "grid-rows-[auto_minmax(0,1fr)]"}`}
    >
      <OcrReviewPage
        jobId={job.id}
        pages={results.pages}
        pageNo={shown}
        pageCount={job.pages.total ?? results.pages.length}
        onPageChange={setPageNo}
        highlight={null}
        imagesDeleted={imagesDeleted}
        imagesExpireAt={imagesExpireAt}
        hasMore={results.hasMore}
        loadingMore={results.loading}
        onLoadMore={results.loadMore}
        open={pageOpen}
        onToggle={() => setPageOpen((value) => !value)}
        caption="The page as it was read; its text is beside it."
      />
      <section aria-label="Text" className="flex min-h-0 min-w-0 flex-col border-t-2 border-[var(--border-default)] xl:border-l-2 xl:border-t-0">
        <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain p-3 sm:p-4">
          {page ? (
            <PagePreview page={page} fill />
          ) : shown !== null && results.hasMore ? (
            <p className="font-ui text-[13px] font-semibold text-[var(--text-secondary)]">Page {shown} is not loaded yet. Load more pages to see its text.</p>
          ) : (
            <p className="font-ui text-[13px] font-semibold text-[var(--text-secondary)]">{shown === null ? "This job has no pages with results." : `Page ${shown} has no result.`}</p>
          )}
        </div>
      </section>
    </div>
  );
}

/** A finished job's downloads, its page-by-page text and, for Extract, the review table. */
export function OcrJobResults({ job }: { job: OcrJob }) {
  const results = useOcrResults(job.id);
  // A finished job's page images are deleted 1 hour after upload (`inputExpiresAt`, architecture §15.5); results may be kept 30 days.
  const [openedAt] = React.useState(() => Date.now());
  const imagesDeleted = openedAt - Date.parse(job.created_at) > OCR_PAGE_IMAGE_HOURS * 3_600_000;
  const imagesExpireAt = Date.parse(job.created_at) + OCR_PAGE_IMAGE_HOURS * 3_600_000;
  return (
    <>
      <Downloads job={job} results={results} />
      {/* QF-9603: the chosen format itself (a searchable PDF as its pages and text layer), not only the text. */}
      {job.result.available && !job.result.pending ? <OcrFormatPreview job={job} /> : null}
      {job.mode === "extract" && results.documents.length ? (
        <OcrReview
          jobId={job.id}
          documents={results.documents}
          pages={results.pages}
          pageCount={job.pages.total ?? results.pages.length}
          hasMore={results.hasMore}
          loadingMore={results.loading}
          onLoadMore={results.loadMore}
          imagesDeleted={imagesDeleted}
          imagesExpireAt={imagesExpireAt}
        />
      ) : null}
      <WorkPanel title={job.mode === "read" ? "Page and text" : "Text by page"} eyebrow={job.mode === "read" ? "The page beside the text read from it" : "Preview of the result"}>
        {results.error ? (
          <div className="grid gap-2">
            <Alert tone="danger">{results.error}</Alert>
            <div><Button type="button" size="sm" variant="secondary" onClick={results.retry}>Try again</Button></div>
          </div>
        ) : results.pages.length === 0 && results.loading ? (
          <div className="grid gap-2" aria-hidden="true"><Skeleton className="h-10 w-full" /><Skeleton className="h-40 w-full" /></div>
        ) : results.pages.length === 0 ? (
          <EmptyState icon={FileText}>This job has no pages with results.</EmptyState>
        ) : job.mode === "read" ? (
          <div className="grid min-w-0 gap-3">
            <ReadPages job={job} results={results} imagesDeleted={imagesDeleted} imagesExpireAt={imagesExpireAt} />
          </div>
        ) : (
          <div className="grid min-w-0 gap-3">
            {results.pages.map((page) => <PagePreview key={page.page_no} page={page} />)}
            {results.hasMore ? (
              <div>
                <PendingAction pending={results.loading} pendingLabel="Loading more pages">
                  <Button type="button" size="sm" variant="secondary" disabled={results.loading} onClick={results.loadMore}>{results.loading ? "Loading…" : "Show more pages"}</Button>
                </PendingAction>
              </div>
            ) : null}
          </div>
        )}
      </WorkPanel>
    </>
  );
}
