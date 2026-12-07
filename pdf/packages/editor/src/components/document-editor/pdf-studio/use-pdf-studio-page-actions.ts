"use client";

import * as React from "react";

import type { PdfEngineClient } from "@/components/document-editor/pdf-studio/pdf-engine-client";
import type { StudioDialog } from "@/components/document-editor/pdf-studio/pdf-studio-dialogs";
import { download, fileToBase64 } from "@/components/document-editor/pdf-studio/pdf-studio-editor-scans";
import type { EditorOperation } from "@/components/document-editor/pdf-studio/pdf-studio-types";

type Feedback = { tone: "info" | "success" | "error"; title: string; message: string } | null;

/**
 * The page actions of the menus, the ribbon and the thumbnail rail: rotate, insert (blank or from a PDF), extract,
 * move to a position and duplicate. Each one is a single engine operation through `apply`, so each is undoable and
 * goes through the editor's checked, one-at-a-time edit path (QF-9402).
 */
export function usePdfStudioPageActions({
  engine,
  apply,
  ask,
  windowed,
  title,
  sizes,
  setFeedback,
  choosePdf,
}: {
  engine: PdfEngineClient | null;
  apply: (operation: EditorOperation) => Promise<unknown>;
  ask: <T>(make: (resolve: (value: T) => void) => StudioDialog) => Promise<T>;
  windowed: boolean;
  title: string;
  sizes: [number, number][];
  setFeedback: (feedback: Feedback) => void;
  choosePdf: () => Promise<File | null>;
}) {
  async function rotatePage(page: number, delta: 90 | -90) {
    if (!engine) return;
    const layout = await engine.textLayout(page).catch(() => null);
    const rotation = ((((layout?.rotation ?? 0) + delta) % 360) + 360) % 360;
    await apply({ op: "rotatePage", page, rotation: rotation as 0 | 90 | 180 | 270 });
  }

  async function insertFromFile(after: number) {
    const file = await choosePdf();
    if (!file) return;
    if (file.size > 24 * 1024 * 1024) {
      setFeedback({ tone: "error", title: "That PDF is too large to insert here", message: "Insert PDFs of up to 24 MB in the editor; merge larger files with the Merge tool." });
      return;
    }
    await apply({ op: "insertPages", after, pdf: await fileToBase64(file), pages: [] });
  }

  async function extractPage(page: number) {
    if (!engine) return;
    const name = `${title.replace(/\.pdf$/i, "")} - page ${page}.pdf`;
    if (windowed) {
      // The page as it is now (edited or inserted pages included).
      download(await engine.windowPdf(page), name);
      return;
    }
    download(await engine.extractPages([page]), name);
  }

  /** QF-9401: "Move to position…": asks for the page number, then moves the page there through the one move operation. */
  async function movePageToPosition(page: number) {
    const to = await ask<number | null>((resolve) => ({ kind: "movePage", page, pageCount: sizes.length, resolve }));
    if (to === null || to === page) return;
    await apply({ op: "movePage", page, to });
  }

  /** QF-9401: a copy of a page right after it: the page's own PDF is inserted, so the copy keeps everything on it. */
  async function duplicatePage(page: number) {
    if (!engine) return;
    const bytes = windowed ? await engine.windowPdf(page) : await engine.extractPages([page]);
    const copy = new File([bytes as BlobPart], `page-${page}.pdf`, { type: "application/pdf" });
    await apply({ op: "insertPages", after: page, pdf: await fileToBase64(copy), pages: [] });
  }

  function insertBlank(after: number) {
    void apply({ op: "insertBlankPage", after, width: sizes[after - 1]?.[0] ?? 612, height: sizes[after - 1]?.[1] ?? 792 });
  }

  return { rotatePage, insertFromFile, extractPage, movePageToPosition, duplicatePage, insertBlank };
}
