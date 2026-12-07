"use client";

import * as React from "react";
import { CircleSlash, RotateCcw } from "lucide-react";

import { Alert } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Progress } from "@/components/ui/progress";
import {
  announcedPercent,
  formatDuration,
  formatRemaining,
  formatTransferBytes,
  formatTransferRate,
  LARGE_UPLOAD_BYTES,
  processingBar,
  processingRemaining,
  queueText,
  RateMeter,
  uploadPercent,
  uploadRemainingSeconds,
} from "@/lib/progress/transfer";
import { cn } from "@/lib/utils";

/**
 * QF-5400: the one upload display and the one processing display every
 * surface uses (tool workspaces, public tools, OCR, the PDF editor,
 * Documents, fill and sign). Both are a labelled `role="progressbar"` with
 * its value, a polite live region that speaks the stage and each quarter,
 * and the same words and layout everywhere.
 *
 * `UploadProgress` is driven by real bytes (XMLHttpRequest progress or
 * finished chunks plus the current chunk's bytes): it shows the percentage,
 * bytes sent of the total and, for a file of 2 MB or more, the speed and the
 * time left from the observed rate. `ProcessingProgress` shows the stage, the
 * queue place, the worker's own progress when it reports one and the time
 * left from that rate or the server's estimate; never 100 before the run is
 * done, and "Estimating…" while the time left is unknown.
 */

export type UploadProgressState = "uploading" | "verifying" | "failed" | "canceled";

/**
 * The speed of a transfer whose `loaded` bytes change, read twice a second
 * while `active`; a new `key` (another upload) starts the measurement again.
 */
function useTransferRate(loaded: number, key: string, active: boolean): number | null {
  const meter = React.useRef<{ key: string; meter: RateMeter } | null>(null);
  const [reading, setReading] = React.useState<{ key: string; rate: number | null }>({ key, rate: null });
  React.useEffect(() => {
    if (!meter.current || meter.current.key !== key) meter.current = { key, meter: new RateMeter() };
    meter.current.meter.push(loaded, Date.now());
  }, [loaded, key]);
  React.useEffect(() => {
    if (!active) return;
    const timer = window.setInterval(() => {
      const current = meter.current;
      setReading({ key, rate: current && current.key === key ? current.meter.rate(Date.now()) : null });
    }, 500);
    return () => window.clearInterval(timer);
  }, [key, active]);
  return active && reading.key === key ? reading.rate : null;
}

function LiveRegion({ text }: { text: string }) {
  return (
    <span className="sr-only" role="status" aria-live="polite" aria-atomic="true">
      {text}
    </span>
  );
}

function ProgressActions({ children }: { children: React.ReactNode }) {
  return <div className="flex flex-wrap items-center gap-2" data-ui="transfer-progress-actions">{children}</div>;
}

export type UploadProgressProps = {
  /** Bytes sent so far. */
  loaded: number;
  /** Bytes in the whole upload. */
  total: number;
  /** The file's name, when one file is sent. */
  fileName?: string | null;
  /** `verifying`: every byte is sent and the server is storing or checking it. */
  state?: UploadProgressState;
  /** What the upload is, in words ("Uploading your file" by default). */
  label?: string;
  /** Why it failed (state `failed`). */
  error?: string | null;
  onCancel?: (() => void) | null;
  onRetry?: (() => void) | null;
  /** Restarts the speed measurement (a new upload in the same place). */
  uploadKey?: string;
  className?: string;
};

