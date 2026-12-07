/** The usage chart's arithmetic (architecture §14.1 item 7), kept apart from the page so it can be tested. */
import type { OcrUsageDay } from "@/lib/ocr/api";

/** An upload cap in whole MB (`GET /usage` `upload.maxBytes`). */
export function ocrUploadLimitMb(maxBytes: number): number {
  return Math.floor(maxBytes / (1024 * 1024));
}

/** `2026-10-31` as a short UTC date ("31 Oct"): the days are UTC days. */
export function ocrUsageDayLabel(date: string): string {
  const day = new Date(`${date}T00:00:00Z`);
  return Number.isNaN(day.getTime()) ? date : day.toLocaleDateString("en-GB", { day: "numeric", month: "short", timeZone: "UTC" });
}

/** Each bar's height in percent of the busiest day (0 for an empty day; at least 2% for a day with any use). */
export function ocrUsageBarHeights(days: readonly OcrUsageDay[]): number[] {
  const most = Math.max(0, ...days.map((day) => day.total));
  return days.map((day) => (most > 0 && day.total > 0 ? Math.max(2, Math.round((day.total / most) * 100)) : 0));
}

