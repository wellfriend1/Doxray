/**
 * The account-deletion screen's warning about Wellfriend OCR (docs/ocr/architecture.md §15.5): deleting the account
 * deletes every OCR file, result, key and webhook. OCR is billed in plan credits (QF-3240); the page ledger and
 * purchase records of earlier OCR pages are kept under a pseudonym (`wf_ocr::erasure`).
 *
 * OWNER WORDING PLACEHOLDER: the owner replaces `OCR_DELETION_FORFEIT_WARNING` with the approved customer copy and
 * removes the `[OWNER WORDING NEEDED]` marker. Until then the warning is never shown (`ocrDeletionForfeitWarning`
 * answers `null`), so placeholder text cannot reach a customer; `scripts/ocr-pages-contract-tests.mjs` reports it.
 */
export const OCR_OWNER_WORDING_MARKER = "[OWNER WORDING NEEDED]";

export const OCR_DELETION_FORFEIT_WARNING = `${OCR_OWNER_WORDING_MARKER} Deleting your account also deletes your Wellfriend OCR files, results, API keys and webhooks.`;

/** The approved warning, or `null` while it is still the owner-wording placeholder. */
export function ocrDeletionForfeitWarning(text: string = OCR_DELETION_FORFEIT_WARNING): string | null {
  return text.includes(OCR_OWNER_WORDING_MARKER) ? null : text;
}
