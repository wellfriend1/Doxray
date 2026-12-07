"use client";

import Link from "next/link";
import { ScanText, ShieldCheck } from "lucide-react";

import { EmptyState, WorkPanel } from "@/components/dashboard/primitives";
import { PageDataFailure } from "@/components/ui/page-data";
import { Alert } from "@/components/ui/alert";
import { OcrRequestError } from "@/lib/ocr/api";
import { OCR_UNAVAILABLE_MESSAGE, isOcrUnavailable, ocrErrorMessage } from "@/lib/ocr/errors";

/** The state of every OCR page while the OCR API is switched off. */
export function OcrUnavailable() {
  return (
    <EmptyState icon={ScanText} title={OCR_UNAVAILABLE_MESSAGE}>
      Wellfriend OCR is being prepared. This page will work as soon as it is switched on for your account; nothing has been uploaded or charged.
    </EmptyState>
  );
}

/** A failed OCR page read: the unavailable state when OCR is off, the shared retryable failure otherwise. */
export function OcrReadFailure({ error, retry, what }: { error: unknown; retry?: () => void; what: string }) {
  if (isOcrUnavailable(error)) return <OcrUnavailable />;
  // A record the API answers for (unknown job, deleted results) has its own plain message.
  if (error instanceof OcrRequestError && (error.status === 404 || error.status === 410)) return <Alert tone="warning">{ocrErrorMessage(error)}</Alert>;
  return <PageDataFailure error={error} retry={retry} what={what} />;
}

const link = "font-bold text-[var(--text-brand)] underline underline-offset-2";

/**
 * What happens to an uploaded document (architecture §14.4). AI processing is
 * part of the Terms of Service and the Privacy Policy accepted at sign-up or
 * at the legal gate (QF-2149), and the OCR API records no separate agreement,
 * so this is a notice with links to both policies, not a second prompt.
 * A guest (the public `/tools/ocr` page) has accepted neither, so the line
 * that says they did is not shown to them; the wording for guests is the
 * owner's to add.
 */
/** How OCR handles a document, before the upload: the provider, retention and review. The AI processing rules stay visible. */
export function OcrProcessingPoints({ guest = false }: { guest?: boolean }) {
  return (
    <ul className="grid min-w-0 list-disc gap-1.5 pl-4 font-ui text-[13px] font-semibold leading-5 text-[var(--text-secondary)]">
      <li>Wellfriend OCR sends the page images of the files you upload to a third-party AI processing provider acting as Wellfriend&apos;s sub-processor. It processes them only to produce your result, and copies sent to it are deleted after processing.</li>
      <li>Your uploaded file is deleted after 1 hour. Results are deleted after 1 hour, or after 30 days when you choose to keep them. You can delete a job&apos;s files and results at any time from the job page.</li>
      <li>Results are proposals: review extracted values before you rely on them.</li>
      {guest ? null : <li>
        This processing is part of the <Link href="/terms#ai-features" className={link}>Terms of Service</Link> and the{" "}
        <Link href="/privacy#ai-processing" className={link}>Privacy Policy</Link> you accepted. Don&apos;t upload a document you may not process this way.
      </li>}
    </ul>
  );
}

export function OcrProcessingNotice({ guest = false }: { guest?: boolean }) {
  return (
    <WorkPanel title="How your documents are handled" eyebrow="Before you upload">
      <div className="flex min-w-0 items-start gap-3">
        <ShieldCheck size={18} className="mt-0.5 shrink-0 text-[var(--text-brand)]" aria-hidden="true" />
        <OcrProcessingPoints guest={guest} />
      </div>
    </WorkPanel>
  );
}