export function UploadProgress({ loaded, total, fileName = null, state = "uploading", label, error = null, onCancel = null, onRetry = null, uploadKey = "upload", className }: UploadProgressProps) {
  const sent = Math.max(0, Math.min(loaded, total > 0 ? total : loaded));
  const percent = state === "verifying" ? 100 : uploadPercent(sent, total);
  const moving = state === "uploading" && percent < 100;
  const rate = useTransferRate(sent, `${uploadKey}:${total}`, moving);
  const remaining = uploadRemainingSeconds(sent, total, rate);
  const large = total >= LARGE_UPLOAD_BYTES;
  const title =
    state === "failed" ? "The upload stopped" : state === "canceled" ? "Upload cancelled" : state === "verifying" || percent >= 100 ? "Upload complete, checking the file" : (label ?? "Uploading your file");
  const bytesLine = total > 0 ? `${formatTransferBytes(sent)} of ${formatTransferBytes(total)}` : null;
  const timing = moving && large ? [rate !== null ? formatTransferRate(rate) : null, formatRemaining(remaining)].filter(Boolean).join(" · ") : null;
  const valueText = [`${percent}%`, bytesLine, timing].filter(Boolean).join(", ");
  const spoken = state === "uploading" ? `${label ?? "Uploading your file"}: ${announcedPercent(percent)}%` : title;
  return (
    <div className={cn("grid min-w-0 gap-1.5", className)} data-ui="upload-progress" data-state={state} data-percent={percent}>
      <div className="flex min-w-0 items-baseline justify-between gap-3 font-ui text-[13px] leading-5">
        <span className="min-w-0 font-semibold text-[var(--text-primary)] [overflow-wrap:anywhere]">{title}</span>
        <span className="shrink-0 font-semibold tabular-nums text-[var(--text-primary)]" data-ui="upload-percent">{percent}%</span>
      </div>
      <Progress
        value={percent}
        className={cn("h-2", state === "failed" && "[&>div]:bg-[var(--text-danger)]")}
        aria-label={fileName ? `Upload of ${fileName}` : (label ?? "Upload")}
        aria-valuetext={valueText}
      />
      <div className="flex min-w-0 flex-wrap items-baseline justify-between gap-x-3 gap-y-0.5 font-ui text-[12px] leading-5 text-[var(--text-secondary)] tabular-nums">
        <span className="min-w-0 [overflow-wrap:anywhere]" data-ui="upload-bytes">{[fileName, bytesLine].filter(Boolean).join(" · ")}</span>
        {timing ? <span className="shrink-0" data-ui="upload-eta">{timing}</span> : null}
      </div>
      {state === "failed" ? <Alert tone="danger">{error || "The connection dropped before the file was sent. Nothing was charged."}</Alert> : null}
      {(moving && onCancel) || (state === "failed" && onRetry) ? (
        <ProgressActions>
          {state === "failed" && onRetry ? <Button type="button" variant="secondary" size="sm" onClick={onRetry}><RotateCcw size={14} aria-hidden="true" /> Try the upload again</Button> : null}
          {moving && onCancel ? <Button type="button" variant="ghost" size="sm" onClick={onCancel}><CircleSlash size={14} aria-hidden="true" /> Cancel upload</Button> : null}
        </ProgressActions>
      ) : null}
      <LiveRegion text={spoken} />
    </div>
  );
}

export type ProcessingStatus = "queued" | "running" | "finishing" | "succeeded" | "failed" | "canceled";

export type ProcessingProgressProps = {
  status: ProcessingStatus;
  /** The stage in words while running ("Compressing", "Reading pages"); "Processing" by default. */
  label?: string;
  /** The worker's own progress, 0..1, only when it reports one. */
  fraction?: number | null;
  /** What the fraction counts: "12 of 40 pages". */
  detail?: { completed: number; total: number; unit: string } | null;
  /** The server's estimate of the whole processing time, in seconds. */
  estimateSeconds?: number | null;
  /** When the worker started (the server's clock), for a run already running when the page opened. */
  startedAt?: string | null;
  /** Jobs queued before this one. */
  queueAhead?: number | null;
  /** Why it failed (status `failed`). */
  error?: string | null;
  errorCode?: string | null;
  onCancel?: (() => void) | null;
  canceling?: boolean;
  onRetry?: (() => void) | null;
  /** A new key (a new run) starts the clock again. */
  runKey?: string;
  className?: string;
  children?: React.ReactNode;
};

/**
 * Seconds since this stage started here (or since the server's `startedAt`
 * when that is earlier: a run already running when the page opened), counted
 * once a second while `running`.
 */
function useStageSeconds(key: string, running: boolean, startedAt: string | null): number {
  const [reading, setReading] = React.useState<{ key: string; seconds: number }>({ key, seconds: 0 });
  React.useEffect(() => {
    if (!running) return;
    const local = Date.now();
    const server = startedAt ? Date.parse(startedAt) : Number.NaN;
    const since = Number.isFinite(server) && server < local && local - server < 24 * 3600 * 1000 ? server : local;
    const tick = () => setReading({ key, seconds: Math.max(0, (Date.now() - since) / 1000) });
    const first = window.setTimeout(tick, 0);
    const timer = window.setInterval(tick, 1000);
    return () => {
      window.clearTimeout(first);
      window.clearInterval(timer);
    };
  }, [key, running, startedAt]);
  return reading.key === key ? reading.seconds : 0;
}

