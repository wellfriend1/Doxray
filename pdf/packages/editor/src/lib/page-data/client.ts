/**
 * Browser reads of page data from the Rust core.
 *
 * Pages under `src/app` render a static shell and load their data here, from
 * the Rust-only `/api/page-data/*` reads (crate `wf-page-data`, admitted by
 * the Rust edge) or from an existing Rust `/api/*` read. No page loads data
 * in a TypeScript server component.
 *
 * A `/api/page-data/*` path is the server-render read the page used before,
 * with `/internal/core-rs/` replaced by `/api/page-data/`; the response is the
 * same JSON. `pageDataPath` builds it so call sites keep naming the read they
 * replaced.
 */

import { authPageHref, safeReturnUrl } from "@/lib/safe-return-url";

/**
 * A refused page-data read: the HTTP status, the registry code, the reference the core logged it under, and
 * (batch 17, QF-3720) the refusal body and Retry-After, so the failure shown says why and what to do next
 * (`explainPageFailure` in src/components/ui/page-data.tsx).
 */
export class PageDataError extends Error {
  constructor(
    readonly status: number,
    readonly code: string,
    readonly referenceId: string | null,
    readonly body: unknown = null,
    readonly retryAfterHeader: string | null = null,
  ) {
    super(code || `HTTP ${status}`);
    this.name = "PageDataError";
  }
}

/**
 * QF-3331: a 404 that is not the read's own answer. The Rust core's page reads
 * answer a missing record with an empty body or the JSON `NOT_FOUND` envelope;
 * a `text/plain` 404 is a boundary refusal in front of the read (the edge's
 * private Admin check, `Not found`) and a `text/html` 404 is Next.js's page
 * for an `/api` path it does not serve (an `/api` request that reached the web
 * application instead of the core). Neither says the record is missing, so a
 * page shows the failure, not its not-found page.
 */
export const PAGE_READ_NOT_SERVED = "PAGE_READ_NOT_SERVED";

/** A 404 the read itself answered: the record does not exist (the page's `notFound()`). */
export function isMissingRecord(error: unknown): boolean {
  return error instanceof PageDataError && error.status === 404 && error.code !== PAGE_READ_NOT_SERVED;
}

const INTERNAL_PREFIX = "/internal/core-rs/";

/**
 * `/internal/core-rs/<read>` → `/api/page-data/<read>`; an `/api/` path is
 * kept. A private Admin read names its browser path
 * (`/api/admin/page-data/<read>`) directly.
 */
export function pageDataPath(path: string): string {
  if (path.startsWith(INTERNAL_PREFIX)) return `/api/page-data/${path.slice(INTERNAL_PREFIX.length)}`;
  if (path.startsWith("/api/")) return path;
  throw new Error("A page-data path is an /api/ or /internal/core-rs/ path.");
}

/** `?a=1&b=2` from defined values, or nothing (never a bare `?`). */
export function pageQuery(values: Record<string, string | number | null | undefined> | URLSearchParams): string {
  const search = values instanceof URLSearchParams ? values : new URLSearchParams();
  if (!(values instanceof URLSearchParams)) {
    for (const [key, value] of Object.entries(values)) if (value != null) search.set(key, String(value));
  }
  const text = search.toString();
  return text ? `?${text}` : "";
}

function referenceFrom(headers: Headers) {
  const value = headers.get("x-wellfriend-reference-id");
  return value && /^[A-Za-z0-9_-]{8,128}$/.test(value) ? value : null;
}

/**
 * `GET <path>` with the visitor's cookies; the parsed JSON body, exactly as
 * the server component's `rustCorePageJson` returned it. A refusal throws
 * {@link PageDataError}.
 */
