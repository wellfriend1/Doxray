/**
 * QF-4302 … QF-4305: the one display rule for values a person reads. Pages never print a stored value as it is
 * kept: a timestamp, an enum code, an internal ID, a user-agent string, a private network address or an amount in
 * minor units. They pass it through one of these.
 *
 *   displayDateTime("2026-11-14T11:07:40.117Z")  -> "14 Nov 2026, 4:37 pm" (the viewer's time zone in the browser)
 *   displayRelativeTime(value)                    -> "3 hours ago", "in 2 days"; a date once it is over a week away
 *   humanizeCode("PAYMENT_FAILED")                -> "Payment failed"; humanizeCode("in_progress") -> "In progress"
 *   displayUserAgent(ua)                          -> "Chrome 141 on Windows"
 *   displayNetworkAddress("10.77.0.1")            -> "Wellfriend internal network"
 *   isInternalId("cmwhkq13h00dwbmsqvwpev0mn")      -> true (never shown; show the public reference instead)
 *
 * Components use <LocalDateTime> and <RelativeDateTime> (components/ui/local-date-time.tsx), which call these after
 * hydration so the time is the viewer's, not the server's.
 */
import { formatUserAgent } from "@/lib/user-agent";

export type DisplayDateInput = Date | string | number | null | undefined;

export function toDisplayDate(value: DisplayDateInput): Date | null {
  if (value === null || value === undefined || value === "") return null;
  const date = value instanceof Date ? value : new Date(value);
  return Number.isFinite(date.getTime()) ? date : null;
}

type ZoneOptions = { timeZone?: string; locale?: string };

/**
 * "14 Nov 2026, 4:37 PM" (the same form as the r54 Sessions page's friendlyDateTime, QF-4193). `fallback` when the
 * value is missing or not a date.
 */
export function displayDateTime(value: DisplayDateInput, { timeZone, fallback = "Not recorded" }: ZoneOptions & { fallback?: string } = {}) {
  const date = toDisplayDate(value);
  if (!date) return fallback;
  const parts = new Intl.DateTimeFormat("en-GB", { day: "numeric", month: "short", year: "numeric", hour: "numeric", minute: "2-digit", hour12: true, timeZone }).formatToParts(date);
  const part = (type: Intl.DateTimeFormatPartTypes) => parts.find((entry) => entry.type === type)?.value ?? "";
  return `${part("day")} ${part("month").replace(/\.$/, "")} ${part("year")}, ${clockTime(parts)}`;
}

/** "4:37 PM" from formatted parts: the clock form displayDateTime and displayTime share. */
function clockTime(parts: Intl.DateTimeFormatPart[]) {
  const part = (type: Intl.DateTimeFormatPartTypes) => parts.find((entry) => entry.type === type)?.value ?? "";
  const hour = part("hour") === "0" ? "12" : part("hour");
  return `${hour}:${part("minute")} ${part("dayPeriod").toUpperCase()}`;
}

/** A calendar day without a time ("2026-11-14") is that day everywhere, so it is read in UTC. */
function calendarDayZone(value: DisplayDateInput, timeZone: string | undefined) {
  return typeof value === "string" && /^\d{4}-\d{2}-\d{2}$/.test(value) ? "UTC" : timeZone;
}

/** QF-5887: "4:37 PM", the time of day alone (a start window, a chat message), in the same form as displayDateTime. */
export function displayTime(value: DisplayDateInput, { timeZone, fallback = "Not recorded" }: ZoneOptions & { fallback?: string } = {}) {
  const date = toDisplayDate(value);
  if (!date) return fallback;
  return clockTime(new Intl.DateTimeFormat("en-GB", { hour: "numeric", minute: "2-digit", hour12: true, timeZone }).formatToParts(date));
}

/**
 * QF-5887: a day as a heading or a chart label, day before month like every other date: "Thursday 19 November"
 * (weekday "long"), "Thu 19 Nov" (weekday "short"), "19 Nov" (weekday false); `year` adds the year.
 */
export function displayDay(
  value: DisplayDateInput,
  { weekday = "long", year = false, timeZone, fallback = "Not recorded" }: ZoneOptions & { weekday?: "long" | "short" | false; year?: boolean; fallback?: string } = {},
) {
  const date = toDisplayDate(value);
  if (!date) return fallback;
  return new Intl.DateTimeFormat("en-GB", {
    weekday: weekday || undefined,
    day: "numeric",
    month: weekday === "long" ? "long" : "short",
    year: year ? "numeric" : undefined,
    timeZone: calendarDayZone(value, timeZone),
  }).format(date).replace(/,/g, "");
}

