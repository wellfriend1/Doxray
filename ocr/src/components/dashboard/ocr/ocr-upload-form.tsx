"use client";

import Link from "next/link";

import type { OcrUploadController, OcrSource } from "@/components/dashboard/ocr/use-ocr-upload";
import { OCR_FEATURES, OCR_OPTION_LIMITS } from "@/components/dashboard/ocr/use-ocr-upload";
import { AdvancedDisclosure } from "@/components/dashboard/guided-integration";
import { OcrLanguagePicker } from "@/components/dashboard/ocr/ocr-language-picker";
import { Alert } from "@/components/ui/alert";
import { Checkbox } from "@/components/ui/checkbox";
import { DocumentDropzone } from "@/components/ui/document-dropzone";
import { FormField } from "@/components/ui/form-field";
import { Input } from "@/components/ui/input";
import { PremiumSelect } from "@/components/ui/premium-select";
import { Segmented } from "@/components/ui/segmented";
import { Textarea } from "@/components/ui/textarea";
import { OCR_MAX_FILE_MB, OCR_MAX_JOB_PAGES } from "@/lib/ocr/errors";
import { OCR_ACCEPT, OCR_MODES, OCR_OUTPUT_FORMATS, OCR_QUALITY_OPTIONS, OCR_UPLOAD_TYPES_TEXT, ocrSentence } from "@/lib/ocr/formats";
import type { OcrMode, OcrQuality, OcrTemplate } from "@/lib/ocr/api";
import { ocrTemplateFieldCount } from "@/lib/ocr/document";
import { OCR_CREDITS_HREF } from "@/lib/ocr/price";
import { ocrUploadLimitMb } from "@/lib/ocr/usage";
import { PLAN_UPGRADE_HREF, PLAN_UPGRADE_LABEL, planLimitSentence, planUpgradeHelps } from "@/lib/uploads/plan-limit-message";
import * as React from "react";

/** The id of the upload form; the workspace's Run OCR button submits it. */
export const OCR_UPLOAD_FORM_ID = "ocr-upload-form";
/** The id of the cost line above the Run OCR button, which describes the form. */
export const OCR_RUN_COST_ID = "ocr-run-cost";

const SOURCES: Array<{ value: OcrSource; label: string }> = [
  { value: "file", label: "Upload a file" },
  { value: "url", label: "From a link" },
];

// QF-2830: option copy at the dashboard's readable sizes (15px names, 13–14px help), not 12px.
const help = "font-ui text-[14px] font-medium leading-[1.5] text-[var(--text-secondary)]";
const optionRow = "flex min-w-0 cursor-pointer items-start gap-2 rounded-[var(--wf-control-radius)] py-1 pr-2 hover:bg-[var(--bg-hover)]";
const optionName = "font-ui text-[15px] font-bold leading-5 text-[var(--text-primary)]";
const optionHelp = "font-ui text-[13px] font-medium leading-5 text-[var(--text-secondary)]";

function templateSummary(template: OcrTemplate) {
  const count = ocrTemplateFieldCount(template);
  if (!template.schema) return `Your questions · ${count}`;
  return `${template.description ? "Described fields" : "Your fields"} · ${count}`;
}

/**
 * A refused job, in the result panel; a job refused for credits links to the account's credits (QF-3240), and a
 * guest's job that needs an account (`sign_up_required`) links to sign-up.
 */
export function OcrUploadFailure({ upload, signUpHref = null }: { upload: OcrUploadController; signUpHref?: string | null }) {
  if (!upload.failure) return null;
  return (
    <Alert tone="danger">
      {upload.failure.message}
      {upload.failure.code === "insufficient_credits" || upload.failure.code === "insufficient_pages" ? (
        <> <Link href={OCR_CREDITS_HREF} className="font-bold underline underline-offset-2">See your credits</Link></>
      ) : null}
      {(upload.failure.code === "sign_up_required" || upload.failure.code === "consent_required") && signUpHref ? (
        <> <Link href={signUpHref} className="font-bold underline underline-offset-2">Sign up free</Link></>
      ) : null}
    </Alert>
  );
}

/**
 * The document of an OCR job: a file (or a pasted screenshot, or a phone photo) or a link. The public OCR
 * page shows it as its first step; the dashboard form puts it first.
 */
