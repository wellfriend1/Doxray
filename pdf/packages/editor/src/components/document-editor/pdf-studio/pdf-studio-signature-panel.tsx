"use client";

import * as React from "react";
import { StudioLink as Link } from "@/components/document-editor/pdf-studio/host";
import { BadgeCheck, CircleHelp, CircleX, ExternalLink, FileSignature, LogIn, ShieldCheck, TriangleAlert, Users } from "lucide-react";

import { Button, buttonVariants } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { OperationFeedback } from "@/components/ui/operation-feedback";
import { Skeleton } from "@/components/ui/skeleton";
import { STATUS_LABELS, signatureTime, signatureSummary, type SignatureEntry, type SignatureStatus } from "@/components/document-editor/pdf-studio/pdf-studio-signatures";
import type { StudioSignatures } from "@/components/document-editor/pdf-studio/use-studio-signatures";
import { cn } from "@/lib/utils";

/* ------------------------------------------------------------------------------------------------------------------
 * Status marks
 * ---------------------------------------------------------------------------------------------------------------- */

export const STATUS_STYLE: Record<SignatureStatus, { icon: React.ComponentType<{ className?: string; size?: number }>; tone: string; badge: string }> = {
  unknown: { icon: CircleHelp, tone: "text-[var(--text-secondary)]", badge: "bg-[var(--bg-elevated)] text-[var(--text-secondary)] border-[var(--border-strong)]" },
  valid: { icon: BadgeCheck, tone: "text-[var(--text-success)]", badge: "bg-[var(--status-success-bg)] text-[var(--text-success)] border-[var(--status-success-border)]" },
  warning: { icon: TriangleAlert, tone: "text-[var(--text-warning)]", badge: "bg-[var(--status-warning-bg)] text-[var(--text-warning)] border-[var(--status-warning-border)]" },
  invalid: { icon: CircleX, tone: "text-[var(--text-danger)]", badge: "bg-[var(--status-danger-bg)] text-[var(--text-danger)] border-[var(--status-danger-border)]" },
};

export function SignatureStatusIcon({ status, className }: { status: SignatureStatus; className?: string }) {
  const { icon: Icon, tone } = STATUS_STYLE[status];
  return <Icon className={cn("shrink-0", tone, className)} aria-hidden="true" />;
}

/* ------------------------------------------------------------------------------------------------------------------
 * The bar over the canvas: "Signed, 2 signatures. Validate all"
 * ---------------------------------------------------------------------------------------------------------------- */

export function PdfStudioSignatureBar({ signatures, onOpenPanel }: { signatures: StudioSignatures; onOpenPanel: () => void }) {
  if (!signatures.signed) return null;
  const { text, tone } = signatureSummary(signatures.entries);
  const running = signatures.validation.running;
  return (
    <div className={cn("flex min-h-9 shrink-0 flex-wrap items-center gap-x-3 gap-y-1 border-b border-[var(--border-default)] px-3 py-1 font-ui text-[13px]", tone === "invalid" ? "bg-[var(--status-danger-bg)]" : tone === "warning" ? "bg-[var(--status-warning-bg)]" : tone === "valid" ? "bg-[var(--status-success-bg)]" : "bg-[var(--status-info-bg)]")} data-ui="pdf-studio-signature-bar" data-tone={tone}>
      <SignatureStatusIcon status={tone} className="size-4" />
      {/* The words keep a readable width; on a phone the actions wrap onto their own line. */}
      <span className="min-w-[min(100%,12rem)] flex-1 text-[var(--text-primary)]">
        {text}
        {signatures.editsAcknowledged() ? " Your edits change the signed content; saving makes a new version whose signatures no longer validate." : ""}
      </span>
      <div className="flex shrink-0 gap-2">
        <Button type="button" size="sm" variant="secondary" className="h-7" disabled={running} onClick={() => void signatures.validate(null)} data-ui="signature-validate-all">
          {running ? "Validating…" : "Validate all"}
        </Button>
        <Button type="button" size="sm" variant="ghost" className="h-7" onClick={onOpenPanel}>Signature panel</Button>
      </div>
    </div>
  );
}

/* ------------------------------------------------------------------------------------------------------------------
 * The rail's Signatures panel
 * ---------------------------------------------------------------------------------------------------------------- */

