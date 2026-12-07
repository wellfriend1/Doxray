/**
 * QF-9121 to QF-9127: digital signatures in the document editor (Fill & Sign), like Acrobat's signature panel.
 *
 * - Every signature of the opened PDF is listed (signer, time, reason, location) from the engine's own offline
 *   check (`verifySignatures` in the browser build: ByteRange, digest, CMS signature, coverage, certificate).
 * - A signature starts as "not checked yet" (question mark). Validating it (the field, its panel row or Validate all)
 *   gives one of four states: valid (green), valid with a problem (yellow: changed after signing, signer not
 *   trusted or not checked), invalid (red), or still unknown.
 * - Signed in, validation is the Signatures > Validate check (`/api/document-platform/signatures/validations`):
 *   certificate chain and trust, revocation, time-stamp and long-term validation. A PDF opened from this browser
 *   (no account) is checked in the browser only: integrity and coverage, and trust needs an account.
 */
import type { SignatureValidationView } from "@/components/dashboard/signature-validation-adapter";
import { displayDateTime } from "@/lib/display/format";
import type { PdfRect } from "@/components/document-editor/pdf-studio/pdf-studio-types";

export type SignatureStatus = "unknown" | "valid" | "warning" | "invalid";

/** The engine's `SignatureReport` (snake_case JSON), the fields the editor reads. */
export type EngineSignatureReport = {
  index: number;
  field_name: string | null;
  signer_name: string | null;
  signing_time: string | null;
  reason: string | null;
  location: string | null;
  contact_info?: string | null;
  sub_filter: string | null;
  digest_algorithm: string | null;
  validity: "valid" | "invalid" | "unsupported_algorithm" | "error";
  trust: "not_verified" | "trusted" | "untrusted" | "expired" | "revoked";
  coverage: "whole_file" | "modified_after_signing";
  status: "trusted" | "valid_untrusted" | "revoked" | "valid_but_modified" | "invalid" | "unsupported_algorithm" | "error";
  signed_revision_end: number | null;
  certificate: { subject: string; issuer: string; serial_hex: string; not_before: string; not_after: string } | null;
  ltv?: { pades_level?: string; timestamp_token_count?: number; dss_present?: boolean; embedded_ocsp_responses?: number; embedded_crls?: number; revocation_status?: string } | null;
  pades_ltv?: { timestamp_tokens?: Array<{ status?: string; gen_time?: string | null; tsa_subject?: string | null }> } | null;
  checks?: { byte_range_well_formed?: boolean; byte_range_covers_whole_file?: boolean; digest_matches?: boolean; cms_verified?: boolean; timestamp_present?: boolean; timestamp_verified?: boolean; ltv_material_present?: boolean } | null;
};

export type ServerSignatureRecord = SignatureValidationView["signatures"][number];

export type SignatureCheck = { label: string; ok: boolean | null };

/** What one validation found, in words, for the details dialog. */
export type SignatureDetail = {
  by: "browser" | "server";
  status: SignatureStatus;
  summary: string;
  checks: SignatureCheck[];
  certificate: { subject: string | null; issuer: string | null; serial: string | null; notBefore: string | null; notAfter: string | null } | null;
  chain: { subject: string; note: string | null }[];
  trust: string;
  stamping: string;
  changes: string;
  changed: boolean;
  revocation: string;
  longTerm: string;
  notes: string[];
};

export type SignatureEntry = {
  /** The field name, or `#index` for a signature without one. */
  key: string;
  index: number;
  fieldName: string | null;
  signer: string | null;
  signedAt: string | null;
  reason: string | null;
  location: string | null;
  /** End of the revision the signature covers (bytes of the opened file); "view the signed version". */
  revisionEnd: number | null;
  status: SignatureStatus;
  detail: SignatureDetail | null;
  /** The browser's own check, kept so a server validation can fall back to it. */
  browser: SignatureDetail | null;
};

/** The common name of an X.500 subject (`CN=…`), else the subject. */
export function commonName(subject: string | null | undefined): string | null {
  if (!subject) return null;
  const match = /(?:^|[,/]\s*)CN=([^,/]+)/i.exec(subject);
  return (match?.[1] ?? subject).trim() || null;
}

