"use client";

import * as React from "react";
import Link from "next/link";
import { Hourglass, LayoutTemplate, Loader2, Plus } from "lucide-react";

import { OcrTemplateEdit } from "@/components/dashboard/ocr/ocr-template-edit";
import { OcrTemplateZones } from "@/components/dashboard/ocr/ocr-template-zones";
import { OcrTemplateShaping } from "@/components/dashboard/ocr/ocr-template-shaping";
import { OcrTemplateSample } from "@/components/dashboard/ocr/ocr-template-sample";
import { OcrReadFailure, OcrUnavailable } from "@/components/dashboard/ocr/ocr-states";
import { OCR_TEMPLATE_LIMITS, useOcrTemplates, type OcrTemplateKind, type OcrTemplatesController } from "@/components/dashboard/ocr/use-ocr-templates";
import { EmptyState, WorkPanel } from "@/components/dashboard/primitives";
import { SectionContentSkeleton, SectionPageSection } from "@/components/dashboard/section-page";
import { Alert } from "@/components/ui/alert";
import { AlertDialog, AlertDialogActionButton, AlertDialogCancelButton, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle, AlertDialogTrigger } from "@/components/ui/alert-dialog";
import { Badge } from "@/components/ui/badge";
import { Button, buttonVariants } from "@/components/ui/button";
import { FormField } from "@/components/ui/form-field";
import { Input } from "@/components/ui/input";
import { LocalDateTime } from "@/components/ui/local-date-time";
import { usePageData } from "@/components/ui/page-data";
import { PendingAction } from "@/components/ui/pending-action";
import { ResponsiveDataSurface } from "@/components/ui/responsive-data-surface";
import { Segmented } from "@/components/ui/segmented";
import { Textarea } from "@/components/ui/textarea";
import { listOcrTemplates, type OcrTemplate } from "@/lib/ocr/api";
import { ocrTemplateFieldCount, ocrTemplateFields } from "@/lib/ocr/document";
import { ocrShapingSummary } from "@/lib/ocr/shaping";
import { isOcrUnavailable, ocrTemplateBuildMessage } from "@/lib/ocr/errors";

async function templatesRead(signal: AbortSignal): Promise<{ templates: OcrTemplate[] } | { unavailable: true }> {
  try {
    return { templates: (await listOcrTemplates({ signal })).data };
  } catch (error) {
    if (isOcrUnavailable(error)) return { unavailable: true };
    throw error;
  }
}

const KINDS: Array<{ value: OcrTemplateKind; label: string }> = [
  { value: "describe", label: "Describe the fields" },
  { value: "questions", label: "Ask questions" },
];

/** The upload page with this template chosen (Extract). */
export function ocrTemplateUploadHref(templateId: string) {
  return `/dashboard/ocr?template=${encodeURIComponent(templateId)}`;
}

function kindText(template: OcrTemplate) {
  if (template.description) return "Described in plain English";
  return template.schema ? "Your fields" : "Your questions";
}

function countText(template: OcrTemplate) {
  if (template.status !== "ready") return "—";
  const count = ocrTemplateFieldCount(template);
  if (!template.schema) return count === 1 ? "1 question" : `${count} questions`;
  return count === 1 ? "1 field" : `${count} fields`;
}

function TemplateStatus({ template }: { template: OcrTemplate }) {
  if (template.status === "building") {
    return (
      <span className="inline-flex flex-wrap items-center gap-1.5">
        <Badge variant="info"><Loader2 size={12} className="mr-1 inline animate-spin motion-reduce:animate-none" aria-hidden="true" />Building</Badge>
      </span>
    );
  }
  if (template.status === "failed") {
    return (
      <span className="grid min-w-0 gap-1">
        <span><Badge variant="danger">Failed</Badge></span>
        <span className="font-ui text-[12px] font-semibold leading-4 text-[var(--text-secondary)]">{ocrTemplateBuildMessage(template.error)}</span>
      </span>
    );
  }
  return <Badge variant="success">Ready</Badge>;
}

/**
 * QF-3422: the template is drawn on a sample page (the fields' boxes); the
 * plain-English description and the questions are the text alternative, in
 * Precise settings with their own create button.
 */
