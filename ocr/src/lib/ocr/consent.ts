/**
 * The Wellfriend OCR AI-processing agreement in the browser (docs/ocr/architecture.md §14.4). The agreement's
 * version, text and acceptance line have one source, `wf_ocr::consent` in the Rust OCR crate
 * (`AGREEMENT_VERSION`, `AGREEMENT_TEXT`, `ACCEPT_LABEL`); the browser shows exactly what `GET /consent` answers
 * and writes none of the wording itself.
 *
 * OWNER WORDING PLACEHOLDER: until the owner replaces the three constants, the API answers `active: false` and
 * browser jobs are not gated. `ocrConsentNeeded` also refuses any text that still carries the
 * `[OWNER WORDING NEEDED]` marker, so the placeholder can never reach a customer;
 * `scripts/ocr-pages-contract-tests.mjs` reports it.
 */
import type { OcrConsent } from "@/lib/ocr/api";

import { OCR_OWNER_WORDING_MARKER } from "./deletion.ts";

/** An agreement in force, with every field present. */
export type OcrAgreement = OcrConsent & { agreement_version: string; text: string; accept_label: string; text_sha256: string };

/** The agreement to show before an upload, or `null` when there is none to accept (no gate, placeholder, or accepted). */
export function ocrConsentNeeded(consent: OcrConsent | null | undefined): OcrAgreement | null {
  if (!consent || !consent.active || consent.accepted) return null;
  const { agreement_version: version, text, accept_label: label, text_sha256: sha256 } = consent;
  if (!version || !text?.trim() || !label?.trim() || !sha256) return null;
  if ([version, text, label].some((part) => part.includes(OCR_OWNER_WORDING_MARKER))) return null;
  return { ...consent, agreement_version: version, text, accept_label: label, text_sha256: sha256 };
}

/** The agreement's paragraphs (separated by a blank line in the owner's text). */
export function ocrConsentParagraphs(text: string): string[] {
  return text
    .split(/\r?\n\s*\r?\n/)
    .map((paragraph) => paragraph.trim())
    .filter(Boolean);
}
