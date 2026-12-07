import { clsx, type ClassValue } from "clsx";
import { extendTailwindMerge } from "tailwind-merge";
import { pdfToolIdToRoute } from "./pdf-page-tool-routes";

/**
 * The type styles defined as `.text-*` rules in `src/app/globals.css`.
 * tailwind-merge does not know them, so by default it treats `text-badge` as a
 * text colour and deletes it whenever a colour such as `text-[var(--x)]` is
 * also present: every coloured Badge rendered at 16px regular (QF-2032).
 * Declaring them as font sizes keeps them beside colour classes.
 */
export const DESIGN_TEXT_STYLES = [
  "badge", "body-sm", "body", "button-lg", "button-sm", "button", "caption", "card-description", "card-title",
  "eyebrow", "field", "heading", "help", "hero", "label", "large", "mono", "page-description", "page-title",
  "section-description", "section-title", "section", "support-message", "table-cell", "table-head", "tool-help",
  "tool-label", "tool-title",
] as const;

const twMerge = extendTailwindMerge({ extend: { classGroups: { "font-size": [{ text: [...DESIGN_TEXT_STYLES] }] } } });

export function cn(...inputs: ClassValue[]) {
  return twMerge(clsx(inputs));
}

/**
 * Public canonical tool routing. Dashboard launchers should link to the same
 * public routes as anonymous users rather than duplicating tool workspaces.
 */
export function getToolHref(dashboardPath: string): string {
  if (dashboardPath.startsWith("/products/")) return dashboardPath;
  const slug = dashboardPath.split("/").filter(Boolean).at(-1);
  if (!slug) return dashboardPath;
  const canonicalRoute = pdfToolIdToRoute(slug);
  if (canonicalRoute) return canonicalRoute;
  return "/" + slug;
}

export function formatBytes(bytes: number, decimals = 1): string {
  if (bytes === 0) return "0 B";
  const kb = bytes / 1024;
  const mb = kb / 1024;
  const gb = mb / 1024;
  if (mb < 1) return `${Math.max(1, Math.round(kb))} KB`;
  if (mb <= 100) return `${mb.toFixed(decimals)} MB`;
  if (gb < 1) return `${Math.round(mb)} MB`;
  return `${gb.toFixed(decimals)} GB`;
}

export function formatFileSize(bytes: number, decimals = 1): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let size = bytes;
  let index = 0;
  while (size >= 1024 && index < units.length - 1) {
    size /= 1024;
    index += 1;
  }
  return `${size.toFixed(index === 0 ? 0 : decimals)} ${units[index]}`;
}

export function formatTransferRate(bytesPerSecond: number, options: { idleLabel?: string } = {}) {
  if (!Number.isFinite(bytesPerSecond) || bytesPerSecond <= 0) return options.idleLabel ?? "Calculating...";
  if (bytesPerSecond >= 1024 * 1024) return `${(bytesPerSecond / (1024 * 1024)).toFixed(1)} MB/s`;
  if (bytesPerSecond >= 1024) return `${Math.round(bytesPerSecond / 1024)} KB/s`;
  return `${Math.round(bytesPerSecond)} B/s`;
}

export function formatDurationEta(
  ms: number,
  options: { prefix?: string; omitZeroSeconds?: boolean } = {}
) {
  if (!Number.isFinite(ms) || ms <= 0) return "";
  const seconds = Math.ceil(ms / 1000);
  const prefix = options.prefix ?? "";
  if (seconds < 60) return `${prefix}${seconds}s left`;
  const minutes = Math.floor(seconds / 60);
  const remainder = seconds % 60;
  if (options.omitZeroSeconds && !remainder) return `${prefix}${minutes}m left`;
  return `${prefix}${minutes}m ${remainder}s left`;
}

export function relativeTime(date: Date | string): string {
  const d = typeof date === "string" ? new Date(date) : date;
  const diff = Date.now() - d.getTime();
  const mins = Math.floor(diff / 60000);
  if (mins < 1) return "Just now";
  if (mins < 60) return `${mins} minute${mins === 1 ? "" : "s"} ago`;
  const hours = Math.floor(mins / 60);
  if (hours < 24) return `${hours} hour${hours === 1 ? "" : "s"} ago`;
  const days = Math.floor(hours / 24);
  if (days === 1) return "Yesterday";
  return `${days} days ago`;
}

export function truncateMiddle(name: string, max = 28): string {
  if (name.length <= max) return name;
  const dot = name.lastIndexOf(".");
  const ext = dot > -1 ? name.slice(dot) : "";
  const base = dot > -1 ? name.slice(0, dot) : name;
  const keep = max - ext.length - 3;
  const front = Math.ceil(keep / 2);
  const back = Math.floor(keep / 2);
  return `${base.slice(0, front)}...${base.slice(base.length - back)}${ext}`;
}
