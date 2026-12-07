/**
 * Browser client of the Wellfriend OCR API (the /api/ocr/v1 routes of crate
 * `wf-ocr`).
 *
 * The OCR pages call the Rust routes directly with the signed-in session
 * (no Next.js route handler sits in between: the edge forwards these paths to
 * the Rust core, `infra/core-rs/edge-rust-api-routes.json`). Every call goes
 * through `ocrRequest(method, path, …)` (or, for a URL the browser loads
 * itself, `ocrUrl(method, path)`) with the method and the full path
 * literal side by side, so `scripts/ocr-pages-contract-tests.mjs` can check
 * each one against the crate's `ROUTES`. Writes carry an `Idempotency-Key`
 * (required by the API on every write); a retry of the same intent reuses it.
 *
 * Errors keep the API's own codes (architecture §13.4). `OcrRequestError`
 * extends `PageDataError`, so a page read refused for an ended session sends
 * the visitor to sign-in exactly as the other dashboard reads do.
 */
import { sendWithUploadProgress, type UploadProgressListener } from "@/lib/progress/xhr-upload";
import { humanCheckHeaders } from "@/lib/human-check-client";
import { PageDataError } from "@/lib/page-data/client";
import type { OcrShaping } from "@/lib/ocr/shaping";

export type OcrMode = "read" | "extract";
export type OcrQuality = "fast" | "standard" | "high";
export type OcrJobStatus = "queued" | "running" | "completed" | "partially_completed" | "failed" | "canceled";

export type OcrJob = {
  id: string;
  object: "ocr.job";
  status: OcrJobStatus;
  mode: OcrMode;
  engine: string;
  quality: OcrQuality;
  channel: "api" | "browser";
  test: boolean;
  options: { outputs?: string[]; pages?: string; save_history?: boolean } & Record<string, unknown>;
  input: { name: string; media_type: string; bytes: number };
  pages: { total: number | null; done: number; failed: number; charged: number; free: number };
  error: { code: string; message: string } | null;
  /** Pages that could not be read, with §13.4's public codes: `content_refused`, `unreadable`, `engine_failed` or `timeout`. */
  failed_pages: Array<{ page_no: number; code: string }>;
  /** `pending`: a cancelled job's result for the pages read before the cancel is still being assembled (single-job reads only). */
  result: { available: boolean; expired: boolean; expires_at: string; formats: string[]; url: string; pending?: boolean };
  created_at: string;
  started_at: string | null;
  completed_at: string | null;
  canceled_at: string | null;
  deleted?: boolean;
};


/**
 * `GET /usage` (QF-3244): the pages read this month and the upload cap. OCR is billed in plan credits
 * (`billing: "credits"`), so there is no OCR page balance, page bucket or free OCR run to report.
 */
export type OcrUsage = {
  object: "ocr.usage";
  /** `user` for a signed-in account; an API older than the public tools omits it. */
  viewer?: "user";
  billing?: "credits";
  pages_used_this_month: number;
  /** The caller's upload cap: the plan's limit up to one OCR request's maximum (100 MB; QF-5964). */
  upload: { maxBytes: number };
};

/**
 * `GET /usage` for a guest (the public `/tools/ocr` page, not signed in, the `wf_studio_guest` cookie): the 100 MB (the FREE plan per-file limit)
 * upload cap. OCR is billed in an account's credits, so a guest's run needs an account (`402 sign_up_required`);
 * `signUpUrl` is where they make one.
 */
export type OcrGuestUsage = {
  object: "ocr.usage";
  viewer: "guest";
  billing?: "credits";
  upload: { maxBytes: number };
  signUpUrl?: string;
};

export function isOcrGuestUsage(usage: OcrUsage | OcrGuestUsage): usage is OcrGuestUsage {
  return usage.viewer === "guest";
}

/**
 * `GET /usage?by=day`: pages used per UTC day over the window (oldest first,
 * every day listed), split by the channel of the job that used them. A
 * refunded page lowers the day it was used.
 */
