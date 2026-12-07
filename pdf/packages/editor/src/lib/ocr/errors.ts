/**
 * Plain-language messages for the OCR API's error codes (architecture §13.4)
 * and the per-page failure codes. The API's codes never name a model or a
 * provider, and neither do these messages.
 */
import { OcrRequestError } from "@/lib/ocr/api";
import { OCR_BILLING_SENTENCE } from "@/lib/ocr/price";
import { OCR_UPLOAD_TYPES_TEXT } from "@/lib/ocr/formats";
import { PageDataError } from "@/lib/page-data/client";

export const OCR_UNAVAILABLE_MESSAGE = "OCR is not available yet.";
/** QF-6400: OCR is switched off from Admin (`reason: "ocr_switched_off"`); nothing was started or charged. */
export const OCR_SWITCHED_OFF_MESSAGE = "OCR is switched off at the moment, so no job was started and nothing was charged. Please try again later.";
export const OCR_MAX_FILE_MB = 50;
export const OCR_MAX_JOB_PAGES = 2_000;

/** The codes a 404 can carry that are about a record, not about OCR being off. */
const RECORD_NOT_FOUND = new Set(["job_not_found", "not_found"]);

/**
 * While `WELLFRIEND_OCR_ENABLED` is off every OCR route answers the core's
 * unknown-route 404 (`NOT_FOUND`); an edge that does not route OCR yet answers
 * a plain 404. Either way OCR is not available.
 */
export function isOcrUnavailable(error: unknown): boolean {
  return error instanceof PageDataError && error.status === 404 && !RECORD_NOT_FOUND.has(error.code);
}

function retryText(seconds: number | null) {
  if (!seconds) return "Try again in a minute.";
  return seconds === 1 ? "Try again in 1 second." : `Try again in ${seconds} seconds.`;
}

/** The message for one API error code. `error` supplies the envelope extras when there is one. */
export function ocrCodeMessage(code: string, error?: OcrRequestError | null): string {
  if (code === "engine_unavailable" && error?.reason === "ocr_switched_off") return OCR_SWITCHED_OFF_MESSAGE;
  switch (code) {
    // QF-3240: OCR is billed in plan credits; there is no OCR page balance to top up.
    case "insufficient_credits":
    case "insufficient_pages":
      return `You don't have enough credits for this job. ${OCR_BILLING_SENTENCE}`;
    // OCR plans and page packs are withdrawn: whatever the older purchase codes were, the answer is the same.
    case "ocr_product_withdrawn":
    case "billing_not_configured":
    case "payment_provider_unavailable":
    case "plan_already_active":
      return OCR_BILLING_SENTENCE;
    case "account_restricted":
      return "New OCR jobs are paused on this account after a payment was reversed. Contact support to settle it.";
    case "file_encrypted":
      return "This file is password-protected, or the password is wrong. Enter the file's password and upload it again.";
    case "unsupported_file_type":
      return `This file type isn't supported. Upload ${OCR_UPLOAD_TYPES_TEXT}.`;
    case "file_corrupt":
      return "The file could not be read. It may be damaged or empty; export it again and retry.";
    case "file_too_large":
      return `The file is too large. Each upload can be up to ${OCR_MAX_FILE_MB} MB.`;
    case "too_many_pages":
      return `The file has too many pages. A job can have up to ${OCR_MAX_JOB_PAGES.toLocaleString("en-US")} pages; choose a page range to read part of it.`;
    case "image_too_large":
      return "An image in the file is too large to read. Reduce its resolution and upload it again.";
    case "archive_rejected":
      return "The ZIP file was rejected. Upload the documents inside it one by one.";
    case "content_refused":
      return "This content could not be processed.";
    case "rate_limited":
      return `Too many requests right now. ${retryText(error?.retryAfter ?? null)}`;
    case "engine_busy":
    case "engine_unavailable":
    case "engine_timeout":
      return "OCR is busy right now. Nothing was charged; try again in a minute.";
    case "engine_output_invalid":
    case "cost_limit_reached":
      return "This job could not be completed. Pages that were not read are not charged.";
    case "idempotency_conflict":
      return "This upload was already sent with different settings. Start a new upload.";
    case "job_not_found":
      return "This job does not exist, or it belongs to a different account.";
    case "not_found":
      return "This item no longer exists.";
    case "result_expired":
      return "These results were deleted. Results are kept for 1 hour, or 30 days when you choose to keep them.";
    case "result_not_ready":
      return error?.serverMessage?.startsWith("The corrected files") ? "Your corrections are being applied to the downloads. Try again in a few seconds." : "The results are not ready yet.";
    case "schema_invalid":
      return error?.serverMessage || "This template or schema can't be used. Check its field names and types.";
    case "invalid_api_key":
      return "Your session has ended. Sign in again to continue.";
    case "forbidden":
      return "Your account can't use OCR right now.";
    case "sign_up_required":
      // QF-3240: OCR is billed in plan credits, and a guest has none.
      return "OCR uses credits, which come with a free account. Sign up free to run it.";
    case "human_check_required":
      return "Complete the security check above Run OCR, then run it again. Nothing was uploaded.";
    case "AI_PROCESSING_NOT_ENABLED":
      return "OCR runs in AI mode. Accept the AI processing terms in the current Terms of Service and Privacy Policy, then start the job again.";
    case "consent_required":
      return "Accept the Wellfriend OCR processing agreement on the OCR upload page before starting a job. If it was updated, accept the new version.";
    case "invalid_request":
      return error?.serverMessage || "Some of the settings are not valid. Check them and try again.";
    case "internal_error":
    default:
      return "Something went wrong. Nothing was charged for pages that were not read; try again.";
  }
}