export function OcrDocumentInput({ upload, maxBytes }: { upload: OcrUploadController; maxBytes: number | null }) {
  const maxMb = maxBytes ? ocrUploadLimitMb(maxBytes) : OCR_MAX_FILE_MB;
  // QF-7193: a file over the plan's limit is refused before anything is uploaded, with its size and the limit.
  const [sizeProblem, setSizeProblem] = React.useState<{ text: string; upgrade: boolean } | null>(null);
  const limitBytes = maxBytes ?? OCR_MAX_FILE_MB * 1024 * 1024;
  const chooseFile = (next: File | null) => {
    if (next && next.size > limitBytes) {
      setSizeProblem({ text: planLimitSentence(next.size, limitBytes, upload.guest ? null : undefined, next.name), upgrade: planUpgradeHelps(next.size, limitBytes) });
      upload.setFile(null);
      return;
    }
    setSizeProblem(null);
    upload.setFile(next);
  };
  return (
      <div className="grid min-w-0 gap-3">
        <div className="grid min-w-0 gap-1.5">
          <span className="wf-field-label">Document</span>
          <Segmented<OcrSource> semantics="radio" density="comfortable" ariaLabel="Document source" options={SOURCES} value={upload.source} onChange={upload.setSource} />
        </div>
        {upload.source === "file" ? (
          <DocumentDropzone
            id="ocr-file"
            name="file"
            label="File"
            description={`${ocrSentence(OCR_UPLOAD_TYPES_TEXT)}, up to ${maxMb} MB and ${OCR_MAX_JOB_PAGES.toLocaleString("en-US")} pages.`}
            accept={OCR_ACCEPT}
            required
            disabled={upload.pending}
            onFileSelect={chooseFile}
            invalid={Boolean(sizeProblem)}
            pasteImages
            capture="environment"
          />
        ) : null}
        {upload.source === "file" && sizeProblem ? (
          <Alert tone="warning" data-ui="ocr-file-too-large">
            {sizeProblem.text}
            {sizeProblem.upgrade ? <Link href={PLAN_UPGRADE_HREF} className="mt-1 block font-bold underline underline-offset-4">{PLAN_UPGRADE_LABEL}</Link> : null}
          </Alert>
        ) : null}
        {upload.source === "file" ? null : (
          <FormField id="ocr-url" label="Document link" helper={`An https:// link to the file. It is fetched once, up to ${maxMb} MB.`} error={upload.problems.url ?? undefined}>
            <Input value={upload.url} onChange={(event) => upload.setUrl(event.target.value)} inputMode="url" placeholder="https://" autoComplete="off" maxLength={OCR_OPTION_LIMITS.url} disabled={upload.pending} />
          </FormField>
        )}
      </div>
  );
}

