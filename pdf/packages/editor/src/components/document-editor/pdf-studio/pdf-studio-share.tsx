"use client";

import * as React from "react";
import { StudioLink as Link } from "@/components/document-editor/pdf-studio/host";
import { Check, Copy, ExternalLink, LogIn, Share2, UserRoundPlus } from "lucide-react";

import { Button, buttonVariants } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { OperationFeedback } from "@/components/ui/operation-feedback";
import { studioRequest as browserRequest } from "@/components/document-editor/pdf-studio/host";
import { displayDateTime } from "@/lib/display/format";
import { secureLinkViewerPath } from "@/lib/secure-link-url";

/**
 * QF-3465: Share from PDF Studio. The edited PDF (saved first as a new version when there are unsaved edits) gets a
 * Secure Link (the document service's own links, `POST /api/document-platform/links`) that opens for exactly 24
 * hours from when it is made: anyone with the link can view and download that version, nothing else. The dialog
 * shows when it stops working and copies the link. A guest is asked to sign in first; their edited PDF waits in
 * this browser and opens in the editor after sign-in.
 */

/** A share link lives exactly this long. */
export const SHARE_LINK_HOURS = 24;
export const SHARE_LINK_MS = SHARE_LINK_HOURS * 60 * 60 * 1000;

/** The Secure Link request for an editor share: the version, unlisted, viewable and downloadable, expiring in 24 h. */
export function editorShareLinkRequest(documentId: string, versionId: string, now: number = Date.now()) {
  return {
    documentId,
    versionId,
    linkType: "UNLISTED",
    authenticationMode: "PUBLIC_UNLISTED",
    expiresAt: new Date(now + SHARE_LINK_MS).toISOString(),
    downloadPolicy: "ORIGINAL",
    printPolicy: "DISABLED",
    copyPolicy: "TEXT_LAYER",
    annotationPermission: "NONE",
    formPermission: "NONE",
    analyticsPolicy: "ESSENTIAL",
    accessReasonRequired: false,
    recipients: [],
  };
}

export type SharedLink = { url: string; expiresAt: string; detailHref: string | null };

function failure(payload: unknown): string {
  const error = payload && typeof payload === "object" ? (payload as { error?: { message?: unknown }; message?: unknown }) : null;
  if (error?.error && typeof error.error.message === "string") return error.error.message;
  if (typeof error?.message === "string") return error.message;
  return "The link could not be made.";
}

/** QF-4404: how long Share waits for a just-saved version's viewer pages (the server prepares them after the save). */
export const SHARE_PREPARE_WAIT_MS = 120_000;
const PREPARE_STEPS_MS = [1000, 1500, 2000, 3000, 4000, 5000];

/**
 * Makes the 24-hour link for a saved version. A version saved a moment ago answers 409 REPRESENTATION_PENDING
 * until the server has drawn its viewer pages: Share waits for them (saying so through `onPreparing`) instead of
 * failing with "The requested document representation is not ready yet" (QF-4404).
 */
export async function createEditorShareLink(documentId: string, versionId: string, onPreparing?: () => void): Promise<SharedLink> {
  const request = editorShareLinkRequest(documentId, versionId);
  const deadline = Date.now() + SHARE_PREPARE_WAIT_MS;
  let response: Response;
  let payload: unknown;
  for (let attempt = 0; ; attempt += 1) {
    response = await browserRequest("/api/document-platform/links", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(request) });
    payload = await response.json().catch(() => null);
    const code = payload && typeof payload === "object" ? (payload as { code?: unknown }).code : null;
    if (response.status !== 409 || code !== "REPRESENTATION_PENDING" || Date.now() >= deadline) break;
    onPreparing?.();
    await new Promise((resolve) => window.setTimeout(resolve, PREPARE_STEPS_MS[Math.min(attempt, PREPARE_STEPS_MS.length - 1)]));
  }
  if (!response.ok) {
    const code = payload && typeof payload === "object" ? (payload as { code?: unknown }).code : null;
    throw new Error(code === "REPRESENTATION_PENDING" ? "The saved version is still being prepared for viewing. Try Share again in a minute; the version is saved." : failure(payload));
  }
  const link = (payload as { link?: { id?: string; publicLookupId?: string; expiresAt?: string | null } } | null)?.link;
  if (!link?.publicLookupId) throw new Error("The link was made without its address. Try again.");
  return { url: `${window.location.origin}${secureLinkViewerPath(link.publicLookupId)}`, expiresAt: link.expiresAt ?? request.expiresAt, detailHref: link.id ? `/dashboard/links/${encodeURIComponent(link.id)}` : null };
}