/** A PDF date (`D:YYYYMMDDHHmmSS±HH'mm'` or `Z`) as an ISO time; other strings pass through. */
export function pdfDate(raw: string | null | undefined): string | null {
  if (!raw) return null;
  const match = /^D?:?(\d{4})(\d{2})?(\d{2})?(\d{2})?(\d{2})?(\d{2})?([Zz+-])?(\d{2})?'?(\d{2})?'?/.exec(raw.trim());
  if (!match) return raw;
  const [, y, mo = "01", d = "01", h = "00", mi = "00", s = "00", sign, oh = "00", om = "00"] = match;
  const offset = !sign || sign === "Z" || sign === "z" ? "Z" : `${sign}${oh}:${om}`;
  const iso = `${y}-${mo}-${d}T${h}:${mi}:${s}${offset}`;
  return Number.isNaN(Date.parse(iso)) ? raw : new Date(iso).toISOString();
}

/** A signing, certificate or time-stamp time through the shared display formatter (the viewer's zone). */
export function signatureTime(iso: string | null | undefined): string {
  if (!iso) return "Not stated";
  return Number.isNaN(Date.parse(iso)) ? iso : displayDateTime(iso, { fallback: "Not stated" });
}

const PADES: Record<string, string> = { baseline_b: "PAdES B-B", baseline_t: "PAdES B-T", baseline_lt: "PAdES B-LT", baseline_lta: "PAdES B-LTA" };

/** The engine's offline check of one signature as the editor shows it (trust is not evaluated in the browser). */
export function engineDetail(report: EngineSignatureReport): SignatureDetail {
  const intact = report.validity === "valid";
  const changed = report.coverage === "modified_after_signing";
  const status: SignatureStatus = report.validity === "invalid" || report.status === "revoked" ? "invalid" : intact ? "warning" : "unknown";
  const timestamps = report.pades_ltv?.timestamp_tokens ?? [];
  const stamp = timestamps.find((token) => token.gen_time) ?? null;
  const level = report.ltv?.pades_level ? PADES[report.ltv.pades_level] ?? report.ltv.pades_level : null;
  return {
    by: "browser",
    status,
    summary: report.validity === "invalid"
      ? "The document changed in the signed part, or the signature is damaged. This signature is not valid."
      : report.validity === "valid"
        ? changed
          ? "The signature is intact for the version it signed. The document changed after signing."
          : "The signature is intact: nothing in the document changed since it was signed."
        : report.validity === "unsupported_algorithm"
          ? "This signature uses an algorithm the browser check does not read."
          : "This signature could not be read.",
    checks: [
      { label: "Signed byte ranges are well formed", ok: report.checks?.byte_range_well_formed ?? null },
      { label: "Digest of the signed bytes matches", ok: report.checks?.digest_matches ?? null },
      { label: "Signature verifies with the signer's certificate", ok: report.checks?.cms_verified ?? (intact ? true : null) },
      { label: "Covers the whole document", ok: report.checks?.byte_range_covers_whole_file ?? !changed },
    ],
    certificate: report.certificate
      ? { subject: report.certificate.subject, issuer: report.certificate.issuer, serial: report.certificate.serial_hex, notBefore: report.certificate.not_before, notAfter: report.certificate.not_after }
      : null,
    chain: report.certificate ? [{ subject: commonName(report.certificate.subject) ?? report.certificate.subject, note: "Signer" }, { subject: commonName(report.certificate.issuer) ?? report.certificate.issuer, note: "Issuer" }] : [],
    trust: "Who signed is checked against trusted certificate authorities with an account. This check covers integrity only.",
    stamping: stamp?.gen_time ? `Time-stamped ${signatureTime(pdfDate(stamp.gen_time) ?? stamp.gen_time)}${stamp.tsa_subject ? ` by ${commonName(stamp.tsa_subject)}` : ""}.` : report.checks?.timestamp_present ? "A time-stamp is present." : "No time-stamp: the signing time is the signer's own clock.",
    changes: changed ? "Content was added after this signature. View the signed version to see the document exactly as it was signed." : "No changes since signing.",
    changed,
    revocation: report.ltv?.embedded_ocsp_responses || report.ltv?.embedded_crls ? `Revocation information is embedded (${report.ltv.embedded_ocsp_responses ?? 0} OCSP, ${report.ltv.embedded_crls ?? 0} CRL).` : "No revocation information is embedded.",
    longTerm: level ? `${level}${report.ltv?.dss_present ? ", with validation material for long-term checks" : ""}.` : "Not stated.",
    notes: [],
  };
}