/** Every job option after the document: mode, template, outputs, quality, pages, password, then More options. */
export function OcrJobOptions({ upload }: { upload: OcrUploadController }) {
  const mode = OCR_MODES.find((item) => item.value === upload.mode);
  const extract = upload.mode === "extract";
  const guest = upload.guest;
  return (
    <>
      <div className="grid min-w-0 gap-1.5">
        <span id="ocr-mode-label" className="wf-field-label">Mode</span>
        <Segmented<OcrMode>
          semantics="radio"
          density="comfortable"
          ariaLabel="Mode"
          ariaDescribedBy="ocr-mode-description"
          options={OCR_MODES.map((item) => ({ value: item.value, label: item.label }))}
          value={upload.mode}
          onChange={upload.setMode}
        />
        <p id="ocr-mode-description" className={help}>{mode?.description}</p>
      </div>

      {extract && !guest ? (
        <div className="grid min-w-0 gap-1.5">
          <PremiumSelect
            label="Template"
            value={upload.templateId}
            onChange={upload.setTemplateId}
            disabled={upload.pending || upload.templates === null}
            options={[
              { value: "", label: "Detect the document type", description: "Invoices, receipts, statements and other common documents with their usual fields." },
              ...(upload.templates ?? []).map((template) => ({
                value: template.id,
                label: template.name,
                description: templateSummary(template),
              })),
            ]}
          />
          <p className={help}>
            Only ready templates are listed. <Link href="/dashboard/ocr/templates" className="font-bold text-[var(--text-brand)] underline underline-offset-2">Create or manage templates</Link>
          </p>
        </div>
      ) : null}

      <fieldset className="grid min-w-0 gap-2">
        <legend className="wf-field-label mb-1.5">Output formats <span className="font-medium text-[var(--text-tertiary)]">· {upload.outputs.length} selected</span></legend>
        <div className="grid min-w-0 gap-1 sm:grid-cols-2">
          {OCR_OUTPUT_FORMATS.map((format) => (
            <label key={format.value} className={optionRow}>
              <Checkbox
                checked={upload.outputs.includes(format.value)}
                onCheckedChange={(checked) => upload.toggleOutput({ format: format.value, on: checked === true })}
                disabled={upload.pending}
                aria-describedby={`ocr-format-${format.value}`}
              />
              <span className="grid min-w-0 gap-0.5 pt-2">
                <span className={optionName}>{format.label}</span>
                <span id={`ocr-format-${format.value}`} className={optionHelp}>{format.description}</span>
              </span>
            </label>
          ))}
        </div>
        {upload.outputs.length === 0 ? <Alert tone="warning">Choose at least one format.</Alert> : null}
      </fieldset>

      <div className="grid min-w-0 gap-4 sm:grid-cols-2">
        <PremiumSelect
          label="Quality"
          value={upload.quality}
          onChange={(value) => upload.setQuality(value as OcrQuality)}
          options={OCR_QUALITY_OPTIONS.map((item) => ({ value: item.value, label: item.label, description: item.description }))}
          disabled={upload.pending}
        />
        <FormField
          id="ocr-pages"
          label="Pages (optional)"
          helper="For example 1-5,8,10- to read pages 1 to 5, 8, and 10 to the end. Leave empty to read every page."
          error={upload.pagesValid ? undefined : "Use page numbers and ranges separated by commas, such as 1-5,8."}
        >
          <Input value={upload.pages} onChange={(event) => upload.setPages(event.target.value)} inputMode="numeric" autoComplete="off" maxLength={256} disabled={upload.pending} aria-invalid={!upload.pagesValid || undefined} />
        </FormField>
      </div>

      <div className={guest ? "grid min-w-0 gap-4" : "grid min-w-0 gap-4 sm:grid-cols-2"}>
        <FormField id="ocr-password" label="PDF password (optional)" helper="Sent once with this upload to open the file. It is never stored or shown again.">
          <Input type="password" value={upload.password} onChange={(event) => upload.setPassword(event.target.value)} autoComplete="off" maxLength={256} disabled={upload.pending} />
        </FormField>
        {guest ? null : <label className="flex min-w-0 cursor-pointer items-start gap-2 self-end pb-1">
          <Checkbox checked={upload.saveHistory} onCheckedChange={(checked) => upload.setSaveHistory(checked === true)} disabled={upload.pending} aria-describedby="ocr-keep-help" />
          <span className="grid min-w-0 gap-0.5 pt-2">
            <span className={optionName}>Keep results for 30 days</span>
            <span id="ocr-keep-help" className={optionHelp}>Otherwise the results are deleted after 1 hour.</span>
          </span>
        </label>}
      </div>

      <AdvancedDisclosure title="More options" description={guest ? "Features, languages, questions, schema, layout, batch" : "Features, languages, questions, schema, layout, webhook, batch"}>
        <div className="grid min-w-0 gap-5">
          <fieldset className="grid min-w-0 gap-2">
            <legend className="wf-field-label mb-1.5">Features <span className="font-medium text-[var(--text-tertiary)]">· what to read</span></legend>
            <div className="grid min-w-0 gap-1 sm:grid-cols-2">
              {OCR_FEATURES.map((feature) => (
                <label key={feature.value} className={optionRow}>
                  <Checkbox
                    checked={upload.features.includes(feature.value)}
                    onCheckedChange={(checked) => upload.toggleFeature({ feature: feature.value, on: checked === true })}
                    disabled={upload.pending}
                    aria-describedby={`ocr-feature-${feature.value}`}
                  />
                  <span className="grid min-w-0 gap-0.5 pt-2">
                    <span className={optionName}>{feature.label}</span>
                    <span id={`ocr-feature-${feature.value}`} className={optionHelp}>{feature.description}</span>
                  </span>
                </label>
              ))}
            </div>
            {upload.features.length === 0 ? <Alert tone="warning">Choose at least one feature.</Alert> : null}
          </fieldset>

          <div className="grid min-w-0 gap-1.5">
            <OcrLanguagePicker id="ocr-languages" value={upload.languages} onChange={upload.setLanguages} max={OCR_OPTION_LIMITS.languages} disabled={upload.pending} />
            {upload.problems.languages ? <p role="alert" className="font-ui text-[14px] font-semibold text-[var(--text-danger)]">{upload.problems.languages}</p> : <p className="text-help text-[var(--text-tertiary)]">Leave it empty to detect the languages; up to {OCR_OPTION_LIMITS.languages}.</p>}
          </div>

          <FormField
            id="ocr-queries"
            label="Questions (optional)"
            helper={upload.usingTemplate ? "The chosen template's fields are used, so questions can't be added." : `One question per line, such as "What is the policy number?"; up to ${OCR_OPTION_LIMITS.queries}.`}
            error={upload.problems.queries ?? undefined}
          >
            <Textarea value={upload.queries} onChange={(event) => upload.setQueries(event.target.value)} rows={3} disabled={upload.pending || upload.usingTemplate} />
          </FormField>

          {extract ? (
            <>
              <FormField
                id="ocr-schema"
                label="Custom schema (optional, JSON)"
                helper={upload.usingTemplate ? "The chosen template's schema is used." : "The fields to extract, as a JSON schema object. Use a template, questions or a schema, not more than one."}
                error={upload.problems.schema ?? undefined}
              >
                <Textarea value={upload.schema} onChange={(event) => upload.setSchema(event.target.value)} rows={4} spellCheck={false} className="font-mono text-[12px]" disabled={upload.pending || upload.usingTemplate} />
              </FormField>
              <FormField
                id="ocr-shaping"
                label="Spreadsheet layout (optional, JSON)"
                helper="The columns and number style of the Excel and CSV files. Leave empty to use the template's layout or the default."
                error={upload.problems.shaping ?? undefined}
              >
                <Textarea value={upload.shaping} onChange={(event) => upload.setShaping(event.target.value)} rows={3} spellCheck={false} className="font-mono text-[12px]" disabled={upload.pending} />
              </FormField>
            </>
          ) : null}

          {guest ? null : <div className="grid min-w-0 gap-1.5">
            <PremiumSelect
              label="Webhook (optional)"
              value={upload.webhookUrl}
              onChange={upload.setWebhookUrl}
              disabled={upload.pending || upload.webhooks === null}
              options={[
                { value: "", label: "No webhook" },
                ...(upload.webhooks ?? []).map((endpoint) => ({ value: endpoint.url, label: endpoint.url, description: endpoint.events.join(", ") })),
              ]}
            />
            <p className={help}>
              Only registered endpoints can be told about a job. <Link href="/dashboard/ocr/webhooks" className="font-bold text-[var(--text-brand)] underline underline-offset-2">Manage webhooks</Link>
            </p>
          </div>}

          <label className="flex min-w-0 cursor-pointer items-start gap-2">
            <Checkbox checked={upload.batch} onCheckedChange={(checked) => upload.setBatch(checked === true)} disabled={upload.pending} aria-describedby="ocr-batch-help" />
            <span className="grid min-w-0 gap-0.5 pt-2">
              <span className={optionName}>Run as a batch job</span>
              <span id="ocr-batch-help" className={optionHelp}>The same page price; finished within 24 hours.</span>
            </span>
          </label>
        </div>
      </AdvancedDisclosure>
    </>
  );
}

/**
 * The upload form (architecture §14.1), with every option `POST /jobs` takes:
 * the document (a file, a pasted screenshot, a phone photo, or a link), mode
 * (and, for Extract, a saved template), outputs, quality, page range,
 * password and keeping results; then, under More options, the features,
 * language hints, questions, a custom schema, the spreadsheet layout, a
 * webhook and the batch path. The Run OCR button sits under the form in the
 * workspace and submits it by its id. A guest (`upload.guest`) gets every
 * option a guest job takes: no saved templates, no webhooks, and results are
 * kept for 1 hour.
 */
export function OcrUploadForm({ upload, maxBytes }: { upload: OcrUploadController; maxBytes: number | null }) {
  return (
    <form id={OCR_UPLOAD_FORM_ID} onSubmit={(event) => void upload.submit(event)} className="grid min-w-0 gap-6" aria-describedby={OCR_RUN_COST_ID}>
      <OcrDocumentInput upload={upload} maxBytes={maxBytes} />
      <OcrJobOptions upload={upload} />
    </form>
  );
}
