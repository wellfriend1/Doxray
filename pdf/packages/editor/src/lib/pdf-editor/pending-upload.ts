/**
 * The PDF a guest dropped on `/tools/document-editor` before signing in (QF-2851).
 * The editor works on a document in the visitor's account, so the file waits
 * in this browser (IndexedDB, same origin as the page) while the visitor signs
 * up or signs in, and the page picks it up when they come back. Nothing is
 * sent anywhere until the visitor is signed in; the copy is dropped when the
 * upload starts, when the visitor discards it, and after a day.
 *
 * Every call fails soft: a private window or blocked storage only means the
 * visitor chooses the file again after signing in.
 */

const DATABASE = "wellfriend-pdf-editor";
const STORE = "pending";
const KEY = "file";
/** How long a dropped file waits for its visitor to sign in. */
export const PENDING_EDITOR_FILE_TTL_MS = 24 * 60 * 60 * 1_000;
/** The query a sign-in returns with, so the page opens the waiting file without asking again. */
export const PENDING_EDITOR_CONTINUE_PARAM = "continue";

type Stored = { name: string; type: string; lastModified: number; savedAt: number; blob: Blob };

function open(): Promise<IDBDatabase | null> {
  return new Promise((resolve) => {
    try {
      if (typeof indexedDB === "undefined") return resolve(null);
      const request = indexedDB.open(DATABASE, 1);
      request.onupgradeneeded = () => { request.result.createObjectStore(STORE); };
      request.onsuccess = () => resolve(request.result);
      request.onerror = () => resolve(null);
      request.onblocked = () => resolve(null);
    } catch {
      resolve(null);
    }
  });
}

async function run<T>(mode: IDBTransactionMode, work: (store: IDBObjectStore) => IDBRequest<T>): Promise<T | null> {
  const database = await open();
  if (!database) return null;
  return new Promise<T | null>((resolve) => {
    try {
      const transaction = database.transaction(STORE, mode);
      const request = work(transaction.objectStore(STORE));
      transaction.oncomplete = () => { database.close(); resolve(request.result ?? null); };
      transaction.onerror = () => { database.close(); resolve(null); };
      transaction.onabort = () => { database.close(); resolve(null); };
    } catch {
      database.close();
      resolve(null);
    }
  });
}

/** Keeps the file for after sign-in; false when this browser cannot keep it. */
export async function savePendingEditorFile(file: File): Promise<boolean> {
  const stored: Stored = { name: file.name, type: file.type || "application/pdf", lastModified: file.lastModified, savedAt: Date.now(), blob: file };
  const result = await run("readwrite", (store) => store.put(stored, KEY));
  return result !== null;
}

/** The waiting file, if there is one younger than a day. */
export async function readPendingEditorFile(): Promise<{ file: File; savedAt: number } | null> {
  const stored = (await run<Stored | undefined>("readonly", (store) => store.get(KEY))) as Stored | null;
  if (!stored || !(stored.blob instanceof Blob) || typeof stored.savedAt !== "number") return null;
  if (Date.now() - stored.savedAt > PENDING_EDITOR_FILE_TTL_MS) {
    await clearPendingEditorFile();
    return null;
  }
  return { file: new File([stored.blob], stored.name, { type: stored.type, lastModified: stored.lastModified }), savedAt: stored.savedAt };
}

export async function clearPendingEditorFile(): Promise<void> {
  await run("readwrite", (store) => store.delete(KEY));
}

/** Where a sign-up or sign-in returns: the page, told to open the waiting file. */
export function pendingEditorReturnPath(pathname: string): string {
  return `${pathname}?${PENDING_EDITOR_CONTINUE_PARAM}=1`;
}
