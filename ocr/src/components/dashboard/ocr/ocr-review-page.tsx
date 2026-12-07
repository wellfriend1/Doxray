"use client";

import * as React from "react";
import Image from "next/image";
import { ChevronLeft, ChevronRight, Maximize2, ZoomIn } from "lucide-react";

import { Button } from "@/components/ui/button";
import { PendingAction } from "@/components/ui/pending-action";
import { ocrPageImageUrl, type OcrResultPage } from "@/lib/ocr/api";
import { ocrPageImageSize, ocrPageLayout, type OcrBox } from "@/lib/ocr/document";
import { cn } from "@/lib/utils";

/** What the page view marks: the selected value, its page and where it was read (if found). */
export type OcrPageHighlight = { name: string; page: number | null; box: OcrBox | null };

/** A box as CSS position and size, in percent of the page. */
function placed(box: OcrBox, pad = 0): React.CSSProperties {
  const x0 = Math.max(0, box[0] - pad);
  const y0 = Math.max(0, box[1] - pad);
  const x1 = Math.min(1, box[2] + pad);
  const y1 = Math.min(1, box[3] + pad);
  return { left: `${x0 * 100}%`, top: `${y0 * 100}%`, width: `${(x1 - x0) * 100}%`, height: `${(y1 - y0) * 100}%` };
}

/** The selected value's `box`, marked over the page (scan or drawn sheet). */
function Highlight({ box }: { box: OcrBox }) {
  return (
    <span
      data-ocr-highlight
      className="absolute rounded-[3px] bg-[color-mix(in_srgb,var(--brand)_22%,transparent)] ring-2 ring-[var(--border-brand)]"
      style={placed(box, 0.004)}
    />
  );
}

/**
 * The page as it was uploaded (`GET …/pages/{page}/image`), with every word
 * read outlined and the selected value's `box` marked. The boxes are
 * page-relative on this very image, so they are placed in percent of the
 * image as it is drawn, at any width or zoom.
 */
function PageScan({
  src,
  page,
  size,
  highlight,
  zoomed,
  onLoad,
  onError,
}: {
  src: string;
  page: OcrResultPage;
  size: { width: number; height: number };
  highlight: OcrBox | null;
  zoomed: boolean;
  onLoad: () => void;
  onError: () => void;
}) {
  const { words } = React.useMemo(() => ocrPageLayout(page), [page]);
  return (
    <div data-ocr-scan className={cn("relative overflow-hidden rounded-[var(--wf-control-radius)] bg-[var(--bg-elevated)] shadow-[0_0_0_1px_var(--border-default)]", zoomed ? "w-[200%]" : "w-full")}>
      {/* The API answers with the session cookie, so the image is not sent through the image optimizer (unoptimized). */}
      <Image
        src={src}
        alt={`Page ${page.page_no} as uploaded`}
        width={size.width}
        height={size.height}
        unoptimized
        loading="eager"
        draggable={false}
        onLoad={onLoad}
        onError={onError}
        className="block h-auto w-full select-none"
      />
      <div aria-hidden="true" className="pointer-events-none absolute inset-0">
        {words.map((word, index) => (
          <span key={index} className="absolute rounded-[1px] shadow-[inset_0_0_0_1px_color-mix(in_srgb,var(--brand)_28%,transparent)]" style={placed(word.box)} />
        ))}
        {highlight ? <Highlight box={highlight} /> : null}
      </div>
    </div>
  );
}

/**
 * The page drawn from the result: each word at the box it was read from, on
 * a sheet of the page's shape, with the selected value's `box` marked. Shown
 * when the page has no image (spreadsheet cells, Office pages) or its image
 * is gone: page images are deleted 1 hour after upload, and the note says
 * so.
 */