export type OcrUsageDay = { date: string; browser: number; api: number; total: number };
export type OcrUsageByDay = { object: "ocr.usage_by_day"; from: string; to: string; days: OcrUsageDay[] };

/** `GET /health`: whether OCR answers, and whether the engine is degraded (§15.4: slower, jobs still finish). */
export type OcrHealth = { ok: boolean; degraded: boolean };

/**
 * `GET`/`POST /consent` (session only): the OCR AI-processing agreement in force (architecture §14.4) and whether
 * this person accepted it. `active` is false, with every agreement field null, while the agreement is still the
 * owner-wording placeholder: then there is nothing to show and browser jobs are not gated.
 */
export type OcrConsent = {
  object: "ocr.consent";
  active: boolean;
  agreement_version: string | null;
  text: string | null;
  accept_label: string | null;
  text_sha256: string | null;
  accepted: boolean;
  accepted_at: string | null;
};

export type OcrApiKey = {
  id: string;
  object: "ocr.api_key";
  name: string;
  mode: "live" | "test";
  display: string;
  scopes: string[];
  last_used_at: string | null;
  revoked_at: string | null;
  created_at: string;
  /** Present only in the create response, once. */
  key?: string | null;
};

export type OcrWebhookEndpoint = {
  id: string;
  object: "ocr.webhook_endpoint";
  url: string;
  events: string[];
  status: string;
  secret_last4: string;
  consecutive_failures: number;
  last_success_at: string | null;
  last_failure_at: string | null;
  created_at: string;
  /** Present only in the create response, once. */
  secret?: string | null;
};

/** The canonical result (ocr-core `OcrDocument`), as `GET …/result?format=json` pages it. */
/** Where a word was read: `bbox` is `[x0, y0, x1, y1]`, page-relative (0–1) on the uploaded page. */
export type OcrWord = { text: string; confidence: number; geometry?: { bbox?: number[] } };
export type OcrResultPage = {
  page_no: number;
  kind: "born_digital" | "scanned" | "blank" | "cells";
  /** The page's pixel size (ocr-core `PageSize`): its shape, for drawing boxes on it. */
  size?: { width_px: number; height_px: number };
  confidence: number;
  charged: boolean;
  flags?: string[];
  blocks?: Array<{ kind: string; paragraphs?: Array<{ lines?: Array<{ words?: OcrWord[] }> }> }>;
};
export type OcrFieldValue = { value?: unknown; edited_value?: unknown; confidence?: number; page?: number; source?: string; box?: number[] } & Record<string, unknown>;
export type OcrExtractedDocument = {
  type: string;
  type_confidence: number;
  pages: number[];
  fields: Record<string, unknown>;
  line_items?: Array<Record<string, unknown>>;
  checks?: Array<{ name: string; passed: boolean; detail?: string }>;
  document_inconsistent: boolean;
  flags?: string[];
};
export type OcrResultBatch = {
  job_id: string;
  engine: string;
  pages: OcrResultPage[];
  documents?: OcrExtractedDocument[];
  failed_pages?: Array<{ page_no: number; code: string; retryable: boolean }>;
  usage: { pages_charged: number; pages_free: number };
  next_page_token: string | null;
  status: OcrJobStatus;
};

