"use client";

import * as React from "react";
import { Coins, FileStack, Receipt, Upload } from "lucide-react";

import { OcrConsentPanel } from "@/components/dashboard/ocr/ocr-consent-panel";
import { OcrRecentJobs } from "@/components/dashboard/ocr/ocr-recent-jobs";
import { OcrProcessingNotice, OcrReadFailure, OcrUnavailable } from "@/components/dashboard/ocr/ocr-states";
import { OCR_RUN_COST_ID, OCR_UPLOAD_FORM_ID, OcrUploadForm } from "@/components/dashboard/ocr/ocr-upload-form";
import { OcrUploadResult } from "@/components/dashboard/ocr/ocr-upload-result";
import { useOcrUpload } from "@/components/dashboard/ocr/use-ocr-upload";
import { StudioRunAction, StudioWorkspaceLayout } from "@/components/studio/studio-workspace-layout";
import { SummaryMetric, SummaryStrip } from "@/components/dashboard/primitives";
import { SectionContentSkeleton, SectionPageSection } from "@/components/dashboard/section-page";
import { usePageData } from "@/components/ui/page-data";
import { getOcrConsent, getOcrUsage, type OcrConsent, type OcrUsage } from "@/lib/ocr/api";
import { OCR_BILLING_SENTENCE, OCR_CREDIT_PRICE, OCR_JOB_PRICE } from "@/lib/ocr/price";
import { ocrConsentNeeded } from "@/lib/ocr/consent";
import { isOcrUnavailable, OCR_MAX_FILE_MB } from "@/lib/ocr/errors";
import { studioFormatBytes } from "@/lib/studio/workspace";

async function uploadRead(signal: AbortSignal): Promise<{ usage: OcrUsage; consent: OcrConsent } | { unavailable: true }> {
  try {
    const [usage, consent] = await Promise.all([getOcrUsage({ signal }), getOcrConsent({ signal })]);
    return { usage, consent };
  } catch (error) {
    if (isOcrUnavailable(error)) return { unavailable: true };
    throw error;
  }
}

/**
 * What a run costs (QF-3240): OCR is billed in credits from the plan, like every tool, so the meter states the
 * price, this month's pages and the upload cap; there is no OCR page balance or free OCR run to show.
 */
function OcrAllowance({ usage }: { usage: OcrUsage }) {
  return (
    <SummaryStrip cols={3}>
      <SummaryMetric icon={Coins} label="Billed in" value="Plan credits" hint={OCR_CREDIT_PRICE} tone="brand" />
      <SummaryMetric icon={FileStack} label="Pages read this month" value={usage.pages_used_this_month.toLocaleString("en-US")} />
      <SummaryMetric icon={Upload} label="OCR file limit" value={studioFormatBytes(usage.upload?.maxBytes ?? OCR_MAX_FILE_MB * 1024 * 1024)} hint="OCR reads files up to this size on every plan" />
    </SummaryStrip>
  );
}

/**
 * A guest on the public `/tools/ocr` page: the upload cap, where they sign up, and the catalogue's rules. OCR is
 * billed in credits, which come with a free account, so a guest's run asks them to sign up.
 */
export type OcrGuestWorkspace = {
  maxBytes: number;
  signUpHref: string;
};

/** A guest's meter: the price and the upload cap. */
function OcrGuestAllowance({ guest }: { guest: OcrGuestWorkspace }) {
  return (
    <SummaryStrip cols={3}>
      <SummaryMetric icon={Coins} label="Billed in" value="Plan credits" hint="Credits come with a free account" tone="brand" />
      <SummaryMetric icon={Receipt} label="Price per job" value={OCR_JOB_PRICE.value} hint={OCR_JOB_PRICE.hint} />
      <SummaryMetric icon={Upload} label="OCR file limit" value={studioFormatBytes(guest.maxBytes)} hint="OCR reads files up to this size on every plan" />
    </SummaryStrip>
  );
}

