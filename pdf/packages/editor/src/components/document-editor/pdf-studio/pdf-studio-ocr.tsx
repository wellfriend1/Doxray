"use client";

import { StudioLink as Link } from "@/components/document-editor/pdf-studio/host";
import * as React from "react";
import { CircleStop, LogIn, UserRoundPlus } from "lucide-react";

import { Button, buttonVariants } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { ProcessingProgress } from "@/components/ui/transfer-progress";
import { Segmented } from "@/components/ui/segmented";
import { ocrJobCredits, OCR_CREDITS_HREF, OCR_JOB_INCLUDED_PAGES } from "@/lib/ocr/price";
import { PdfStudioFontPicker } from "@/components/document-editor/pdf-studio/pdf-studio-font-picker";
import { PdfStudioScanLayer, readableOutline } from "@/components/document-editor/pdf-studio/pdf-studio-scan-layer";
import { latestLayout, usePdfStudioScanState, type DocumentMode, type ScanProps } from "@/components/document-editor/pdf-studio/pdf-studio-scan-state";
import type { Transform } from "@/components/document-editor/pdf-studio/pdf-studio-types";

/** QF-9223: the whole-document dialog's words for each mode. */
const DOCUMENT_TITLES: Record<DocumentMode, string> = { read: "Read all pages", layer: "Make all pages searchable", convert: "Make all pages editable" };
/** The start button: what it does, how many pages are read and the exact total. */
function documentAction(mode: DocumentMode, read: number, credits: number) {
  if (!read) return mode === "layer" ? "Make the pages searchable" : mode === "convert" ? "Make the pages editable" : "Read";
  const pages = pagesText(read);
  return `${mode === "read" ? `Read ${pages}` : mode === "layer" ? `Read and make ${pages} searchable` : `Read and make ${pages} editable`} · ${credits} credits`;
}
const DOCUMENT_HINTS: Record<DocumentMode, string> = {
  read: "The text shows over each page, ready to select, copy, find and edit line by line. The document changes only where you edit.",
  layer: "Invisible text is placed over each word of every scanned page, one undo step per page. The pages look exactly the same, and their text can be selected, searched and copied in any reader.",
  convert: "Each line of every scanned page becomes real text in the chosen font, sized and coloured like the scan, one undo step per page.",
};
const DOCUMENT_FINISHING: Record<DocumentMode, string> = { read: "Placing the text", layer: "Adding the searchable text", convert: "Adding the editable text" };

function pagesText(count: number) {
  return `${count} page${count === 1 ? "" : "s"}`;
}

/**
 * Scanned pages, pictures on scans and outlined letters (QF-9080 to QF-9084): the page layer, the dialogs and the
 * guest banner over the state in pdf-studio-scan-state.ts (see its comment for the rules).
 */
