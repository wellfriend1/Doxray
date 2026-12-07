/**
 * QF-9125: the server calls behind the editor's certificate signature and validation. Signing is the website's own
 * signing request (`wf-fill-sign`), with the signed-in account as its one signer (`POST …/signatures/self-sign`),
 * then the signer routes every signer uses (manifest, second factor, complete). Validation is the Signatures >
 * Validate check of a saved version.
 */
import { studioRequest as browserRequest } from "@/components/document-editor/pdf-studio/host-core";
import { planFeatureRefusalText } from "@/lib/billing/plan-features";
import { readEsignCatalog, type EsignCatalog, type SigningCredentialView } from "@/components/dashboard/signature-request-adapter";
import { createSignatureValidation, readSignatureValidation, type SignatureValidationView } from "@/components/dashboard/signature-validation-adapter";

export type SigningOptions = {
  catalog: EsignCatalog | null;
  /** The workspace's uploaded certificates that can sign. */
  credentials: SigningCredentialView[];
  /** Whether the organisation seal is switched on (and this person may apply it). */
  seal: { enabled: boolean; canManage: boolean };
};

/** Levels, governing laws, document types, uploaded certificates and the seal, read in parallel; each may be missing. */
export async function readSigningOptions(signal?: AbortSignal): Promise<SigningOptions> {
  const [catalog, credentials, seal] = await Promise.allSettled([
    readEsignCatalog(),
    browserRequest("/api/document-platform/signatures/credentials", { cache: "no-store", signal }).then(async (response) => (response.ok ? ((await response.json()) as { items?: SigningCredentialView[] }).items ?? [] : [])),
    browserRequest("/api/document-platform/signatures/organisation-seal", { cache: "no-store", signal }).then(async (response) => (response.ok ? ((await response.json()) as { enabled?: boolean; canManage?: boolean }) : {})),
  ]);
  const sealValue = seal.status === "fulfilled" ? seal.value : {};
  return {
    catalog: catalog.status === "fulfilled" ? catalog.value : null,
    credentials: credentials.status === "fulfilled" ? credentials.value.filter((credential) => credential.status === "ACTIVE") : [],
    seal: { enabled: Boolean(sealValue.enabled), canManage: Boolean(sealValue.canManage) },
  };
}

export type SelfSignInput = {
  documentId: string;
  documentVersionId: string;
  title: string;
  provider: "WELLFRIEND_ESIGN" | "WELLFRIEND_NATIVE_PKCS12";
  providerCredentialId?: string;
  signatureLevel?: "simple" | "advanced" | "organisation_seal";
  jurisdiction?: string;
  documentType?: string;
  excludedDocumentAcknowledged?: boolean;
  legalName: string;
  /** QF-9129: the PDF's own empty signature field, signed in place. */
  fieldName?: string;
  page: number;
  xPercent: number;
  yPercent: number;
  widthPercent: number;
  heightPercent: number;
  idempotencyKey: string;
};

export class SigningStepError extends Error {
  constructor(message: string, readonly code: string | null) {
    super(message);
    this.name = "SigningStepError";
  }
}

/** Creates the one-signer request for this account and opens its signing session (a cookie). */
export async function startSelfSign(input: SelfSignInput): Promise<{ requestId: string; created: boolean }> {
  const response = await browserRequest("/api/document-platform/signatures/self-sign", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(input) });
  const payload = (await response.json().catch(() => null)) as { request?: { id?: string }; created?: boolean; message?: string; code?: string } | null;
  // QF-9271: a plan-feature refusal names the feature and the plan that includes it.
  if (!response.ok || !payload?.request?.id) throw new SigningStepError(planFeatureRefusalText(payload) ?? payload?.message ?? "The signature could not be started. Try again.", payload?.code ?? null);
  return { requestId: payload.request.id, created: Boolean(payload.created) };
}

/** Signs nothing and leaves no open request behind (Cancel after the request was made). */
export async function cancelSelfSign(requestId: string) {
  await browserRequest(`/api/document-platform/signatures/requests/${encodeURIComponent(requestId)}`, { method: "DELETE" }).catch(() => undefined);
}

const POLL_MS = 2000;
const POLL_TRIES = 45;

/**
 * The Signatures > Validate check of a saved version: started, then read every 2 s until it completes (about 90 s
 * at most, as the Validate page waits).
 */
export async function validateSavedVersion(documentId: string, versionId: string, signal?: AbortSignal): Promise<SignatureValidationView> {
  let { validation } = await createSignatureValidation({ documentId, documentVersionId: versionId });
  for (let attempt = 0; attempt < POLL_TRIES && validation.status !== "COMPLETED" && validation.status !== "FAILED"; attempt += 1) {
    await new Promise((resolve) => window.setTimeout(resolve, POLL_MS));
    if (signal?.aborted) throw new Error("Stopped.");
    validation = await readSignatureValidation(validation.id);
  }
  if (validation.status === "FAILED") throw new Error("The signature check could not finish. Try again in a moment.");
  if (validation.status !== "COMPLETED") throw new Error("The signature check is taking longer than usual. Try Validate again in a minute.");
  return validation;
}