export function PdfStudioSignaturePanel({ signatures, onGoToField, onSign, onRequest, guest }: { signatures: StudioSignatures; onGoToField: (entry: SignatureEntry) => void; onSign: () => void; onRequest: () => void; guest: boolean }) {
  const { entries, loaded, validation } = signatures;
  return (
    <div className="flex min-h-0 flex-1 flex-col" data-ui="pdf-studio-signature-panel">
      <div className="flex h-9 shrink-0 items-center justify-between border-b border-[var(--border-subtle)] px-3">
        <h2 className="font-ui text-[12px] font-semibold text-[var(--text-primary)]">Signatures</h2>
        {entries.length ? <span className="font-ui text-[11px] tabular-nums text-[var(--text-tertiary)]">{entries.length}</span> : null}
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain p-1.5">
        {!loaded ? Array.from({ length: 2 }, (_, index) => <Skeleton key={index} className="my-2 h-12 w-full" />) : null}
        {loaded && signatures.windowed && !entries.length ? (
          <div className="grid gap-2 px-2 py-3">
            <p className="font-ui text-[12px] leading-5 text-[var(--text-secondary)]">This large document opens page by page, so its signatures are read by the full check.</p>
            <Button type="button" size="sm" variant="secondary" disabled={validation.running} onClick={() => void signatures.validate(null)}>{validation.running ? "Validating…" : "Validate signatures"}</Button>
          </div>
        ) : null}
        {loaded && !signatures.windowed && !entries.length ? <p className="px-3 py-4 font-ui text-[12px] leading-5 text-[var(--text-secondary)]">This PDF has no digital signatures yet. Sign it with a certificate or request signatures from others.</p> : null}
        {entries.length ? (
          <div className="flex items-center justify-between gap-2 px-2 pb-1.5 pt-1">
            <span className="font-ui text-[11px] text-[var(--text-tertiary)]">{guest ? "Checked in this browser" : "Click a signature to validate it"}</span>
            <Button type="button" size="sm" variant="ghost" className="h-7 px-2" disabled={validation.running} onClick={() => void signatures.validate(null)}>{validation.running ? "Validating…" : "Validate all"}</Button>
          </div>
        ) : null}
        <ul className="grid gap-0.5">
          {entries.map((entry) => (
            <li key={entry.key}>
              <Button
                type="button"
                variant="ghost"
                onClick={() => {
                  onGoToField(entry);
                  signatures.showDetails(entry.key);
                }}
                aria-label={`Signature ${entry.index}${entry.signer ? ` by ${entry.signer}` : ""}: ${STATUS_LABELS[entry.status]}. Show details`}
                className="h-auto w-full min-w-0 items-start justify-start gap-2 whitespace-normal px-2 py-1.5 text-left font-ui text-[12px] font-normal leading-[18px] text-[var(--text-primary)]"
                data-status={entry.status}
                data-ui="signature-row"
              >
                <SignatureStatusIcon status={entry.status} className="mt-0.5 size-4" />
                <span className="min-w-0 flex-1 text-left">
                  <span className="block truncate font-semibold">{entry.signer ?? `Signature ${entry.index}`}</span>
                  <span className="block text-[11px] text-[var(--text-secondary)]">{signatureTime(entry.signedAt)}</span>
                  {entry.reason ? <span className="block truncate text-[11px] text-[var(--text-secondary)]">Reason: {entry.reason}</span> : null}
                  {entry.location ? <span className="block truncate text-[11px] text-[var(--text-secondary)]">Location: {entry.location}</span> : null}
                  <span className={cn("block text-[11px] font-semibold", STATUS_STYLE[entry.status].tone)}>{validation.running && (validation.key === null || validation.key === entry.key) ? "Validating…" : STATUS_LABELS[entry.status]}</span>
                </span>
              </Button>
            </li>
          ))}
        </ul>
        {validation.error ? <p className="px-2 py-2 font-ui text-[11px] leading-4 text-[var(--text-danger)]">The full check did not finish: {validation.error} The browser check is shown.</p> : null}
      </div>
      <div className="grid shrink-0 gap-1.5 border-t border-[var(--border-subtle)] p-2">
        <Button type="button" size="sm" onClick={onSign} data-ui="signature-panel-sign"><FileSignature size={14} aria-hidden="true" /> Sign with a certificate</Button>
        <Button type="button" size="sm" variant="secondary" onClick={onRequest}><Users size={14} aria-hidden="true" /> Request signatures</Button>
      </div>
    </div>
  );
}