/** Copies the link; falls back to a selected field when the async clipboard is unavailable (an http page, a denied permission). */
async function copyLink(url: string): Promise<boolean> {
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(url);
      return true;
    }
  } catch {
    // fall through to the selection copy
  }
  const field = document.getElementById("pdf-studio-share-url") as HTMLInputElement | null;
  if (!field) return false;
  field.focus();
  field.select();
  try {
    return document.execCommand("copy");
  } catch {
    return false;
  }
}

/** Known reasons a save is refused, in words (the server's message for them is the generic validation text). */
const SAVE_REFUSALS: Record<string, string> = {
  DOCUMENT_EDITOR_PDF_EDITOR_FONT_UNAVAILABLE: "a font your edits use could not be embedded",
};

/**
 * QF-4404: what the Share dialog says when no link was made: whether the edits could not be saved (and why, with
 * the code for support) or the link itself was refused. Download keeps working either way.
 */
export function shareFailureMessage(error: Error, step: "saving" | "linking"): string {
  const raw = error.message || "";
  const code = /\(([A-Z][A-Z0-9_]{6,})\)/.exec(raw)?.[1] ?? null;
  const reason = code && SAVE_REFUSALS[code] ? `${SAVE_REFUSALS[code]} (${code})` : raw || "the request failed";
  return step === "saving"
    ? `Your edits could not be saved, so no link was made: ${reason}. Your edits are still here; Download gives you the edited PDF now.`
    : `The link could not be made: ${reason}.`;
}

export function expiryWords(iso: string): string {
  return displayDateTime(iso);
}

export type ShareState =
  | { kind: "confirm"; unsaved: number }
  | { kind: "working"; step: "saving" | "preparing" | "linking" }
  | { kind: "ready"; link: SharedLink }
  | { kind: "failed"; message: string }
  | { kind: "sign-in"; signInHref: string; signUpHref: string; kept: boolean };