function CreateTemplate({ control }: { control: OcrTemplatesController }) {
  const atLimit = control.templates.length >= OCR_TEMPLATE_LIMITS.templates;
  const pending = control.pending === "create";
  return (
    <WorkPanel title="Create a template" description="Open one document like the ones you will upload, then draw a box around each value you want and name it. Choose the template when you upload in Extract mode.">
      <form onSubmit={(event) => void control.createFromZones(event)} className="grid min-w-0 gap-4" aria-label="Create a template">
        <FormField id="ocr-template-name" label="Name" helper="How the template appears in the upload form, such as “Supplier invoices”.">
          <Input value={control.name} onChange={(event) => control.setName(event.target.value)} maxLength={OCR_TEMPLATE_LIMITS.name} autoComplete="off" disabled={pending} />
        </FormField>
        <OcrTemplateZones fields={control.zoneFields} onFields={control.setZoneFields} disabled={pending} preciseExtra={<TextTemplate control={control} />} />
        {atLimit ? <Alert tone="warning">You have {OCR_TEMPLATE_LIMITS.templates} templates, the most an account can keep. Delete one to create another.</Alert> : null}
        {control.formError ? <Alert tone="danger">{control.formError}</Alert> : null}
        <div className="flex min-w-0 flex-wrap items-center gap-3">
          <PendingAction pending={pending} pendingLabel="Creating the template">
            <Button type="submit" disabled={!control.canCreateFromZones}><Plus size={15} aria-hidden="true" /> {pending ? "Creating…" : "Create template"}</Button>
          </PendingAction>
          {!control.nameValid ? <span className="font-ui text-[12px] font-semibold text-[var(--text-secondary)]">Name the template.</span> : control.zonesProblem ? <span className="font-ui text-[12px] font-semibold text-[var(--text-secondary)]" data-ui="ocr-zones-problem">{control.zonesProblem}</span> : null}
        </div>
      </form>
    </WorkPanel>
  );
}

/** The template written as text instead (Precise settings): described in plain English, or as questions. */
function TextTemplate({ control }: { control: OcrTemplatesController }) {
  const describe = control.kind === "describe";
  const descriptionLength = control.description.trim().length;
  const longQuestion = control.questions.find((question) => question.length > OCR_TEMPLATE_LIMITS.query);
  return (
      <div className="grid min-w-0 gap-4 border-t border-[var(--border-default)] pt-3" data-ui="ocr-template-text">
        <p className="font-ui text-[13px] font-bold text-[var(--text-primary)]">Or write the template as text</p>
        <div className="grid min-w-0 gap-1.5">
          <span className="wf-field-label">How</span>
          <Segmented<OcrTemplateKind>
            semantics="radio"
            ariaLabel="How to create the template"
            ariaDescribedBy="ocr-template-kind-help"
            options={KINDS}
            value={control.kind}
            onChange={control.setKind}
          />
          <p id="ocr-template-kind-help" className="font-ui text-[12px] font-semibold text-[var(--text-secondary)]">
            {describe
              ? "Wellfriend OCR turns your description into a list of fields, each with a type. It takes a few seconds."
              : "Each question is answered from the document, with the page it came from."}
          </p>
        </div>
        {describe ? (
          <FormField
            id="ocr-template-description"
            label="What do you want from each document?"
            helper={`For example: vendor, invoice date, GST number, each item with its HSN code and amount, grand total. ${descriptionLength.toLocaleString("en-US")} of ${OCR_TEMPLATE_LIMITS.description.toLocaleString("en-US")} characters.`}
            error={descriptionLength > OCR_TEMPLATE_LIMITS.description ? `Keep the description under ${OCR_TEMPLATE_LIMITS.description.toLocaleString("en-US")} characters.` : undefined}
          >
            <Textarea size="lg" value={control.description} onChange={(event) => control.setDescription(event.target.value)} maxLength={OCR_TEMPLATE_LIMITS.description + 200} disabled={control.pending === "create"} />
          </FormField>
        ) : (
          <FormField
            id="ocr-template-questions"
            label="Questions"
            helper={`One question per line, up to ${OCR_TEMPLATE_LIMITS.queries}, such as “Who signed the contract?”. ${control.questions.length} of ${OCR_TEMPLATE_LIMITS.queries}.`}
            error={control.questions.length > OCR_TEMPLATE_LIMITS.queries
              ? `Use at most ${OCR_TEMPLATE_LIMITS.queries} questions.`
              : longQuestion ? `Keep each question under ${OCR_TEMPLATE_LIMITS.query} characters.` : undefined}
          >
            <Textarea size="lg" value={control.questionsText} onChange={(event) => control.setQuestions(event.target.value)} disabled={control.pending === "create"} />
          </FormField>
        )}
        <div>
          <Button type="button" variant="secondary" disabled={!control.canCreate} onClick={() => void control.create()}>{control.pending === "create" ? "Creating…" : "Create from text"}</Button>
        </div>
      </div>
  );
}

