"use client";

import * as React from "react";
import { StudioLink as Link } from "@/components/document-editor/pdf-studio/host";
import { FileSignature, LogIn, UserRoundPlus } from "lucide-react";

import { Button, buttonVariants } from "@/components/ui/button";
import { ChoiceList, type ChoiceListOption } from "@/components/ui/choice-list";
import { ConsentField } from "@/components/ui/consent-field";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { OperationFeedback, type OperationFeedbackState } from "@/components/ui/operation-feedback";
import { PremiumSelect } from "@/components/ui/premium-select";
import { Segmented } from "@/components/ui/segmented";
import { LEVEL_LABELS } from "@/components/dashboard/esign-choice-details";
import { planFeatureAction, planFeatureHint } from "@/lib/billing/plan-features";
import { formalitiesNote } from "@/components/dashboard/signature-request-adapter";
import { completeSignature, readSignatureManifest, verifySecondFactor, type SignatureManifest } from "@/components/signatures/signature-recipient-adapter";
import type { PdfEngineClient } from "@/components/document-editor/pdf-studio/pdf-engine-client";
import { SignatureForm } from "@/components/document-editor/pdf-studio/pdf-studio-dialogs";
import type { StudioSnippet } from "@/components/document-editor/pdf-studio/pdf-studio-prefill-panel";
import { VALIDATE_ON_OPEN, boxPercent, splitSignatureBox } from "@/components/document-editor/pdf-studio/pdf-studio-signatures";
import { cancelSelfSign, readSigningOptions, startSelfSign, type SigningOptions } from "@/components/document-editor/pdf-studio/pdf-studio-signing-api";
import type { EditorOperation, PdfRect } from "@/components/document-editor/pdf-studio/pdf-studio-types";

/** Where the certificate signature goes: the page and the box drawn (or the empty field chosen), in user space. */
/** `fieldName`: the PDF's own empty signature field ("Sign here"), signed in place (QF-9129). */
export type SignTarget = { page: number; rect: PdfRect; fieldName?: string };

/** A field the signing service fills in place: a top-level name of these characters. */
const IN_PLACE_FIELD = /^[A-Za-z0-9_-]{1,100}$/;

type Method = "simple" | "advanced" | "organisation_seal" | "legacy";
type Picture = { base64: string; width: number; height: number };
type Form = { method: Method; credentialId: string; jurisdiction: string; documentType: string; acknowledged: boolean; name: string; appearance: "details" | "picture"; picture: Picture | null };
type Step =
  | { kind: "setup" }
  | { kind: "draw" }
  | { kind: "working"; message: string }
  | { kind: "confirm"; requestId: string; manifest: SignatureManifest; saved: boolean }
  | { kind: "done" };

const METHOD_SUMMARIES: Record<Method, string> = {
  simple: "Your name and the time, sealed by Wellfriend so any change shows.",
  advanced: "A certificate issued to you for this signature, confirmed with the authenticator app on your account.",
  organisation_seal: "Your organisation's seal, applied in its name.",
  legacy: "Signed with your workspace's own certificate.",
};

function pngSize(base64: string): Promise<{ width: number; height: number }> {
  return new Promise((resolve) => {
    const image = new Image();
    image.onload = () => resolve({ width: image.naturalWidth || 480, height: image.naturalHeight || 160 });
    image.onerror = () => resolve({ width: 480, height: 160 });
    image.src = `data:image/png;base64,${base64}`;
  });
}

/**
 * QF-9122/QF-9125: sign the open PDF with a certificate, from Fill & Sign, with the choices the website's Signatures
 * offer (electronic signature, advanced electronic signature, organisation seal, the workspace's uploaded certificate;
 * the governing law and document type with their formalities). Pending edits are saved as a new version first (with
 * the signature picture, when one is chosen), that version is signed through the signing service, and the editor
 * reopens on the signed version, which it then validates. A PDF from this browser asks to sign in first.
 */
