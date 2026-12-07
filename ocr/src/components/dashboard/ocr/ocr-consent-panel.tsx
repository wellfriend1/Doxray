"use client";

import * as React from "react";
import { Check } from "lucide-react";

import { Alert } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { ConsentField } from "@/components/ui/consent-field";
import { PendingAction } from "@/components/ui/pending-action";
import { acceptOcrConsent, ocrIdempotencyKey, OcrRequestError, type OcrConsent } from "@/lib/ocr/api";
import { type OcrAgreement, ocrConsentParagraphs } from "@/lib/ocr/consent";
import { ocrErrorMessage } from "@/lib/ocr/errors";

/**
 * The OCR AI-processing agreement before a first upload (architecture §14.4), shown only while
 * `ocrConsentNeeded` returns it: the full text as the API serves it, then the shared `ConsentField` with the
 * owner's acceptance line. Accepting names the version and text hash shown; when the agreement changed in the
 * meantime the API answers `consent_required` and the panel reads the current one.
 */
export function OcrConsentPanel({ agreement, onAccepted, onChanged }: { agreement: OcrAgreement; onAccepted: (consent: OcrConsent) => void; onChanged: () => void }) {
  const [checked, setChecked] = React.useState(false);
  const [pending, setPending] = React.useState(false);
  const [failure, setFailure] = React.useState<string | null>(null);
  const intent = React.useRef<string | null>(null);
  const paragraphs = ocrConsentParagraphs(agreement.text);

  // A different agreement (a new version, or edited text) is a new decision: the box starts unticked again.
  const shownKey = `${agreement.agreement_version}:${agreement.text_sha256}`;
  const [shown, setShown] = React.useState(shownKey);
  if (shown !== shownKey) {
    setShown(shownKey);
    setChecked(false);
  }

  async function submit(event: React.FormEvent) {
    event.preventDefault();
    if (!checked || pending) return;
    intent.current ??= ocrIdempotencyKey();
    setPending(true);
    setFailure(null);
    try {
      const consent = await acceptOcrConsent({ agreement_version: agreement.agreement_version, text_sha256: agreement.text_sha256 }, intent.current);
      intent.current = null;
      onAccepted(consent);
    } catch (error) {
      if (error instanceof OcrRequestError) intent.current = null;
      if (error instanceof OcrRequestError && error.code === "consent_required") {
        setFailure("This agreement was updated. Read the current version and accept it.");
        onChanged();
      } else {
        setFailure(ocrErrorMessage(error));
      }
    } finally {
      setPending(false);
    }
  }

  return (
    <form onSubmit={(event) => void submit(event)} className="grid min-w-0 gap-4" aria-labelledby="ocr-consent-title">
      <div className="grid min-w-0 gap-1">
        <h3 id="ocr-consent-title" className="font-display text-[17px] font-bold text-[var(--text-primary)]">Processing agreement</h3>
        <p className="font-ui text-[12px] font-semibold text-[var(--text-secondary)]">
          Version <span className="font-mono">{agreement.agreement_version}</span>. Accept it before your first job; you are asked again only when it changes.
        </p>
      </div>
      <div data-ocr-consent-text className="grid min-w-0 gap-3 rounded-lg border border-[var(--border-default)] bg-[var(--bg-page)] p-4 font-ui text-[13px] font-medium leading-6 text-[var(--text-primary)]">
        {paragraphs.map((paragraph, index) => (
          <p key={index} className="whitespace-pre-line break-words">{paragraph}</p>
        ))}
      </div>
      <ConsentField id="ocr-consent" name="ocr-consent" checked={checked} onCheckedChange={setChecked} required disabled={pending}>
        {agreement.accept_label}
      </ConsentField>
      {failure ? <Alert tone="danger">{failure}</Alert> : null}
      <div>
        <PendingAction pending={pending} pendingLabel="Saving your acceptance">
          <Button type="submit" disabled={!checked || pending}>
            <Check size={15} aria-hidden="true" /> {pending ? "Saving…" : "Accept and continue"}
          </Button>
        </PendingAction>
      </div>
    </form>
  );
}
