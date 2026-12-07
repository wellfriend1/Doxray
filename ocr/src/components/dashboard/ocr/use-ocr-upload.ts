"use client";

import { ocrLanguageSupported } from "@/lib/ocr/languages";
import * as React from "react";

import { useHumanCheck } from "@/components/ui/human-check";
import { createOcrJob, listOcrTemplates, listOcrWebhooks, ocrIdempotencyKey, OcrRequestError, type OcrJobOptions, type OcrMode, type OcrQuality, type OcrTemplate, type OcrWebhookEndpoint } from "@/lib/ocr/api";
import { ocrErrorMessage } from "@/lib/ocr/errors";
import { OCR_DEFAULT_OUTPUTS, validOcrPageRange } from "@/lib/ocr/formats";
import { studioFilePages } from "@/lib/studio/page-count";

export type OcrUploadFailure = { message: string; code: string | null };

/** Where the document comes from: an upload, or an https URL the API fetches (`url`). */
export type OcrSource = "file" | "url";

/** The `features` a person picks; `queries` is added by itself when questions are given. */
export const OCR_FEATURES = [
  { value: "text", label: "Text", description: "Every word in reading order." },
  { value: "layout", label: "Layout", description: "Headings, paragraphs, lists and reading order." },
  { value: "tables", label: "Tables", description: "Rows and cells of every table." },
  { value: "forms", label: "Form fields", description: "Labels and the values filled in beside them." },
  { value: "signatures", label: "Signatures", description: "Where a page is signed." },
] as const;

/** The API's limits on the options (`wf-ocr` `options`). */
export const OCR_OPTION_LIMITS = { languages: 10, queries: 30, query: 200, url: 2_048 } as const;

/** Whether a job can name this template: only a `ready` one (a building one answers 409, a failed one 422). */
export function ocrTemplateUsable(template: OcrTemplate): boolean {
  return (template.status ?? "ready") === "ready";
}


/** `en, hi` → `["en", "hi"]`; `null` when one is not a language tag or there are too many. */
export function ocrLanguages(text: string): string[] | null {
  const tags = [...new Set(text.split(/[\s,]+/).map((tag) => tag.trim()).filter(Boolean))];
  // QF-3061 (E14): one of the published languages, as wf-ocr checks it.
  if (tags.length > OCR_OPTION_LIMITS.languages || !tags.every(ocrLanguageSupported)) return null;
  return tags;
}

/** One question per line; `null` when there are too many or one is too long. */
export function ocrQueries(text: string): string[] | null {
  const queries = [...new Set(text.split("\n").map((line) => line.trim()).filter(Boolean))];
  if (queries.length > OCR_OPTION_LIMITS.queries || queries.some((query) => query.length > OCR_OPTION_LIMITS.query)) return null;
  return queries;
}

/** A JSON object typed into a box, `undefined` when the box is empty, `null` when it is not an object. */
export function ocrJsonObject(text: string): Record<string, unknown> | null | undefined {
  if (!text.trim()) return undefined;
  try {
    const value: unknown = JSON.parse(text);
    return value && typeof value === "object" && !Array.isArray(value) ? (value as Record<string, unknown>) : null;
  } catch {
    return null;
  }
}

/**
 * The upload form's state and its one write. Every option `POST /jobs`
 * takes is here: the source (a file, or a URL), mode, template or questions
 * or schema, features, outputs, quality, languages, pages, password,
 * keeping results, the XLSX/CSV layout, a webhook and the batch path. The
 * Idempotency-Key belongs to the intent: any change to the file or a setting
 * starts a new one, and a retry of an unchanged form reuses it, so a lost
 * response never starts a second job. The password is sent with that one
 * request and then cleared. `initialTemplateId` (the templates page's "Use
 * for an upload") starts the form in Extract with that template, once it is
 * listed as ready. The accepted job is followed in the result panel.
 *
 * `guest` is the public `/tools/ocr` page for a visitor who is not signed in:
 * saved templates and registered webhooks are account features, so they are
 * not read, results are not kept past 1 hour, and the first job (and any
 * job the API answers with `403 human_check_required`) passes the security
 * check, whose single-use token travels with that job only.
 */