export function PdfStudioSignDialog({
  target,
  onClose,
  guest,
  engine,
  documentId,
  title,
  accountName,
  alreadySigned,
  unsaved,
  savedSignatures,
  prepare,
  onSigned,
}: {
  target: SignTarget | null;
  onClose: (saved: boolean) => void;
  /** A PDF from this browser: signing needs an account (the file is kept for after sign-in). */
  guest: { signInHref: string; signUpHref: string; keep: () => Promise<boolean> } | null;
  engine: PdfEngineClient | null;
  documentId: string;
  title: string;
  accountName: string | null;
  /** The PDF already carries signatures: a new one is added without changing what they signed. */
  alreadySigned: boolean;
  unsaved: number;
  savedSignatures: StudioSnippet[];
  /** Saves pending edits plus `extra` as a new version (none: the opened version); null when the save did not happen. */
  prepare: (extra: EditorOperation[]) => Promise<{ versionId: string; saved: boolean } | null>;
  onSigned: () => void;
}) {
  const [step, setStep] = React.useState<Step>({ kind: "setup" });
  const [options, setOptions] = React.useState<SigningOptions | null>(null);
  // The choices of the first step, and the confirmations of the second (one state each).
  const [form, setForm] = React.useState<Form>({ method: "simple", credentialId: "", jurisdiction: "", documentType: "commercial_contract", acknowledged: false, name: accountName ?? "", appearance: "details", picture: null });
  const [consent, setConsent] = React.useState({ disclosure: false, intent: false, code: "" });
  const update = (patch: Partial<Form>) => setForm((current) => ({ ...current, ...patch }));
  const { method, credentialId, jurisdiction, documentType, acknowledged, name, appearance, picture } = form;
  const { disclosure, intent, code } = consent;
  const [feedback, setFeedback] = React.useState<OperationFeedbackState | null>(null);
  const [kept, setKept] = React.useState<boolean | null>(null);
  const open = Boolean(target);

  React.useEffect(() => {
    if (!open) return;
    setStep({ kind: "setup" });
    setFeedback(null);
    setConsent({ disclosure: false, intent: false, code: "" });
    if (guest) {
      void guest.keep().then(setKept).catch(() => setKept(false));
      return;
    }
    const controller = new AbortController();
    void readSigningOptions(controller.signal).then((loaded) => {
      setOptions(loaded);
      const available = methodsOf(loaded).map((item) => item.value);
      setForm((current) => ({ ...current, method: available.includes(current.method) ? current.method : available[0] ?? "simple", credentialId: current.credentialId || loaded.credentials[0]?.id || "" }));
    });
    return () => controller.abort();
    // Read once per opening.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);
  React.useEffect(() => {
    if (accountName) setForm((current) => (current.name ? current : { ...current, name: accountName }));
  }, [accountName]);

  const methods = options ? methodsOf(options) : [];
  const legacy = method === "legacy";
  const catalog = options?.catalog ?? null;
  const formalities = legacy ? null : formalitiesNote(catalog, jurisdiction, documentType);
  const lawOptions = React.useMemo(() => (catalog?.jurisdictions ?? []).filter((item) => item.code !== "OTHER").map((item) => ({ value: item.code, label: item.name })).sort((a, b) => a.label.localeCompare(b.label)), [catalog]);
  const typeOptions = React.useMemo(() => (catalog?.documentTypes ?? []).map((item) => ({ value: item.code, label: item.label })), [catalog]);
  const law = catalog?.jurisdictions.find((item) => item.code === jurisdiction) ?? null;
  // QF-9129: an e-signature fills the chosen empty field itself, in its own box (the uploaded certificate signs over it).
  const inField = target?.fieldName && IN_PLACE_FIELD.test(target.fieldName) && !legacy ? target.fieldName : null;
  const usePicture = appearance === "picture" && !alreadySigned && !inField;
  const ready = Boolean(name.trim()) && (legacy ? Boolean(credentialId) : Boolean(catalog) && Boolean(jurisdiction) && (!formalities || acknowledged)) && (!usePicture || Boolean(picture));

  async function begin() {
    if (!target || !engine || !ready) return;
    setFeedback(null);
    let saved = false;
    try {
      const size = picture && usePicture ? picture : null;
      const boxes = splitSignatureBox(target.rect, size);
      const extra: EditorOperation[] = size && boxes.image ? [{ op: "addImage", page: target.page, rect: boxes.image, image: { mimeType: "image/png", base64: size.base64 } }] : [];
      setStep({ kind: "working", message: unsaved || extra.length ? "Saving your edits as a new version…" : "Preparing the signature…" });
      const prepared = await prepare(extra);
      if (!prepared) {
        setStep({ kind: "setup" });
        return;
      }
      saved = prepared.saved;
      const objects = await engine.pageObjects(target.page);
      const geometry = boxPercent(boxes.field, objects.mediaBox);
      setStep({ kind: "working", message: "Preparing the signature…" });
      const { requestId } = await startSelfSign({
        documentId,
        documentVersionId: prepared.versionId,
        title: title.replace(/\.pdf$/i, "").slice(0, 160) || "Document",
        provider: legacy ? "WELLFRIEND_NATIVE_PKCS12" : "WELLFRIEND_ESIGN",
        ...(legacy ? { providerCredentialId: credentialId } : { signatureLevel: method as "simple" | "advanced" | "organisation_seal", jurisdiction, documentType, ...(formalities ? { excludedDocumentAcknowledged: acknowledged } : {}) }),
        legalName: name.trim(),
        ...(inField ? { fieldName: inField } : {}),
        page: target.page,
        ...geometry,
        idempotencyKey: `editor-self-sign-${crypto.randomUUID()}`,
      });
      const manifest = await readSignatureManifest();
      setStep({ kind: "confirm", requestId, manifest, saved });
    } catch (error) {
      setStep({ kind: "setup" });
      setFeedback({ tone: "error", title: "Not signed", message: failure(error), action: planFeatureAction(error) });
      if (saved) onClose(true);
    }
  }

  async function sign() {
    if (step.kind !== "confirm") return;
    const { manifest } = step;
    const esign = manifest.esign;
    setFeedback(null);
    let confirmStep = step;
    try {
      if (esign?.secondFactor && !esign.secondFactorVerified) {
        setStep({ kind: "working", message: "Checking your code…" });
        await verifySecondFactor(code.trim());
        // The code is used once: a retry of the signing itself does not ask for it again.
        confirmStep = { ...step, manifest: { ...manifest, esign: { ...esign, secondFactorVerified: true } } };
      }
      setStep({ kind: "working", message: "Signing and sealing the document…" });
      const signatureField = manifest.fields.find((field) => field.type === "SIGNATURE");
      await completeSignature({
        consentVersion: esign ? esign.consentVersion : manifest.request.consentVersion,
        ...(esign ? { consentTextSha256: esign.consentTextSha256 } : {}),
        legalName: name.trim(),
        values: manifest.fields.map((field) => ({ fieldId: field.id, value: field === signatureField || field.type === "SIGNATURE" || field.type === "NAME" ? name.trim() : field.type === "DATE" ? new Date().toISOString().slice(0, 10) : "" })),
      });
      try {
        window.sessionStorage.setItem(VALIDATE_ON_OPEN, documentId);
      } catch {
        // The signature panel can still be validated by hand.
      }
      setStep({ kind: "done" });
      onSigned();
    } catch (error) {
      setStep(confirmStep);
      setFeedback({ tone: "error", title: "Not signed", message: failure(error) });
    }
  }

  function cancel() {
    if (step.kind === "working") return;
    if (step.kind === "confirm") void cancelSelfSign(step.requestId);
    onClose(step.kind === "confirm" ? step.saved : false);
  }

  return (
    <Dialog open={open} onOpenChange={(next) => (!next ? cancel() : undefined)}>
      {target ? (
        <DialogContent className="max-w-lg" data-ui="pdf-studio-sign-dialog" data-step={guest ? "sign-in" : step.kind}>
          <DialogTitle className="flex items-center gap-2 font-ui text-base font-semibold text-[var(--text-primary)]">
            <FileSignature size={18} aria-hidden="true" /> {guest ? "Sign in to sign with a certificate" : step.kind === "confirm" ? "Review and sign" : step.kind === "draw" ? "Draw or type your signature" : "Sign with a certificate"}
          </DialogTitle>
          {guest ? (
            <>
              <DialogDescription className="font-ui text-sm leading-6 text-[var(--text-secondary)]">A certificate signature is made by Wellfriend&apos;s signing service, so the PDF goes to your Documents first. That needs a free account; placing a drawn signature works without one.</DialogDescription>
              <p className="font-ui text-[13px] leading-5 text-[var(--text-secondary)]">{kept === null ? "Keeping your PDF in this browser…" : kept ? "Your PDF, with your edits, waits in this browser and opens in the editor after you sign in, ready to sign." : "This browser cannot keep the file while you sign in: download it first, then open it in the editor after signing in."}</p>
              <div className="grid gap-3 sm:grid-cols-2">
                <Link href={guest.signInHref} className={buttonVariants({ size: "lg" })} data-ui="sign-dialog-sign-in"><LogIn size={16} aria-hidden="true" /> Sign in</Link>
                <Link href={guest.signUpHref} className={buttonVariants({ size: "lg", variant: "secondary" })}><UserRoundPlus size={16} aria-hidden="true" /> Sign up free</Link>
              </div>
            </>
          ) : null}

          {!guest && step.kind === "setup" ? (
            <form
              className="grid max-h-[70vh] gap-4 overflow-y-auto pr-1"
              onSubmit={(event) => {
                event.preventDefault();
                void begin();
              }}
            >
              <DialogDescription className="font-ui text-sm text-[var(--text-secondary)]">{inField ? <>Your signature goes in the signature field <span className="font-semibold text-[var(--text-primary)]">{inField}</span> on page {target.page}.</> : <>Your signature goes in the box you chose on page {target.page}.</>}</DialogDescription>
              {options && !methods.length ? <OperationFeedback state={{ tone: "info", title: "Signing is not turned on here", message: "Ask your workspace admin to turn on signatures, then sign again." }} /> : null}
              {!options ? <p className="font-ui text-sm text-[var(--text-secondary)]" aria-live="polite">Loading the signing choices…</p> : null}
              {methods.length ? <ChoiceList name="signature-method" legend="How to sign" value={method} options={methods} onChange={(value) => update({ method: value })} /> : null}
              {legacy && options ? (
                <PremiumSelect label="Certificate" value={credentialId} onChange={(value) => update({ credentialId: value })} options={options.credentials.map((credential) => ({ value: credential.id, label: credential.label }))} />
              ) : null}
              {!legacy && catalog ? (
                <div className="grid gap-3 sm:grid-cols-2">
                  <PremiumSelect label="Governing law" value={jurisdiction} onChange={(value) => update({ jurisdiction: value })} options={lawOptions} placeholder="Choose a country" searchable required />
                  <PremiumSelect label="Document type" value={documentType} onChange={(value) => update({ documentType: value })} options={typeOptions} />
                </div>
              ) : null}
              {law && !legacy ? <p className="font-ui text-[12px] leading-5 text-[var(--text-secondary)]">{law.notice}</p> : null}
              {formalities ? <ConsentField id="editor-sign-formalities" checked={acknowledged} onCheckedChange={(value) => update({ acknowledged: value })} required>{formalities} I have checked the formalities that apply and confirm this document can be signed electronically.</ConsentField> : null}
              <label className="grid gap-1.5 font-ui text-[12px] font-semibold text-[var(--text-primary)]">
                Your legal name
                <Input value={name} maxLength={120} required onChange={(event) => update({ name: event.target.value })} autoComplete="name" />
              </label>
              {inField ? null : alreadySigned ? (
                <p className="font-ui text-[12px] leading-5 text-[var(--text-secondary)]">This PDF is already signed: your signature is added after the existing ones and leaves them valid. It shows your name, the time and the signature level.</p>
              ) : (
                <div className="grid gap-2">
                  <span className="font-ui text-[12px] font-semibold text-[var(--text-primary)]" id="editor-sign-appearance">Appearance</span>
                  <Segmented ariaLabel="Signature appearance" semantics="radio" value={appearance} onChange={(value) => update({ appearance: value })} options={[{ value: "details", label: "Name and details" }, { value: "picture", label: "With my signature" }]} />
                  {appearance === "picture" ? (
                    <div className="grid gap-2">
                      <div className="flex flex-wrap gap-2">
                        {savedSignatures.map((item) => (
                          <Button
                            key={item.id}
                            type="button"
                            variant="outline"
                            aria-pressed={picture?.base64 === item.value}
                            onClick={() => void pngSize(item.value).then((size) => update({ picture: { base64: item.value, ...size } }))}
                            className={`h-14 w-32 rounded-md border bg-white p-1 outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-brand)] ${picture?.base64 === item.value ? "border-[var(--border-brand)] ring-2 ring-[var(--border-brand)]" : "border-[var(--border-default)]"}`}
                          >
                            {/* eslint-disable-next-line @next/next/no-img-element -- a data URL of the person's own signature */}
                            <img src={`data:image/png;base64,${item.value}`} alt={item.label} className="size-full object-contain" />
                          </Button>
                        ))}
                        {picture && !savedSignatures.some((item) => item.value === picture.base64) ? (
                          <span className="h-14 w-32 rounded-md border border-[var(--border-brand)] bg-white p-1 ring-2 ring-[var(--border-brand)]">
                            {/* eslint-disable-next-line @next/next/no-img-element -- a data URL of the person's own signature */}
                            <img src={`data:image/png;base64,${picture.base64}`} alt="Your new signature" className="size-full object-contain" />
                          </span>
                        ) : null}
                      </div>
                      <Button type="button" size="sm" variant="secondary" className="justify-self-start" onClick={() => setStep({ kind: "draw" })}>Draw or type a signature</Button>
                      <p className="font-ui text-[12px] leading-5 text-[var(--text-secondary)]">Your signature sits in the top of the box, with your name, the time and the signature level under it.</p>
                    </div>
                  ) : null}
                </div>
              )}
              {method === "advanced" ? <p className="font-ui text-[12px] leading-5 text-[var(--text-secondary)]">You confirm with a code from the authenticator app on your account.</p> : null}
              {unsaved ? <p className="rounded-md border border-[var(--border-default)] bg-[var(--bg-subtle)] px-3 py-2 font-ui text-[12px] leading-5 text-[var(--text-primary)]">Your {unsaved} unsaved edit{unsaved === 1 ? " is" : "s are"} saved first as a new version, and that version is signed.</p> : null}
              {feedback ? <OperationFeedback state={feedback} /> : null}
              <div className="flex justify-end gap-2 border-t border-[var(--border-default)] pt-3">
                <Button type="button" variant="ghost" size="sm" onClick={cancel}>Cancel</Button>
                <Button type="submit" size="sm" disabled={!ready || !methods.length} data-ui="sign-dialog-continue">Continue</Button>
              </div>
            </form>
          ) : null}

          {!guest && step.kind === "draw" ? (
            <SignatureForm
              confirm="Use this signature"
              onDone={(value) => {
                if (value) update({ picture: { base64: value.base64, width: value.width, height: value.height } });
                setStep({ kind: "setup" });
              }}
            />
          ) : null}

          {!guest && step.kind === "working" ? <p className="font-ui text-sm text-[var(--text-secondary)]" aria-live="polite" data-ui="sign-dialog-working">{step.message}</p> : null}

          {!guest && step.kind === "confirm" ? (
            <form
              className="grid max-h-[70vh] gap-3 overflow-y-auto pr-1"
              onSubmit={(event) => {
                event.preventDefault();
                void sign();
              }}
            >
              {step.manifest.esign ? (
                <>
                  <DialogDescription className="font-ui text-sm text-[var(--text-secondary)]"><span className="font-semibold text-[var(--text-primary)]">{LEVEL_LABELS[step.manifest.esign.level] ?? step.manifest.esign.level}.</span> {step.manifest.esign.levelDescription}</DialogDescription>
                  {step.manifest.esign.jurisdiction ? <p className="font-ui text-[12px] leading-5 text-[var(--text-secondary)]"><span className="font-semibold text-[var(--text-primary)]">{step.manifest.esign.jurisdiction.name}: </span>{step.manifest.esign.jurisdiction.notice}</p> : null}
                  {step.manifest.esign.documentType?.warning ? <p role="note" className="rounded-md border border-[var(--status-warning-border)] bg-[var(--status-warning-bg)] p-2 font-ui text-[12px] leading-5">{step.manifest.esign.documentType.warning}</p> : null}
                  <div tabIndex={0} aria-label="Electronic records and signature disclosure" className="max-h-40 overflow-y-auto whitespace-pre-line rounded-md border border-[var(--border-default)] bg-[var(--bg-page)] p-3 font-ui text-[12px] leading-5 text-[var(--text-secondary)]">{step.manifest.esign.consentText}</div>
                  <ConsentField id="editor-sign-disclosure" checked={disclosure} onCheckedChange={(value) => setConsent((current) => ({ ...current, disclosure: value }))} required>I have read the disclosure above and agree to use electronic records and signatures for this document.</ConsentField>
                  {step.manifest.esign.secondFactor && !step.manifest.esign.secondFactorVerified ? (
                    <label className="grid gap-1.5 font-ui text-[12px] font-semibold text-[var(--text-primary)]">
                      Code from your authenticator app
                      <Input value={code} inputMode="numeric" autoComplete="one-time-code" maxLength={10} required onChange={(event) => setConsent((current) => ({ ...current, code: event.target.value }))} />
                    </label>
                  ) : null}
                </>
              ) : (
                <DialogDescription className="font-ui text-sm text-[var(--text-secondary)]">Signed with your workspace&apos;s certificate.</DialogDescription>
              )}
              <ConsentField id="editor-sign-intent" checked={intent} onCheckedChange={(value) => setConsent((current) => ({ ...current, intent: value }))} required>
                {step.manifest.esign ? step.manifest.esign.intentText : <>I have reviewed this exact document version, consent to use an electronic signature under {step.manifest.request.consentVersion}, and authorize Wellfriend to apply the signature now.</>}
              </ConsentField>
              <p className="font-ui text-[11px] leading-4 text-[var(--text-secondary)]">{step.manifest.legalNotice}</p>
              {feedback ? <OperationFeedback state={feedback} /> : null}
              {feedback && /authenticator/i.test(feedback.message ?? "") ? <Link href="/dashboard/account/security" className="font-ui text-[12px] font-semibold text-[var(--text-brand)] underline">Set up an authenticator app in account security</Link> : null}
              <div className="flex justify-end gap-2 border-t border-[var(--border-default)] pt-3">
                <Button type="button" variant="ghost" size="sm" onClick={cancel}>Cancel</Button>
                <Button type="submit" size="sm" disabled={!intent || (Boolean(step.manifest.esign) && (!disclosure || (Boolean(step.manifest.esign?.secondFactor) && !step.manifest.esign?.secondFactorVerified && code.trim().length < 6)))} data-ui="sign-dialog-sign">
                  <FileSignature size={14} aria-hidden="true" /> Sign
                </Button>
              </div>
            </form>
          ) : null}

          {!guest && step.kind === "done" ? <p className="font-ui text-sm text-[var(--text-secondary)]" aria-live="polite" data-ui="sign-dialog-done">Signed. Opening the signed version…</p> : null}
        </DialogContent>
      ) : null}
    </Dialog>
  );
}

function methodsOf(options: SigningOptions): ChoiceListOption<Method>[] {
  const levels = (options.catalog?.levels ?? []).filter((item) => item.available).map((item) => item.level);
  const list: ChoiceListOption<Method>[] = [];
  for (const level of ["simple", "advanced", "organisation_seal"] as const) {
    if (!levels.includes(level)) continue;
    if (level === "organisation_seal" && !(options.seal.enabled && options.seal.canManage)) continue;
    // QF-9271: the advanced level names the plans that include it.
    const hint = level === "advanced" ? planFeatureHint("advanced_esignature") : null;
    list.push({ value: level, label: LEVEL_LABELS[level], summary: hint ? `${METHOD_SUMMARIES[level]} Part of ${hint}.` : METHOD_SUMMARIES[level] });
  }
  if (options.credentials.length) list.push({ value: "legacy", label: LEVEL_LABELS.legacy, summary: METHOD_SUMMARIES.legacy });
  return list;
}

const STEP_MESSAGES: Record<string, string> = {
  SIGNATURE_AUTHENTICATOR_NOT_SET_UP: "Your account has no authenticator app yet. Set one up in account security, then sign again.",
  SIGNATURE_SECOND_FACTOR_INVALID: "That code did not match. Enter the current code from your authenticator app.",
  ORGANISATION_SEAL_NOT_ENABLED: "The organisation seal is not switched on. Turn it on in your organisation's settings, or choose another way to sign.",
  ORGANISATION_SEAL_FORBIDDEN: "Only an administrator of your organisation can apply its seal.",
};

function failure(error: unknown): string {
  const code = (error as { code?: string | null }).code ?? null;
  if (code && STEP_MESSAGES[code]) return STEP_MESSAGES[code];
  return (error as Error).message || "Something went wrong. Try again.";
}
