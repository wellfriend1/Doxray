"use client";

import * as React from "react";

import { createOcrWebhook, deleteOcrWebhook, ocrIdempotencyKey, OcrRequestError, type OcrWebhookEndpoint } from "@/lib/ocr/api";
import { ocrErrorMessage } from "@/lib/ocr/errors";

/** The events an OCR endpoint can subscribe to (`wf-ocr` `webhooks::EVENTS`). */
export const OCR_WEBHOOK_EVENTS = [
  { value: "ocr.job.completed", label: "A job finished", description: "Sent when a job completes, fully or partly." },
  { value: "ocr.job.failed", label: "A job failed", description: "Sent when a job fails; no pages are charged for it." },
  { value: "ocr.page.completed", label: "A page finished", description: "Sent for every page as it is read. Busy jobs send many." },
] as const;

const DEFAULT_EVENTS = ["ocr.job.completed", "ocr.job.failed"];

/**
 * Create and delete OCR webhook endpoints. The signing secret is returned
 * once, kept only in this state until dismissed, and never shown again.
 */
export function useOcrWebhooks(initial: OcrWebhookEndpoint[]) {
  const [endpoints, setEndpoints] = React.useState(initial);
  const [url, setUrlState] = React.useState("");
  const [events, setEventsState] = React.useState<string[]>(DEFAULT_EVENTS);
  const [pending, setPending] = React.useState<string | null>(null);
  const [error, setError] = React.useState<string | null>(null);
  const [secret, setSecret] = React.useState<{ url: string; secret: string } | null>(null);
  const intents = React.useRef(new Map<string, string>());

  const intentFor = (action: string) => {
    const existing = intents.current.get(action);
    if (existing) return existing;
    const created = ocrIdempotencyKey();
    intents.current.set(action, created);
    return created;
  };
  const resetCreate = () => {
    intents.current.delete("create");
    setError(null);
  };

  const urlValid = /^https:\/\/[^\s/]+/i.test(url.trim());

  async function create(event?: React.FormEvent) {
    event?.preventDefault();
    if (!urlValid || !events.length || pending) return;
    setPending("create");
    setError(null);
    try {
      const created = await createOcrWebhook({ url: url.trim(), events }, intentFor("create"));
      intents.current.delete("create");
      const { secret: signingSecret, ...listed } = created;
      setEndpoints((current) => [listed, ...current.filter((item) => item.id !== listed.id)]);
      if (signingSecret) setSecret({ url: listed.url, secret: signingSecret });
      else setError("This endpoint was already created and its secret was shown then. Delete it and add it again if you did not save the secret.");
      setUrlState("");
    } catch (caught) {
      if (caught instanceof OcrRequestError) intents.current.delete("create");
      setError(caught instanceof OcrRequestError && caught.code === "invalid_request" && caught.param === "url"
        ? "The URL must be a public https address on port 443."
        : ocrErrorMessage(caught));
    } finally {
      setPending(null);
    }
  }

  async function remove(endpointId: string) {
    setPending(endpointId);
    setError(null);
    try {
      await deleteOcrWebhook(endpointId, intentFor(`delete:${endpointId}`));
      intents.current.delete(`delete:${endpointId}`);
      setEndpoints((current) => current.filter((item) => item.id !== endpointId));
    } catch (caught) {
      setError(ocrErrorMessage(caught));
    } finally {
      setPending(null);
    }
  }

  return {
    endpoints,
    url,
    setUrl: (value: string) => { resetCreate(); setUrlState(value); },
    urlValid,
    events,
    toggleEvent: (value: string, on: boolean) => { resetCreate(); setEventsState((current) => (on ? [...new Set([...current, value])] : current.filter((item) => item !== value))); },
    pending,
    error,
    secret,
    dismissSecret: () => setSecret(null),
    create,
    remove,
  };
}

export type OcrWebhooksController = ReturnType<typeof useOcrWebhooks>;
