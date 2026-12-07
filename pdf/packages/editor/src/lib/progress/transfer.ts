/**
 * QF-5400: the arithmetic behind every upload and processing progress display
 * (`src/components/ui/transfer-progress.tsx`): a percentage that reaches 100
 * only when every byte is sent, the transfer speed over a sliding window, the
 * time left from the observed rate, and the processing time left from the
 * worker's own progress, the server's estimate, or both. Nothing here invents
 * progress: without real progress or an estimate the time left is unknown
 * ("Estimating…").
 */

/** One reading of a transfer: bytes done at a moment (milliseconds). */
export type RateSample = { at: number; bytes: number };

/** The window the speed is measured over. */
export const RATE_WINDOW_MS = 6_000;
/** The shortest span a speed is measured from. */
export const RATE_MIN_SPAN_MS = 700;
/** Files at least this large show their speed and the time left while they upload. */
export const LARGE_UPLOAD_BYTES = 2 * 1024 * 1024;

/**
 * A transfer's speed over the last {@link RATE_WINDOW_MS}. A reading below
 * the previous one (a retried chunk) starts the measurement again.
 */
export class RateMeter {
  private samples: RateSample[] = [];

  constructor(private readonly windowMs = RATE_WINDOW_MS) {}

  push(bytes: number, at: number): void {
    const last = this.samples[this.samples.length - 1];
    if (last && bytes < last.bytes) this.samples = [];
    if (last && at <= last.at) {
      last.bytes = Math.max(last.bytes, bytes);
      return;
    }
    this.samples.push({ at, bytes });
    const oldest = at - this.windowMs;
    while (this.samples.length > 2 && this.samples[1].at <= oldest) this.samples.shift();
  }

  /** Bytes per second, or null until there is a measurable span with bytes moving. */
  rate(now?: number): number | null {
    if (this.samples.length < 2) return null;
    const first = this.samples[0];
    const last = this.samples[this.samples.length - 1];
    // A stalled transfer: the last reading is old, so the speed counts the time since.
    const end = now !== undefined && now > last.at ? now : last.at;
    const span = end - first.at;
    const moved = last.bytes - first.bytes;
    if (span < RATE_MIN_SPAN_MS || moved <= 0) return null;
    return (moved / span) * 1000;
  }

  reset(): void {
    this.samples = [];
  }
}

/** Whole percent sent: 100 only when every byte is. */
export function uploadPercent(loaded: number, total: number): number {
  if (!(total > 0)) return 0;
  if (loaded >= total) return 100;
  return Math.max(0, Math.min(99, Math.floor((loaded / total) * 100)));
}

/** Seconds left at `rate` bytes per second, or null when the rate is unknown. */
export function uploadRemainingSeconds(loaded: number, total: number, rate: number | null): number | null {
  if (!(total > 0) || rate === null || !(rate > 0)) return null;
  return Math.max(0, (total - Math.min(loaded, total)) / rate);
}

/**
 * QF-5708: real progress is trusted on its own from this fraction done, or
 * after {@link PROGRESS_TRUST_SECONDS} of it, whichever comes first; before
 * that it is blended with the server's estimate. (It was a quarter done,
 * which kept a far-off estimate on screen for most of a fast run.)
 */
export const PROGRESS_TRUST_FRACTION = 0.1;
/** Seconds of real progress after which the observed rate alone is used. */
export const PROGRESS_TRUST_SECONDS = 8;
/** The longest processing time a display states; beyond it the time left is "Estimating…". */
export const PROCESSING_REMAINING_MAX_SECONDS = 6 * 3600;

export type ProcessingRemaining = {
  /** Seconds left, or null when unknown ("Estimating…"). */
  seconds: number | null;
  /** What the seconds come from. */
  basis: "progress" | "estimate" | "blend" | null;
  /** The estimate has passed and there is no real progress to say how much is left. */
  overdue: boolean;
};

/**
 * The processing time left. With real progress (`fraction`, 0..1) the
 * observed rate (time so far for the part done) is used, blended with the
 * server's `estimateSeconds` until a tenth is done or
 * {@link PROGRESS_TRUST_SECONDS} have passed; without it, the estimate less
 * the time so far. Once the estimate has passed without real progress, the
 * time left is unknown (`overdue`). No answer is above
 * {@link PROCESSING_REMAINING_MAX_SECONDS}.
 */