/** Every option `POST /jobs` takes (`wf-ocr` `options::FIELDS`); unknown fields are refused. */
export type OcrJobOptions = {
  mode: OcrMode;
  outputs: string[];
  quality: OcrQuality;
  /** What to read: `text`, `layout`, `tables`, `forms`, `signatures`, and `queries` with `queries`. */
  features?: string[];
  /** Language hints (BCP-47 tags such as `en` or `pt-BR`), at most 10. */
  languages?: string[];
  pages?: string;
  password?: string;
  save_history?: boolean;
  /** A saved template (Extract only): its schema or questions are used. */
  template_id?: string;
  /** Questions to answer (1-200 characters each, at most 30); they need the `queries` feature. */
  queries?: string[];
  /** A custom JSON schema (Extract only), instead of a template or questions. */
  schema?: Record<string, unknown>;
  /** The XLSX and CSV layout (Extract only). */
  shaping?: Record<string, unknown>;
  /** A registered webhook endpoint's URL, told when the job finishes. */
  webhook_url?: string;
  /** Run the job's reads through the batch path: same page price, finished within 24 hours. */
  batch?: boolean;
  /** An https URL the API fetches the document from, instead of an uploaded file. */
  url?: string;
};

/** `GET /jobs`: the caller's own jobs, newest first, one keyset page. */
export type OcrJobList = { object: "list"; data: OcrJob[]; next_cursor: string | null };

/** A saved Extract template: a custom schema or a list of questions under a name. */
export type OcrTemplateStatus = "building" | "ready" | "failed";

/**
 * A template described in plain English is saved `building`; Wellfriend OCR
 * turns the description into fields and it ends `ready`, or `failed` with a
 * catalogue code (`schema_invalid` with its reason, `content_refused`,
 * `engine_busy`). A schema or questions template is `ready` at once.
 */
export type OcrTemplate = {
  id: string;
  object: "ocr.template";
  name: string;
  status: OcrTemplateStatus;
  /** The plain-English request it was built from, when it was described. */
  description: string | null;
  schema: Record<string, unknown> | null;
  queries: string[];
  /** The output shaping of its XLSX and CSV downloads (architecture §9.5), when set. */
  shaping?: OcrShaping | null;
  error: { code: string; message: string; reason?: string } | null;
  created_at: string;
  updated_at: string;
  deleted?: boolean;
};

/** How a template is created from the browser: drawn on a sample (a schema, QF-3422), described in plain English, or as questions. */
export type OcrTemplateInput = { name: string; schema: Record<string, unknown> } | { name: string; description: string } | { name: string; queries: string[] };

/**
 * `PATCH /templates/{id}` (`wf-ocr` `templates::update`): a new name, and/or
 * new content that replaces the template's (questions, or a schema). The API
 * takes no description here; saving questions or a schema over a `failed`
 * template makes it `ready`. `shaping` sets the output layout (`null`
 * removes it); the API checks it against the template's fields.
 */
export type OcrTemplateUpdate = { name?: string; queries?: string[]; schema?: Record<string, unknown>; shaping?: OcrShaping | null };

/**
 * One correction of the bulk shape (`{ "edits": [...] }`): a value sets the
 * document's `edited_value` next to the value read, `null` undoes it. A
 * line-item column names its row with `line_item`.
 */
export type OcrFieldEdit = { document: number; line_item?: number; field: string; value: string | boolean | null };

/**
 * A line-item column remap (architecture §14.2, "fix a column mapping once"):
 * in every document of the job, the values shown in column `from` move to
 * column `to`, as corrections next to the values read; `undo` removes both
 * columns' corrections. The job's template is not changed.
 */
export type OcrColumnRemap = { remap: { from: string; to: string }; scope: "line_items"; undo?: boolean };

/** The answer to a bulk correction: every edit applied (or none, as an error naming the refused `edit`). */
export type OcrFieldEditsResult = {
  object: "ocr.document_edits";
  job_id: string;
  changed: number;
  /** The downloadable files are being prepared again with the corrected values. */
  rendering: boolean;
  documents: Array<{ index: number; changed: number; document: OcrExtractedDocument | null }>;
};

type Method = "GET" | "POST" | "PATCH" | "DELETE";

