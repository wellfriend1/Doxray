"use client";

import * as React from "react";
import { Bookmark, FormInput, Link2, Tags } from "lucide-react";

import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { OperationFeedback, type OperationFeedbackState } from "@/components/ui/operation-feedback";
import { Skeleton } from "@/components/ui/skeleton";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { NativePdfBookmarkEditor } from "@/components/document-editor/native-pdf-bookmark-editor";
import { NativePdfFormFieldCreator } from "@/components/document-editor/native-pdf-form-field-creator";
import { NativePdfFormFieldEditor } from "@/components/document-editor/native-pdf-form-field-editor";
import { NativePdfLinkEditor } from "@/components/document-editor/native-pdf-link-editor";
import { NativePdfMetadataEditor } from "@/components/document-editor/native-pdf-metadata-editor";
import type { PdfEditableBookmark, PdfEditableFormField, PdfEditableLink, PdfEditableLinkPage } from "@/components/document-editor/native-pdf-editor-contracts";
import {
  applyStructureEdit,
  bookmarkEdit,
  fieldCreateEdit,
  fieldDeleteEdit,
  fieldGeometryEdit,
  fieldLabelEdit,
  fieldOptionsEdit,
  fieldRepairEdit,
  fieldValueEdit,
  linkEdit,
  metadataEdit,
  openStructureSession,
  signatureNote,
  type StructureEdit,
  type StructureSession,
  type StructureVersion,
} from "@/components/document-editor/pdf-studio/pdf-studio-structure-api";

/** QF-9330: the parts of a PDF's structure PDF Studio edits on a saved document. */
export type StructureTab = "fields" | "bookmarks" | "metadata" | "links";

const PICK = "h-auto min-h-12 w-full flex-col items-start justify-start rounded-[var(--wf-control-radius)] border-2 p-3 text-left transition-colors";
const pick = (active: boolean) => `${PICK} ${active ? "border-[var(--border-brand)] bg-[var(--brand-subtle)]" : "border-[var(--border-default)] bg-[var(--bg-page)] hover:bg-[var(--bg-hover)]"}`;

const fieldKey = (field: PdfEditableFormField) => `${field.selector.fieldObject.number}:${field.selector.expectedFieldSha256}`;
const linkKey = (link: PdfEditableLink) => `${link.selector.annotationObject.number}:${link.selector.annotationObject.generation}`;
const bookmarkKey = (bookmark: PdfEditableBookmark) => `${bookmark.selector.outlineObject.number}:${bookmark.selector.outlineObject.generation}`;

function Empty({ children }: { children: React.ReactNode }) {
  return <p className="rounded-[var(--wf-control-radius)] border border-dashed border-[var(--border-default)] p-3 text-body-sm text-[var(--text-secondary)]">{children}</p>;
}

/**
 * QF-9330: PDF Studio's document-structure editor: form fields (create and edit), bookmarks, document properties and
 * links, on the saved version. It replaces the classic editor's panels for these edits (the same components and server
 * routes), so the classic editor can retire. An edit creates a new version; `onSaved` reopens Studio on it.
 */
