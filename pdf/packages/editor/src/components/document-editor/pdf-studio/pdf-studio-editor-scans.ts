"use client";

import * as React from "react";

import type { OperationFeedbackState } from "@/components/ui/operation-feedback";
import type { PdfEngineClient } from "@/components/document-editor/pdf-studio/pdf-engine-client";
import type { StudioSelection } from "@/components/document-editor/pdf-studio/pdf-studio-geometry";
import { editedImageName, imageAsDocument, pageAsImage } from "@/components/document-editor/pdf-studio/pdf-studio-image";
import { usePdfStudioOcr } from "@/components/document-editor/pdf-studio/pdf-studio-ocr";
import { usePageIds } from "@/components/document-editor/pdf-studio/pdf-studio-page-ids";
import type { EditorOperation, EditorTool, FontCatalogEntry, PageObjects, PageTextLayout } from "@/components/document-editor/pdf-studio/pdf-studio-types";

/**
 * QF-9080 to QF-9084: the editor's wiring of scanned pages and images, kept out of the editor's coordinator.
 * Scanned pages are read when their text is edited; a guest is asked to create a free account first, and the
 * document as edited waits in this browser (`keep`).
 */
export function useEditorScans(input: {
  engine: PdfEngineClient | null;
  currentPage: number;
  pageCount: number;
  /** QF-9223: the document opens page by page (whole-document reading needs it whole). */
  windowed: boolean;
  /** The applied operations (the page identities follow their page changes, QF-9088). */
  operations: EditorOperation[];
  visible: Set<number>;
  revisionOf: (page: number) => number;
  layouts: Record<string, PageTextLayout>;
  objects: Record<string, PageObjects>;
  ready: boolean;
  busy: boolean;
  tool: EditorTool;
  fonts: FontCatalogEntry[];
  documentId: string;
  local: { signInHref: string; signUpHref: string } | null;
  selection: StudioSelection | null;
  apply: (operation: EditorOperation) => Promise<boolean>;
  setFeedback: (feedback: OperationFeedbackState | null) => void;
  /** Selects the image nearest `center` once the page's new object map arrives. */
  reselectImage: (page: number, center: [number, number]) => void;
  setSelection: (selection: StudioSelection | null) => void;
  keep: () => Promise<boolean>;
}) {
  const { setFeedback, reselectImage, setSelection, local } = input;
  const keep = React.useRef(input.keep);
  React.useEffect(() => {
    keep.current = input.keep;
  });
  const notify = React.useCallback((tone: "success" | "info" | "error", title: string, message: string) => setFeedback({ tone, title, message }), [setFeedback]);
  const clearSelection = React.useCallback(() => setSelection(null), [setSelection]);
  const pageIds = usePageIds(input.operations, input.pageCount);
  const guest = React.useMemo(() => (local ? { signInHref: local.signInHref, signUpHref: local.signUpHref, keep: () => keep.current() } : null), [local]);
  return usePdfStudioOcr({
    engine: input.engine,
    page: input.currentPage,
    pageCount: input.pageCount,
    windowed: input.windowed,
    pageIds,
    visible: input.visible,
    revisionOf: input.revisionOf,
    layouts: input.layouts,
    objects: input.objects,
    ready: input.ready,
    busy: input.busy,
    tool: input.tool,
    fonts: input.fonts,
    documentId: input.documentId,
    guest,
    selection: input.selection,
    apply: input.apply,
    selectObjectNear: reselectImage,
    clearSelection,
    notify,
  });
}

/**
 * QF-9082: an image as it leaves the editor: unedited, its own bytes; edited, the page written back in its format
 * at its pixel size, named `photo (edited).png`.
 */
export async function imageForDownload(engine: PdfEngineClient, source: { type: string; original: ArrayBuffer }, title: string, edited: boolean): Promise<File> {
  if (!edited) return new File([source.original], editedImageName(title, source.type, false), { type: source.type });
  const out = await pageAsImage(engine, 1, source.type);
  return new File([out.blob], editedImageName(title, out.type, true), { type: out.type });
}

/** QF-9082: Download of an image; the feedback to show. */
export async function downloadImage(engine: PdfEngineClient, source: { type: string; original: ArrayBuffer }, title: string, edits: number): Promise<OperationFeedbackState> {
  const file = await imageForDownload(engine, source, title, edits > 0);
  download(file, file.name);
  return { tone: "success", title: "Downloaded", message: edits ? `Your image with ${edits} edit${edits === 1 ? "" : "s"}, as it is on screen.` : "Your image, as it is on screen." };
}

/** Opens a document's bytes; an image (QF-9082) opens as a one-page document of its pixel size and is remembered. */
export async function openSource(client: PdfEngineClient, bytes: ArrayBuffer, imageType: string | null, remember: (source: { type: string; original: ArrayBuffer }) => void) {
  if (!imageType) return client.open(bytes);
  remember({ type: imageType, original: bytes.slice(0) });
  return client.open(await imageAsDocument(client, bytes, imageType));
}

export async function fileToBase64(file: File) {
  const buffer = new Uint8Array(await file.arrayBuffer());
  let binary = "";
  for (let index = 0; index < buffer.length; index += 0x8000) binary += String.fromCharCode(...buffer.subarray(index, index + 0x8000));
  return btoa(binary);
}

export function download(bytes: Uint8Array | ArrayBuffer | Blob, name: string) {
  const url = URL.createObjectURL(bytes instanceof Blob ? bytes : new Blob([bytes as BlobPart], { type: "application/pdf" }));
  const link = document.createElement("a");
  link.href = url;
  link.download = name;
  link.click();
  window.setTimeout(() => URL.revokeObjectURL(url), 10_000);
}