export function usePdfStudioOcr(props: ScanProps) {
  const { page, revisionOf, layouts, objects, busy, tool, fonts, documentId, guest, selection, apply, selectObjectNear, clearSelection, notify } = props;
  const { kinds, regions, reads, phase, setPhase, mode, setMode, font, setFont, close, approve, start, request, editLine, readOutline, findSource, pendingOf, finish, replaceOutline, keepAndGo, documentRun, documentMode, setDocumentMode, startDocument, runDocument, stopDocument } = usePdfStudioScanState(props);

  // ---- rendering ----
  const credits = ocrJobCredits(1);
  const layer = (target: number, transform: Transform | null, cssPerPoint: number) => {
    const kind = kinds[target] ?? "text";
    // An outlined logo on any page can be read in Edit Object; otherwise only scans and invisible-layer pages need this layer.
    const outline = tool === "editObject" && selection?.kind === "object" && selection.page === target && readableOutline(selection.item);
    if (!transform || (kind === "text" && !outline)) return null;
    const key = `${target}:${revisionOf(target)}`;
    return (
      <PdfStudioScanLayer
        key={`scan-${target}`}
        page={target}
        kind={kind}
        tool={tool}
        busy={busy}
        transform={transform}
        cssPerPoint={cssPerPoint}
        read={reads[target] ?? null}
        layout={latestLayout(layouts, target)}
        converting={pendingOf(target)}
        regions={regions[key] ?? null}
        objects={objects[key] ?? null}
        selection={selection}
        guest={Boolean(guest)}
        credits={credits}
        onRead={() => request(target, false)}
        onEditLine={(index, text) => editLine(target, index, text)}
        onLift={(operation, center) => {
          clearSelection();
          void apply(operation).then((ok) => {
            if (ok && center) selectObjectNear(target, center);
          });
        }}
        onClearSelection={clearSelection}
        onReadOutline={(object) => readOutline(target, object)}
        onCopied={(count) => notify("success", "Copied", count === 1 ? "The line's text is on the clipboard." : `The text of ${count} lines is on the clipboard.`)}
      />
    );
  };

  const returnTo = documentId ? `/dashboard/documents/${encodeURIComponent(documentId)}/edit` : "/dashboard";
  const open = phase.kind !== "closed";
  const preview = phase.kind === "choose" ? phase.lines.slice(0, 8).map((line) => line.text) : [];
  const dialog = (
    <Dialog open={open} onOpenChange={(next) => (!next ? close() : undefined)}>
      {open ? (
        <DialogContent className="max-w-lg" data-ui="pdf-studio-ocr-dialog" data-phase={phase.kind}>
          <DialogTitle className="font-ui text-base font-semibold text-[var(--text-primary)]">
            {phase.kind === "guest"
              ? "Edit the text of scanned pages"
              : phase.kind === "document"
                ? DOCUMENT_TITLES[documentMode]
                : phase.kind === "agreement"
                ? "Read the text of scanned pages"
                : phase.kind === "cost"
                  ? phase.object
                    ? "Read the letters of this object"
                    : `Read the text on page ${phase.page}`
                  : phase.kind === "choose"
                    ? `Make page ${phase.page} searchable or editable`
                    : "Replace with real text"}
          </DialogTitle>

          {phase.kind === "guest" ? (
            <div className="space-y-4">
              <DialogDescription className="font-ui text-sm leading-6 text-[var(--text-secondary)]">
                Scanned pages are read on Wellfriend&apos;s servers, so reading their text needs a free account. Your document waits in this browser and opens in the editor again after you sign up or sign in.
              </DialogDescription>
              <div className="grid gap-3 sm:grid-cols-2">
                <Button type="button" size="lg" onClick={() => guest && void keepAndGo(guest.signUpHref)} data-ui="pdf-studio-scan-sign-up">
                  <UserRoundPlus size={16} aria-hidden="true" /> Create free account
                </Button>
                <Button type="button" size="lg" variant="secondary" onClick={() => guest && void keepAndGo(guest.signInHref)}>
                  <LogIn size={16} aria-hidden="true" /> Sign in
                </Button>
              </div>
            </div>
          ) : null}

          {phase.kind === "agreement" ? (
            <div className="space-y-3">
              <DialogDescription className="font-ui text-sm text-[var(--text-secondary)]">
                {phase.reason === "ai"
                  ? "Scanned pages are read in AI mode: the page image is read by a third-party AI processing provider acting as Wellfriend's sub-processor. Your account has not accepted the current Terms of Service and Privacy Policy, which include AI processing, so nothing has been sent."
                  : "Wellfriend OCR has its own agreement that you have not accepted yet, so nothing has been sent. Accept it on the OCR page, then come back to this document."}
              </DialogDescription>
              <ul className="list-disc space-y-1 pl-5 font-ui text-sm">
                {phase.reason === "ai" ? (
                  <>
                    <li>
                      <Link className="font-semibold text-[var(--text-brand)] underline" href="/terms#ai-features">Read the AI features terms</Link>
                    </li>
                    <li>
                      <Link className="font-semibold text-[var(--text-brand)] underline" href={`/legal/accept?returnTo=${encodeURIComponent(returnTo)}`}>Review and accept the current policies</Link>
                    </li>
                  </>
                ) : (
                  <li>
                    <Link className="font-semibold text-[var(--text-brand)] underline" href="/dashboard/ocr">Open Wellfriend OCR</Link>
                  </li>
                )}
              </ul>
              <div className="flex justify-end">
                <Button type="button" size="sm" variant="ghost" onClick={close}>Close</Button>
              </div>
            </div>
          ) : null}

          {phase.kind === "cost" ? (
            <div className="space-y-4">
              <DialogDescription className="font-ui text-sm leading-6 text-[var(--text-secondary)]">
                {phase.object
                  ? `The letters are read from an image of this object. Reading uses ${credits} credits; your plan's included credits for this month count.`
                  : `This page is a scan. Its text is read from the page image, and then you can select, copy, find and edit it. Reading uses ${credits} credits per page; your plan's included credits for this month count.`}{" "}
                The image is deleted as soon as it is read, and the document changes only where you edit.
              </DialogDescription>
              <div className="flex flex-wrap justify-end gap-3">
                <Button type="button" variant="ghost" onClick={close}>Not now</Button>
                <Button type="button" variant="secondary" onClick={() => approve(true)} data-ui="pdf-studio-scan-always">Always for this document</Button>
                <Button type="button" onClick={() => approve(false)} data-ui="pdf-studio-scan-read">{phase.object ? `Read it · ${credits} credits` : `Read this page · ${credits} credits`}</Button>
              </div>
              {phase.object ? null : (
                <div className="flex flex-wrap items-center justify-between gap-3 border-t border-[var(--border-subtle)] pt-3">
                  <p className="min-w-0 flex-1 font-ui text-xs text-[var(--text-secondary)]">Every scanned page at once costs {credits} credits for each {OCR_JOB_INCLUDED_PAGES} pages.</p>
                  <Button type="button" size="sm" variant="outline" onClick={() => startDocument("read")} data-ui="pdf-studio-scan-read-all">Read all pages</Button>
                </div>
              )}
              <p className="font-ui text-xs text-[var(--text-tertiary)]">
                &ldquo;Always for this document&rdquo; reads each scanned page of this document when you edit its text, at {credits} credits a page. <Link className="underline" href={OCR_CREDITS_HREF}>Your credits</Link>
              </p>
            </div>
          ) : null}

          {phase.kind === "document" ? (
            <div className="space-y-4" aria-live="polite" data-ui="pdf-studio-document-read" data-step={phase.step}>
              {phase.step === "checking" ? (
                <>
                  <DialogDescription className="font-ui text-sm text-[var(--text-secondary)]">Finding the scanned pages of this document.</DialogDescription>
                  <ProcessingProgress status="running" label={`Checking page ${Math.min(phase.total, phase.checked + 1)} of ${phase.total}`} fraction={phase.total ? phase.checked / phase.total : null} detail={{ completed: phase.checked, total: phase.total, unit: "pages" }} runKey="document-check" />
                  <div className="flex justify-end">
                    <Button type="button" size="sm" variant="ghost" onClick={close}>Cancel</Button>
                  </div>
                </>
              ) : phase.step === "none" ? (
                <>
                  <DialogDescription className="font-ui text-sm text-[var(--text-secondary)]">Every page of this document already has real text, so it can be selected, searched and edited as it is.</DialogDescription>
                  <div className="flex justify-end">
                    <Button type="button" size="sm" onClick={close}>Close</Button>
                  </div>
                </>
              ) : (
                <>
                  <DialogDescription className="font-ui text-sm leading-6 text-[var(--text-secondary)]">
                    {phase.read.length
                      ? `${pagesText(phase.read.length)} ${phase.read.length === 1 ? "is a scan" : "are scans"} not read yet. ${phase.read.length === 1 ? "It is" : "They are"} read together in ${phase.jobs.length === 1 ? "one go" : `${phase.jobs.length} parts of up to ${OCR_JOB_INCLUDED_PAGES} pages`}, side by side, and each page shows its text as soon as its part is read. Reading uses ${phase.credits} credits in all; blank pages are free, and your plan's included credits for this month count.`
                      : `Every scanned page has been read already, so nothing more is sent and nothing is charged.`}
                    {phase.more ? ` This run reads the first ${phase.read.length} scanned pages; run it again for the other ${phase.more}.` : ""}
                  </DialogDescription>
                  <Segmented
                    ariaLabel="What to do with the text"
                    semantics="radio"
                    value={documentMode}
                    onChange={(value) => setDocumentMode(value as DocumentMode)}
                    options={[
                      { value: "read", label: "Read the text" },
                      { value: "layer", label: "Searchable" },
                      { value: "convert", label: "Editable" },
                    ]}
                  />
                  <p className="font-ui text-xs text-[var(--text-secondary)]">{DOCUMENT_HINTS[documentMode]}</p>
                  {documentMode === "convert" ? <PdfStudioFontPicker fonts={fonts} value={font} onChange={setFont} label="Font for the text" /> : null}
                  <div className="flex flex-wrap justify-end gap-3">
                    <Button type="button" variant="ghost" onClick={close}>Not now</Button>
                    <Button
                      type="button"
                      disabled={!phase.read.length && (documentMode === "read" || (documentMode === "layer" && !phase.ready.length))}
                      onClick={() => void runDocument()}
                      data-ui="pdf-studio-document-start"
                    >
                      {documentAction(documentMode, phase.read.length, phase.credits)}
                    </Button>
                  </div>
                </>
              )}
            </div>
          ) : null}

          {phase.kind === "choose" ? (
            <div className="space-y-3">
              <DialogDescription className="font-ui text-sm text-[var(--text-secondary)]">
                {phase.lines.length} line{phase.lines.length === 1 ? "" : "s"} read. Choose how they become text; Undo removes it again.
              </DialogDescription>
              <div className="max-h-32 overflow-y-auto rounded-[var(--wf-control-radius)] border border-[var(--border-default)] bg-[var(--bg-surface)] px-3 py-2 font-ui text-xs leading-5 text-[var(--text-primary)]" aria-label="Text read from the page">
                {preview.map((text, index) => (
                  <p key={index} className="truncate">{text}</p>
                ))}
                {phase.lines.length > preview.length ? <p className="text-[var(--text-tertiary)]">…and {phase.lines.length - preview.length} more lines</p> : null}
              </div>
              <Segmented
                ariaLabel="How the text is added"
                semantics="radio"
                value={mode}
                onChange={setMode}
                options={[
                  { value: "layer", label: "Searchable (invisible text)" },
                  { value: "convert", label: "Editable text (keeps the scan's look)" },
                ]}
              />
              <p className="font-ui text-xs text-[var(--text-secondary)]">
                {mode === "layer"
                  ? "Invisible text is placed over each word. The page looks exactly the same; its text can be selected, searched and copied in any reader."
                  : "Each line becomes real text in the chosen font, sized and coloured like the scan, over the scan's paper colour."}
              </p>
              {mode === "convert" ? <PdfStudioFontPicker fonts={fonts} value={font} onChange={setFont} label="Font for the text" /> : null}
              <div className="flex justify-end gap-2">
                <Button type="button" size="sm" variant="ghost" onClick={close}>Cancel</Button>
                <Button type="button" size="sm" onClick={() => void finish()}>{mode === "layer" ? "Add searchable text" : "Convert to editable text"}</Button>
              </div>
            </div>
          ) : null}

          {phase.kind === "outline" ? (
            <div className="space-y-3" aria-live="polite">
              {phase.step ? (
                <>
                  <DialogDescription className="font-ui text-sm text-[var(--text-secondary)]">Reading the letters…</DialogDescription>
                  <ProcessingProgress status={phase.step === "queued" ? "queued" : phase.step === "placing" ? "finishing" : "running"} label="Reading the letters" runKey="outline" />
                </>
              ) : (
                <>
                  <DialogDescription className="font-ui text-sm text-[var(--text-secondary)]">
                    {phase.error ?? "Check the text, choose a font, and the object becomes real text at its place and size."}
                  </DialogDescription>
                  <Input value={phase.text} onChange={(event) => setPhase({ ...phase, text: event.target.value })} aria-label="Text of the object" density="compact" />
                  <PdfStudioFontPicker fonts={fonts} value={font} onChange={setFont} label="Font" />
                </>
              )}
              <div className="flex justify-end gap-2">
                <Button type="button" size="sm" variant="ghost" onClick={close}>Cancel</Button>
                <Button type="button" size="sm" disabled={Boolean(phase.step) || !phase.text.trim()} onClick={() => void replaceOutline()}>Replace with text</Button>
              </div>
            </div>
          ) : null}
        </DialogContent>
      ) : null}
    </Dialog>
  );

  const pageKind = kinds[page];
  // QF-9223: a whole-document run shows its progress under the ribbon, with Stop, while the pages stay editable.
  const progress = documentRun ? (
    <div className="flex shrink-0 flex-wrap items-center gap-3 border-b border-[var(--border-default)] bg-[var(--bg-elevated)] px-3 py-2" data-ui="pdf-studio-document-progress">
      <ProcessingProgress
        className="min-w-[min(100%,16rem)] flex-1"
        status={documentRun.done >= documentRun.total ? "finishing" : "running"}
        label={documentRun.done >= documentRun.total ? DOCUMENT_FINISHING[documentRun.mode] : `Reading page ${Math.min(documentRun.total, documentRun.done + 1)} of ${documentRun.total}`}
        fraction={documentRun.total ? documentRun.done / documentRun.total : null}
        detail={{ completed: documentRun.done, total: documentRun.total, unit: "pages read" }}
        runKey="document-read"
      />
      <Button type="button" size="sm" variant="secondary" onClick={stopDocument} data-ui="pdf-studio-document-stop">
        <CircleStop size={14} aria-hidden="true" /> Stop
      </Button>
    </div>
  ) : null;
  const banner =
    progress ?? (guest && tool === "editText" && pageKind === "scan" ? (
      <div className="flex min-h-9 shrink-0 flex-wrap items-center gap-3 border-b border-[var(--border-default)] bg-[var(--status-info-bg)] px-3 py-1 font-ui text-[13px]" data-ui="pdf-studio-scanned-page">
        <span className="min-w-0 flex-1 text-[var(--text-primary)]">Page {page} is a scan. Create a free account to read and edit its text.</span>
        <Link href={guest.signUpHref} onClick={(event) => { event.preventDefault(); void keepAndGo(guest.signUpHref); }} className={buttonVariants({ size: "sm", variant: "secondary" })}>
          Create free account
        </Link>
      </div>
    ) : null);

  return { scanned: pageKind === "scan", start, startDocument, banner, dialog, layer, findSource, kindOf: (target: number) => kinds[target] ?? null };
}