/** A refused OCR request: HTTP status, the API's error code and its envelope extras. */
export class OcrRequestError extends PageDataError {
  readonly serverMessage: string;
  readonly retryAfter: number | null;
  readonly pagesNeeded: number | null;
  readonly pagesAvailable: number | null;
  /** A browser job refused only because overflow is off: `false`, and the pages it could use with overflow on. */
  readonly overflow: boolean | null;
  readonly pagesAvailableWithOverflow: number | null;
  readonly param: string | null;
  /** A refused bulk correction: its position in the `edits` list, and the document it names. */
  readonly edit: number | null;
  readonly document: number | null;
  /** A failed template build: the template it saved, and the schema rule's reason. */
  readonly templateId: string | null;
  readonly reason: string | null;
  /** `402 sign_up_required` (guests): read from older APIs' envelopes; not shown (QF-3240). */
  readonly freePageLimit: number | null;
  readonly freeRunsRemaining: number | null;

  constructor(status: number, envelope: Record<string, unknown>, referenceId: string | null) {
    const text = (key: string) => (typeof envelope[key] === "string" ? (envelope[key] as string) : null);
    const number = (key: string) => (typeof envelope[key] === "number" && Number.isFinite(envelope[key]) ? (envelope[key] as number) : null);
    super(status, text("code") ?? "", text("request_id") ?? referenceId);
    this.name = "OcrRequestError";
    this.serverMessage = text("message") ?? "";
    this.retryAfter = number("retry_after");
    this.pagesNeeded = number("pages_needed");
    this.pagesAvailable = number("pages_available");
    this.overflow = typeof envelope.overflow === "boolean" ? envelope.overflow : null;
    this.pagesAvailableWithOverflow = number("pages_available_with_overflow");
    this.param = text("param");
    this.edit = number("edit");
    this.document = number("document");
    this.templateId = text("template_id");
    // The guest refusal's extras may sit beside the code or in its `details`.
    const details = envelope.details && typeof envelope.details === "object" ? (envelope.details as Record<string, unknown>) : {};
    this.reason = text("reason") ?? (typeof details.reason === "string" ? details.reason : null);
    const limit = envelope.freePageLimit ?? details.freePageLimit;
    this.freePageLimit = typeof limit === "number" && Number.isFinite(limit) ? limit : null;
    const freeRuns = (envelope.freeRuns ?? details.freeRuns) as Record<string, unknown> | undefined;
    this.freeRunsRemaining = freeRuns && typeof freeRuns.remaining === "number" ? freeRuns.remaining : null;
  }
}

/** A fresh key for one user intent; reuse it when retrying that same intent. */
export function ocrIdempotencyKey(): string {
  const random = globalThis.crypto?.randomUUID?.().replaceAll("-", "") ?? `${Date.now()}${Math.random()}`.replace(".", "");
  return `ocr_${random}`;
}

function envelopeOf(body: unknown): Record<string, unknown> {
  const record = body && typeof body === "object" && !Array.isArray(body) ? (body as Record<string, unknown>) : {};
  const nested = record.error && typeof record.error === "object" && !Array.isArray(record.error) ? (record.error as Record<string, unknown>) : record;
  return nested;
}

function referenceFrom(headers: Headers) {
  const value = headers.get("x-wellfriend-reference-id");
  return value && /^[A-Za-z0-9_-]{8,128}$/.test(value) ? value : null;
}

