"use client";

import * as React from "react";

import type { OperationFeedbackState } from "@/components/ui/operation-feedback";
import { boxToCss, type PdfEngineClient } from "@/components/document-editor/pdf-studio/pdf-engine-client";
import type { StudioSelection } from "@/components/document-editor/pdf-studio/pdf-studio-geometry";
import type { StudioSnippet } from "@/components/document-editor/pdf-studio/pdf-studio-prefill-panel";
import { PdfStudioSignDialog, type SignTarget } from "@/components/document-editor/pdf-studio/pdf-studio-sign-dialog";
import { PdfStudioSignatureLayer } from "@/components/document-editor/pdf-studio/pdf-studio-signature-layer";
import { PdfStudioSignatureBar, PdfStudioSignatureDetails, PdfStudioSignaturePanel, PdfStudioSignedEditWarning } from "@/components/document-editor/pdf-studio/pdf-studio-signature-panel";
import type { EditorOperation, EditorTool, PageObjects, Transform } from "@/components/document-editor/pdf-studio/pdf-studio-types";
import { useStudioSignatures } from "@/components/document-editor/pdf-studio/use-studio-signatures";
import { savePendingEditorFile } from "@/lib/pdf-editor/pending-upload";

export { PdfStudioSignatureBar };

/** Carries the save confirmation onto the editor of the new version (`pdf-studio-editor.tsx` SAVED_FLASH). */
const SAVED_FLASH = "wf.pdfStudio.saved";

/**
 * QF-9121 to QF-9127: what the editor hands Fill & Sign's signatures (the panel, the field badges, validation,
 * certificate signing, signing requests and placed signatures). Kept out of the editor so it stays one coordinator.
 */
export type SigningContext = {
  local: { file: File; signInHref: string; signUpHref: string } | null;
  engine: PdfEngineClient | null;
  ready: boolean;
  documentId: string;
  title: string;
  author: string | null;
  /** The version open in the editor (the last one saved in this session, else the opened one). */
  versionId: string;
  page: number;
  unsaved: number;
  busy: boolean;
  tool: EditorTool;
  transforms: Record<number, Transform>;
  cssPerPoint: number;
  objects: Record<string, PageObjects>;
  revisionOf: (page: number) => number;
  selection: StudioSelection | null;
  select: (next: StudioSelection | null) => void;
  setTool: (tool: EditorTool) => void;
  apply: (operation: EditorOperation) => Promise<boolean>;
  save: (options: { stay?: boolean; extra?: EditorOperation[] }) => Promise<{ id: string; versionNumber: number } | null>;
  feedback: (state: OperationFeedbackState) => void;
  navigate: (href: string) => void;
  /** The editor opens on the document's current version (after a save or a signature). */
  reopen: () => void;
  goToPage: (page: number, offset?: number) => void;
  savedSignatures: StudioSnippet[];
  /** Closes the left panel (below a tablet it lies over the page). */
  closeRail: () => void;
};

/** The signatures of the open PDF and the box being signed with a certificate. */
export function usePdfStudioSigning(input: { engine: PdfEngineClient | null; ready: boolean; guest: boolean; documentId: string; versionId: string; windowed: boolean; edits: number }) {
  const signatures = useStudioSignatures(input);
  const [target, setTarget] = React.useState<SignTarget | null>(null);
  return { signatures, target, setTarget };
}

export type StudioSigning = ReturnType<typeof usePdfStudioSigning>;

/** Fill & Sign's commands: Sign digitally, Request, and the Sign tool's apply that selects the placed signature. */
export function signingCommands(signing: StudioSigning, context: SigningContext) {
  // A guest is asked to sign in: the certificate signature and the request need the PDF in Documents.
  const askGuest = () => signing.setTarget({ page: context.page, rect: { x: 0, y: 0, width: 0, height: 0 } });
  return {
    signDigitally: () => {
      if (context.local) return askGuest();
      context.setTool("signDigital");
      context.feedback({ tone: "info", title: "Draw your signature box", message: "Drag on the page where the signature goes, or click an empty signature field. A click places a standard-size box." });
    },
    requestSignatures: () => {
      if (context.local) return askGuest();
      // The request is for a saved version: pending edits are saved first.
      void (async () => {
        if (context.unsaved && !(await context.save({ stay: true }).catch(() => null))) return;
        context.navigate(`/dashboard/documents/${encodeURIComponent(context.documentId)}/signatures`);
      })();
    },
    /** QF-9127: the signature the Sign tool just placed is selected, ready to move, resize or delete. */
    applyFromOverlay: async (operation: EditorOperation) => {
      const applied = await context.apply(operation);
      if (applied && context.tool === "sign" && operation.op === "addImage") {
        signing.signatures.notePlaced(operation.page, [operation.rect.x + operation.rect.width / 2, operation.rect.y + operation.rect.height / 2]);
      }
      return applied;
    },
  };
}

