"use client";

import * as React from "react";

import { OcrTemplateZones, ocrZoneFieldsFromSchema, ocrZonesProblem, ocrZonesSchema, type OcrZoneField } from "@/components/dashboard/ocr/ocr-template-zones";
import { OCR_TEMPLATE_LIMITS, ocrTemplateQuestions, type OcrTemplatesController } from "@/components/dashboard/ocr/use-ocr-templates";
import { Alert } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { FormField } from "@/components/ui/form-field";
import { Input } from "@/components/ui/input";
import { PendingAction } from "@/components/ui/pending-action";
import { Segmented } from "@/components/ui/segmented";
import { Textarea } from "@/components/ui/textarea";
import type { OcrTemplate, OcrTemplateUpdate } from "@/lib/ocr/api";

/** What replaces a failed template's build: questions, or a schema written as JSON. */
export type OcrTemplateReplacement = "questions" | "schema";

const REPLACEMENTS: Array<{ value: OcrTemplateReplacement; label: string }> = [
  { value: "questions", label: "Questions" },
  { value: "schema", label: "Schema (JSON)" },
];

/** A schema typed as JSON: the object, or why it isn't one. The API checks its fields again. */
export function ocrSchemaDraft(text: string): { schema: Record<string, unknown> } | { error: string } | null {
  if (!text.trim()) return null;
  try {
    const value: unknown = JSON.parse(text);
    if (!value || typeof value !== "object" || Array.isArray(value)) return { error: "The schema must be a JSON object, such as { \"properties\": { … } }." };
    return { schema: value as Record<string, unknown> };
  } catch {
    return { error: "This isn't valid JSON. Check the brackets, quotes and commas." };
  }
}

/**
 * Editing a template (`PATCH /templates/{id}`): any template can be renamed;
 * a failed one can also be given questions or a schema in place of the build
 * that failed, which makes it ready. The API takes no new description here,
 * so describing it again means creating a new template.
 *
 * QF-3422: a template of plain fields (drawn, built from a description, or a
 * failed one) is edited on a sample page: its fields' boxes are moved and
 * resized, fields added, named and typed, and saving sends the new schema.
 * The questions and the JSON schema are the text alternative, in Precise
 * settings.
 */
