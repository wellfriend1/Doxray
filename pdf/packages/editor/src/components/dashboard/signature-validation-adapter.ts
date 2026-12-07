import { browserRequest } from "@/lib/browser-request";

export type SignatureDocumentChoice = {
  id: string;
  title: string;
  version: {
    id: string;
    sha256: string;
    signatureRiskState: string;
  };
};

/** QF-7680: the workspace's PDF documents (from the document picker read), as the signature pickers list them. */
export function pdfDocumentChoices(documents: { items: Array<{ id: string; title: string; currentVersion?: { id: string; mimeType: string; sha256: string; signatureRiskState: string } | null }> }): SignatureDocumentChoice[] {
  return documents.items.flatMap((document) => document.currentVersion?.mimeType === "application/pdf" ? [{ id: document.id, title: document.title, version: { id: document.currentVersion.id, sha256: document.currentVersion.sha256, signatureRiskState: document.currentVersion.signatureRiskState } }] : []);
}

type SignatureEvidenceRecord = {
  id: string;
  signatureIndex: number;
  fieldName: string | null;
  state: string;
  byteRangeValid: boolean;
  digestAlgorithm: string | null;
  digestValid: boolean | null;
  cmsValid: boolean | null;
  certificate: {
    subject: string | null;
    issuer: string | null;
    serial: string | null;
    notBefore: string | null;
    notAfter: string | null;
  };
  signingTime: string | null;
  timestampState: string;
  revocationState: string;
  trustState: string;
  modificationState: string;
  warnings: unknown;
  /** Engine evidence: validation time, signature level, long-term validation, certification, EU qualification. */
  evidence?: Record<string, unknown> | null;
};

export type SignatureValidationView = {
  id: string;
  document: { id: string; title: string };
  documentVersion: {
    id: string;
    versionNumber: number;
    sha256: string;
    signatureRiskState: string;
  };
  status: string;
  overallState: string;
  validator: string;
  validatorVersion: string;
  trustPolicy: unknown;
  summary: unknown;
  inputSha256: string;
  evidenceSha256: string | null;
  evidenceStorageObjectId: string | null;
  jobId: string | null;
  signatures: SignatureEvidenceRecord[];
  createdAt: string;
  startedAt: string | null;
  completedAt: string | null;
};

async function responseMessage(response: Response) {
  try {
    const payload = await response.json() as { error?: { message?: string }; message?: string };
    return payload.error?.message || payload.message || "The signature check did not go through. Try again in a moment.";
  } catch {
    return "The signature check did not go through. Try again in a moment.";
  }
}

export async function createSignatureValidation(input: { documentId: string; documentVersionId: string }) {
  const response = await browserRequest("/api/document-platform/signatures/validations", {
    method: "POST",
    credentials: "same-origin",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      documentId: input.documentId,
      documentVersionId: input.documentVersionId,
      idempotencyKey: `dashboard-${Date.now()}-${crypto.randomUUID()}`,
    }),
  });
  if (!response.ok) throw new Error(await responseMessage(response));
  return response.json() as Promise<{ validation: SignatureValidationView }>;
}

export async function readSignatureValidation(validationId: string) {
  const response = await browserRequest(`/api/document-platform/signatures/validations/${encodeURIComponent(validationId)}`, {
    credentials: "same-origin",
    cache: "no-store",
  });
  if (!response.ok) throw new Error(await responseMessage(response));
  return response.json() as Promise<SignatureValidationView>;
}