/**
 * "14 Nov 2026". A calendar day without a time ("2026-11-14") is that day everywhere, so it is read in UTC (where
 * `new Date` puts it) instead of shifting to the day before west of Greenwich.
 */
export function displayDate(value: DisplayDateInput, { timeZone, locale = "en-GB", fallback = "Not recorded" }: ZoneOptions & { fallback?: string } = {}) {
  const date = toDisplayDate(value);
  if (!date) return fallback;
  return new Intl.DateTimeFormat(locale, { day: "numeric", month: "short", year: "numeric", timeZone: calendarDayZone(value, timeZone) }).format(date);
}

/** The full form for a tooltip: "Saturday 14 November 2026, 4:37:40 pm GMT+5:30". */
export function displayFullDateTime(value: DisplayDateInput, { timeZone, locale = "en-GB" }: ZoneOptions = {}) {
  const date = toDisplayDate(value);
  if (!date) return "";
  return new Intl.DateTimeFormat(locale, { weekday: "long", day: "numeric", month: "long", year: "numeric", hour: "numeric", minute: "2-digit", second: "2-digit", hour12: true, timeZoneName: "short", timeZone }).format(date).replace(" at ", ", ");
}

const RELATIVE_STEPS: ReadonlyArray<[Intl.RelativeTimeFormatUnit, number]> = [["second", 60], ["minute", 60], ["hour", 24], ["day", 7]];

/** "just now", "5 minutes ago", "in 3 hours"; over a week away it is the date ("14 Nov 2026"). */
export function displayRelativeTime(value: DisplayDateInput, { now = Date.now(), timeZone, locale = "en-GB", fallback = "Not recorded" }: ZoneOptions & { now?: number; fallback?: string } = {}) {
  const date = toDisplayDate(value);
  if (!date) return fallback;
  let amount = (date.getTime() - now) / 1000;
  if (Math.abs(amount) < 45) return "just now";
  for (const [unit, size] of RELATIVE_STEPS) {
    if (Math.abs(amount) < size) return new Intl.RelativeTimeFormat(locale, { numeric: "auto" }).format(Math.round(amount), unit);
    amount /= size;
  }
  return displayDate(date, { timeZone, locale });
}

/** Words kept in capitals when a code becomes a label. */
const ACRONYMS = new Set(["API", "OCR", "PDF", "ID", "IDS", "URL", "GST", "GSTIN", "PAN", "UPI", "IP", "SSO", "OTP", "SLA", "HR", "KYC", "TDS", "SDK", "CLI", "MCP", "CSV", "JSON", "XML", "SMS", "IST", "UTC", "USD", "INR", "EU", "UK", "US", "AI", "DPDP", "GDPR", "TOTP", "2FA", "MFA", "QA", "UI", "UX", "VAT", "PF", "ESI", "CTC", "D1", "D2", "D3", "OK", "NEFT", "RTGS", "IMPS", "ACH", "SEPA", "IBAN", "IFSC", "DNS", "TLS", "SPF", "DKIM", "DMARC", "SMTP", "IMAP", "HTTP", "HTTPS", "S3"]);

/**
 * An enum or status code as plain words: "PAYMENT_FAILED" -> "Payment failed", "in_progress" -> "In progress",
 * "pendingReview" -> "Pending review", "api_key" -> "API key". `labels` gives the exact words for codes that need
 * more than this (a code that means something else to a person).
 */
export function humanizeCode(code: string | null | undefined, labels: Record<string, string> = {}, fallback = "Not set") {
  if (code === null || code === undefined) return fallback;
  const value = String(code).trim();
  if (!value) return fallback;
  if (labels[value]) return labels[value];
  const words = value
    .replace(/([a-z0-9])([A-Z])/g, "$1 $2")
    .split(/[\s_.:-]+/)
    .filter(Boolean)
    .map((word) => (ACRONYMS.has(word.toUpperCase()) ? word.toUpperCase() : word.toLowerCase()));
  if (!words.length) return fallback;
  const [first, ...rest] = words;
  return [ACRONYMS.has(first.toUpperCase()) ? first : first.charAt(0).toUpperCase() + first.slice(1), ...rest].join(" ");
}

/** "Chrome 141 on Windows"; "Unknown browser" when nothing was recorded. */
export function displayUserAgent(userAgent: string | null | undefined) {
  const parsed = formatUserAgent(userAgent);
  if (!userAgent || !userAgent.trim()) return "Unknown browser";
  return parsed.os.startsWith("Unknown") ? parsed.browser : `${parsed.browser} on ${parsed.os}`;
}