function PageSheet({ page, highlight, zoomed }: { page: OcrResultPage; highlight: OcrBox | null; zoomed: boolean }) {
  const { ratio, words } = React.useMemo(() => ocrPageLayout(page), [page]);
  return (
    <div
      className={cn("@container relative overflow-hidden rounded-[var(--wf-control-radius)] bg-[var(--bg-elevated)] shadow-[0_0_0_1px_var(--border-default)]", zoomed ? "w-[200%]" : "w-full")}
      style={{ aspectRatio: `1 / ${ratio}` }}
      aria-hidden="true"
    >
      {words.map((word, index) => (
        <span
          key={index}
          className="absolute flex items-center overflow-visible whitespace-nowrap font-ui leading-none text-[var(--text-secondary)]"
          style={{ ...placed(word.box), fontSize: `${Math.max(0.6, (word.box[3] - word.box[1]) * ratio * 80)}cqw` }}
        >
          {word.text}
        </span>
      ))}
      {highlight ? <Highlight box={highlight} /> : null}
    </div>
  );
}

/** What the pane shows for a page: its scan, or the drawn sheet because the image is gone or there is none. */
type OcrPageImageState = "shown" | "not-kept" | "unavailable";

/**
 * The review's page pane (architecture §14.2 "the page image on the left"):
 * the scan of the selected value's page with its source marked, page by page
 * navigation and a zoom. A page with no image, or whose image is gone (24
 * hours after upload, `410 result_expired`), is drawn from the text that was
 * read, and the note says which. Scrolling to the mark moves this pane only,
 * never the page around it.
 */
