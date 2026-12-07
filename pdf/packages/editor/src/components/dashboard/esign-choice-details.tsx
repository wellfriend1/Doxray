import * as React from "react";

import type { EsignCatalog, SecondFactor } from "@/components/dashboard/signature-request-adapter";

/**
 * QF-7680: option lists carry short labels only; what the selected choice means is explained here, on the page,
 * beside the pickers.
 */

/** Short picker labels for each signature level. */
export const LEVEL_LABELS: Record<string, string> = {
  simple: "Electronic signature",
  advanced: "Advanced electronic signature",
  organisation_seal: "Organisation seal",
  legacy: "Uploaded certificate",
};

/** QF-6507/QF-6571/QF-7680: short picker labels for each second factor. */
export const SECOND_FACTOR_OPTIONS: Record<SecondFactor, { label: string }> = {
  access_code: { label: "Access code" },
  authenticator: { label: "Authenticator app" },
  sms: { label: "Text message code" },
};

/** What each second factor asks of the signer, shown beside the picker. */
export const SECOND_FACTOR_DETAILS: Record<SecondFactor, string> = {
  access_code: "You tell each signer a code by phone or message. They enter it before signing.",
  authenticator: "Each signer confirms with the authenticator app on their Wellfriend account, using the same email address.",
  sms: "Each signer gets a one-time code by text message on the mobile number you enter for them.",
};

/** What each signing order does, shown under the picker. */
export const SIGNING_ORDER_DETAILS: Record<string, string> = {
  PARALLEL: "Every signer gets their link at once and can sign in any order.",
  SEQUENTIAL: "Signers sign one after another, in the order listed. Each gets their link when the previous signer has signed.",
};

function DetailBlock({ term, children }: { term: string; children: React.ReactNode }) {
  return (
    <div className="grid gap-1 border-b border-[var(--border-default)] py-3 first:pt-0 last:border-b-0 last:pb-0">
      <dt className="font-mono text-[11px] font-bold uppercase tracking-[0.12em] text-[var(--text-tertiary)]">{term}</dt>
      <dd className="min-w-0 break-words font-ui text-[13px] font-semibold leading-5 text-[var(--text-primary)]">{children}</dd>
    </div>
  );
}

/** The details panel beside a group of pickers. */
export function ChoiceDetails({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <aside aria-label={label} data-ui="esign-choice-details" className="min-w-0 rounded-none border-2 border-[var(--border-default)] bg-[var(--bg-page)] p-4">
      <dl className="grid">{children}</dl>
    </aside>
  );
}

/** The selected signature level (and second factor) explained. */
export function LevelDetails({ catalog, level, secondFactor }: { catalog: EsignCatalog | null; level: string; secondFactor: SecondFactor | null }) {
  const description = level === "legacy"
    ? "Signs with the PKCS#12 certificate your workspace uploaded. Each signer verifies their email address with a one-time code."
    : catalog?.levels.find((item) => item.level === level)?.description ?? "";
  return (
    <ChoiceDetails label="About the selected signature level">
      <DetailBlock term={LEVEL_LABELS[level] ?? "Signature level"}>{description}</DetailBlock>
      {secondFactor ? <DetailBlock term={`Second factor: ${SECOND_FACTOR_OPTIONS[secondFactor].label}`}>{SECOND_FACTOR_DETAILS[secondFactor]}</DetailBlock> : null}
    </ChoiceDetails>
  );
}

/** The selected governing law and document type explained. */
export function LawDetails({ catalog, jurisdiction, documentType }: { catalog: EsignCatalog; jurisdiction: string; documentType: string }) {
  const law = catalog.jurisdictions.find((item) => item.code === jurisdiction) ?? null;
  const kind = catalog.documentTypes.find((item) => item.code === documentType) ?? null;
  const formalities = law ? law.excluded.flatMap((code) => catalog.documentTypes.find((item) => item.code === code)?.label ?? []) : [];
  return (
    <ChoiceDetails label="About the selected governing law and document type">
      {law ? (
        <DetailBlock term={law.name}>
          <span className="block">{law.notice}</span>
          {law.law ? <span className="mt-1 block text-[12px] text-[var(--text-secondary)]">Law: {law.law}</span> : null}
          {formalities.length ? <span className="mt-1 block text-[12px] text-[var(--text-secondary)]">Documents with their own signing formalities here: {formalities.join(", ")}.</span> : null}
        </DetailBlock>
      ) : (
        <DetailBlock term="Governing law">Choose the country whose law governs this document. You can search by name.</DetailBlock>
      )}
      {kind ? <DetailBlock term={kind.label}>{kind.warning ?? "Electronic signatures suit this document type in most countries."}</DetailBlock> : null}
    </ChoiceDetails>
  );
}