export function PdfStudioShareDialog({ state, onConfirm, onClose }: { state: ShareState | null; onConfirm: () => void; onClose: () => void }) {
  const [copied, setCopied] = React.useState(false);
  React.useEffect(() => setCopied(false), [state]);
  const working = state?.kind === "working";
  return (
    <Dialog open={Boolean(state)} onOpenChange={(open) => { if (!open && !working) onClose(); }}>
      {/* QF-4405: relaxed spacing from the scale (20 px between blocks, 12 px between controls, 24 px padding); no line touches a button. */}
      <DialogContent className="grid max-w-lg gap-5 border-2 border-[var(--border-strong)] p-5 sm:p-6" data-ui="pdf-studio-share" data-state={state?.kind}>
        <DialogTitle className="flex items-center gap-2 pr-10 font-display text-[19px] font-bold text-[var(--text-primary)]"><Share2 size={18} aria-hidden="true" /> {state?.kind === "sign-in" ? "Sign in to share" : "Share for 24 hours"}</DialogTitle>
        {state?.kind === "sign-in" ? (
          <>
            <DialogDescription className="font-ui text-[14px] leading-6 text-[var(--text-secondary)]">A share link opens your PDF from your Documents, so it needs a free account. Download works without one.</DialogDescription>
            <p className="font-ui text-[13px] leading-5 text-[var(--text-secondary)]">{state.kept ? "Your edited PDF waits in this browser and opens in the editor after you sign in, ready to share." : "This browser cannot keep the file while you sign in: download it first, then open it in the editor after signing in."}</p>
            <div className="grid gap-3 sm:grid-cols-2">
              <Link href={state.signInHref} className={buttonVariants({ size: "lg" })} data-ui="pdf-studio-share-sign-in"><LogIn size={16} aria-hidden="true" /> Sign in</Link>
              <Link href={state.signUpHref} className={buttonVariants({ size: "lg", variant: "secondary" })}><UserRoundPlus size={16} aria-hidden="true" /> Sign up free</Link>
            </div>
          </>
        ) : null}
        {state?.kind === "confirm" ? (
          <>
            <DialogDescription className="font-ui text-[14px] leading-6 text-[var(--text-secondary)]">Anyone with the link can view and download this PDF for the next 24 hours. After that the link stops working. You can stop it sooner from secure links.</DialogDescription>
            {state.unsaved ? <p className="rounded-lg border border-[var(--border-default)] bg-[var(--bg-subtle)] px-3 py-2 font-ui text-[13px] leading-5 text-[var(--text-primary)]">Your {state.unsaved} unsaved edit{state.unsaved === 1 ? " is" : "s are"} saved first as a new version, and the link shares that version.</p> : null}
            <div className="flex flex-wrap justify-end gap-3 border-t border-[var(--border-default)] pt-4">
              <Button type="button" variant="ghost" onClick={onClose}>Cancel</Button>
              <Button type="button" onClick={onConfirm} data-ui="pdf-studio-share-create"><Share2 size={15} aria-hidden="true" /> {state.unsaved ? "Save and make the link" : "Make the link"}</Button>
            </div>
          </>
        ) : null}
        {state?.kind === "working" ? <p className="font-ui text-[14px] text-[var(--text-secondary)]" aria-live="polite" data-ui="pdf-studio-share-working" data-step={state.step}>{state.step === "saving" ? "Saving your edits as a new version…" : state.step === "preparing" ? "Preparing the saved version for viewing…" : "Making the link…"}</p> : null}
        {state?.kind === "failed" ? (
          <>
            <OperationFeedback state={{ tone: "error", title: "No link was made", message: state.message }} />
            <div className="flex justify-end border-t border-[var(--border-default)] pt-4"><Button type="button" variant="secondary" onClick={onClose}>Close</Button></div>
          </>
        ) : null}
        {state?.kind === "ready" ? (
          <>
            <DialogDescription className="font-ui text-[14px] leading-6 text-[var(--text-secondary)]">Anyone with this link can view and download the PDF until <strong className="text-[var(--text-primary)]" data-ui="pdf-studio-share-expiry" data-expires-at={state.link.expiresAt}>{expiryWords(state.link.expiresAt)}</strong> (24 hours).</DialogDescription>
            <div className="grid gap-3" data-ui="pdf-studio-share-link">
              <label htmlFor="pdf-studio-share-url" className="wf-field-label">Share link</label>
              <input id="pdf-studio-share-url" readOnly value={state.link.url} onFocus={(event) => event.currentTarget.select()} className="h-11 w-full min-w-0 rounded-lg border-2 border-[var(--border-strong)] bg-[var(--bg-surface)] px-3 font-mono text-[12.5px] text-[var(--text-primary)] outline-none focus-visible:border-[var(--border-brand)]" data-ui="pdf-studio-share-url" />
              <div className="flex flex-wrap gap-3">
                <Button type="button" data-ui="pdf-studio-share-copy" onClick={() => void copyLink(state.link.url).then(setCopied)}>
                  {copied ? <Check size={15} aria-hidden="true" /> : <Copy size={15} aria-hidden="true" />} {copied ? "Copied" : "Copy link"}
                </Button>
                <a href={state.link.url} target="_blank" rel="noopener noreferrer" className={buttonVariants({ variant: "secondary" })} data-ui="pdf-studio-share-visit"><ExternalLink size={15} aria-hidden="true" /> Open link</a>
              </div>
            </div>
            <div className="flex flex-wrap items-center justify-between gap-3 border-t border-[var(--border-default)] pt-4">
              {state.link.detailHref ? <Link href={state.link.detailHref} className="inline-flex min-h-9 items-center gap-1.5 font-ui text-[13px] font-semibold text-[var(--text-brand)] underline-offset-4 hover:underline" data-ui="pdf-studio-share-manage">Manage or stop the link <ExternalLink size={13} aria-hidden="true" /></Link> : <span />}
              <Button type="button" variant="secondary" onClick={onClose}>Done</Button>
            </div>
          </>
        ) : null}
      </DialogContent>
    </Dialog>
  );
}