async function ocrResponse(
  method: Method,
  path: string,
  init: { signal?: AbortSignal; idempotencyKey?: string; json?: unknown; form?: FormData; query?: Record<string, string | undefined>; humanCheckToken?: string | null; onUploadProgress?: UploadProgressListener } = {},
): Promise<Response> {
  if (method !== "GET" && !init.idempotencyKey) throw new Error(`${method} ${path} needs an Idempotency-Key.`);
  // A guest's job carries the security check token (`X-Wellfriend-Human-Check`).
  const headers: Record<string, string> = { Accept: "application/json", ...humanCheckHeaders(init.humanCheckToken) };
  if (init.idempotencyKey) headers["Idempotency-Key"] = init.idempotencyKey;
  let body: BodyInit | undefined;
  if (init.form) body = init.form;
  else if (init.json !== undefined) {
    headers["Content-Type"] = "application/json";
    body = JSON.stringify(init.json);
  }
  const search = new URLSearchParams();
  for (const [key, value] of Object.entries(init.query ?? {})) if (value !== undefined) search.set(key, value);
  const query = search.toString();
  const url = query ? `${path}?${query}` : path;
  // QF-5400: an uploaded document reports its bytes (XMLHttpRequest); every other call is a plain fetch.
  const response =
    init.form && init.onUploadProgress && typeof XMLHttpRequest !== "undefined"
      ? await sendWithUploadProgress(method, url, { headers, body: init.form, signal: init.signal, withCredentials: true, onUploadProgress: init.onUploadProgress })
      : await fetch(url, { method, credentials: "same-origin", cache: "no-store", headers, body, signal: init.signal });
  if (!response.ok) {
    const parsed: unknown = await response.json().catch(() => null);
    throw new OcrRequestError(response.status, envelopeOf(parsed), referenceFrom(response.headers));
  }
  return response;
}

/** One OCR call answered with JSON. */
async function ocrRequest<T>(method: Method, path: string, init: Parameters<typeof ocrResponse>[2] = {}): Promise<T> {
  const response = await ocrResponse(method, path, init);
  return (await response.json()) as T;
}

const id = (value: string) => encodeURIComponent(value);

/**
 * The URL of an OCR GET the browser loads itself (an image), named with its
 * method beside the path like every other call. The session cookie goes with
 * it as with any same-origin image.
 */
function ocrUrl(method: "GET", path: string): string {
  return path;
}

/** Whether the OCR API is switched on (`WELLFRIEND_OCR_ENABLED`): the unauthenticated health probe answers 200. */
export async function ocrAvailable(read: { signal?: AbortSignal } = {}): Promise<boolean> {
  return (await getOcrHealth(read)).ok;
}

/** The health probe: `ok` false when OCR is off or unreachable; `degraded` while a worker reports an outage. */
export async function getOcrHealth(read: { signal?: AbortSignal } = {}): Promise<OcrHealth> {
  try {
    const health = await ocrRequest<{ ok?: boolean; degraded?: boolean }>("GET", "/api/ocr/v1/health", read);
    return { ok: health.ok === true, degraded: health.ok === true && health.degraded === true };
  } catch (error) {
    if (read.signal?.aborted) throw error;
    return { ok: false, degraded: false };
  }
}

export function getOcrUsage(read: { signal?: AbortSignal } = {}) {
  return ocrRequest<OcrUsage>("GET", "/api/ocr/v1/usage", read);
}

/** `GET /usage` on the public OCR page: the account's usage, or a guest's view (`isOcrGuestUsage`). */
export function getOcrUsageView(read: { signal?: AbortSignal } = {}) {
  return ocrRequest<OcrUsage | OcrGuestUsage>("GET", "/api/ocr/v1/usage", read);
}

/** `GET /usage?by=day&days=`: the usage chart's days (7–90, every day of the window). */
export function getOcrUsageByDay(days: number, read: { signal?: AbortSignal } = {}) {
  return ocrRequest<OcrUsageByDay>("GET", "/api/ocr/v1/usage", { signal: read.signal, query: { by: "day", days: String(days) } });
}

export function getOcrConsent(read: { signal?: AbortSignal } = {}) {
  return ocrRequest<OcrConsent>("GET", "/api/ocr/v1/consent", read);
}

/** `POST /consent`: accept the agreement shown, named by its version and text hash (409 `consent_required` once it changed). */
export function acceptOcrConsent(input: { agreement_version: string; text_sha256: string }, idempotencyKey: string) {
  return ocrRequest<OcrConsent>("POST", "/api/ocr/v1/consent", { json: input, idempotencyKey });
}

/**
 * `POST /jobs`: multipart `file` (or `options.url` and no file) plus the `options` JSON field; answers 202 with the
 * queued job. A guest sends the security check token when the page asks for one (`403 human_check_required`).
 */
