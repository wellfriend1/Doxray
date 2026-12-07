import { browserRequest } from "@/lib/browser-request";
import { planFeatureRequiredError } from "@/lib/billing/plan-features";

export type SigningCredentialView = {
  id: string;
  provider: string;
  label: string;
  certificateSha256: string | null;
  status: string;
  createdAt: string;
  revokedAt: string | null;
};

export type SigningRequestView = {
  id: string;
  title: string;
  status: string;
  signingOrder: string;
  consentVersion: string | null;
  provider: string;
  document: { id: string; title: string } | null;
  documentVersion: { id: string; versionNumber: number; sha256: string; pageCount: number | null } | null;
  sourceSha256: string;
  signedDocumentVersion: { id: string; versionNumber: number; sha256: string } | null;
  signedSha256: string | null;
  signatureValidationState: string;
  signatureValidationSummary: unknown;
  recipients: Array<{
    id: string;
    name: string;
    email: string;
    role: string;
    status: string;
    order: number;
    authenticationMethod: string;
    authenticationStrength: string;
    verificationState: string;
    viewedAt: string | null;
    verifiedAt: string | null;
    consentedAt: string | null;
    signedAt: string | null;
    signedSha256: string | null;
    evidenceSha256: string | null;
    validation: { id: string; status: string; overallState: string; completedAt: string | null } | null;
    fields: Array<{ id: string; type: string; fieldName: string | null; label: string | null; page: number; xPercent: number; yPercent: number; widthPercent: number; heightPercent: number; required: boolean; status: string }>;
  }>;
  events: Array<{ id: string; recipientId: string | null; actorType: string; eventType: string; authentication: unknown; metadata: unknown; previousHash: string | null; eventHash: string | null; createdAt: string }>;
  expiresAt: string;
  completedAt: string | null;
  cancelledAt: string | null;
  createdAt: string;
  updatedAt: string;
};

async function jsonOrError<T>(response: Response): Promise<T> {
  const payload = await response.json().catch(() => null) as { message?: unknown } | null;
  // QF-9271: a plan-feature refusal names the feature and the plan that includes it.
  if (!response.ok) throw planFeatureRequiredError(payload) ?? new Error(typeof payload?.message === "string" ? payload.message : "The sign request could not be completed. Try again.");
  return payload as T;
}

export async function createSigningCredential(input: { label: string; passphrase: string; certificate: File }) {
  const form = new FormData();
  form.set("label", input.label);
  form.set("passphrase", input.passphrase);
  form.set("certificate", input.certificate);
  return jsonOrError<{ credential: SigningCredentialView }>(await browserRequest("/api/document-platform/signatures/credentials", { method: "POST", body: form }));
}

export async function createSigningRequest(input: {
  documentId: string;
  documentVersionId: string;
  title: string;
  signingOrder: string;
  providerCredentialId?: string;
  /** QF-6501: a signature level instead of an uploaded certificate. */
  esign?: EsignChoice;
  recipients: Array<{ name: string; email: string; role: string; authenticationMethod: "EMAIL_OTP"; mobileNumber?: string }>;
  fields: Array<{ recipientEmail: string; type: "SIGNATURE"; fieldName: string; label: string; page: number; xPercent: number; yPercent: number; widthPercent: number; heightPercent: number; required: true }>;
}) {
  return jsonOrError<{ request: SigningRequestView; created: boolean }>(await browserRequest("/api/document-platform/signatures/requests", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      ...(({ esign, ...rest }) => rest)(input), expiresInDays: 14, idempotencyKey: `signature-request-${crypto.randomUUID()}`,
      ...(input.esign
        ? { ...input.esign, provider: "WELLFRIEND_ESIGN", consentVersion: "wellfriend-esign-consent/v2" }
        : { provider: "WELLFRIEND_NATIVE_PKCS12", consentVersion: "wellfriend-signature-consent/v1" }),
    }),
  }));
}

