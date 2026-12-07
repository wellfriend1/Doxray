import { browserRequest } from "@/lib/browser-request";

export type SignatureLanding = {
  requestId: string;
  title: string;
  status: string;
  recipient: { id: string; name: string; maskedEmail: string; verificationState: string };
  authenticationMethod: string;
  expiresAt: string;
  /** Release 6 (QF-8504): a Team organisation's logo and colour (null without them). */
  branding?: { organisationName: string; logoUrl: string | null; color: string | null; ink: string | null } | null;
  /** QF-9272: the sender (Developer D1 and up) leaves out the Wellfriend mark in the page chrome (older cores omit it). */
  hideWellfriendMark?: boolean;
};

export type SignatureManifest = {
  request: { id: string; title: string; status: string; signingOrder: string; consentVersion: string; provider: string; expiresAt: string };
  document: { id: string; title: string; versionId: string; versionNumber: number; sha256: string; pageCount: number | null; documentUrl: string };
  recipient: { id: string; name: string; email: string; status: string; authenticationMethod: string; authenticationStrength: string };
  fields: Array<{ id: string; type: string; fieldName: string; label: string; page: number; xPercent: number; yPercent: number; widthPercent: number; heightPercent: number; required: boolean; status: string }>;
  qualifiedSignature: false;
  legalNotice: string;
  /** QF-6501/QF-6502: levels, the electronic records disclosure and notices (WELLFRIEND_ESIGN envelopes). */
  esign: SignatureEsignNotices | null;
};

export type SignatureEsignNotices = {
  level: "simple" | "advanced" | "organisation_seal";
  levelDescription: string;
  consentVersion: string;
  consentText: string;
  consentTextSha256: string;
  intentText: string;
  jurisdiction: { code: string; name: string; notice: string } | null;
  documentType: { code: string; label: string; warning: string | null } | null;
  secondFactor: "access_code" | "authenticator" | "sms" | null;
  secondFactorVerified: boolean;
  /** QF-6571: the masked mobile number the SMS code goes to. */
  secondFactorDestination?: string | null;
  sender: string;
};

/** A refused signing step, with the server's error code (QF-6507: the page explains a missing authenticator). */
export class SignatureStepError extends Error {
  constructor(message: string, readonly code: string | null) {
    super(message);
    this.name = "SignatureStepError";
  }
}

async function jsonOrError<T>(response: Response): Promise<T> {
  const payload = await response.json().catch(() => null) as { message?: unknown; code?: unknown } | null;
  if (!response.ok) throw new SignatureStepError(typeof payload?.message === "string" ? payload.message : "Something went wrong. Try again.", typeof payload?.code === "string" ? payload.code : null);
  return payload as T;
}

export function inspectSignatureRecipient(token: string) {
  return browserRequest("/api/document-platform/signatures/recipient/inspect", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ token }) }).then(jsonOrError<SignatureLanding>);
}

export function requestSignatureOtp(token: string) {
  return browserRequest("/api/document-platform/signatures/recipient/challenge", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ token }) }).then(jsonOrError<{ challengeSent: boolean; expiresAt: string; retryAfterSeconds: number }>);
}

export function verifySignatureOtp(token: string, code: string) {
  return browserRequest("/api/document-platform/signatures/recipient/verify", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ token, code }) }).then(jsonOrError<{ verified: true; expiresAt: string }>);
}

export function readSignatureManifest() {
  return browserRequest("/api/document-platform/signatures/recipient/manifest", { cache: "no-store" }).then(jsonOrError<SignatureManifest>);
}

/** QF-6571: text the signer a one-time code (advanced level, SMS second factor). */
export function sendSecondFactorCode() {
  return browserRequest("/api/document-platform/signatures/recipient/second-factor/send", { method: "POST", headers: { "Content-Type": "application/json" }, body: "{}" }).then(jsonOrError<{ sent: boolean; verified?: boolean; destination?: string; expiresAt?: string; retryAfterSeconds?: number }>);
}

/** QF-6501/QF-6507/QF-6571: the advanced level's second code: the sender's access code, an authenticator code or the SMS code. */
export function verifySecondFactor(code: string) {
  return browserRequest("/api/document-platform/signatures/recipient/second-factor", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ code }) }).then(jsonOrError<{ verified: true; verifiedAt: string }>);
}

export function completeSignature(input: { consentVersion: string; consentTextSha256?: string; legalName: string; values: Array<{ fieldId: string; value: string }> }) {
  return browserRequest("/api/document-platform/signatures/recipient/complete", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ ...input, consentAccepted: true }) }).then(jsonOrError<{ request: { id: string; status: string; signedSha256: string | null; signatureValidationState: string } | null; replay: boolean }>);
}

/** QF-3562: the verified signer declines to sign; the optional reason goes to the sender. */
export function declineSignature(input: { reason: string }) {
  const reason = input.reason.trim();
  return browserRequest("/api/document-platform/signatures/recipient/decline", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(reason ? { reason } : {}) }).then(jsonOrError<{ declined: true; declinedAt: string; request: { id: string; status: "DECLINED" } }>);
}

/** QF-6506: withdraw consent to electronic records; the envelope stops for this signer. */
export function withdrawSignatureConsent() {
  return browserRequest("/api/document-platform/signatures/recipient/withdraw-consent", { method: "POST", headers: { "Content-Type": "application/json" }, body: "{}" }).then(jsonOrError<{ declined: true; declinedAt: string; consentWithdrawn: true }>);
}

/** QF-6506: ask the sender for a paper copy; the envelope continues. */
export function requestPaperCopy() {
  return browserRequest("/api/document-platform/signatures/recipient/paper-copy", { method: "POST", headers: { "Content-Type": "application/json" }, body: "{}" }).then(jsonOrError<{ paperCopyRequested: true; requestedAt: string }>);
}