/**
 * The OCR workspace: the allowance meter and the shared two-column layout with
 * every job option, for `/dashboard/ocr` and the public `/tools/ocr` page.
 * Signed in, `usage` and `consent` are the account's; for a guest they are
 * `null` and `guest` carries the upload cap and the sign-up page. The recent
 * jobs list is a signed-in dashboard section (`recentJobs`).
 */
export function OcrUploadWorkspace({ usage, consent: initialConsent, templateId, guest = null, recentJobs = true }: { usage: OcrUsage | null; consent: OcrConsent | null; templateId: string | null; guest?: OcrGuestWorkspace | null; recentJobs?: boolean }) {
  const upload = useOcrUpload(templateId, guest !== null);
  // The AI-processing agreement (§14.4): shown before the form only while one is in force and not yet accepted.
  const [consent, setConsent] = React.useState(initialConsent);
  const agreement = ocrConsentNeeded(consent);
  const reloadConsent = React.useCallback(() => {
    getOcrConsent().then(setConsent).catch(() => undefined);
  }, []);
  // A job refused because the agreement changed since this page loaded: read the current one.
  const refusedForConsent = upload.failure?.code === "consent_required" && guest === null;
  React.useEffect(() => {
    if (refusedForConsent) reloadConsent();
  }, [refusedForConsent, reloadConsent]);

  // QF-3240: every OCR run is billed in plan credits; a guest has none, so their run asks them to sign up.
  const free: boolean | null = false;
  const signUpHref: string | null = guest ? guest.signUpHref : null;
  const note = guest ? "OCR uses credits, which come with a free account. Sign up free to run it." : `${OCR_BILLING_SENTENCE} Blank and failed pages are never charged.`;
  return (
    <>
      {guest ? <OcrGuestAllowance guest={guest} /> : usage ? <OcrAllowance usage={usage} /> : null}
      <StudioWorkspaceLayout
        inputTitle="Document and options"
        input={agreement ? (
          <OcrConsentPanel agreement={agreement} onAccepted={setConsent} onChanged={reloadConsent} />
        ) : (
          <OcrUploadForm upload={upload} maxBytes={guest?.maxBytes ?? usage?.upload?.maxBytes ?? null} />
        )}
        action={
          <>
            {signUpHref ? null : upload.humanCheck}
            <StudioRunAction
              label="Run OCR"
              form={agreement ? undefined : OCR_UPLOAD_FORM_ID}
              signUpHref={agreement ? null : signUpHref}
              noteId={OCR_RUN_COST_ID}
              note={agreement ? "Accept the agreement above to run OCR." : note}
              free={agreement ? null : free}
              pending={upload.pending}
              pendingLabel="Uploading the document"
              disabled={Boolean(agreement) || !upload.ready}
            />
          </>
        }
        result={<OcrUploadResult upload={upload} signUpHref={guest?.signUpHref ?? null} />}
      />
      <OcrProcessingNotice guest={guest !== null} />
      {recentJobs ? <OcrRecentJobs /> : null}
    </>
  );
}

/** `/dashboard/ocr`: upload a document, choose what to get back, and follow the job beside the form. */
export function OcrUploadView({ refreshKey, templateId = null }: { refreshKey: string; templateId?: string | null }) {
  const result = usePageData(uploadRead, "ocr-upload", refreshKey);
  return (
    <SectionPageSection title="Upload" description="Drop a file, pick Read or Extract, and download the formats you need.">
      {result.status === "loading" ? (
        <SectionContentSkeleton heading={false} metrics={3} rows={4} label="Loading OCR" />
      ) : result.status === "error" ? (
        <OcrReadFailure error={result.error} retry={result.retry} what="OCR" />
      ) : "unavailable" in result.data ? (
        <OcrUnavailable />
      ) : (
        <OcrUploadWorkspace usage={result.data.usage} consent={result.data.consent} templateId={templateId} />
      )}
    </SectionPageSection>
  );
}