export function useOcrUpload(initialTemplateId: string | null = null, guest = false) {
  const [checkNeeded, setCheckNeeded] = React.useState(guest);
  const humanCheck = useHumanCheck("studio_run", { enabled: guest && checkNeeded });
  const [source, setSourceState] = React.useState<OcrSource>("file");
  const [file, setFileState] = React.useState<File | null>(null);
  const [url, setUrlState] = React.useState("");
  const [mode, setModeState] = React.useState<OcrMode>(initialTemplateId ? "extract" : "read");
  const [outputs, setOutputsState] = React.useState<string[]>([...OCR_DEFAULT_OUTPUTS[initialTemplateId ? "extract" : "read"]]);
  const [features, setFeaturesState] = React.useState<string[]>(["text"]);
  const [quality, setQualityState] = React.useState<OcrQuality>("standard");
  const [languages, setLanguagesState] = React.useState("");
  const [pages, setPagesState] = React.useState("");
  const [password, setPasswordState] = React.useState("");
  const [saveHistory, setSaveHistoryState] = React.useState(false);
  const [templateId, setTemplateIdState] = React.useState(initialTemplateId ?? "");
  const [queries, setQueriesState] = React.useState("");
  const [schema, setSchemaState] = React.useState("");
  const [shaping, setShapingState] = React.useState("");
  const [webhookUrl, setWebhookUrlState] = React.useState("");
  const [batch, setBatchState] = React.useState(false);
  // A guest has no saved templates or registered webhooks: the lists start (and stay) empty.
  const [templates, setTemplates] = React.useState<OcrTemplate[] | null>(guest ? [] : null);
  const [webhooks, setWebhooks] = React.useState<OcrWebhookEndpoint[] | null>(guest ? [] : null);
  const [filePages, setFilePages] = React.useState<number | null>(null);
  const [pending, setPending] = React.useState(false);
  const [uploadProgress, setUploadProgress] = React.useState<{ sent: number; total: number; key: string } | null>(null);
  const sending = React.useRef<AbortController | null>(null);
  React.useEffect(() => () => sending.current?.abort(), []);
  const [failure, setFailure] = React.useState<OcrUploadFailure | null>(null);
  const [jobId, setJobId] = React.useState<string | null>(null);
  const intent = React.useRef<string | null>(null);
  const counted = React.useRef(0);

  const changed = <T,>(setter: (value: T) => void) => (value: T) => {
    intent.current = null;
    setFailure(null);
    setter(value);
  };

  // The saved templates that are ready (Extract only), read once; without them Extract uses its
  // built-in document types. A template still being built, or one that failed, can't run a job.
  // The active webhook endpoints are read once too: a job can name only a registered one.
  React.useEffect(() => {
    if (guest) return;
    const controller = new AbortController();
    listOcrTemplates({ signal: controller.signal })
      .then((list) => {
        const ready = list.data.filter(ocrTemplateUsable);
        setTemplates(ready);
        setTemplateIdState((current) => (current && !ready.some((template) => template.id === current) ? "" : current));
      })
      .catch(() => {
        if (controller.signal.aborted) return;
        setTemplates([]);
        setTemplateIdState("");
      });
    listOcrWebhooks({ signal: controller.signal })
      .then((list) => setWebhooks(list.data.filter((endpoint) => endpoint.status === "active")))
      .catch(() => {
        if (!controller.signal.aborted) setWebhooks([]);
      });
    return () => controller.abort();
  }, [guest]);

  /** The chosen file (a new intent), and its pages where the browser can count them (a PDF or an image). */
  function setFile(next: File | null) {
    intent.current = null;
    setFailure(null);
    setFileState(next);
    const ticket = ++counted.current;
    setFilePages(null);
    if (next) void studioFilePages(next).then((count) => { if (ticket === counted.current) setFilePages(count); });
  }

  const extract = mode === "extract";
  const usingTemplate = extract && Boolean(templateId);
  const languageList = ocrLanguages(languages);
  const queryList = usingTemplate ? [] : ocrQueries(queries);
  const schemaObject = extract && !usingTemplate ? ocrJsonObject(schema) : undefined;
  const shapingObject = extract ? ocrJsonObject(shaping) : undefined;
  const urlValid = /^https:\/\/\S+$/.test(url.trim()) && url.trim().length <= OCR_OPTION_LIMITS.url;
  const pagesValid = validOcrPageRange(pages);
  const problems = {
    url: source === "url" && url.trim() && !urlValid ? "Use an https:// address." : null,
    languages: languageList ? null : `Choose up to ${OCR_OPTION_LIMITS.languages} languages from the list.`,
    queries: queryList ? null : `Use up to ${OCR_OPTION_LIMITS.queries} questions of up to ${OCR_OPTION_LIMITS.query} characters, one per line.`,
    schema: schemaObject === null ? "The schema must be a JSON object." : queryList?.length && schemaObject ? "Send questions or a schema, not both." : null,
    shaping: shapingObject === null ? "The layout must be a JSON object." : null,
  };
  const optionsValid = Object.values(problems).every((problem) => problem === null);
  const hasSource = source === "file" ? Boolean(file) : urlValid;
  const ready = hasSource && outputs.length > 0 && features.length > 0 && pagesValid && optionsValid && !pending && humanCheck.ready;
  /** The pages this job reads, when known before the upload: a counted file with no page range. */
  const knownPages = source === "file" && !pages.trim() ? filePages : null;

  /** QF-5400: stops the upload in flight; no job starts. */
  function cancelUpload() {
    sending.current?.abort();
  }

  async function submit(event?: React.FormEvent) {
    event?.preventDefault();
    if (!ready || (source === "file" && !file)) return;
    intent.current ??= ocrIdempotencyKey();
    setPending(true);
    setFailure(null);
    const sentPassword = password;
    setPasswordState("");
    const questions = queryList ?? [];
    const options: OcrJobOptions = {
      mode,
      outputs,
      quality,
      features: questions.length ? [...features, "queries"] : features,
      save_history: guest ? false : saveHistory,
      ...(languageList?.length ? { languages: languageList } : {}),
      ...(usingTemplate ? { template_id: templateId } : {}),
      ...(questions.length ? { queries: questions } : {}),
      ...(schemaObject ? { schema: schemaObject } : {}),
      ...(shapingObject ? { shaping: shapingObject } : {}),
      ...(webhookUrl ? { webhook_url: webhookUrl } : {}),
      ...(batch ? { batch: true } : {}),
      ...(source === "url" ? { url: url.trim() } : {}),
      ...(pages.trim() ? { pages: pages.trim() } : {}),
      ...(sentPassword ? { password: sentPassword } : {}),
    };
    const checked = guest && checkNeeded;
    // QF-5400: the document's upload in real bytes, at most once an animation frame, and Cancel upload.
    const controller = new AbortController();
    sending.current = controller;
    const uploadKey = `${Date.now()}`;
    if (source === "file" && file) setUploadProgress({ sent: 0, total: file.size, key: uploadKey });
    let frame = 0;
    const onUploadProgress = (sent: number, total: number) => {
      if (frame) return;
      frame = window.requestAnimationFrame(() => { frame = 0; setUploadProgress({ sent, total, key: uploadKey }); });
    };
    try {
      const job = await createOcrJob(source === "file" ? file : null, options, intent.current, checked ? humanCheck.token : null, { signal: controller.signal, onUploadProgress });
      intent.current = null;
      if (checked) setCheckNeeded(false);
      setJobId(job.id);
    } catch (error) {
      if (controller.signal.aborted) return;
      // A refused request released its key; a password retry is a new intent.
      if (error instanceof OcrRequestError || sentPassword) intent.current = null;
      if (guest && error instanceof OcrRequestError && error.code === "human_check_required") setCheckNeeded(true);
      setFailure({ message: ocrErrorMessage(error), code: error instanceof OcrRequestError ? error.code : null });
    } finally {
      if (frame) window.cancelAnimationFrame(frame);
      if (sending.current === controller) sending.current = null;
      setUploadProgress(null);
      setPending(false);
      // The token is single use: the next job solves a new one.
      if (checked) humanCheck.reset();
    }
  }

  return {
    source,
    setSource: changed(setSourceState),
    file,
    setFile,
    url,
    setUrl: changed(setUrlState),
    mode,
    setMode: changed((next: OcrMode) => {
      setModeState(next);
      setOutputsState([...OCR_DEFAULT_OUTPUTS[next]]);
    }),
    outputs,
    toggleOutput: changed((value: { format: string; on: boolean }) =>
      setOutputsState((current) => (value.on ? [...new Set([...current, value.format])] : current.filter((item) => item !== value.format)))),
    features,
    toggleFeature: changed((value: { feature: string; on: boolean }) =>
      setFeaturesState((current) => (value.on ? [...new Set([...current, value.feature])] : current.filter((item) => item !== value.feature)))),
    quality,
    setQuality: changed(setQualityState),
    languages,
    setLanguages: changed(setLanguagesState),
    pages,
    setPages: changed(setPagesState),
    pagesValid,
    password,
    setPassword: changed(setPasswordState),
    saveHistory,
    setSaveHistory: changed(setSaveHistoryState),
    templates,
    templateId,
    setTemplateId: changed(setTemplateIdState),
    usingTemplate,
    queries,
    setQueries: changed(setQueriesState),
    schema,
    setSchema: changed(setSchemaState),
    shaping,
    setShaping: changed(setShapingState),
    webhooks,
    webhookUrl,
    setWebhookUrl: changed(setWebhookUrlState),
    batch,
    setBatch: changed(setBatchState),
    problems,
    knownPages,
    pending,
    ready,
    failure,
    jobId,
    submit,
    /** QF-5400: the document's upload while it is sent (bytes of the whole request), else null. */
    uploadProgress,
    cancelUpload,
    guest,
    /** The security check, shown above Run OCR while a guest's job needs it; `null` otherwise. */
    humanCheck: guest && checkNeeded ? humanCheck.node : null,
  };
}

export type OcrUploadController = ReturnType<typeof useOcrUpload>;
