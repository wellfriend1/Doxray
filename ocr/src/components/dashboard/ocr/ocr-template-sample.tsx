"use client";

import Link from "next/link";
import { FlaskConical } from "lucide-react";

import { OcrConfidenceBadge } from "@/components/dashboard/ocr/ocr-review";
import { OCR_SAMPLE_PAGES, useOcrTemplateSample } from "@/components/dashboard/ocr/use-ocr-template-sample";
import { EmptyState } from "@/components/dashboard/primitives";
import { Alert } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button, buttonVariants } from "@/components/ui/button";
import { DocumentDropzone } from "@/components/ui/document-dropzone";
import { PendingAction } from "@/components/ui/pending-action";
import { ProcessingProgress, UploadProgress } from "@/components/ui/transfer-progress";
import { ocrProcessingStatus } from "@/components/dashboard/ocr/ocr-upload-result";
import { ResponsiveDataSurface } from "@/components/ui/responsive-data-surface";
import { OCR_BILLING_SENTENCE, OCR_CREDITS_HREF } from "@/lib/ocr/price";
import type { OcrExtractedDocument, OcrJob, OcrTemplate } from "@/lib/ocr/api";
import { ocrFieldLabel, ocrLineItems, ocrReviewFields } from "@/lib/ocr/document";
import { OCR_MAX_FILE_MB } from "@/lib/ocr/errors";
import { OCR_ACCEPT, OCR_UPLOAD_TYPES_TEXT, ocrSentence } from "@/lib/ocr/formats";

function pages(count: number) {
  return `${count.toLocaleString("en-US")} ${count === 1 ? "page" : "pages"}`;
}

function jobHref(job: OcrJob) {
  return `/dashboard/ocr/jobs/${encodeURIComponent(job.id)}`;
}

function SampleDocument({ document, index }: { document: OcrExtractedDocument; index: number }) {
  const fields = ocrReviewFields(document);
  const items = ocrLineItems(document);
  return (
    <section className="grid min-w-0 gap-2" aria-label={`Test document ${index + 1}: ${ocrFieldLabel(document.type)}`}>
      <h4 className="font-display text-[14px] font-bold text-[var(--text-primary)]">{ocrFieldLabel(document.type)} · {document.pages.length === 1 ? `page ${document.pages[0]}` : `pages ${document.pages.join(", ")}`}</h4>
      {fields.length ? (
        <ResponsiveDataSurface
          density="compact"
          columns={["Field", "Value", "Confidence"]}
          columnLayout={[{ width: 160 }, { width: 240, grow: true }, { width: 150 }]}
          rowLabels={fields.map((field) => field.name)}
          rows={fields.map((field) => [
            <span key="name" className="font-bold">{field.name}</span>,
            field.value ? <span key="value" className="break-words">{field.value}</span> : <span key="value" className="text-[var(--text-tertiary)]">Not found</span>,
            <OcrConfidenceBadge key="confidence" value={field.confidence} />,
          ])}
        />
      ) : (
        <EmptyState>No fields were found on the sample.</EmptyState>
      )}
      {items.rows.length ? (
        <p className="font-ui text-[13px] font-semibold text-[var(--text-secondary)]">
          {items.rows.length === 1 ? "1 line item" : `${items.rows.length} line items`} with {items.columns.map(ocrFieldLabel).join(", ")}. Open the job to see them.
        </p>
      ) : null}
    </section>
  );
}

/**
 * "Test on a sample" (architecture §14.1 item 6): the template run on the
 * first pages of a file through the ordinary job path. The charge is stated
 * before the test starts, because the test is a real job: like any upload it
 * is billed in plan credits (QF-3240). The extracted fields
 * are shown here, labelled as a test, with a link to the full job.
 */