export function PdfStudioStructureDialog({
  open,
  tab,
  onTab,
  documentId,
  versionId,
  onSaved,
  onClose,
}: {
  open: boolean;
  tab: StructureTab;
  onTab: (tab: StructureTab) => void;
  documentId: string;
  versionId: string;
  onSaved: (version: StructureVersion, message: string) => void;
  onClose: () => void;
}) {
  const [session, setSession] = React.useState<StructureSession | null>(null);
  const [loadError, setLoadError] = React.useState<string | null>(null);
  const [saving, setSaving] = React.useState(false);
  const [feedback, setFeedback] = React.useState<OperationFeedbackState | null>(null);
  const [signatureConfirmed, setSignatureConfirmed] = React.useState(false);
  const [field, setField] = React.useState<PdfEditableFormField | null>(null);
  const [bookmark, setBookmark] = React.useState<PdfEditableBookmark | null>(null);
  const [link, setLink] = React.useState<PdfEditableLink | null>(null);
  const [linkPage, setLinkPage] = React.useState<PdfEditableLinkPage | null>(null);

  React.useEffect(() => {
    if (!open) return;
    const controller = new AbortController();
    setSession(null);
    setLoadError(null);
    setFeedback(null);
    setSignatureConfirmed(false);
    openStructureSession(documentId, versionId, controller.signal)
      .then((opened) => {
        setSession(opened);
        setField(opened.inspection.editableFormFields[0] ?? null);
        setBookmark(opened.inspection.editableBookmarks[0] ?? null);
        setLink(opened.inspection.editableLinks[0] ?? null);
        setLinkPage(opened.inspection.editableLinkPages[0] ?? null);
      })
      .catch((error: unknown) => {
        if (!controller.signal.aborted) setLoadError(error instanceof Error ? error.message : "The PDF could not be opened for structure edits.");
      });
    return () => controller.abort();
  }, [open, documentId, versionId]);

  const inspection = session?.inspection ?? null;
  const requiresSignatureConfirmation = Boolean(inspection?.signatures.requiresInvalidationConfirmation);

  async function run(edit: StructureEdit) {
    if (!session || saving) return;
    setSaving(true);
    setFeedback(null);
    try {
      const result = await applyStructureEdit(session, edit, signatureConfirmed);
      onSaved(result.version, [result.message, signatureNote(result.signatureEffect)].filter(Boolean).join(" "));
    } catch (error) {
      setFeedback({ tone: "error", title: edit.failure.title, message: error instanceof Error ? error.message : edit.failure.fallback, nextAction: edit.failure.nextAction });
    } finally {
      setSaving(false);
    }
  }

  const common = { saving, disabled: false, requiresSignatureConfirmation, signatureConfirmed, onSignatureConfirmed: setSignatureConfirmed };

  return (
    <Dialog open={open} onOpenChange={(next) => { if (!next && !saving) onClose(); }}>
      <DialogContent className="grid max-h-[88vh] max-w-3xl grid-rows-[auto_auto_minmax(0,1fr)] gap-3 overflow-hidden border-2 border-[var(--border-strong)] p-4 sm:p-5" data-ui="pdf-studio-structure">
        <DialogTitle className="pr-10 font-display text-[19px] font-bold text-[var(--text-primary)]">Document structure</DialogTitle>
        <DialogDescription className="font-ui text-[13px] leading-5 text-[var(--text-secondary)]">
          Form fields, bookmarks, document properties and links of the saved PDF. Each change creates a new version; the original is unchanged.
        </DialogDescription>
        <div className="min-h-0 overflow-y-auto pr-1">
          {loadError ? <OperationFeedback state={{ tone: "error", title: "The structure could not be opened", message: loadError, nextAction: "Close this, save or discard your edits, and try again." }} /> : null}
          {!inspection && !loadError ? <div className="grid gap-3">{Array.from({ length: 4 }, (_, index) => <Skeleton key={index} className="h-10 w-full" />)}</div> : null}
          {inspection ? (
            <Tabs value={tab} onValueChange={(next) => { setFeedback(null); onTab(next as StructureTab); }}>
              <TabsList className="mb-3 flex flex-wrap" aria-label="Document structure">
                <TabsTrigger value="fields"><FormInput className="mr-1.5 size-4" aria-hidden="true" />Form fields</TabsTrigger>
                <TabsTrigger value="bookmarks"><Bookmark className="mr-1.5 size-4" aria-hidden="true" />Bookmarks</TabsTrigger>
                <TabsTrigger value="metadata"><Tags className="mr-1.5 size-4" aria-hidden="true" />Properties</TabsTrigger>
                <TabsTrigger value="links"><Link2 className="mr-1.5 size-4" aria-hidden="true" />Links</TabsTrigger>
              </TabsList>

              <TabsContent value="fields" className="grid gap-4 outline-none">
                {inspection.formCreation && inspection.editablePages.length > 0
                  ? <NativePdfFormFieldCreator selector={inspection.formCreation} pages={inspection.editablePages} {...common} onSubmit={(creation) => void run(fieldCreateEdit(creation))} />
                  : <Empty>Fields can't be added to this PDF here (it has no supported form structure).</Empty>}
                <div className="grid gap-2" role={inspection.editableFormFields.length ? "listbox" : undefined} aria-label={inspection.editableFormFields.length ? "Editable form fields" : undefined}>
                  <p className="text-label">Existing fields</p>
                  {inspection.editableFormFields.map((candidate) => (
                    <Button key={fieldKey(candidate)} type="button" variant="ghost" role="option" aria-selected={field === candidate} onClick={() => { setField(candidate); setFeedback(null); }} className={pick(field === candidate)}>
                      <span className="font-ui text-[12px] font-bold text-[var(--text-primary)]">{candidate.name}</span>
                      <span className="mt-1 font-ui text-[10px] font-semibold text-[var(--text-tertiary)]">{candidate.kind.toLowerCase()}</span>
                    </Button>
                  ))}
                  {!inspection.editableFormFields.length ? <Empty>This PDF has no form fields yet. Add the first one above.</Empty> : null}
                </div>
                {field ? (
                  <NativePdfFormFieldEditor
                    key={fieldKey(field)}
                    field={field}
                    {...common}
                    onSubmit={(value) => void run(fieldValueEdit(field, value))}
                    onGeometrySubmit={(widget, rectangle) => void run(fieldGeometryEdit(field, widget, rectangle))}
                    onLabelSubmit={(label) => void run(fieldLabelEdit(field, label))}
                    onOptionsSubmit={(options, value) => void run(fieldOptionsEdit(field, options, value))}
                    onAppearanceRepair={() => void run(fieldRepairEdit(field))}
                    onDelete={() => void run(fieldDeleteEdit(field))}
                  />
                ) : null}
              </TabsContent>

              <TabsContent value="bookmarks" className="grid gap-4 outline-none">
                {inspection.editableBookmarkTree ? (
                  <>
                    <div className="grid gap-2" role={inspection.editableBookmarks.length ? "listbox" : undefined} aria-label={inspection.editableBookmarks.length ? "Editable PDF bookmarks" : undefined}>
                      {inspection.editableBookmarks.map((candidate) => (
                        <Button key={bookmarkKey(candidate)} type="button" variant="ghost" role="option" aria-selected={bookmark === candidate} onClick={() => { setBookmark(candidate); setFeedback(null); }} className={pick(bookmark === candidate)} style={{ paddingInlineStart: `${12 + Math.min(candidate.depth, 6) * 14}px` }}>
                          <span className="line-clamp-2 break-words font-ui text-[12px] font-bold text-[var(--text-primary)]">{candidate.title}</span>
                          <span className="mt-1 line-clamp-1 font-ui text-[10px] font-semibold text-[var(--text-tertiary)]">{candidate.target.kind === "EXTERNAL_URL" ? candidate.target.url : `Page ${candidate.target.pageNumber}`} · {candidate.childCount} child{candidate.childCount === 1 ? "" : "ren"}</span>
                        </Button>
                      ))}
                      {!inspection.editableBookmarks.length ? <Empty>This PDF has no bookmarks yet. Add the first one below.</Empty> : null}
                    </div>
                    <NativePdfBookmarkEditor
                      key={bookmark ? bookmarkKey(bookmark) : "new"}
                      tree={inspection.editableBookmarkTree}
                      bookmarks={inspection.editableBookmarks}
                      bookmark={bookmark}
                      pageCount={inspection.pageCount}
                      {...common}
                      onSubmit={(mutation) => void run(bookmarkEdit(mutation))}
                    />
                  </>
                ) : <Empty>This PDF's bookmarks can't be edited here.</Empty>}
              </TabsContent>

              <TabsContent value="metadata" className="outline-none">
                {inspection.editableMetadata
                  ? <NativePdfMetadataEditor metadata={inspection.editableMetadata} {...common} onSubmit={(mutation) => void run(metadataEdit(mutation))} />
                  : <Empty>This PDF's properties can't be edited here.</Empty>}
              </TabsContent>

              <TabsContent value="links" className="grid gap-4 outline-none">
                <div className="grid gap-2" role={inspection.editableLinks.length ? "listbox" : undefined} aria-label={inspection.editableLinks.length ? "Editable PDF links" : undefined}>
                  <p className="text-label">Existing links</p>
                  {inspection.editableLinks.map((candidate) => (
                    <Button key={linkKey(candidate)} type="button" variant="ghost" role="option" aria-selected={link === candidate} onClick={() => { setLink(candidate); setLinkPage(inspection.editableLinkPages.find((page) => page.selector.pageNumber === candidate.selector.pageNumber) ?? null); setFeedback(null); }} className={pick(link === candidate)}>
                      <span className="font-ui text-[12px] font-bold text-[var(--text-primary)]">Link · page {candidate.selector.pageNumber}</span>
                      <span className="mt-1 line-clamp-2 break-all font-ui text-[10px] font-semibold text-[var(--text-tertiary)]">{candidate.target.kind === "EXTERNAL_URL" ? candidate.target.url : `Internal page ${candidate.target.pageNumber}`}</span>
                    </Button>
                  ))}
                  {!inspection.editableLinks.length ? <Empty>No links can be edited yet. Select a page below to add one, or drag over an area with the Link tool.</Empty> : null}
                </div>
                <div className="grid gap-2">
                  <p className="text-label">Create on page</p>
                  {inspection.editableLinkPages.map((page) => (
                    <Button key={`${page.selector.pageNumber}:${page.selector.pageObject.number}`} type="button" variant="ghost" aria-pressed={link === null && linkPage === page} onClick={() => { setLink(null); setLinkPage(page); setFeedback(null); }} className={`${pick(link === null && linkPage === page)} min-h-11 flex-row justify-between`}>
                      <span>Page {page.selector.pageNumber}</span>
                      <span className="font-mono text-[10px]">{page.linkCount} link{page.linkCount === 1 ? "" : "s"}</span>
                    </Button>
                  ))}
                </div>
                <NativePdfLinkEditor
                  key={link ? linkKey(link) : `new:${linkPage?.selector.pageNumber ?? 0}`}
                  link={link}
                  page={linkPage}
                  pageCount={inspection.pageCount}
                  {...common}
                  onSubmit={(mutation) => void run(linkEdit(mutation))}
                />
              </TabsContent>
            </Tabs>
          ) : null}
          {feedback ? <div className="mt-3"><OperationFeedback state={feedback} onDismiss={() => setFeedback(null)} /></div> : null}
        </div>
      </DialogContent>
    </Dialog>
  );
}