export function OcrTemplateEdit({ template, control, onDone }: { template: OcrTemplate; control: OcrTemplatesController; onDone: () => void }) {
  const [name, setName] = React.useState(template.name);
  const [kind, setKind] = React.useState<OcrTemplateReplacement>("questions");
  const [questionsText, setQuestionsText] = React.useState("");
  const [schemaText, setSchemaText] = React.useState("");
  const [error, setError] = React.useState<string | null>(null);
  const replaceable = template.status === "failed";
  // Null when the template holds questions, a table or choices: those are edited as text.
  const seeded = React.useMemo(() => (template.queries.length ? null : ocrZoneFieldsFromSchema(template.schema)), [template]);
  const [zoneFields, setZoneFields] = React.useState<OcrZoneField[]>(seeded ?? []);
  const [zonesTouched, setZonesTouched] = React.useState(false);
  const zonesProblem = zonesTouched ? ocrZonesProblem(zoneFields) : null;
  const pending = control.pending === `update:${template.id}`;
  const changed = <T,>(setter: (value: T) => void) => (value: T) => {
    control.editChanged(template.id);
    setError(null);
    setter(value);
  };

  const trimmed = name.trim();
  const nameError = !trimmed ? "Name the template." : trimmed.length > OCR_TEMPLATE_LIMITS.name ? `Keep the name under ${OCR_TEMPLATE_LIMITS.name} characters.` : null;
  const questions = ocrTemplateQuestions(questionsText);
  const questionsError = questions.length > OCR_TEMPLATE_LIMITS.queries
    ? `Use at most ${OCR_TEMPLATE_LIMITS.queries} questions.`
    : questions.some((question) => question.length > OCR_TEMPLATE_LIMITS.query) ? `Keep each question under ${OCR_TEMPLATE_LIMITS.query} characters.` : null;
  const schema = ocrSchemaDraft(schemaText);
  const textContent: Pick<OcrTemplateUpdate, "queries" | "schema"> | null = !replaceable
    ? null
    : kind === "questions"
      ? questions.length && !questionsError ? { queries: questions } : null
      : schema && "schema" in schema ? { schema: schema.schema } : null;
  const content: Pick<OcrTemplateUpdate, "queries" | "schema"> | null = zonesTouched ? (zonesProblem ? null : { schema: ocrZonesSchema(zoneFields) }) : textContent;
  const renamed = trimmed !== template.name;
  const canSave = !nameError && !pending && !zonesProblem && (renamed || content !== null) && (zonesTouched || !(kind === "questions" ? questionsError : schema && "error" in schema));

  async function submit(event: React.FormEvent) {
    event.preventDefault();
    if (!canSave) return;
    const input: OcrTemplateUpdate = { ...(renamed ? { name: trimmed } : {}), ...(content ?? {}) };
    const refused = await control.update(template.id, input);
    if (refused) setError(refused);
    else onDone();
  }

  return (
    <form onSubmit={(event) => void submit(event)} className="grid min-w-0 gap-4" aria-label={`Edit ${template.name}`}>
      <FormField id="ocr-template-edit-name" label="Name" error={nameError ?? undefined}>
        <Input value={name} onChange={(event) => changed(setName)(event.target.value)} maxLength={OCR_TEMPLATE_LIMITS.name + 20} autoComplete="off" disabled={pending} />
      </FormField>
      {seeded ? (
        <OcrTemplateZones fields={zoneFields} onFields={(next) => { control.editChanged(template.id); setError(null); setZonesTouched(true); setZoneFields(next); }} disabled={pending} preciseExtra={replaceable && !zonesTouched ? textReplacement() : null} />
      ) : replaceable ? textReplacement() : null}
      {zonesProblem ? <p className="font-ui text-[12px] font-semibold text-[var(--text-secondary)]">{zonesProblem}</p> : null}
      {error ? <Alert tone="danger">{error}</Alert> : null}
      <div className="flex flex-wrap gap-2">
        <PendingAction pending={pending} pendingLabel="Saving the template">
          <Button type="submit" disabled={!canSave}>{pending ? "Saving…" : "Save template"}</Button>
        </PendingAction>
        <Button type="button" variant="secondary" disabled={pending} onClick={onDone}>Cancel</Button>
      </div>
    </form>
  );

  function textReplacement() {
    return (
        <div className="grid min-w-0 gap-3" data-ui="ocr-template-text-replacement">
          <div className="grid min-w-0 gap-1.5">
            <span className="wf-field-label">Replace what it asks for (optional)</span>
            <Segmented<OcrTemplateReplacement>
              semantics="radio"
              ariaLabel="Replace the failed build with"
              ariaDescribedBy="ocr-template-edit-kind-help"
              options={REPLACEMENTS}
              value={kind}
              onChange={changed(setKind)}
            />
            <p id="ocr-template-edit-kind-help" className="font-ui text-[12px] font-semibold text-[var(--text-secondary)]">
              Saving questions or a schema makes the template ready to use. To describe it in plain English again, create a new template.
            </p>
          </div>
          {kind === "questions" ? (
            <FormField
              id="ocr-template-edit-questions"
              label="Questions"
              helper={`One question per line, up to ${OCR_TEMPLATE_LIMITS.queries}. ${questions.length} of ${OCR_TEMPLATE_LIMITS.queries}.`}
              error={questionsError ?? undefined}
            >
              <Textarea size="lg" value={questionsText} onChange={(event) => changed(setQuestionsText)(event.target.value)} disabled={pending} />
            </FormField>
          ) : (
            <FormField
              id="ocr-template-edit-schema"
              label="Schema (JSON)"
              helper={'A JSON Schema object whose properties are the fields, for example { "properties": { "invoice_number": { "type": "string" } } }.'}
              error={schema && "error" in schema ? schema.error : undefined}
            >
              <Textarea size="lg" value={schemaText} onChange={(event) => changed(setSchemaText)(event.target.value)} spellCheck={false} className="font-mono" disabled={pending} />
            </FormField>
          )}
        </div>
    );
  }
}