export function OcrTemplateSample({ template }: { template: OcrTemplate }) {
  const sample = useOcrTemplateSample(template.id);
  const { state } = sample;
  return (
    <section className="grid min-w-0 gap-3 border-t-2 border-[var(--border-default)] pt-4" aria-labelledby="ocr-template-sample-title">
      <div className="grid min-w-0 gap-1">
        <h3 id="ocr-template-sample-title" className="flex items-center gap-2 font-display text-[15px] font-bold text-[var(--text-primary)]">
          <FlaskConical size={16} aria-hidden="true" /> Test on a sample
        </h3>
        <p id="ocr-template-sample-charge" className="font-ui text-[13px] font-semibold leading-5 text-[var(--text-secondary)]">
          The test runs this template on the first {pages(OCR_SAMPLE_PAGES)} of a file you choose, as a normal Extract job. <strong className="text-[var(--text-primary)]">It is charged like any upload. {OCR_BILLING_SENTENCE}</strong> Blank pages and pages that can&apos;t be read are not charged.
        </p>
      </div>
      <DocumentDropzone
        id={`ocr-template-sample-${template.id}`}
        name="sample"
        label="Sample document"
        description={`${ocrSentence(OCR_UPLOAD_TYPES_TEXT)}, up to ${OCR_MAX_FILE_MB} MB. Only its first ${pages(OCR_SAMPLE_PAGES)} are read.`}
        accept={OCR_ACCEPT}
        compact
        disabled={sample.busy}
        onFileSelect={sample.setFile}
      />
      <div className="flex flex-wrap items-center gap-2">
        <PendingAction pending={sample.busy} pendingLabel="Testing the template">
          <Button type="button" disabled={!sample.file || sample.busy} aria-describedby="ocr-template-sample-charge" onClick={() => void sample.run()}>
            {state.status === "uploading" ? "Uploading…" : state.status === "running" ? "Reading the sample…" : `Run the test · up to ${pages(OCR_SAMPLE_PAGES)}`}
          </Button>
        </PendingAction>
        {state.status === "done" || state.status === "failed" ? <Button type="button" variant="secondary" onClick={sample.reset}>Clear the result</Button> : null}
      </div>
      <p className="sr-only" role="status" aria-live="polite">
        {state.status === "running" ? "Reading the sample." : state.status === "done" ? "The test result is ready." : state.status === "failed" ? "The test did not finish." : ""}
      </p>
      {/* QF-5400: the sample's upload, then its pages read, in the shared displays. */}
      {state.status === "uploading" ? <UploadProgress loaded={state.sent} total={state.total} fileName={sample.file?.name ?? null} uploadKey={`${sample.file?.name ?? "sample"}:${state.total}`} onCancel={sample.reset} /> : null}
      {state.status === "running" ? <ProcessingProgress status={ocrProcessingStatus(state.job.status)} label="Reading the sample" fraction={state.job.pages.total ? state.job.pages.done / state.job.pages.total : null} detail={state.job.pages.total ? { completed: state.job.pages.done, total: state.job.pages.total, unit: "pages" } : null} startedAt={state.job.started_at} runKey={state.job.id} /> : null}
      {state.status === "running" ? (
        <Alert tone="info">
          Reading the sample{state.job.pages.total ? `: ${state.job.pages.done} of ${pages(state.job.pages.total)}` : ""}. You can leave this page; the job stays in <Link href={jobHref(state.job)} className="font-bold underline underline-offset-2">your jobs</Link>.
        </Alert>
      ) : null}
      {state.status === "failed" ? (
        <Alert tone="danger">
          {state.message}
          {state.code === "insufficient_credits" || state.code === "insufficient_pages" ? <> <Link href={OCR_CREDITS_HREF} className="font-bold underline underline-offset-2">See your credits</Link></> : null}
          {state.code === "consent_required" ? <> <Link href="/dashboard/ocr" className="font-bold underline underline-offset-2">Open the upload page</Link></> : null}
          {state.job ? <> <Link href={jobHref(state.job)} className="font-bold underline underline-offset-2">Open the job</Link></> : null}
        </Alert>
      ) : null}
      {state.status === "done" ? (
        <div className="grid min-w-0 gap-3 rounded-none border-2 border-[var(--border-default)] p-3">
          <div className="flex min-w-0 flex-wrap items-center justify-between gap-2">
            <span className="flex flex-wrap items-center gap-2">
              <Badge variant="info">Test result</Badge>
              <span className="font-ui text-[13px] font-semibold text-[var(--text-secondary)]">
                {pages(state.job.pages.charged)} charged{state.job.pages.free ? ` · ${pages(state.job.pages.free)} not charged` : ""}
              </span>
            </span>
            <Link href={jobHref(state.job)} className={buttonVariants({ size: "sm", variant: "secondary" })}>Open the full job to review it</Link>
          </div>
          {state.documents.length ? (
            state.documents.map((document, index) => <SampleDocument key={`${document.type}-${index}`} document={document} index={index} />)
          ) : (
            <EmptyState>The template found no document in the sample.</EmptyState>
          )}
        </div>
      ) : null}
    </section>
  );
}