/** Signatures of a PDF from the engine's reports (one entry per PDF signature; a CMS with several signers counts once). */
export function entriesFromEngine(reports: EngineSignatureReport[]): SignatureEntry[] {
  const seen = new Set<number>();
  const entries: SignatureEntry[] = [];
  for (const report of reports) {
    if (seen.has(report.index)) continue;
    seen.add(report.index);
    const browser = engineDetail(report);
    entries.push({
      key: report.field_name ?? `#${report.index}`,
      index: report.index,
      fieldName: report.field_name,
      signer: report.signer_name || commonName(report.certificate?.subject) || null,
      signedAt: pdfDate(report.signing_time),
      reason: report.reason,
      location: report.location,
      revisionEnd: report.signed_revision_end,
      status: "unknown",
      detail: null,
      browser,
    });
  }
  return entries;
}

const SERVER_VALID = new Set(["VALID"]);
const SERVER_WARNING = new Set(["VALID_WITH_WARNINGS", "UNKNOWN_TRUST", "EXPIRED_CERTIFICATE", "DOCUMENT_MODIFIED"]);
const SERVER_INVALID = new Set(["INVALID", "REVOKED"]);

/** The four badge states from the Signatures > Validate state of one signature. */
export function serverStatus(record: Pick<ServerSignatureRecord, "state" | "modificationState">): SignatureStatus {
  if (SERVER_INVALID.has(record.state)) return "invalid";
  if (SERVER_VALID.has(record.state)) return record.modificationState === "DOCUMENT_MODIFIED" ? "warning" : "valid";
  if (SERVER_WARNING.has(record.state)) return "warning";
  return "unknown";
}

type Evidence = {
  coverage?: string;
  modificationLevel?: string;
  modificationReasons?: string[];
  validationTime?: string;
  validationTimeSource?: string;
  padesLevel?: string | null;
  ltvEnabled?: boolean;
  signatureTimestamp?: { time?: string | null; state?: string; authority?: string | null } | null;
  certificatePath?: { status?: string; chain?: { subject?: string; notAfter?: string }[]; trustSource?: string | null; trustListTerritory?: string | null; revocation?: { subject?: string; status?: string; source?: string | null; revokedAt?: string | null }[] } | null;
  trustProblem?: string | null;
  summary?: string | null;
  certificateExpiredNow?: boolean;
  eu?: { qualifiedCertificate?: boolean; signatureQualification?: string | null; trustedListProblem?: string | null } | null;
};

const TRUST_WORDS: Record<string, string> = {
  TRUSTED: "The signer's certificate chains to a trusted certificate authority.",
  UNKNOWN_TRUST: "The signer's certificate does not chain to a trusted certificate authority, so who signed is not confirmed.",
  UNKNOWN: "Whether the signer's certificate is trusted could not be decided.",
  REVOKED: "The signer's certificate was revoked.",
};

const MODIFICATION_WORDS: Record<string, string> = {
  UNMODIFIED: "No changes since signing.",
  PERMITTED_INCREMENTAL_UPDATE: "Changes after signing are ones the signature allows (later signatures, form filling or validation data).",
  DOCUMENT_MODIFIED: "The document changed after signing. View the signed version to see it exactly as it was signed.",
  UNKNOWN: "Whether the document changed after signing could not be decided.",
};

const STATE_WORDS: Record<string, string> = {
  VALID: "The signature is valid: the document is unchanged since signing and the signer's certificate is trusted.",
  VALID_WITH_WARNINGS: "The signature is valid, with the warnings below.",
  UNKNOWN_TRUST: "The signature is intact, but the signer's certificate is not from a trusted certificate authority.",
  EXPIRED_CERTIFICATE: "The signature is intact, but the signer's certificate has expired.",
  DOCUMENT_MODIFIED: "The signature is intact for the version it signed, but the document changed afterwards.",
  INVALID: "The signature is not valid: the signed content changed or the signature is damaged.",
  REVOKED: "The signer's certificate was revoked. This signature is not valid.",
  UNKNOWN: "The signature could not be fully checked.",
};

