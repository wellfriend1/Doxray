"use client";

import * as React from "react";

import { createOcrTemplate, deleteOcrTemplate, getOcrTemplate, ocrIdempotencyKey, OcrRequestError, updateOcrTemplate, type OcrTemplate, type OcrTemplateInput, type OcrTemplateUpdate } from "@/lib/ocr/api";
import { ocrErrorMessage } from "@/lib/ocr/errors";
import { ocrTemplateFieldCount } from "@/lib/ocr/document";
import { ocrZonesProblem, ocrZonesSchema, type OcrZoneField } from "@/components/dashboard/ocr/ocr-template-zones";

/** The API's limits (`wf-ocr` `templates.rs`): name, description, questions, templates per person. */
export const OCR_TEMPLATE_LIMITS = { name: 80, description: 2_000, queries: 30, query: 200, templates: 200 } as const;

export type OcrTemplateKind = "describe" | "questions";

/** Seconds between reads of a template that is being built; the last value repeats. */
export const OCR_TEMPLATE_POLL_SECONDS = [2, 2, 3, 3, 5, 5, 10] as const;

/** The questions of the questions box: one per line, trimmed, blank lines and repeats dropped. */
export function ocrTemplateQuestions(text: string): string[] {
  return [...new Set(text.split("\n").map((line) => line.trim()).filter(Boolean))];
}

/**
 * The templates page's state: the caller's templates, the create form, the
 * template being viewed, and delete. A template described in plain English
 * answers `building` at once (`?wait=false`); while any is building it is
 * read again every few seconds until it is `ready` or `failed`, and the
 * change is announced. Each write's Idempotency-Key belongs to its intent.
 */
