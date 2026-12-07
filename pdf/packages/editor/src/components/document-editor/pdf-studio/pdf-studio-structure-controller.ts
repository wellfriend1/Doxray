import * as React from "react";

import type { OperationFeedbackState } from "@/components/ui/operation-feedback";
import type { StructureTab } from "@/components/document-editor/pdf-studio/pdf-studio-structure";
import { rememberSavedFlash } from "@/components/document-editor/pdf-studio/pdf-studio-saved-flash";

type SavedVersion = { id: string; versionNumber: number };

/**
 * QF-9330: the document-structure editor's open/saved flow for PDF Studio (form fields, bookmarks, properties, links).
 * These edits change the saved PDF and create a new version, so unsaved edits are saved first and a guest has no saved
 * document; after a save the editor reopens on the new version, as after a normal save.
 */
export function usePdfStudioStructure(input: {
  documentId: string;
  guest: boolean;
  hasEdits: boolean;
  askSignIn: () => Promise<void>;
  setFeedback: (feedback: OperationFeedbackState | null) => void;
  setSavedVersion: (version: SavedVersion) => void;
  resetHistory: () => void;
  setBusy: (busy: boolean) => void;
  setReopening: (reopening: boolean) => void;
  reopenOnSaved: () => void;
}) {
  const { documentId, guest, hasEdits, askSignIn, setFeedback, setSavedVersion, resetHistory, setBusy, setReopening, reopenOnSaved } = input;
  const [structure, setStructure] = React.useState<StructureTab | null>(null);

  function openStructure(tab: StructureTab) {
    if (guest) {
      void askSignIn();
      return;
    }
    if (hasEdits) {
      setFeedback({ tone: "info", title: "Save your edits first", message: "Form fields, bookmarks, properties and links change the saved PDF and create a new version. Save your edits (Ctrl+S), then open this again." });
      return;
    }
    setFeedback(null);
    setStructure(tab);
  }

  function structureSaved(version: SavedVersion) {
    rememberSavedFlash(documentId, version.versionNumber);
    setStructure(null);
    setSavedVersion(version);
    resetHistory();
    setBusy(true);
    setReopening(true);
    reopenOnSaved();
  }

  return { structure, setStructure, openStructure, structureSaved };
}
