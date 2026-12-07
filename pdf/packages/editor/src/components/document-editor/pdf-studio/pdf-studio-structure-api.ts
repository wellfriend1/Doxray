import { studioRequest as browserRequest } from "@/components/document-editor/pdf-studio/host-core";
import {
  nativePdfClientKey,
  type NativePdfSessionResponse,
  type ReplacementResponse,
} from "@/components/document-editor/native-pdf-editor-contracts";
import type { NativePdfBookmarkMutation } from "@/components/document-editor/native-pdf-bookmark-editor";
import type { NativePdfFormFieldCreation } from "@/components/document-editor/native-pdf-form-field-creator";
import type { NativePdfLinkMutation } from "@/components/document-editor/native-pdf-link-editor";
import type { NativePdfMetadataMutation } from "@/components/document-editor/native-pdf-metadata-editor";
import type { PdfBox, PdfEditableFormField, PdfEditableFormWidget } from "@/components/document-editor/native-pdf-editor-contracts";

/**
 * QF-9330: the document-structure edits PDF Studio makes on a saved document: form fields (create, value, label, options,
 * move, repair, delete), bookmarks, document properties and links. They are the edits the classic editor made, with the
 * same server routes, selectors and signature confirmation, so retiring the classic editor loses none of them. Each is
 * one request against a PDF session and creates one new version; Studio reopens on that version afterwards.
 */
export type StructureInspection = NonNullable<NativePdfSessionResponse["inspection"]>;
export type StructureSession = Readonly<{ id: string; inspection: StructureInspection }>;
export type StructureVersion = NonNullable<ReplacementResponse["version"]>;

/** What the dialog says after an edit, or why it failed (the words are the classic editor's). */
export type StructureEdit = Readonly<{
  resource: string;
  method: "POST" | "DELETE";
  /** The request body, without the signature confirmation and the idempotency key (they are added when it is sent). */
  body: Record<string, unknown>;
  keyPrefix: string;
  success: string;
  failure: Readonly<{ title: string; fallback: string; nextAction: string }>;
}>;

export type StructureResult = Readonly<{ version: StructureVersion; signatureEffect?: string; message: string }>;

/** The statement a person confirms before an edit that invalidates an existing signature. */
export const SIGNATURE_STATEMENT_VERSION = "wellfriend.pdf-signature-invalidation.v1";

const SIGNATURE_NOTE = "Existing signatures are no longer valid on the new version.";

export function signatureNote(effect: string | undefined) {
  return effect === "INVALIDATES_EXISTING_SIGNATURES" ? SIGNATURE_NOTE : null;
}

/** Opens a PDF session on a version of a document and reads what can be edited (the classic editor's opening call). */
export async function openStructureSession(documentId: string, versionId: string, signal?: AbortSignal): Promise<StructureSession> {
  const response = await browserRequest(`/api/document-platform/editor/documents/${encodeURIComponent(documentId)}/pdf-session`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ sourceVersionId: versionId, idempotencyKey: nativePdfClientKey("pdf_open") }),
    signal,
  });
  const payload = (await response.json().catch(() => ({}))) as NativePdfSessionResponse;
  if (!response.ok || !payload.session || !payload.inspection) throw new Error(payload.domainCode ?? "The editor could not open this version.");
  return { id: payload.session.id, inspection: payload.inspection };
}

/** Sends one edit and returns the new version. The body carries the signature confirmation when the document is signed. */
export async function applyStructureEdit(session: StructureSession, edit: StructureEdit, signatureConfirmed: boolean): Promise<StructureResult> {
  const response = await browserRequest(`/api/document-platform/editor/pdf-sessions/${encodeURIComponent(session.id)}/${edit.resource}`, {
    method: edit.method,
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      ...edit.body,
      signatureInvalidationConfirmation: session.inspection.signatures.requiresInvalidationConfirmation
        ? { confirmed: signatureConfirmed, statementVersion: SIGNATURE_STATEMENT_VERSION }
        : null,
      idempotencyKey: nativePdfClientKey(edit.keyPrefix),
    }),
  });
  const payload = (await response.json().catch(() => ({}))) as ReplacementResponse;
  if (!response.ok || !payload.version) throw new Error(payload.domainCode ?? edit.failure.fallback);
  return { version: payload.version, signatureEffect: payload.signatureEffect, message: edit.success };
}

const linkWord = { CREATE: "created", UPDATE: "updated", DELETE: "deleted" } as const;
const bookmarkWord = { CREATE: "created", UPDATE: "updated", MOVE: "moved", DELETE: "deleted with its child outline items" } as const;

export function linkEdit(mutation: NativePdfLinkMutation): StructureEdit {
  return {
    resource: "links",
    method: "POST",
    body: { mutation },
    keyPrefix: "pdf_link_edit",
    success: `The link was ${linkWord[mutation.kind]}. The original version is unchanged.`,
    failure: { title: "PDF link edit not applied", fallback: "The PDF link edit was not applied.", nextAction: "Reopen the current version and select the link or page again. Some links can't be changed here." },
  };
}