export function ProcessingProgress({ status, label = "Processing", fraction = null, detail = null, estimateSeconds = null, startedAt = null, queueAhead = null, error = null, errorCode = null, onCancel = null, canceling = false, onRetry = null, runKey = "run", className, children }: ProcessingProgressProps) {
  const active = status === "queued" || status === "running" || status === "finishing";
  const elapsed = useStageSeconds(`${runKey}:${status === "finishing" ? "running" : status}`, active, status === "running" ? startedAt : null);
  const real = typeof fraction === "number" && fraction > 0 ? Math.min(fraction, 0.99) : null;
  const remaining = status === "running" ? processingRemaining({ fraction: real, elapsedSeconds: elapsed, estimateSeconds }) : null;
  const bar = status === "running" ? processingBar({ fraction: real, elapsedSeconds: elapsed, estimateSeconds }) : status === "succeeded" ? { value: 100, real: true } : status === "finishing" ? { value: 99, real: false } : { value: null, real: false };
  const queue = status === "queued" ? queueText(queueAhead) : null;
  const title =
    status === "queued" ? "Waiting to start…" : status === "finishing" ? "Finishing up" : status === "succeeded" ? "Done" : status === "failed" ? "It could not finish" : status === "canceled" ? "Cancelled" : label;
  const counted = detail && detail.total > 0 ? `${Math.min(detail.completed, detail.total).toLocaleString("en-US")} of ${detail.total.toLocaleString("en-US")} ${detail.unit}` : null;
  const timeLeft =
    status === "running" ? (remaining?.overdue ? "Taking longer than usual" : formatRemaining(remaining?.seconds ?? null)) : status === "queued" && estimateSeconds ? `About ${formatDuration(estimateSeconds)} once it starts` : null;
  const facts =
    status === "queued" ? [queue, elapsed >= 5 ? `waiting ${formatDuration(elapsed)}` : null] : status === "running" ? [counted, elapsed >= 3 ? `${formatDuration(elapsed)} so far` : null] : [];
  const percentText = bar.real && bar.value !== null ? `${bar.value}%` : null;
  const valueText = [percentText, counted, timeLeft, bar.real ? null : bar.value !== null ? "estimated" : null].filter(Boolean).join(", ") || title;
  const spoken = status === "running" ? `${label}${percentText ? `: ${announcedPercent(bar.value ?? 0)}%` : ""}` : status === "queued" ? `Waiting to start${queue ? `, ${queue}` : ""}` : title;
  return (
    <div className={cn("grid min-w-0 gap-1.5", className)} data-ui="processing-progress" data-status={status} data-basis={bar.real ? "progress" : bar.value !== null && status === "running" ? "estimate" : "none"}>
      <div className="flex min-w-0 items-baseline justify-between gap-3 font-ui text-[13px] leading-5">
        <span className="min-w-0 font-semibold text-[var(--text-primary)] [overflow-wrap:anywhere]">{title}</span>
        {percentText || timeLeft ? <span className="shrink-0 font-semibold tabular-nums text-[var(--text-primary)]" data-ui="processing-eta">{percentText && timeLeft ? `${percentText} · ${timeLeft}` : (percentText ?? timeLeft)}</span> : null}
      </div>
      {status === "failed" || status === "canceled" ? null : (
        <Progress value={bar.value} className="h-2" aria-label={title} aria-valuetext={valueText} />
      )}
      {facts.some(Boolean) ? (
        <p className="min-w-0 font-ui text-[12px] leading-5 text-[var(--text-secondary)] tabular-nums [overflow-wrap:anywhere]" data-ui="processing-facts">{facts.filter(Boolean).join(" · ")}</p>
      ) : null}
      {status === "failed" ? (
        <Alert tone="danger">
          {error || "The run could not finish."}
          {errorCode ? <span className="mt-1 block font-mono text-[12px]">{errorCode}</span> : null}
        </Alert>
      ) : null}
      {(active && onCancel) || (status === "failed" && onRetry) ? (
        <ProgressActions>
          {status === "failed" && onRetry ? <Button type="button" variant="secondary" size="sm" onClick={onRetry}><RotateCcw size={14} aria-hidden="true" /> Try again</Button> : null}
          {active && onCancel ? (
            <Button type="button" variant="ghost" size="sm" disabled={canceling} aria-busy={canceling || undefined} onClick={onCancel}>
              <CircleSlash size={14} aria-hidden="true" /> {canceling ? "Cancelling…" : "Cancel"}
            </Button>
          ) : null}
        </ProgressActions>
      ) : null}
      {children}
      <LiveRegion text={spoken} />
    </div>
  );
}
