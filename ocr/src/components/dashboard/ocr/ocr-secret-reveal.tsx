"use client";

import { KeyRound } from "lucide-react";

import { CopyButton } from "@/components/dashboard/webhooks/webhook-ui";
import { Alert } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";

/**
 * A secret shown once (a new API key or webhook signing secret). It lives
 * only in the caller's state: dismissing it or leaving the page drops it, and
 * the API never returns it again.
 */
export function OcrSecretReveal({ title, label, secret, onDismiss }: { title: string; label: string; secret: string; onDismiss: () => void }) {
  return (
    <div className="grid min-w-0 gap-3 rounded-none border-2 border-[var(--border-brand)] bg-[var(--brand-subtle)] p-4" data-ui="ocr-secret-reveal">
      <div className="flex min-w-0 items-center gap-2">
        <KeyRound size={16} className="shrink-0 text-[var(--text-brand)]" aria-hidden="true" />
        <p className="font-display text-[15px] font-bold text-[var(--text-primary)]">{title}</p>
      </div>
      <Alert tone="warning">Copy it now. It is shown only once and cannot be shown again.</Alert>
      <div className="flex min-w-0 flex-wrap items-center gap-2">
        <code className="min-w-0 flex-1 break-all rounded-[var(--wf-control-radius)] border border-[var(--border-default)] bg-[var(--bg-page)] px-3 py-2 font-mono text-[12px] text-[var(--text-primary)]">{secret}</code>
        <CopyButton value={secret} label={label} />
      </div>
      <div>
        <Button type="button" size="sm" variant="secondary" onClick={onDismiss}>I&apos;ve saved it</Button>
      </div>
    </div>
  );
}