export function metadataEdit(mutation: NativePdfMetadataMutation): StructureEdit {
  return {
    resource: "metadata",
    method: "POST",
    body: { ...mutation },
    keyPrefix: "pdf_metadata_edit",
    success: mutation.xmpMode === "SYNC_BASIC_FIELDS" ? "The document properties were updated." : "The document properties were updated. Metadata written by other apps was kept.",
    failure: { title: "PDF metadata not edited", fallback: "The PDF metadata edit was not applied.", nextAction: "Reopen the current version and try again. Metadata written by other apps is kept as it is." },
  };
}

export function bookmarkEdit(mutation: NativePdfBookmarkMutation): StructureEdit {
  return {
    resource: "bookmarks",
    method: "POST",
    body: { mutation },
    keyPrefix: "pdf_bookmark_edit",
    success: `The bookmark was ${bookmarkWord[mutation.kind]}. The original version is unchanged.`,
    failure: { title: "PDF bookmark edit not applied", fallback: "The PDF bookmark edit was not applied.", nextAction: "Reopen the current version and select the bookmark again. Some bookmark lists can't be changed here." },
  };
}

export function fieldCreateEdit(creation: NativePdfFormFieldCreation): StructureEdit {
  return {
    resource: "form-fields",
    method: "POST",
    body: { ...creation },
    keyPrefix: "pdf_form_field_create",
    success: "The field was added to the page. The original version is unchanged.",
    failure: { title: "Field not created", fallback: "The field was not created.", nextAction: "Reopen the current version and check the field name, options, initial value and position on the page." },
  };
}

export function fieldValueEdit(field: PdfEditableFormField, value: string | null): StructureEdit {
  return {
    resource: "form-fields/values",
    method: "POST",
    body: { selector: field.selector, value },
    keyPrefix: "pdf_form_value_edit",
    success: "The field value was saved. The original version is unchanged.",
    failure: { title: "Field not updated", fallback: "The field value was not saved.", nextAction: "Reopen the current version and select the field again. Read-only fields, signature fields and values with non-Latin characters can't be changed here." },
  };
}

export function fieldGeometryEdit(field: PdfEditableFormField, widget: PdfEditableFormWidget, rectangle: PdfBox): StructureEdit {
  return {
    resource: "form-fields/geometry",
    method: "POST",
    body: { selector: field.selector, widget: widget.selector, rectangle },
    keyPrefix: "pdf_form_geometry_edit",
    success: "The field was moved or resized. The original version is unchanged.",
    failure: { title: "Field not moved", fallback: "The field was not moved.", nextAction: "Reopen the current version, select the field again, and keep it inside the page." },
  };
}

export function fieldLabelEdit(field: PdfEditableFormField, label: string | null): StructureEdit {
  return {
    resource: "form-fields/labels",
    method: "POST",
    body: { selector: field.selector, label },
    keyPrefix: "pdf_form_label_edit",
    success: "The field label was updated. The field name and value are unchanged.",
    failure: { title: "Label not updated", fallback: "The field label was not saved.", nextAction: "Reopen the current version, select the field again, and enter a different label of up to 512 characters." },
  };
}

export function fieldOptionsEdit(field: PdfEditableFormField, options: string[], value: string): StructureEdit {
  return {
    resource: "form-fields/options",
    method: "POST",
    body: { selector: field.selector, options, value },
    keyPrefix: "pdf_form_options_edit",
    success: "The dropdown options were updated. The original version is unchanged.",
    failure: { title: "Dropdown not updated", fallback: "The dropdown options were not saved.", nextAction: "Reopen the current version and select the dropdown again. Options must be unique, and the selected value must be one of them." },
  };
}

export function fieldRepairEdit(field: PdfEditableFormField): StructureEdit {
  return {
    resource: "form-fields/appearance-repair",
    method: "POST",
    body: { selector: field.selector },
    keyPrefix: "pdf_form_appearance_repair",
    success: "The field now displays its saved value. The original version is unchanged.",
    failure: { title: "Appearance not repaired", fallback: "The field appearance was not repaired.", nextAction: "Reopen the current version and select the field again. Fields that already display correctly don't need a repair." },
  };
}

export function fieldDeleteEdit(field: PdfEditableFormField): StructureEdit {
  return {
    resource: "form-fields",
    method: "DELETE",
    body: { selector: field.selector },
    keyPrefix: "pdf_form_field_delete",
    success: "The field was deleted from every page it was on. The original version is unchanged.",
    failure: { title: "Field not deleted", fallback: "The field was not deleted.", nextAction: "Reopen the current version and select the field again. Some fields can't be deleted here." },
  };
}