/** One signature of a Signatures > Validate result in the editor's words. */
export function serverDetail(record: ServerSignatureRecord): SignatureDetail {
  const evidence = (record.evidence ?? {}) as Evidence;
  const path = evidence.certificatePath ?? null;
  const status = serverStatus(record);
  const changed = record.modificationState === "DOCUMENT_MODIFIED" || record.modificationState === "PERMITTED_INCREMENTAL_UPDATE";
  const stamp = evidence.signatureTimestamp ?? null;
  const revocations = path?.revocation ?? [];
  const warnings = Array.isArray(record.warnings) ? (record.warnings as unknown[]).filter((item): item is string => typeof item === "string") : [];
  const trustSource = path?.trustSource === "EU_TRUSTED_LIST" ? `the EU trusted list${path.trustListTerritory ? ` (${path.trustListTerritory})` : ""}` : path?.trustSource === "APPROVED_ROOT" ? "an approved root authority" : null;
  return {
    by: "server",
    status,
    summary: STATE_WORDS[record.state] ?? "The signature was checked.",
    checks: [
      { label: "Signed byte ranges are well formed", ok: record.byteRangeValid },
      { label: "Digest of the signed bytes matches", ok: record.digestValid },
      { label: "Signature verifies with the signer's certificate", ok: record.cmsValid },
      { label: "Signer's certificate is trusted", ok: record.trustState === "TRUSTED" ? true : record.trustState === "REVOKED" ? false : null },
    ],
    certificate: record.certificate,
    chain: (path?.chain ?? []).map((link, index, all) => ({ subject: commonName(link.subject) ?? link.subject ?? "Certificate", note: index === 0 ? "Signer" : index === all.length - 1 ? (record.trustState === "TRUSTED" ? "Trusted root" : "Root") : "Intermediate" })),
    trust: `${TRUST_WORDS[record.trustState] ?? "Trust was not decided."}${trustSource && record.trustState === "TRUSTED" ? ` Trusted through ${trustSource}.` : ""}${evidence.trustProblem ? ` ${evidence.trustProblem}` : ""}${evidence.eu?.qualifiedCertificate ? " The certificate is a qualified certificate." : ""}`,
    stamping: stamp?.time ? `Time-stamped ${signatureTime(stamp.time)}${stamp.authority ? ` by ${commonName(stamp.authority)}` : ""}${stamp.state && stamp.state !== "VALID" ? ` (${stamp.state.toLowerCase().replaceAll("_", " ")})` : ""}.` : record.timestampState === "ABSENT" ? "No time-stamp: the signing time is the signer's own clock." : `Time-stamp: ${record.timestampState.toLowerCase().replaceAll("_", " ")}.`,
    changes: MODIFICATION_WORDS[record.modificationState] ?? "Not decided.",
    changed,
    revocation: revocations.length
      ? revocations.map((item) => `${commonName(item.subject) ?? "Certificate"}: ${(item.status ?? "unknown").toLowerCase().replaceAll("_", " ")}${item.source ? ` (${item.source.split(":")[0]})` : ""}`).join("; ")
      : record.revocationState === "GOOD" ? "Not revoked." : record.revocationState === "REVOKED" ? "Revoked." : "Revocation could not be checked.",
    longTerm: evidence.padesLevel ? `PAdES ${evidence.padesLevel}${evidence.ltvEnabled ? ", ready for long-term validation" : ""}.` : evidence.ltvEnabled ? "Ready for long-term validation." : "Not stated.",
    notes: warnings,
  };
}

