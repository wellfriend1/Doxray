/**
 * QF-8630: what a failed read of a document version's file tells the person.
 * The content routes answer `410 GONE` when the version still exists but its
 * stored file no longer does; every other failure keeps the caller's own
 * retry message.
 */
export const DOCUMENT_FILE_GONE_MESSAGE = "The file for this version is no longer stored, so it can't be opened.";

export function documentContentErrorMessage(status: number, fallback: string): string {
  return status === 410 ? DOCUMENT_FILE_GONE_MESSAGE : fallback;
}
