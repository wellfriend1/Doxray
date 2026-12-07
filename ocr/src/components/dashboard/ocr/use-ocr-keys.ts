"use client";

import * as React from "react";

import { createOcrKey, ocrIdempotencyKey, OcrRequestError, revokeOcrKey, type OcrApiKey } from "@/lib/ocr/api";
import { ocrErrorMessage } from "@/lib/ocr/errors";

/** The scopes an OCR key can hold (`wf-ocr` `auth::SCOPES`). */
export const OCR_KEY_SCOPES = [
  { value: "jobs:write", label: "Start and cancel jobs" },
  { value: "jobs:read", label: "Read jobs and results" },
  { value: "usage:read", label: "Read OCR usage" },
  { value: "webhooks:manage", label: "Manage webhooks" },
] as const;

/**
 * Create and revoke OCR API keys. The new key's secret is returned once, kept
 * only in this state until dismissed, and never shown again. Each write keeps
 * its Idempotency-Key until it succeeds or the form changes.
 */
export function useOcrKeys(initial: OcrApiKey[]) {
  const [keys, setKeys] = React.useState(initial);
  const [name, setNameState] = React.useState("");
  const [mode, setModeState] = React.useState<"live" | "test">("live");
  const [scopes, setScopesState] = React.useState<string[]>(OCR_KEY_SCOPES.map((scope) => scope.value));
  const [pending, setPending] = React.useState<string | null>(null);
  const [error, setError] = React.useState<string | null>(null);
  const [secret, setSecret] = React.useState<{ name: string; key: string } | null>(null);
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

  async function create(event?: React.FormEvent) {
    event?.preventDefault();
    if (!scopes.length || pending) return;
    setPending("create");
    setError(null);
    try {
      const created = await createOcrKey({ name: name.trim() || "API key", mode, scopes }, intentFor("create"));
      intents.current.delete("create");
      const { key, ...listed } = created;
      setKeys((current) => [listed, ...current.filter((item) => item.id !== listed.id)]);
      // A replayed create answers without the key, which was shown the first time only.
      if (key) setSecret({ name: listed.name, key });
      else setError("This key was already created and its secret was shown then. Revoke it and create a new one if you did not save it.");
      setNameState("");
    } catch (caught) {
      if (caught instanceof OcrRequestError) intents.current.delete("create");
      setError(ocrErrorMessage(caught));
    } finally {
      setPending(null);
    }
  }

  async function revoke(keyId: string) {
    setPending(keyId);
    setError(null);
    try {
      const revoked = await revokeOcrKey(keyId, intentFor(`revoke:${keyId}`));
      intents.current.delete(`revoke:${keyId}`);
      setKeys((current) => current.map((item) => (item.id === revoked.id ? revoked : item)));
    } catch (caught) {
      setError(ocrErrorMessage(caught));
    } finally {
      setPending(null);
    }
  }

  return {
    keys,
    name,
    setName: (value: string) => { resetCreate(); setNameState(value); },
    mode,
    setMode: (value: "live" | "test") => { resetCreate(); setModeState(value); },
    scopes,
    toggleScope: (scope: string, on: boolean) => { resetCreate(); setScopesState((current) => (on ? [...new Set([...current, scope])] : current.filter((item) => item !== scope))); },
    pending,
    error,
    secret,
    dismissSecret: () => setSecret(null),
    create,
    revoke,
  };
}

export type OcrKeysController = ReturnType<typeof useOcrKeys>;