export async function pageJson<T>(path: string, init: { signal?: AbortSignal } = {}): Promise<T> {
  // QF-5072: a read of a load that was already given up is never started; the load restarts instead.
  init.signal?.throwIfAborted();
  const response = await fetch(pageDataPath(path), {
    method: "GET",
    credentials: "same-origin",
    cache: "no-store",
    headers: { Accept: "application/json" },
    signal: init.signal,
  });
  const body: unknown = await response.json().catch(() => null);
  if (!response.ok) {
    const record = body && typeof body === "object" && !Array.isArray(body) ? body as Record<string, unknown> : {};
    const nested = record.error && typeof record.error === "object" && !Array.isArray(record.error) ? record.error as Record<string, unknown> : record;
    const notServed = response.status === 404 && /^text\/(?:plain|html)\b/i.test(response.headers.get("content-type") ?? "");
    throw new PageDataError(response.status, notServed ? PAGE_READ_NOT_SERVED : typeof nested.code === "string" ? nested.code : "", referenceFrom(response.headers), body, response.headers.get("retry-after"));
  }
  return body as T;
}

/** {@link pageJson}, with the read's own 404 (`NOT_FOUND`) as `null` where the page calls `notFound()`. */
export async function pageJsonOrNull<T>(path: string, init: { signal?: AbortSignal } = {}): Promise<T | null> {
  try {
    return await pageJson<T>(path, init);
  } catch (error) {
    if (isMissingRecord(error)) return null;
    throw error;
  }
}

/**
 * The tagged values of the page endpoints (`{"$date": iso}` and
 * `{"$bigint": "<digits>"}`) revived as the TypeScript page received them.
 * Exactly those single-key objects are revived.
 */
export function revivePageValues(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(revivePageValues);
  if (value && typeof value === "object") {
    const entries = Object.entries(value as Record<string, unknown>);
    if (entries.length === 1 && entries[0][0] === "$date" && typeof entries[0][1] === "string") return new Date(entries[0][1]);
    if (entries.length === 1 && entries[0][0] === "$bigint" && typeof entries[0][1] === "string" && /^-?\d+$/.test(entries[0][1])) return BigInt(entries[0][1]);
    return Object.fromEntries(entries.map(([key, item]) => [key, revivePageValues(item)]));
  }
  return value;
}

/** `rustPageRead`: {@link pageJsonOrNull} with tagged values revived. */
export async function pageRead<T>(path: string, init: { signal?: AbortSignal } = {}): Promise<T | null> {
  const value = await pageJsonOrNull<unknown>(path, init);
  return value === null ? null : revivePageValues(value) as T;
}

/**
 * Where a refused page read sends the visitor, as the server gates did:
 * `getFullAuth()` in the dashboard layout and `requireFullAuthPage()` in the
 * pages. `null` keeps the visitor on the page with its error state.
 */
export function pageGateDestination(error: unknown, returnTo: string, portal: "dashboard" | "admin" = "dashboard"): string | null {
  if (!(error instanceof PageDataError)) return null;
  // `requireNewAdminOwner()`: its own sign-in, and legal acceptance back to Customer 360.
  if (portal === "admin") {
    if (error.status === 428) return "/legal/accept?returnTo=/admin/customer-360";
    if (error.status === 401) return "/admin/customer-360/sign-in";
    return null;
  }
  // `safeReturnUrl`: only a same-origin path is carried, as `authPageHref` does.
  const destination = encodeURIComponent(safeReturnUrl(returnTo));
  if (error.status === 428 || error.code === "LEGAL_ACCEPTANCE_REQUIRED") return `/legal/accept?returnTo=${destination}`;
  if (error.status === 403 && error.code === "ACCOUNT_BLOCKED") return "/support?account=blocked";
  if (error.status === 401 && error.code === "TWO_FACTOR_REQUIRED") return `/sign-in?twoFactor=required&callbackUrl=${destination}`;
  // A signed-out or expired session: the real sign-in page, back to `returnTo`.
  if (error.status === 401) return authPageHref("/sign-in", returnTo);
  return null;
}