/** Applies a Signatures > Validate result to the listed signatures (matched by field name, else by order). */
export function withServerResult(entries: SignatureEntry[], view: SignatureValidationView, only?: string): SignatureEntry[] {
  const records = view.signatures ?? [];
  const list = entries.length ? entries : records.map((record) => ({
    key: record.fieldName ?? `#${record.signatureIndex}`,
    index: record.signatureIndex,
    fieldName: record.fieldName,
    signer: commonName(record.certificate?.subject),
    signedAt: record.signingTime,
    reason: null,
    location: null,
    revisionEnd: null,
    status: "unknown" as SignatureStatus,
    detail: null,
    browser: null,
  }));
  return list.map((entry) => {
    if (only && entry.key !== only) return entry;
    const record = records.find((item) => item.fieldName && item.fieldName === entry.fieldName) ?? records.find((item) => item.signatureIndex === entry.index);
    if (!record) return entry;
    const detail = serverDetail(record);
    return { ...entry, signer: entry.signer ?? commonName(record.certificate?.subject), signedAt: entry.signedAt ?? record.signingTime, status: detail.status, detail };
  });
}

/** The bar's words: "Signed, 2 signatures." and how they stand. */
export function signatureSummary(entries: SignatureEntry[]): { text: string; tone: SignatureStatus } {
  const count = entries.length;
  const lead = `Signed, ${count} signature${count === 1 ? "" : "s"}.`;
  if (entries.some((entry) => entry.status === "invalid")) return { text: `${lead} At least one signature is not valid.`, tone: "invalid" };
  if (entries.every((entry) => entry.status === "valid")) return { text: `${lead} All signatures are valid.`, tone: "valid" };
  if (entries.some((entry) => entry.status === "unknown")) return { text: lead, tone: "unknown" };
  return { text: `${lead} At least one signature has a problem.`, tone: "warning" };
}

export const STATUS_LABELS: Record<SignatureStatus, string> = {
  unknown: "Not checked yet",
  valid: "Valid",
  warning: "Valid, with a problem",
  invalid: "Not valid",
};

/**
 * Where a box the person drew sits as the signing request's field geometry: its top-left corner and size in
 * percent of the page's MediaBox (QF-9128, the request contract's convention), page 1-based.
 */
export function boxPercent(rect: PdfRect, mediaBox: [number, number, number, number]) {
  const [x0, y0, x1, y1] = [Math.min(mediaBox[0], mediaBox[2]), Math.min(mediaBox[1], mediaBox[3]), Math.max(mediaBox[0], mediaBox[2]), Math.max(mediaBox[1], mediaBox[3])];
  const width = Math.max(1, x1 - x0);
  const height = Math.max(1, y1 - y0);
  const round = (value: number) => Math.round(value * 100) / 100;
  const w = Math.min(90, Math.max(4, (rect.width / width) * 100));
  const h = Math.min(80, Math.max(2, (rect.height / height) * 100));
  const x = Math.min(100 - w, Math.max(0, ((rect.x - x0) / width) * 100));
  const y = Math.min(100 - h, Math.max(0, ((y1 - (rect.y + rect.height)) / height) * 100));
  return { xPercent: round(x), yPercent: round(y), widthPercent: round(w), heightPercent: round(h) };
}

/**
 * With a drawn, typed or saved signature image the box is split: the image in its upper part (page content saved
 * with the version), the certificate signature's own lines (signer, time, level) below it, like Acrobat's.
 */
export function splitSignatureBox(rect: PdfRect, image: { width: number; height: number } | null): { image: PdfRect | null; field: PdfRect } {
  if (!image) return { image: null, field: rect };
  const fieldHeight = Math.max(18, rect.height * 0.42);
  const top = { x: rect.x, y: rect.y + fieldHeight, width: rect.width, height: Math.max(8, rect.height - fieldHeight) };
  const scale = Math.min(top.width / Math.max(1, image.width), top.height / Math.max(1, image.height));
  const width = image.width * scale;
  const height = image.height * scale;
  const round = (value: number) => Math.round(value * 100) / 100;
  return {
    image: { x: round(top.x), y: round(top.y + (top.height - height) / 2), width: round(width), height: round(height) },
    field: { x: rect.x, y: rect.y, width: rect.width, height: round(fieldHeight) },
  };
}

/** The flag that has the reopened editor validate the signature just made (QF-9125). */
export const VALIDATE_ON_OPEN = "wf.pdfStudio.validateSignatures";