export function OcrReviewPage({
  jobId,
  pages,
  pageNo,
  pageCount,
  onPageChange,
  highlight,
  imagesDeleted,
  imagesExpireAt,
  hasMore,
  loadingMore,
  onLoadMore,
  open,
  onToggle,
  caption: captionOverride,
}: {
  jobId: string;
  pages: readonly OcrResultPage[];
  pageNo: number | null;
  pageCount: number;
  onPageChange: (page: number) => void;
  highlight: OcrPageHighlight | null;
  imagesDeleted: boolean;
  /** When the page images are deleted (ms since the epoch): 1 hour after upload. */
  imagesExpireAt: number;
  hasMore: boolean;
  loadingMore: boolean;
  onLoadMore: () => void;
  /** Below the two-pane width the page can be hidden to give the values more room. */
  open: boolean;
  onToggle: () => void;
  /** The line under the toolbar when nothing is selected (Read results show the page beside its text). */
  caption?: string;
}) {
  const [zoomed, setZoomed] = React.useState(false);
  const pane = React.useRef<HTMLDivElement>(null);
  const page = pageNo === null ? null : pages.find((candidate) => candidate.page_no === pageNo) ?? null;
  const mark = highlight && highlight.page === pageNo ? highlight.box : null;
  // Pages whose image did not load: gone after the 24-hour deletion, or none to show.
  const [failed, setFailed] = React.useState<ReadonlyMap<number, OcrPageImageState>>(new Map());
  const [loadedPage, setLoadedPage] = React.useState<number | null>(null);
  const size = page ? ocrPageImageSize(page) : null;
  const imageState: OcrPageImageState = imagesDeleted ? "not-kept" : page && failed.has(page.page_no) ? failed.get(page.page_no) ?? "unavailable" : size ? "shown" : "unavailable";
  const imageFailed = (failedPage: number) => {
    const state: OcrPageImageState = Date.now() >= imagesExpireAt ? "not-kept" : "unavailable";
    setFailed((current) => new Map(current).set(failedPage, state));
  };

  // Bring the mark into view inside this pane (never `scrollIntoView`, which also scrolls the page's frame).
  React.useEffect(() => {
    const scroller = pane.current;
    const target = scroller?.querySelector<HTMLElement>("[data-ocr-highlight]");
    if (!scroller || !target) return;
    const outer = scroller.getBoundingClientRect();
    const inner = target.getBoundingClientRect();
    scroller.scrollTop += inner.top - outer.top - outer.height / 3;
    scroller.scrollLeft += inner.left - outer.left - outer.width / 4;
  }, [mark, pageNo, zoomed, loadedPage]);

  const caption = !highlight
    ? captionOverride ?? "Select a value to see where it was read."
    : highlight.page === null
      ? `${highlight.name}: the page it came from is not known.`
      : !highlight.box
        ? `${highlight.name}: read on page ${highlight.page}, but its exact position was not found.`
        : highlight.page === pageNo
          ? `${highlight.name}: marked on page ${highlight.page}.`
          : `${highlight.name} is on page ${highlight.page}.`;

  return (
    <section aria-label="Page" className="flex min-h-0 min-w-0 flex-col bg-[var(--bg-page)]">
      <div className="flex min-w-0 flex-none flex-wrap items-center justify-between gap-1 border-b-2 border-[var(--border-default)] px-2 py-2 sm:px-3">
        <span className="flex items-center gap-1">
          <Button type="button" size="icon" variant="ghost" aria-label="Previous page" disabled={!open || pageNo === null || pageNo <= 1} onClick={() => pageNo !== null && onPageChange(pageNo - 1)}>
            <ChevronLeft size={16} aria-hidden="true" />
          </Button>
          <span className="whitespace-nowrap text-center font-ui text-[13px] font-bold text-[var(--text-primary)]" aria-live="polite">
            {pageNo === null ? "No page" : `Page ${pageNo} of ${pageCount}`}
          </span>
          <Button type="button" size="icon" variant="ghost" aria-label="Next page" disabled={!open || pageNo === null || pageNo >= pageCount} onClick={() => pageNo !== null && onPageChange(pageNo + 1)}>
            <ChevronRight size={16} aria-hidden="true" />
          </Button>
        </span>
        <span className="flex shrink-0 items-center gap-1">
          {open ? (
            <Button type="button" size="sm" variant="ghost" aria-pressed={zoomed} aria-label={zoomed ? "Fit page" : "Zoom in"} onClick={() => setZoomed((value) => !value)}>
              {zoomed ? <Maximize2 size={14} aria-hidden="true" /> : <ZoomIn size={14} aria-hidden="true" />}
              <span className="hidden sm:inline" aria-hidden="true">{zoomed ? "Fit page" : "Zoom in"}</span>
            </Button>
          ) : null}
          <Button type="button" size="sm" variant="ghost" className="xl:hidden" aria-expanded={open} onClick={onToggle}>{open ? "Hide page" : "Show page"}</Button>
        </span>
      </div>
      <p className="flex-none px-3 py-1.5 font-ui text-[12px] font-semibold leading-4 text-[var(--text-secondary)]" aria-live="polite">{caption}</p>
      {open ? (
        <>
          <div ref={pane} tabIndex={0} aria-label={pageNo === null ? "Page" : imageState === "shown" ? `Page ${pageNo} as uploaded` : `Page ${pageNo}, drawn from the text that was read`} className="min-h-0 flex-1 overflow-auto overscroll-contain px-3 pb-3 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[var(--border-brand)]">
            {page && size && imageState === "shown" ? (
              <PageScan
                key={page.page_no}
                src={ocrPageImageUrl(jobId, page.page_no)}
                page={page}
                size={size}
                highlight={mark}
                zoomed={zoomed}
                onLoad={() => setLoadedPage(page.page_no)}
                onError={() => imageFailed(page.page_no)}
              />
            ) : page ? (
              <PageSheet page={page} highlight={mark} zoomed={zoomed} />
            ) : pageNo !== null && hasMore ? (
              <div className="grid justify-items-start gap-2 py-4">
                <p className="font-ui text-[13px] font-semibold text-[var(--text-secondary)]">Page {pageNo} is not loaded yet.</p>
                <PendingAction pending={loadingMore} pendingLabel="Loading more pages">
                  <Button type="button" size="sm" variant="secondary" disabled={loadingMore} onClick={onLoadMore}>{loadingMore ? "Loading…" : "Load more pages"}</Button>
                </PendingAction>
              </div>
            ) : (
              <p className="py-4 font-ui text-[13px] font-semibold text-[var(--text-secondary)]">{pageNo === null ? "This document names no page." : `Page ${pageNo} has no text with positions.`}</p>
            )}
          </div>
          <p role="note" data-page-image={imageState} className="flex-none border-t border-[var(--border-default)] px-3 py-2 font-ui text-[12px] font-semibold leading-4 text-[var(--text-secondary)]">
            {imageState === "not-kept"
              ? "Page image not included: page images are deleted 1 hour after upload, so this view shows the page's text only, where it was read."
              : imageState === "unavailable"
                ? "This page has no image to show, so it is drawn from the text Wellfriend OCR read, where it read it."
                : "The page as uploaded, with each word that was read outlined. Page images are deleted 1 hour after upload."}
          </p>
        </>
      ) : null}
    </section>
  );
}