/* ------------------------------------------------------------------------------------------------------------------
 * Details: certificate, trust, time-stamp, changes, revocation and long-term validation
 * ---------------------------------------------------------------------------------------------------------------- */

function Section({ title, children }: { title: string; children: React.ReactNode }) {
  return (
    <section className="grid gap-1 border-t border-[var(--border-default)] pt-3">
      <h3 className="font-ui text-[12px] font-bold text-[var(--text-primary)]">{title}</h3>
      <div className="font-ui text-[13px] leading-5 text-[var(--text-secondary)]">{children}</div>
    </section>
  );
}

export function PdfStudioSignatureDetails({ signatures, signInHref }: { signatures: StudioSignatures; signInHref: string | null }) {
  const entry = signatures.entries.find((item) => item.key === signatures.details) ?? null;
  const detail = entry?.detail ?? null;
  const running = signatures.validation.running;
  const [opening, setOpening] = React.useState(false);

  async function viewSignedVersion() {
    if (!entry?.revisionEnd || !signatures.engine) return;
    setOpening(true);
    try {
      const bytes = await signatures.engine.revisionBytes(entry.revisionEnd);
      const url = URL.createObjectURL(new Blob([bytes as BlobPart], { type: "application/pdf" }));
      window.open(url, "_blank", "noopener");
      window.setTimeout(() => URL.revokeObjectURL(url), 60_000);
    } finally {
      setOpening(false);
    }
  }

  return (
    <Dialog open={Boolean(entry)} onOpenChange={(open) => (!open ? signatures.closeDetails() : undefined)}>
      {entry ? (
        <DialogContent className="max-w-lg" data-ui="signature-details" data-status={entry.status}>
          <DialogTitle className="flex items-center gap-2 font-ui text-base font-semibold text-[var(--text-primary)]">
            <SignatureStatusIcon status={entry.status} className="size-5" />
            {entry.signer ? `Signed by ${entry.signer}` : `Signature ${entry.index}`}
          </DialogTitle>
          <DialogDescription className="font-ui text-sm text-[var(--text-secondary)]">
            <span className={cn("font-semibold", STATUS_STYLE[entry.status].tone)}>{STATUS_LABELS[entry.status]}.</span>{" "}
            {detail?.summary ?? (running ? "Validating this signature…" : "Not checked yet.")}
          </DialogDescription>
          <div className="grid max-h-[60vh] gap-3 overflow-y-auto pr-1">
            <Section title="Signature">
              <dl className="grid grid-cols-[7rem_minmax(0,1fr)] gap-x-2 gap-y-0.5">
                <dt>Signed</dt><dd className="text-[var(--text-primary)]">{signatureTime(entry.signedAt)}</dd>
                {entry.reason ? <><dt>Reason</dt><dd className="text-[var(--text-primary)]">{entry.reason}</dd></> : null}
                {entry.location ? <><dt>Location</dt><dd className="text-[var(--text-primary)]">{entry.location}</dd></> : null}
                {entry.fieldName ? <><dt>Field</dt><dd className="break-all font-mono text-[12px] text-[var(--text-primary)]">{entry.fieldName}</dd></> : null}
              </dl>
            </Section>
            {detail ? (
              <>
                <Section title="Checks">
                  <ul className="grid gap-0.5">
                    {detail.checks.map((check) => (
                      <li key={check.label} className="flex items-center gap-2">
                        <SignatureStatusIcon status={check.ok === true ? "valid" : check.ok === false ? "invalid" : "unknown"} className="size-3.5" />
                        <span>{check.label}</span>
                      </li>
                    ))}
                  </ul>
                </Section>
                <Section title="Certificate and trust">
                  {detail.certificate ? (
                    <dl className="mb-1 grid grid-cols-[7rem_minmax(0,1fr)] gap-x-2 gap-y-0.5">
                      <dt>Issued to</dt><dd className="break-words text-[var(--text-primary)]">{detail.certificate.subject ?? "Not stated"}</dd>
                      <dt>Issued by</dt><dd className="break-words text-[var(--text-primary)]">{detail.certificate.issuer ?? "Not stated"}</dd>
                      <dt>Valid</dt><dd className="text-[var(--text-primary)]">{signatureTime(detail.certificate.notBefore)} to {signatureTime(detail.certificate.notAfter)}</dd>
                    </dl>
                  ) : null}
                  {detail.chain.length ? (
                    <ol className="mb-1 grid gap-0.5" aria-label="Certificate chain">
                      {detail.chain.map((link, index) => (
                        <li key={`${link.subject}:${index}`} style={{ paddingInlineStart: index * 12 }} className="text-[var(--text-primary)]">
                          {link.subject} {link.note ? <span className="text-[var(--text-tertiary)]">({link.note})</span> : null}
                        </li>
                      ))}
                    </ol>
                  ) : null}
                  <p>{detail.trust}</p>
                  {detail.by === "browser" && signInHref ? (
                    <Link href={signInHref} className={cn(buttonVariants({ size: "sm", variant: "secondary" }), "mt-2")}><LogIn size={14} aria-hidden="true" /> Sign in to check who signed</Link>
                  ) : null}
                </Section>
                <Section title="Signing time and time-stamp"><p>{detail.stamping}</p></Section>
                <Section title="Changes since signing">
                  <p>{detail.changes}</p>
                  {detail.changed && entry.revisionEnd && !signatures.windowed ? (
                    <Button type="button" size="sm" variant="secondary" className="mt-2" disabled={opening} onClick={() => void viewSignedVersion()} data-ui="signature-signed-version">
                      <ExternalLink size={14} aria-hidden="true" /> View the signed version
                    </Button>
                  ) : null}
                </Section>
                <Section title="Revocation and long-term validation">
                  <p>{detail.revocation}</p>
                  <p>{detail.longTerm}</p>
                </Section>
                {detail.notes.length ? <Section title="Notes"><ul className="list-disc pl-4">{detail.notes.map((note) => <li key={note}>{note}</li>)}</ul></Section> : null}
              </>
            ) : null}
            {running ? <p className="font-ui text-[12px] text-[var(--text-secondary)]" aria-live="polite">Checking certificate trust, revocation and time-stamp…</p> : null}
            {signatures.validation.error ? <OperationFeedback state={{ tone: "error", title: "The full check did not finish", message: `${signatures.validation.error} The browser check is shown.` }} /> : null}
          </div>
          <div className="flex justify-end gap-2 border-t border-[var(--border-default)] pt-3">
            <Button type="button" size="sm" variant="secondary" disabled={running} onClick={() => void signatures.validate(entry.key)}><ShieldCheck size={14} aria-hidden="true" /> Validate again</Button>
            <Button type="button" size="sm" onClick={signatures.closeDetails}>Done</Button>
          </div>
        </DialogContent>
      ) : null}
    </Dialog>
  );
}