/** The signature layer of one page (badges, empty fields, the certificate box, placed signatures). */
export function PdfStudioSigningPage({ signing, context, page }: { signing: StudioSigning; context: SigningContext; page: number }) {
  const revision = context.revisionOf(page);
  return (
    <PdfStudioSignatureLayer
      page={page}
      revision={revision}
      tool={context.tool}
      transform={context.transforms[page] ?? null}
      cssPerPoint={context.cssPerPoint}
      signatures={signing.signatures}
      objects={context.objects[`${page}:${revision}`] ?? null}
      selection={context.selection}
      onSelect={context.select}
      onApply={context.apply}
      onSignBox={(target, rect, fieldName) => signing.setTarget({ page: target, rect, fieldName })}
      busy={context.busy}
    />
  );
}

/** The rail's Signatures panel. */
export function PdfStudioSigningPanel({ signing, context }: { signing: StudioSigning; context: SigningContext }) {
  const commands = signingCommands(signing, context);
  return (
    <PdfStudioSignaturePanel
      signatures={signing.signatures}
      guest={Boolean(context.local)}
      onSign={commands.signDigitally}
      onRequest={commands.requestSignatures}
      onGoToField={(entry) => {
        // Below a tablet the panel lies over the page: it steps aside so the field and its details show.
        if (window.matchMedia("(max-width: 767px)").matches) context.closeRail();
        const found = signing.signatures.locate(entry);
        const transform = found ? context.transforms[found.page] : null;
        if (found) context.goToPage(found.page, transform ? Math.max(0, boxToCss(transform, found.box, context.cssPerPoint).top - 120) : 0);
      }}
    />
  );
}

/** The PDF as edited waits in this browser and opens in the editor after sign-in. */
async function keepGuestFile(context: SigningContext) {
  if (!context.local) return false;
  try {
    const bytes = context.engine && context.ready ? await context.engine.bytes() : null;
    const name = `${context.title.replace(/\.pdf$/i, "").trim() || "document"}${context.unsaved ? " (edited)" : ""}.pdf`;
    return await savePendingEditorFile(bytes ? new File([bytes as BlobPart], name, { type: "application/pdf" }) : context.local.file);
  } catch {
    return false;
  }
}

/** The signature details, the signed-PDF edit warning and the certificate signing dialog. */
export function PdfStudioSigningDialogs({ signing, context }: { signing: StudioSigning; context: SigningContext }) {
  return (
    <>
      <PdfStudioSignatureDetails signatures={signing.signatures} signInHref={context.local?.signInHref ?? null} />
      <PdfStudioSignedEditWarning signatures={signing.signatures} />
      <PdfStudioSignDialog
        target={signing.target}
        guest={context.local ? { signInHref: context.local.signInHref, signUpHref: context.local.signUpHref, keep: () => keepGuestFile(context) } : null}
        engine={context.engine}
        documentId={context.documentId}
        title={context.title}
        accountName={context.author}
        alreadySigned={signing.signatures.signed}
        unsaved={context.unsaved}
        savedSignatures={context.savedSignatures}
        prepare={async (extra) => {
          // Pending edits and the signature picture become the version that is signed; with neither, the open one.
          if (!context.unsaved && !extra.length) return { versionId: context.versionId, saved: false };
          const saved = await context.save({ stay: true, extra });
          return saved ? { versionId: saved.id, saved: true } : null;
        }}
        onClose={(saved) => {
          signing.setTarget(null);
          if (context.tool === "signDigital") context.setTool("editText");
          // The edits were saved as a new version: the editor opens on it.
          if (saved) context.reopen();
        }}
        onSigned={() => {
          // The reopened editor shows the signature panel's own result, not the save of the edits before signing.
          try {
            window.sessionStorage.removeItem(SAVED_FLASH);
          } catch {
            // Storage unavailable: nothing was flashed.
          }
          window.setTimeout(() => {
            signing.setTarget(null);
            context.reopen();
          }, 600);
        }}
      />
    </>
  );
}

/** The natural size of the chosen signature picture, so the Sign tool places it in proportion. */
export function useSignaturePictureSize(signature: StudioSnippet | null) {
  const [size, setSize] = React.useState<{ width: number; height: number } | null>(null);
  React.useEffect(() => {
    if (!signature) return;
    const image = new Image();
    image.onload = () => setSize({ width: image.naturalWidth, height: image.naturalHeight });
    image.src = `data:image/png;base64,${signature.value}`;
  }, [signature]);
  return size;
}