export async function cancelSigningRequest(requestId: string) {
  return jsonOrError<SigningRequestView>(await browserRequest(`/api/document-platform/signatures/requests/${encodeURIComponent(requestId)}`, { method: "DELETE" }));
}

export type EsignChoice = {
  signatureLevel: "simple" | "advanced" | "organisation_seal";
  jurisdiction: string;
  documentType: string;
  secondFactor?: SecondFactor;
  accessCode?: string;
  excludedDocumentAcknowledged?: boolean;
};

/** QF-7680: a governing law (every country, plus EU and OTHER) as the catalog serves it. */
export type EsignJurisdiction = {
  code: string;
  name: string;
  /** The e-signature statute, when researched. */
  law: string | null;
  /** One short sentence on what electronic signatures do there. */
  notice: string;
  /** Document-type codes that need extra formalities there. */
  excluded: string[];
  /** What those types usually need there; `null` uses the type's own `formality`. */
  requirement: string | null;
};

export type EsignDocumentType = { code: string; label: string; commonlyExcluded: boolean; warning: string | null; formality: string | null };

export type EsignCatalog = {
  levels: Array<{ level: string; available: boolean; description: string }>;
  jurisdictions: EsignJurisdiction[];
  documentTypes: EsignDocumentType[];
};

function jurisdictionHasData(law: EsignJurisdiction) {
  return Boolean(law.law) || law.excluded.length > 0;
}

/**
 * QF-7680: the formalities sentence for the chosen law and document type, or `null` when none is needed. A
 * researched law asks for its own `excluded` types; a law with no data asks for every commonly excluded type.
 * Mirrors `acknowledgement_required` / `formalities_note` in wf-esign `disclosure.rs`, so the server asks for
 * `excludedDocumentAcknowledged` exactly when this returns a sentence.
 */
export function formalitiesNote(catalog: EsignCatalog | null, jurisdictionCode: string, documentTypeCode: string): string | null {
  const kind = catalog?.documentTypes.find((item) => item.code === documentTypeCode);
  if (!catalog || !kind) return null;
  const law = catalog.jurisdictions.find((item) => item.code === jurisdictionCode) ?? null;
  const researched = law ? jurisdictionHasData(law) : false;
  const required = researched && law ? law.excluded.includes(kind.code) : kind.commonlyExcluded;
  if (!required) return null;
  const needs = law?.requirement ?? kind.formality ?? "its own signing formalities";
  return `${law?.name ?? "The chosen law"}: ${kind.label} ${researched ? "usually needs" : "often needs"} ${needs}.`;
}

/** QF-6501: the levels, jurisdictions and document types the server accepts. */
export async function readEsignCatalog() {
  return jsonOrError<EsignCatalog>(await browserRequest("/api/esign/levels", { cache: "no-store" }));
}

/** QF-6507/QF-6571: the advanced signature's second factors. */
export type SecondFactor = "access_code" | "authenticator" | "sms";

/** `+`, a country code and the number, digits only (E.164). */
export const E164_PATTERN = /^\+[1-9]\d{7,14}$/;

/** A typed mobile number without spaces, dashes, dots or brackets. */
export function normaliseMobileNumber(value: string) {
  return value.replace(/[\s().-]/g, "");
}

/**
 * QF-6571: the second factors the sender may choose now. Text messages are offered only while a text message
 * connector is switched on; a failed read offers the two that always work.
 */
export async function readSecondFactorOptions(): Promise<SecondFactor[]> {
  try {
    const payload = await jsonOrError<{ options?: unknown }>(await browserRequest("/api/document-platform/signatures/second-factor-options", { cache: "no-store" }));
    const options = Array.isArray(payload.options) ? payload.options.filter((item): item is SecondFactor => item === "access_code" || item === "authenticator" || item === "sms") : [];
    return options.length ? options : ["access_code", "authenticator"];
  } catch {
    return ["access_code", "authenticator"];
  }
}