export function processingRemaining(input: { fraction: number | null; elapsedSeconds: number; estimateSeconds: number | null }): ProcessingRemaining {
  const elapsed = Math.max(0, input.elapsedSeconds);
  const estimate = input.estimateSeconds !== null && input.estimateSeconds > 0 ? input.estimateSeconds : null;
  const fraction = input.fraction !== null && input.fraction > 0 && input.fraction < 1 ? input.fraction : null;
  const fromEstimate = estimate !== null ? estimate - elapsed : null;
  const capped = (seconds: number) => (seconds > PROCESSING_REMAINING_MAX_SECONDS ? null : seconds);
  if (fraction !== null && elapsed >= 1) {
    const fromProgress = (elapsed * (1 - fraction)) / fraction;
    const weight = Math.min(1, Math.max(fraction / PROGRESS_TRUST_FRACTION, elapsed / PROGRESS_TRUST_SECONDS));
    if (fromEstimate === null || weight >= 1) return { seconds: capped(fromProgress), basis: "progress", overdue: false };
    return { seconds: capped(Math.max(0, weight * fromProgress + (1 - weight) * Math.max(0, fromEstimate))), basis: "blend", overdue: false };
  }
  if (fromEstimate !== null) {
    if (fromEstimate <= 0) return { seconds: null, basis: null, overdue: true };
    return { seconds: capped(fromEstimate), basis: "estimate", overdue: false };
  }
  return { seconds: null, basis: null, overdue: false };
}

/**
 * The processing bar's fill (0..100) and whether it is the worker's own
 * progress. Real progress shows as it is (at most 99 until the run is done);
 * an estimate fills by time up to 95 while the estimate lasts; past the
 * estimate, or with neither, the bar is indeterminate (null), so a slow run
 * never looks frozen near the end.
 */
export function processingBar(input: { fraction: number | null; elapsedSeconds: number; estimateSeconds: number | null }): { value: number | null; real: boolean } {
  if (input.fraction !== null && input.fraction > 0) return { value: Math.min(99, Math.floor(input.fraction * 100)), real: true };
  if (input.estimateSeconds !== null && input.estimateSeconds > 0 && input.elapsedSeconds <= input.estimateSeconds) {
    return { value: Math.min(95, Math.max(2, Math.floor((Math.max(0, input.elapsedSeconds) / input.estimateSeconds) * 100))), real: false };
  }
  return { value: null, real: false };
}

/** "About 2 min left", or "Estimating…" while unknown. */
export function formatRemaining(seconds: number | null): string {
  if (seconds === null || !Number.isFinite(seconds)) return "Estimating…";
  if (seconds < 5) return "A few seconds left";
  if (seconds < 10) return `About ${Math.ceil(seconds)} s left`;
  if (seconds < 60) return `About ${Math.ceil(seconds / 5) * 5} s left`;
  if (seconds < 3600) {
    const minutes = Math.ceil(seconds / 60);
    return `About ${minutes} min left`;
  }
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.ceil((seconds % 3600) / 60);
  return minutes ? `About ${hours} h ${minutes} min left` : `About ${hours} h left`;
}

/** A duration said plainly: "45 s", "3 min", "1 h 5 min". */
export function formatDuration(seconds: number): string {
  const whole = Math.max(0, Math.round(seconds));
  if (whole < 60) return `${whole} s`;
  if (whole < 3600) return `${Math.round(whole / 60)} min`;
  const hours = Math.floor(whole / 3600);
  const minutes = Math.round((whole % 3600) / 60);
  return minutes ? `${hours} h ${minutes} min` : `${hours} h`;
}

/** Bytes for a progress line: "840 KB", "4.2 MB", "150 MB", "1.2 GB". */
export function formatTransferBytes(bytes: number): string {
  const value = Math.max(0, bytes);
  if (value < 1024 * 1024) return `${Math.max(value > 0 ? 1 : 0, Math.round(value / 1024))} KB`;
  const megabytes = value / (1024 * 1024);
  if (megabytes < 1024) return `${megabytes < 10 ? megabytes.toFixed(1) : Math.round(megabytes)} MB`;
  return `${(megabytes / 1024).toFixed(1)} GB`;
}

/** "4.2 MB/s". */
export function formatTransferRate(bytesPerSecond: number): string {
  if (bytesPerSecond >= 1024 * 1024) return `${(bytesPerSecond / (1024 * 1024)).toFixed(1)} MB/s`;
  return `${Math.max(1, Math.round(bytesPerSecond / 1024))} KB/s`;
}

/**
 * The quarter a percentage has reached, so a screen reader hears 25, 50 and
 * 75 percent instead of every change.
 */
export function announcedPercent(percent: number): number {
  if (percent >= 100) return 100;
  return Math.floor(Math.max(0, percent) / 25) * 25;
}

/** "3 jobs ahead", "Next in line". */
export function queueText(ahead: number | null | undefined): string | null {
  if (ahead === null || ahead === undefined || ahead < 0) return null;
  if (ahead === 0) return "Next in line";
  return `${ahead.toLocaleString("en-US")} ${ahead === 1 ? "job" : "jobs"} ahead`;
}