const PRIVATE_ADDRESS = /^(?:10\.\d{1,3}\.\d{1,3}\.\d{1,3}|192\.168\.\d{1,3}\.\d{1,3}|172\.(?:1[6-9]|2\d|3[01])\.\d{1,3}\.\d{1,3}|127\.\d{1,3}\.\d{1,3}\.\d{1,3}|::1|fc[0-9a-f:]*|fd[0-9a-f:]*)$/i;

/** True for an address inside Wellfriend's own network or loopback (a proxy, never the person's own address). */
export function isPrivateAddress(address: string | null | undefined) {
  return PRIVATE_ADDRESS.test(String(address ?? "").trim());
}

/** A network address for a person: a private or proxy address is not where anyone signed in from. */
export function displayNetworkAddress(address: string | null | undefined) {
  const value = String(address ?? "").trim();
  if (!value) return "Not recorded";
  if (isPrivateAddress(value)) return "Wellfriend internal network";
  return value;
}

/**
 * The instant a stored timestamp text names, as ISO: an ISO 8601 date-time, or the "2026-11-14 08:25:43 UTC" form
 * some services print. `null` for anything else (a calendar day alone is not an instant).
 */
export function timestampText(value: string): string | null {
  const text = value.trim();
  if (/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(?::\d{2}(?:\.\d+)?)?(?:Z|[+-]\d{2}:?\d{2})?$/.test(text)) return toDisplayDate(text) ? text : null;
  const utc = text.match(/^(\d{4}-\d{2}-\d{2})[ T](\d{2}:\d{2}(?::\d{2}(?:\.\d+)?)?)\s*(?:UTC)?$/);
  return utc ? `${utc[1]}T${utc[2]}Z` : null;
}

/** A public reference a person quotes (wf_tkt_t5l5fambwe, pay_…): shown as it is, never humanized. */
export function isPublicReference(value: string) {
  return /^(?:wf|org|ws|pay|sub|cus|inv|ord|evt|whk|key|tok)_/.test(value) || value.split("_").some((part) => part.length >= 8 && /\d/.test(part));
}

/** An enum or status code shown on its own: SCREAMING_SNAKE or snake_case, not a public reference. */
export function isEnumCode(value: string) {
  return /^(?:[A-Z][A-Z0-9]*(?:_[A-Z0-9]+)+|[a-z][a-z0-9]*(?:_[a-z0-9]+)+)$/.test(value) && !isPublicReference(value);
}

/** A dotted event or audit action name with a code part: "support.ticket_created", "customer.operation_failure.v1". */
export function isEventName(value: string) {
  return /^[a-z][a-z0-9]*(?:\.[a-z][a-z0-9_]*)+$/.test(value) && value.includes("_")
    && !/\.(?:pdf|docx?|xlsx?|pptx?|csv|txt|json|xml|html?|zip|png|jpe?g|gif|svg|webp|tiff?|heic|md|odt|rtf)$/.test(value);
}

/** "work.customer.contact_viewed" -> "Customer contact viewed"; a version suffix and the "work" area are dropped. */
export function humanizeEventName(value: string) {
  const parts = value.split(".").filter((part, index) => !/^v\d+$/.test(part) && !(index === 0 && part === "work"));
  return humanizeCode(parts.join("_"));
}

/**
 * QF-4303: the display rule for a stored text value on its own (a table cell, a fact): a timestamp in the viewer's
 * zone, an enum code as words, an internal ID hidden, a user agent and a private address readable. Anything else is
 * returned unchanged.
 */
export function displayText(value: string): string {
  const text = value.trim();
  const at = timestampText(text);
  if (at) return displayDateTime(at);
  if (/^\d{4}-\d{2}-\d{2}$/.test(text) && toDisplayDate(text)) return displayDate(text);
  if (isEnumCode(text)) return humanizeCode(text);
  if (isEventName(text)) return humanizeEventName(text);
  if (isInternalId(text)) return "Internal record";
  // The pool and seat balance accounts of a Team organisation are users that cannot sign in.
  if (/@balance\.wellfriend\.invalid$/.test(text)) return "Organisation balance account";
  if (/^Mozilla\/\d|AppleWebKit\/|^curl\/|^okhttp/.test(text)) return displayUserAgent(text);
  if (isPrivateAddress(text)) return displayNetworkAddress(text);
  return value;
}

/** True for an internal record ID (cuid, UUID, long hex) that must not be shown; show the public reference instead. */
export function isInternalId(value: string | null | undefined) {
  const text = String(value ?? "").trim();
  return /^c[a-z0-9]{24}$/.test(text) || /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(text) || /^(?=.*\d)(?=.*[a-f])[0-9a-f]{20,}$/.test(text);
}