export function createOcrJob(file: File | null, options: OcrJobOptions, idempotencyKey: string, humanCheckToken: string | null = null, send: { signal?: AbortSignal; onUploadProgress?: UploadProgressListener } = {}) {
  const form = new FormData();
  form.set("options", JSON.stringify(options));
  if (file) form.set("file", file, file.name);
  return ocrRequest<OcrJob>("POST", "/api/ocr/v1/jobs", { form, idempotencyKey, humanCheckToken, signal: send.signal, onUploadProgress: file ? send.onUploadProgress : undefined });
}

/** `GET /jobs?cursor=&limit=&q=`: this account's jobs, newest first; `q` keeps those whose file name contains it. */
export function listOcrJobs(cursor: string | null, read: { signal?: AbortSignal; limit?: number; q?: string } = {}) {
  const q = read.q?.trim();
  return ocrRequest<OcrJobList>("GET", "/api/ocr/v1/jobs", {
    signal: read.signal,
    query: { limit: String(read.limit ?? 20), cursor: cursor ?? undefined, q: q ? q.slice(0, 200) : undefined },
  });
}

export function getOcrJob(jobId: string, read: { signal?: AbortSignal } = {}) {
  return ocrRequest<OcrJob>("GET", `/api/ocr/v1/jobs/${id(jobId)}`, read);
}

/** `POST /jobs/{id}/cancel`: pages not yet read are released; pages already read stay charged and keep their results (`result.pending` until they are ready). */
export function cancelOcrJob(jobId: string, idempotencyKey: string) {
  return ocrRequest<OcrJob>("POST", `/api/ocr/v1/jobs/${id(jobId)}/cancel`, { idempotencyKey });
}

/** `DELETE /jobs/{id}`: deletes a job's files and results now (a running job is cancelled first, without keeping a result). */
export function deleteOcrJob(jobId: string, idempotencyKey: string) {
  return ocrRequest<OcrJob>("DELETE", `/api/ocr/v1/jobs/${id(jobId)}`, { idempotencyKey });
}

/** One page batch of the canonical JSON result. */
export function getOcrResultBatch(jobId: string, pageToken: string | null, read: { signal?: AbortSignal; pageSize?: number } = {}) {
  return ocrRequest<OcrResultBatch>("GET", `/api/ocr/v1/jobs/${id(jobId)}/result`, {
    signal: read.signal,
    query: { format: "json", page_size: String(read.pageSize ?? 20), page_token: pageToken ?? undefined },
  });
}

/**
 * `GET /jobs/{id}/pages/{page}/image`: the page as it was read (PNG or JPEG);
 * every box of the result is page-relative on this image. It is deleted with
 * the upload 1 hour after it (then `410 result_expired`); a page with no
 * image (spreadsheet cells, Office pages) answers `404 not_found`.
 */
export function ocrPageImageUrl(jobId: string, pageNo: number): string {
  return ocrUrl("GET", `/api/ocr/v1/jobs/${id(jobId)}/pages/${Math.max(1, Math.trunc(pageNo))}/image`);
}

/**
 * The file of one format, as bytes from this origin with the session.
 *
 * QF-2921: the browser never asks for a storage link (`download=url`). The
 * object store sits on the server's loopback, so a signed link pointed the
 * page at `127.0.0.1:9000` and every OCR download failed.
 */
export async function fetchOcrResultFile(jobId: string, format: string): Promise<Blob> {
  const response = await ocrResponse("GET", `/api/ocr/v1/jobs/${id(jobId)}/result`, { query: { format } });
  return response.blob();
}

/**
 * `PATCH …/documents/{index}/fields` with the bulk shape: many corrections,
 * across the job's documents, applied all or none. The path names the first
 * edit's document; every edit names its own.
 */
