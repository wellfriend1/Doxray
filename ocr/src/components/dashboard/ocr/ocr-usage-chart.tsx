"use client";

import * as React from "react";
import { BarChart3 } from "lucide-react";

import { EmptyState, WorkPanel } from "@/components/dashboard/primitives";
import { Alert } from "@/components/ui/alert";
import { ResponsiveDataSurface } from "@/components/ui/responsive-data-surface";
import { Segmented } from "@/components/ui/segmented";
import { Skeleton } from "@/components/ui/skeleton";
import { getOcrUsageByDay, type OcrUsageByDay } from "@/lib/ocr/api";
import { ocrErrorMessage } from "@/lib/ocr/errors";
import { ocrUsageBarHeights, ocrUsageDayLabel } from "@/lib/ocr/usage";

export const OCR_USAGE_WINDOWS = [
  { value: "7", label: "7 days" },
  { value: "30", label: "30 days" },
  { value: "90", label: "90 days" },
] as const;

type Window = (typeof OCR_USAGE_WINDOWS)[number]["value"];

const count = (value: number) => value.toLocaleString("en-US");

/**
 * The usage chart (architecture §14.1 item 7): pages used per UTC day, one
 * bar per day of the window in the brand colour on a single zero baseline,
 * the busiest day labelled directly, and the exact figures in a table below
 * (every day with use), so no value lives only in the bars or on hover.
 * Plain DOM, no chart library or animation (design-system dataviz rule).
 */
function UsageBars({ data }: { data: OcrUsageByDay }) {
  const [active, setActive] = React.useState<number | null>(null);
  const heights = ocrUsageBarHeights(data.days);
  const total = data.days.reduce((sum, day) => sum + day.total, 0);
  const busiest = data.days.reduce((best, day, index) => (day.total > (data.days[best]?.total ?? 0) ? index : best), 0);
  const most = data.days[busiest]?.total ?? 0;
  const shown = active ?? busiest;
  const day = data.days[shown];
  const used = data.days.filter((entry) => entry.total > 0).reverse();
  return (
    <div className="grid min-w-0 gap-4">
      <p className="font-ui text-[13px] font-semibold text-[var(--text-secondary)]" aria-live="polite">
        <strong className="font-display text-[20px] font-bold text-[var(--text-primary)]">{count(total)}</strong> {total === 1 ? "page" : "pages"} used from {ocrUsageDayLabel(data.from)} to {ocrUsageDayLabel(data.to)} (UTC days).
        {day && day.total > 0 ? <> {active === null ? "Busiest day" : "Selected day"}: {ocrUsageDayLabel(day.date)}, {count(day.total)} ({count(day.browser)} browser, {count(day.api)} API).</> : null}
      </p>
      {total > 0 ? (
        <figure className="m-0 grid min-w-0 gap-1.5" aria-label={`Pages used per day, ${ocrUsageDayLabel(data.from)} to ${ocrUsageDayLabel(data.to)}; the figures are in the table below.`}>
          <div className="flex min-w-0 items-stretch gap-2">
            <span className="flex w-8 shrink-0 flex-col justify-between text-right font-ui text-[11px] font-semibold leading-none tabular-nums text-[var(--text-tertiary)]" aria-hidden="true">
              <span>{count(most)}</span>
              <span>0</span>
            </span>
            <div
              data-ocr-usage-bars
              aria-hidden="true"
              className="grid h-40 min-w-0 flex-1 items-end border-b border-[var(--border-default)]"
              style={{ gridTemplateColumns: `repeat(${data.days.length}, minmax(0, 1fr))`, columnGap: data.days.length > 45 ? "1px" : "2px" }}
              onPointerLeave={() => setActive(null)}
            >
              {data.days.map((entry, index) => (
                <span key={entry.date} className="flex h-full min-w-0 items-end" onPointerEnter={() => setActive(index)}>
                  <span
                    className={`block w-full rounded-t-[var(--wf-control-radius)] ${index === shown && entry.total > 0 ? "bg-[var(--text-brand)]" : "bg-[color-mix(in_srgb,var(--text-brand)_72%,transparent)]"}`}
                    style={{ height: `${heights[index]}%` }}
                  />
                </span>
              ))}
            </div>
          </div>
          <div className="flex min-w-0 justify-between pl-10 font-ui text-[11px] font-semibold text-[var(--text-tertiary)]" aria-hidden="true">
            <span>{ocrUsageDayLabel(data.from)}</span>
            <span>{ocrUsageDayLabel(data.to)}</span>
          </div>
        </figure>
      ) : (
        <EmptyState icon={BarChart3}>No pages were used in this period. Days with processed pages appear here.</EmptyState>
      )}
      {used.length ? (
        <div className="grid min-w-0 gap-1.5">
          <ResponsiveDataSurface
            density="compact"
            columns={["Day (UTC)", "Browser", "API", "Total"]}
            rowLabels={used.map((entry) => ocrUsageDayLabel(entry.date))}
            rows={used.map((entry) => [
              <span key="day">{ocrUsageDayLabel(entry.date)}</span>,
              <span key="browser" className="tabular-nums">{count(entry.browser)}</span>,
              <span key="api" className="tabular-nums">{count(entry.api)}</span>,
              <span key="total" className="font-bold tabular-nums">{count(entry.total)}</span>,
            ])}
          />
          <p className="font-ui text-[12px] font-semibold text-[var(--text-secondary)]">Every day with pages used, newest first. A page refunded later is not counted on the day it was used.</p>
        </div>
      ) : null}
    </div>
  );
}

/** The Pages screen's usage chart, with its 7 / 30 / 90 day window. */
export function OcrUsageChart() {
  const [days, setDays] = React.useState<Window>("30");
  const [state, setState] = React.useState<{ days: Window; data: OcrUsageByDay } | { days: Window; error: string } | null>(null);
  React.useEffect(() => {
    const controller = new AbortController();
    getOcrUsageByDay(Number(days), { signal: controller.signal }).then(
      (data) => setState({ days, data }),
      (error: unknown) => {
        if (!controller.signal.aborted) setState({ days, error: ocrErrorMessage(error) });
      },
    );
    return () => controller.abort();
  }, [days]);
  const current = state && state.days === days ? state : null;
  return (
    <WorkPanel
      title="Pages used per day"
      eyebrow="Processed pages, by the day they were read"
      action={<Segmented<Window> semantics="radio" ariaLabel="Period" options={OCR_USAGE_WINDOWS.map((item) => ({ value: item.value, label: item.label }))} value={days} onChange={setDays} />}
    >
      {current === null ? (
        <div className="grid gap-2" aria-hidden="true"><Skeleton className="h-6 w-2/3" /><Skeleton className="h-40 w-full" /></div>
      ) : "error" in current ? (
        <Alert tone="warning">Your usage could not be loaded. {current.error}</Alert>
      ) : (
        <UsageBars data={current.data} />
      )}
    </WorkPanel>
  );
}
