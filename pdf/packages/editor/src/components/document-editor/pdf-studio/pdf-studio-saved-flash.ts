/** Carries the save confirmation onto the editor of the new version (session storage, one read). */
const SAVED_FLASH = "wf.pdfStudio.saved";

export function takeSavedFlash(documentId: string): number | null {
  try {
    const raw = window.sessionStorage.getItem(SAVED_FLASH);
    if (!raw) return null;
    window.sessionStorage.removeItem(SAVED_FLASH);
    const value = JSON.parse(raw) as { documentId?: string; versionNumber?: number };
    return value.documentId === documentId && typeof value.versionNumber === "number" ? value.versionNumber : null;
  } catch {
    return null;
  }
}

export function rememberSavedFlash(documentId: string, versionNumber: number) {
  try {
    window.sessionStorage.setItem(SAVED_FLASH, JSON.stringify({ documentId, versionNumber }));
  } catch {
    // Storage unavailable: the version number in the status bar still shows it.
  }
}