export function saveOcrFieldEdits(jobId: string, edits: OcrFieldEdit[], idempotencyKey: string) {
  return ocrRequest<OcrFieldEditsResult>("PATCH", `/api/ocr/v1/jobs/${id(jobId)}/documents/${edits[0]?.document ?? 0}/fields`, { json: { edits }, idempotencyKey });
}

/**
 * `PATCH …/documents/{n}/fields` with one column remap (every document of the
 * job): the values move as corrections, the values read are kept, and
 * `undo` puts both columns back. Applied all or none, like any bulk edit.
 */
export function remapOcrColumn(jobId: string, remap: OcrColumnRemap, idempotencyKey: string) {
  return ocrRequest<OcrFieldEditsResult>("PATCH", `/api/ocr/v1/jobs/${id(jobId)}/documents/${EVERY_DOCUMENT}/fields`, { json: { edits: [remap] }, idempotencyKey });
}

/** The path's document of a remap: any index will do, as a remap reaches every document. */
const EVERY_DOCUMENT = 0;

/** `GET /templates`: the caller's templates, newest first (at most 200). */
export function listOcrTemplates(read: { signal?: AbortSignal } = {}) {
  return ocrRequest<{ object: "list"; data: OcrTemplate[] }>("GET", "/api/ocr/v1/templates", read);
}

/** `GET /templates/{id}`: one template, polled while it is `building`. */
export function getOcrTemplate(templateId: string, read: { signal?: AbortSignal } = {}) {
  return ocrRequest<OcrTemplate>("GET", `/api/ocr/v1/templates/${id(templateId)}`, read);
}

/** `POST /templates?wait=false`: answers at once, `201` ready or `202` building (then poll it). */
export function createOcrTemplate(input: OcrTemplateInput, idempotencyKey: string) {
  return ocrRequest<OcrTemplate>("POST", "/api/ocr/v1/templates", { json: input, query: { wait: "false" }, idempotencyKey });
}

/** `PATCH /templates/{id}`: rename, or replace a failed template's content with questions or a schema. */
export function updateOcrTemplate(templateId: string, input: OcrTemplateUpdate, idempotencyKey: string) {
  return ocrRequest<OcrTemplate>("PATCH", `/api/ocr/v1/templates/${id(templateId)}`, { json: input, idempotencyKey });
}

/** `DELETE /templates/{id}`: jobs that used it keep their copy. */
export function deleteOcrTemplate(templateId: string, idempotencyKey: string) {
  return ocrRequest<OcrTemplate>("DELETE", `/api/ocr/v1/templates/${id(templateId)}`, { idempotencyKey });
}

export function listOcrKeys(read: { signal?: AbortSignal } = {}) {
  return ocrRequest<{ data: OcrApiKey[] }>("GET", "/api/ocr/v1/keys", read);
}

export function createOcrKey(input: { name: string; mode: "live" | "test"; scopes: string[] }, idempotencyKey: string) {
  return ocrRequest<OcrApiKey>("POST", "/api/ocr/v1/keys", { json: input, idempotencyKey });
}

export function revokeOcrKey(keyId: string, idempotencyKey: string) {
  return ocrRequest<OcrApiKey>("DELETE", `/api/ocr/v1/keys/${id(keyId)}`, { idempotencyKey });
}

export function listOcrWebhooks(read: { signal?: AbortSignal } = {}) {
  return ocrRequest<{ data: OcrWebhookEndpoint[] }>("GET", "/api/ocr/v1/webhooks", read);
}

export function createOcrWebhook(input: { url: string; events: string[] }, idempotencyKey: string) {
  return ocrRequest<OcrWebhookEndpoint>("POST", "/api/ocr/v1/webhooks", { json: input, idempotencyKey });
}

export function deleteOcrWebhook(endpointId: string, idempotencyKey: string) {
  return ocrRequest<OcrWebhookEndpoint>("DELETE", `/api/ocr/v1/webhooks/${id(endpointId)}`, { idempotencyKey });
}