/** QF-9123: the plain warning before the first edit of a signed PDF. */
export function PdfStudioSignedEditWarning({ signatures }: { signatures: StudioSignatures }) {
  const resolve = signatures.editWarning;
  const count = signatures.count;
  return (
    <Dialog open={Boolean(resolve)} onOpenChange={(open) => (!open ? resolve?.(false) : undefined)}>
      {resolve ? (
        <DialogContent className="max-w-md" data-ui="signed-edit-warning">
          <DialogTitle className="flex items-center gap-2 font-ui text-base font-semibold text-[var(--text-primary)]"><TriangleAlert className="size-5 text-[var(--text-warning)]" aria-hidden="true" /> This PDF is signed</DialogTitle>
          <DialogDescription className="font-ui text-sm leading-6 text-[var(--text-secondary)]">
            Editing changes what {count === 1 ? "the signer" : `the ${count} signers`} signed. Your edited PDF will not carry valid signatures: {count === 1 ? "its signature shows as invalid" : "they show as invalid"} once you save or download it. The signed version stays unchanged in the document&apos;s history.
          </DialogDescription>
          <div className="mt-2 flex justify-end gap-2">
            <Button type="button" variant="ghost" size="sm" onClick={() => resolve(false)}>Cancel</Button>
            <Button type="button" size="sm" onClick={() => resolve(true)} data-ui="signed-edit-continue">Edit anyway</Button>
          </div>
        </DialogContent>
      ) : null}
    </Dialog>
  );
}