function DeleteTemplate({ template, control }: { template: OcrTemplate; control: OcrTemplatesController }) {
  return (
    <AlertDialog>
      <AlertDialogTrigger asChild>
        <Button type="button" size="sm" variant="secondary" disabled={control.pending !== null}>Delete</Button>
      </AlertDialogTrigger>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>Delete “{template.name}”?</AlertDialogTitle>
          <AlertDialogDescription>It is no longer offered in the upload form. Jobs that already used it keep their results. This can&apos;t be undone.</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancelButton>Keep template</AlertDialogCancelButton>
          <PendingAction pending={control.pending === template.id} pendingLabel="Deleting the template">
            <AlertDialogActionButton onClick={() => void control.remove(template.id)}>Delete template</AlertDialogActionButton>
          </PendingAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}

/**
 * The template being viewed: its fields (or questions), its build progress or
 * why it failed; Edit renames it (and replaces a failed build), Download
 * layout sets a ready one's output shaping, and a ready one can be tested on
 * a sample.
 */
function TemplateDetail({ template, control }: { template: OcrTemplate; control: OcrTemplatesController }) {
  const [mode, setMode] = React.useState<"view" | "edit" | "layout">("view");
  const fields = template.status === "ready" && template.schema ? ocrTemplateFields(template.schema) : [];
  const rows = fields.flatMap((field) => (field.columns.length
    ? field.columns.map((column) => ({ ...column, label: `${field.label} · ${column.label}`, key: `${field.key}[].${column.key}` }))
    : [field]));
  return (
    <WorkPanel
      title={template.name}
      eyebrow={kindText(template)}
      action={(
        <span className="flex flex-wrap gap-2">
          {template.status === "ready" ? <Link href={ocrTemplateUploadHref(template.id)} className={buttonVariants({ size: "sm" })}>Use for an upload</Link> : null}
          {mode === "view" && template.status === "ready" ? <Button type="button" size="sm" variant="secondary" aria-label={`Download layout of ${template.name}`} onClick={() => setMode("layout")}>Download layout</Button> : null}
          {mode === "view" ? <Button type="button" size="sm" variant="secondary" aria-label={`Edit ${template.name}`} onClick={() => setMode("edit")}>Edit</Button> : null}
          <Button type="button" size="sm" variant="ghost" onClick={() => control.select(null)}>Close</Button>
        </span>
      )}
    >
      {mode === "edit" ? (
        <OcrTemplateEdit template={template} control={control} onDone={() => setMode("view")} />
      ) : mode === "layout" ? (
        <OcrTemplateShaping template={template} control={control} onDone={() => setMode("view")} />
      ) : (
        <div className="grid min-w-0 gap-4">
          {template.description ? (
            <div className="grid min-w-0 gap-1">
              <p className="wf-field-label">You asked for</p>
              <blockquote className="whitespace-pre-wrap break-words border-l-2 border-[var(--border-default)] pl-3 font-ui text-[13px] font-semibold leading-5 text-[var(--text-secondary)]">{template.description}</blockquote>
            </div>
          ) : null}
          {template.status === "building" ? (
            <Alert tone="info" icon={Hourglass}>
              Wellfriend OCR is turning your description into fields. This page checks again every few seconds; you can leave it and come back.
            </Alert>
          ) : template.status === "failed" ? (
            <Alert tone="danger">{ocrTemplateBuildMessage(template.error)} You can also select Edit and give it questions or a schema instead.</Alert>
          ) : template.schema ? (
            rows.length ? (
              <ResponsiveDataSurface
                density="compact"
                columns={["Field", "Type", "What it holds"]}
                rowLabels={rows.map((row) => row.label)}
                rows={rows.map((row) => [
                  <span key="field" className="grid min-w-0 gap-0.5"><span className="font-bold">{row.label}</span><code className="break-all font-mono text-[11px] text-[var(--text-secondary)]">{row.key}</code></span>,
                  <span key="type">{row.type}</span>,
                  row.description ? <span key="description" className="break-words">{row.description}</span> : <span key="description" className="text-[var(--text-tertiary)]">—</span>,
                ])}
              />
            ) : (
              <EmptyState>This template&apos;s schema lists no fields this page can show.</EmptyState>
            )
          ) : (
            <ol className="grid min-w-0 list-decimal gap-1 pl-5 font-ui text-[13px] font-semibold leading-5 text-[var(--text-primary)]">
              {template.queries.map((query) => <li key={query} className="break-words">{query}</li>)}
            </ol>
          )}
          {template.status === "ready" ? (
            <p className="font-ui text-[12px] font-semibold text-[var(--text-secondary)]">
              {template.shaping ? `Download layout: ${ocrShapingSummary(template.shaping)}.` : "Download layout: every field, in the order found. Select Download layout to choose the columns."}
            </p>
          ) : null}
          <p className="font-ui text-[12px] font-semibold text-[var(--text-secondary)]">Created <LocalDateTime value={template.created_at} /></p>
          {template.status === "ready" ? <OcrTemplateSample template={template} /> : null}
        </div>
      )}
    </WorkPanel>
  );
}

function Templates({ initial }: { initial: OcrTemplate[] }) {
  const control = useOcrTemplates(initial);
  const detail = React.useRef<HTMLDivElement>(null);
  const view = (templateId: string) => {
    control.select(templateId);
    window.requestAnimationFrame(() => detail.current?.focus());
  };
  return (
    <>
      <p className="sr-only" role="status" aria-live="polite">{control.announcement}</p>
      <CreateTemplate control={control} />
      {control.selected ? (
        <div ref={detail} id="ocr-template-detail" tabIndex={-1} className="min-w-0 rounded-[var(--wf-control-radius)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-brand)]">
          <TemplateDetail key={control.selected.id} template={control.selected} control={control} />
        </div>
      ) : null}
      {control.error ? <Alert tone="danger">{control.error}</Alert> : null}
      <WorkPanel title="Your templates" eyebrow={`${control.templates.length} of ${OCR_TEMPLATE_LIMITS.templates}`}>
        {control.templates.length ? (
          <ResponsiveDataSurface
            columns={["Name", "Asks for", "Status", "Created", "Action"]}
            rowLabels={control.templates.map((template) => template.name)}
            rows={control.templates.map((template) => [
              <span key="name" className="grid min-w-0 gap-0.5">
                <span className="break-words font-bold">{template.name}</span>
                <span className="font-ui text-[12px] font-semibold text-[var(--text-secondary)]">{kindText(template)}</span>
              </span>,
              <span key="count">{countText(template)}</span>,
              <TemplateStatus key="status" template={template} />,
              <LocalDateTime key="created" value={template.created_at} />,
              <span key="action" className="flex flex-wrap gap-1.5">
                <Button type="button" size="sm" variant="secondary" aria-controls="ocr-template-detail" aria-label={`View ${template.name}`} onClick={() => view(template.id)}>View</Button>
                <DeleteTemplate template={template} control={control} />
              </span>,
            ])}
          />
        ) : (
          <EmptyState icon={LayoutTemplate}>No templates yet. A template names the values Extract takes from a document, such as each invoice&apos;s vendor, date and total, so every upload returns the same columns.</EmptyState>
        )}
      </WorkPanel>
    </>
  );
}

/** `/dashboard/ocr/templates`: saved Extract templates, described in plain English or as questions. */
export function OcrTemplatesView({ refreshKey }: { refreshKey: string }) {
  const result = usePageData(templatesRead, "ocr-templates", refreshKey);
  return (
    <SectionPageSection title="Templates" description="Save the fields you need from a kind of document. Describe them in plain English or as questions, then pick the template when you upload in Extract mode.">
      {result.status === "loading" ? (
        <SectionContentSkeleton heading={false} metrics={0} rows={4} label="Loading your templates" />
      ) : result.status === "error" ? (
        <OcrReadFailure error={result.error} retry={result.retry} what="your OCR templates" />
      ) : "unavailable" in result.data ? (
        <OcrUnavailable />
      ) : (
        <Templates initial={result.data.templates} />
      )}
    </SectionPageSection>
  );
}
