/**
 * Autosave of the unsaved operation list, per document version, in this
 * browser (IndexedDB: operation lists can carry inline images). A draft is
 * only offered back for the exact version it was recorded against. Every
 * access is guarded: a private window or blocked storage just means no draft.
 */
import type { EditorOperation } from "@/components/document-editor/pdf-studio/pdf-studio-types";

const DB = "wellfriend-pdf-studio";
const STORE = "drafts";

export type PdfStudioDraft = { key: string; documentId: string; versionId: string; operations: EditorOperation[]; savedAt: string };

function open(): Promise<IDBDatabase | null> {
  return new Promise((resolve) => {
    try {
      const request = indexedDB.open(DB, 1);
      request.onupgradeneeded = () => request.result.createObjectStore(STORE, { keyPath: "key" });
      request.onsuccess = () => resolve(request.result);
      request.onerror = () => resolve(null);
      request.onblocked = () => resolve(null);
    } catch {
      resolve(null);
    }
  });
}

function draftKey(documentId: string, versionId: string) {
  return `${documentId}:${versionId}`;
}

export async function readDraft(documentId: string, versionId: string): Promise<PdfStudioDraft | null> {
  const db = await open();
  if (!db) return null;
  return new Promise((resolve) => {
    try {
      const request = db.transaction(STORE, "readonly").objectStore(STORE).get(draftKey(documentId, versionId));
      request.onsuccess = () => resolve((request.result as PdfStudioDraft | undefined) ?? null);
      request.onerror = () => resolve(null);
    } catch {
      resolve(null);
    }
  });
}

/** `true` when the draft is stored. */
export async function writeDraft(documentId: string, versionId: string, operations: EditorOperation[]): Promise<boolean> {
  const db = await open();
  if (!db) return false;
  return new Promise((resolve) => {
    try {
      const transaction = db.transaction(STORE, "readwrite");
      const store = transaction.objectStore(STORE);
      if (operations.length === 0) store.delete(draftKey(documentId, versionId));
      else store.put({ key: draftKey(documentId, versionId), documentId, versionId, operations, savedAt: new Date().toISOString() } satisfies PdfStudioDraft);
      transaction.oncomplete = () => resolve(true);
      transaction.onerror = () => resolve(false);
      transaction.onabort = () => resolve(false);
    } catch {
      resolve(false);
    }
  });
}

export function clearDraft(documentId: string, versionId: string) {
  return writeDraft(documentId, versionId, []);
}

/**
 * Server-side drafts (Rust `.../versions/{versionId}/pdf-draft`): the
 * unsaved operation list follows the user to any device. The IndexedDB copy
 * above stays as the offline fallback.
 */
function serverDraftPath(documentId: string, versionId: string) {
  return `/api/document-platform/editor/documents/${encodeURIComponent(documentId)}/versions/${encodeURIComponent(versionId)}/pdf-draft`;
}

export async function readServerDraft(documentId: string, versionId: string): Promise<EditorOperation[] | null> {
  try {
    const response = await fetch(serverDraftPath(documentId, versionId), { credentials: "same-origin" });
    if (!response.ok) return null;
    const body = (await response.json()) as { draft: { operations: { operations: EditorOperation[] } } | null };
    return body.draft?.operations.operations ?? null;
  } catch {
    return null;
  }
}

export async function writeServerDraft(documentId: string, versionId: string, operations: EditorOperation[], windowed: boolean): Promise<boolean> {
  try {
    const response = await fetch(serverDraftPath(documentId, versionId), {
      method: operations.length ? "PUT" : "DELETE",
      credentials: "same-origin",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(operations.length ? { operations: { version: 1, operations }, windowed } : {}),
    });
    return response.ok;
  } catch {
    return false;
  }
}