/** The message for any failure of an OCR call. */
export function ocrErrorMessage(error: unknown): string {
  if (isOcrUnavailable(error)) return OCR_UNAVAILABLE_MESSAGE;
  if (error instanceof OcrRequestError) return ocrCodeMessage(error.code, error);
  if (error instanceof PageDataError) return ocrCodeMessage(error.code);
  if (error instanceof DOMException && error.name === "AbortError") return "The request was cancelled.";
  return "We could not reach OCR. Check your connection and try again.";
}

/**
 * Per-page failure codes (`failed_pages[].code`): architecture §13.4's four public names. The engine's own codes
 * (`file_corrupt`, `engine_unavailable`, `engine_output_invalid`, `engine_timeout`, …) are mapped to these by the API;
 * they are still read here for results stored before that mapping. A failed page is never charged.
 */
export function ocrPageFailureMessage(code: string): string {
  switch (code) {
    case "content_refused":
      return "Wellfriend OCR could not process this page's content. It was not charged.";
    case "unreadable":
    case "file_corrupt":
    case "image_too_large":
      return "This page could not be opened. It may be damaged or too large; export it again and upload it. It was not charged.";
    case "engine_failed":
    case "engine_unavailable":
    case "engine_output_invalid":
    case "cost_limit_reached":
      return "Reading this page failed. It was not charged; upload it again to retry.";
    case "timeout":
    case "engine_timeout":
      return "Reading this page took too long. It was not charged; upload it again to retry.";
    default:
      return ocrCodeMessage(code);
  }
}

/**
 * Why a template described in plain English could not be built (its stored
 * `error`), in plain words. The `reason` is the schema rule that refused the
 * fields (written by Wellfriend's checks, never by a model).
 */
export function ocrTemplateBuildMessage(error: { code: string; reason?: string } | null | undefined): string {
  switch (error?.code) {
    case "content_refused":
      return "Wellfriend OCR could not process this description. Describe the fields in different words, or create the template from questions.";
    case "engine_busy":
      return "OCR was busy and could not build this template. Nothing was charged; delete it and create it again in a minute.";
    case "schema_invalid":
    case undefined: {
      const reason = error?.reason ? `: ${error.reason}` : "";
      return `The description could not be turned into fields${reason}. Name each value you need, separated by commas, and create the template again.`;
    }
    default:
      return ocrCodeMessage(error?.code ?? "");
  }
}

/** The message of a refused bulk correction, naming the change that was refused. */
export function ocrRefusedEditMessage(error: unknown): string {
  if (error instanceof OcrRequestError && error.code === "not_found" && error.document !== null) return "This document is no longer in the result.";
  return ocrErrorMessage(error);
}
