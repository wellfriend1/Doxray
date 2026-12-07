"use client";

import * as React from "react";
import Link from "next/link";
import { AlertCircle, CheckCircle2, RotateCcw, X } from "lucide-react";

import { Button } from "@/components/ui/button";

export type OperationFeedbackState = {
  tone: "success" | "error" | "info";
  title: string;
  message: string;
  code?: string | null;
  nextAction?: string | null;
  details?: string[] | null;
  /** QF-9271: one link to where the person can act (a plan-feature refusal links to Billing). */
  action?: { href: string; label: string } | null;
};

export function OperationFeedback({
  state,
  onRetry,
  onDismiss,
}: {
  state: OperationFeedbackState | null;
  onRetry?: () => void;
  onDismiss?: () => void;
}) {
  const signature = state ? `${state.tone}:${state.title}:${state.message}:${state.code ?? ""}` : "";
  const [dismissedSignature, setDismissedSignature] = React.useState<string | null>(null);
  React.useEffect(() => {
    if (!state || state.tone === "error") return;
    const timer = window.setTimeout(() => {
      if (onDismiss) onDismiss();
      else setDismissedSignature(signature);
    }, 8_000);
    return () => window.clearTimeout(timer);
  }, [onDismiss, signature, state]);
  if (!state || dismissedSignature === signature) return null;
  const error = state.tone === "error";
  return (
    <div
      role={error ? "alert" : "status"}
      data-ui="operation-feedback"
      data-tone={state.tone}
      className={`flex w-full min-w-0 items-start gap-3 rounded-[var(--wf-control-radius)] border-2 p-3 [overflow-wrap:anywhere] ${
        error
          ? "border-[var(--status-danger-border)] bg-[var(--status-danger-bg)]"
          : "border-[var(--border-default)] bg-[var(--brand-subtle)]"
      }`}
    >
      {error ? (
        <AlertCircle size={18} aria-hidden="true" className="mt-0.5 shrink-0 text-[var(--text-danger)]" />
      ) : (
        <CheckCircle2 size={18} aria-hidden="true" className="mt-0.5 shrink-0 text-[var(--text-brand)]" />
      )}
      {/* QF-4981: the reason, the next step and the details are shown, not hidden behind a hover hint. */}
      <div className="grid min-w-0 flex-1 gap-1 font-ui text-[13px] leading-5 text-[var(--text-primary)]">
        <p className="min-w-0 font-bold" data-part="what">{state.title}</p>
        {state.message && state.message !== state.title ? <p className="min-w-0" data-part="why">{state.message}</p> : null}
        {state.details?.length ? (
          <ul className="grid min-w-0 gap-1 pl-5 [list-style:disc]" data-part="details">
            {state.details.map((detail) => <li key={detail}>{detail}</li>)}
          </ul>
        ) : null}
        {state.nextAction ? <p className="min-w-0" data-part="next"><span className="font-semibold">What to do: </span>{state.nextAction}</p> : null}
        {state.action ? <p className="min-w-0" data-part="action"><Link href={state.action.href} className="font-bold text-[var(--text-brand)] underline">{state.action.label}</Link></p> : null}
      </div>
      {onRetry ? (
        <Button
          type="button"
          size="sm"
          variant="secondary"
          onClick={onRetry}
          aria-label="Retry operation"
        >
          <RotateCcw size={14} /> Retry
        </Button>
      ) : null}
      <Button type="button" size="icon" variant="ghost" onClick={() => { if (onDismiss) onDismiss(); else setDismissedSignature(signature); }} aria-label="Dismiss message">
        <X size={15} />
      </Button>
    </div>
  );
}