export function useOcrTemplates(initial: OcrTemplate[]) {
  const [templates, setTemplates] = React.useState(initial);
  const [kind, setKindState] = React.useState<OcrTemplateKind>("describe");
  const [name, setNameState] = React.useState("");
  const [description, setDescriptionState] = React.useState("");
  const [questionsText, setQuestionsState] = React.useState("");
  // QF-3422: the fields drawn on a sample page (the main way to make a template).
  const [zoneFields, setZoneFieldsState] = React.useState<OcrZoneField[]>([]);
  const [pending, setPending] = React.useState<string | null>(null);
  const [formError, setFormError] = React.useState<string | null>(null);
  const [error, setError] = React.useState<string | null>(null);
  const [selectedId, setSelectedId] = React.useState<string | null>(null);
  const [announcement, setAnnouncement] = React.useState("");
  const intents = React.useRef(new Map<string, string>());

  const intentFor = (action: string) => {
    const existing = intents.current.get(action);
    if (existing) return existing;
    const created = ocrIdempotencyKey();
    intents.current.set(action, created);
    return created;
  };
  const changed = <T,>(setter: (value: T) => void) => (value: T) => {
    intents.current.delete("create");
    setFormError(null);
    setter(value);
  };

  // Poll the templates being built until each is ready or failed.
  const building = templates.filter((template) => template.status === "building").map((template) => template.id).join(",");
  React.useEffect(() => {
    if (!building) return;
    const ids = building.split(",");
    const controller = new AbortController();
    let attempt = 0;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const schedule = () => {
      const seconds = OCR_TEMPLATE_POLL_SECONDS[Math.min(attempt, OCR_TEMPLATE_POLL_SECONDS.length - 1)];
      timer = setTimeout(() => void tick(), seconds * 1000);
    };
    const tick = async () => {
      attempt += 1;
      const reads = await Promise.all(ids.map((templateId) => getOcrTemplate(templateId, { signal: controller.signal }).then(
        (template) => ({ templateId, template, gone: false }),
        (caught: unknown) => ({ templateId, template: null, gone: caught instanceof OcrRequestError && caught.status === 404 && caught.code === "not_found" }),
      )));
      if (controller.signal.aborted) return;
      const finished = reads.flatMap((read) => (read.template && read.template.status !== "building" ? [read.template] : []));
      if (finished.length) {
        setAnnouncement(finished.map((template) => (template.status === "ready"
          ? `“${template.name}” is ready with ${ocrTemplateFieldCount(template)} ${ocrTemplateFieldCount(template) === 1 ? "field" : "fields"}.`
          : `“${template.name}” could not be built.`)).join(" "));
      }
      setTemplates((current) => current.flatMap((template) => {
        const read = reads.find((item) => item.templateId === template.id);
        if (!read) return [template];
        if (read.gone) return [];
        return [read.template ?? template];
      }));
      // A finished build changes `building`, which restarts this effect; otherwise read again later.
      schedule();
    };
    schedule();
    return () => {
      controller.abort();
      if (timer) clearTimeout(timer);
    };
  }, [building]);

  const questions = ocrTemplateQuestions(questionsText);
  const nameValid = name.trim().length > 0 && name.trim().length <= OCR_TEMPLATE_LIMITS.name;
  const contentValid = kind === "describe"
    ? description.trim().length > 0 && description.trim().length <= OCR_TEMPLATE_LIMITS.description
    : questions.length > 0 && questions.length <= OCR_TEMPLATE_LIMITS.queries && questions.every((question) => question.length <= OCR_TEMPLATE_LIMITS.query);
  const canCreate = nameValid && contentValid && pending === null && templates.length < OCR_TEMPLATE_LIMITS.templates;
  const zonesProblem = ocrZonesProblem(zoneFields);
  const canCreateFromZones = nameValid && zonesProblem === null && pending === null && templates.length < OCR_TEMPLATE_LIMITS.templates;

  /** QF-3422: the drawn fields become the template's schema (each with where it is on the page). */
  async function createFromZones(event?: React.FormEvent) {
    event?.preventDefault();
    if (!canCreateFromZones) return;
    await submit({ name: name.trim(), schema: ocrZonesSchema(zoneFields) });
  }

  async function create(event?: React.FormEvent) {
    event?.preventDefault();
    if (!canCreate) return;
    await submit(kind === "describe" ? { name: name.trim(), description: description.trim() } : { name: name.trim(), queries: questions });
  }

  async function submit(input: OcrTemplateInput) {
    setPending("create");
    setFormError(null);
    try {
      const created = await createOcrTemplate(input, intentFor("create"));
      intents.current.delete("create");
      setTemplates((current) => [created, ...current.filter((template) => template.id !== created.id)]);
      setSelectedId(created.id);
      setAnnouncement(created.status === "building" ? `“${created.name}” is being built.` : `“${created.name}” is ready.`);
      setNameState("");
      setDescriptionState("");
      setQuestionsState("");
      setZoneFieldsState([]);
    } catch (caught) {
      // A refused request released its key; a lost response retries with the same one.
      if (caught instanceof OcrRequestError) intents.current.delete("create");
      setFormError(ocrErrorMessage(caught));
    } finally {
      setPending(null);
    }
  }

  /**
   * `PATCH /templates/{id}`: a new name, and for a failed template new
   * questions or a schema in place of the build (it is then `ready`). The
   * key belongs to the edit as typed; `editChanged` starts a new one.
   * Answers the refusal's message, or null once saved.
   */
  async function update(templateId: string, input: OcrTemplateUpdate): Promise<string | null> {
    setPending(`update:${templateId}`);
    try {
      const saved = await updateOcrTemplate(templateId, input, intentFor(`update:${templateId}`));
      intents.current.delete(`update:${templateId}`);
      setTemplates((current) => current.map((template) => (template.id === saved.id ? saved : template)));
      setAnnouncement(input.shaping !== undefined ? `The download layout of “${saved.name}” is saved.` : input.queries || input.schema ? `“${saved.name}” is saved and ready.` : `The template is now called “${saved.name}”.`);
      return null;
    } catch (caught) {
      if (caught instanceof OcrRequestError) intents.current.delete(`update:${templateId}`);
      return ocrErrorMessage(caught);
    } finally {
      setPending(null);
    }
  }

  async function remove(templateId: string) {
    setPending(templateId);
    setError(null);
    try {
      await deleteOcrTemplate(templateId, intentFor(`delete:${templateId}`));
      intents.current.delete(`delete:${templateId}`);
      setTemplates((current) => current.filter((template) => template.id !== templateId));
      setSelectedId((current) => (current === templateId ? null : current));
    } catch (caught) {
      if (caught instanceof OcrRequestError && caught.status === 404 && caught.code === "not_found") {
        setTemplates((current) => current.filter((template) => template.id !== templateId));
        setSelectedId((current) => (current === templateId ? null : current));
      } else {
        setError(ocrErrorMessage(caught));
      }
    } finally {
      setPending(null);
    }
  }

  return {
    templates,
    selected: templates.find((template) => template.id === selectedId) ?? null,
    select: setSelectedId,
    kind,
    setKind: changed(setKindState),
    name,
    setName: changed(setNameState),
    nameValid,
    description,
    setDescription: changed(setDescriptionState),
    questionsText,
    setQuestions: changed(setQuestionsState),
    questions,
    canCreate,
    zoneFields,
    setZoneFields: changed(setZoneFieldsState),
    zonesProblem,
    canCreateFromZones,
    createFromZones,
    pending,
    formError,
    error,
    announcement,
    create,
    remove,
    update,
    editChanged: (templateId: string) => intents.current.delete(`update:${templateId}`),
  };
}

export type OcrTemplatesController = ReturnType<typeof useOcrTemplates>;
