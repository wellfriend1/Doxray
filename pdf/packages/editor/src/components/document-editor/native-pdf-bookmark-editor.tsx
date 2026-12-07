"use client";

import * as React from "react";

import type { PdfEditableBookmark, PdfEditableBookmarkTree, PdfLinkTarget } from "@/components/document-editor/native-pdf-editor-contracts";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { PremiumSelect } from "@/components/ui/premium-select";

export type NativePdfBookmarkMutation =
  | { kind: "CREATE"; tree: PdfEditableBookmarkTree["selector"]; parent: PdfEditableBookmark["selector"] | null; siblingIndex: number; title: string; target: PdfLinkTarget }
  | { kind: "UPDATE"; selector: PdfEditableBookmark["selector"]; title: string; target: PdfLinkTarget }
  | { kind: "MOVE"; selector: PdfEditableBookmark["selector"]; destinationParent: PdfEditableBookmark["selector"] | null; destinationSiblingIndex: number }
  | { kind: "DELETE"; selector: PdfEditableBookmark["selector"] };

function objectKey(value: { number: number; generation: number }) {
  return `${value.number}:${value.generation}`;
}

function validExternalUrl(value: string) {
  if (!value || value.trim() !== value || /[\u0000-\u001f\u007f]/u.test(value)) return false;
  try {
    const url = new URL(value);
    if (url.protocol === "http:" || url.protocol === "https:") {
      return Boolean(url.hostname) && !url.username && !url.password;
    }
    return url.protocol === "mailto:" && url.pathname.includes("@");
  } catch {
    return false;
  }
}

function parentValue(bookmark: PdfEditableBookmark | null, tree: PdfEditableBookmarkTree) {
  if (!bookmark) return "ROOT";
  return objectKey(bookmark.selector.parentObject) === objectKey(tree.selector.outlinesObject ?? tree.selector.catalogObject)
    ? "ROOT"
    : objectKey(bookmark.selector.parentObject);
}

export function NativePdfBookmarkEditor({
  tree,
  bookmarks,
  bookmark,
  pageCount,
  saving,
  disabled,
  requiresSignatureConfirmation,
  signatureConfirmed,
  onSignatureConfirmed,
  onSubmit,
}: {
  tree: PdfEditableBookmarkTree;
  bookmarks: PdfEditableBookmark[];
  bookmark: PdfEditableBookmark | null;
  pageCount: number;
  saving: boolean;
  disabled: boolean;
  requiresSignatureConfirmation: boolean;
  signatureConfirmed: boolean;
  onSignatureConfirmed: (confirmed: boolean) => void;
  onSubmit: (mutation: NativePdfBookmarkMutation) => void;
}) {
  const [action, setAction] = React.useState<"CREATE" | "UPDATE" | "MOVE">(bookmark ? "UPDATE" : "CREATE");
  const [title, setTitle] = React.useState(bookmark?.title ?? "");
  const [targetKind, setTargetKind] = React.useState<PdfLinkTarget["kind"]>(bookmark?.target.kind ?? "INTERNAL_PAGE");
  const [url, setUrl] = React.useState(bookmark?.target.kind === "EXTERNAL_URL" ? bookmark.target.url : "https://");
  const [pageNumber, setPageNumber] = React.useState(String(bookmark?.target.kind === "INTERNAL_PAGE" ? bookmark.target.pageNumber : 1));
  const [parent, setParent] = React.useState(parentValue(bookmark, tree));
  const [siblingIndex, setSiblingIndex] = React.useState(String(bookmark?.siblingIndex ?? 0));

  const byObject = React.useMemo(() => new Map(bookmarks.map((item) => [objectKey(item.selector.outlineObject), item])), [bookmarks]);
  const selectedKey = bookmark ? objectKey(bookmark.selector.outlineObject) : null;
  const forbiddenParents = React.useMemo(() => {
    const result = new Set<string>();
    if (!selectedKey) return result;
    result.add(selectedKey);
    for (const candidate of bookmarks) {
      let current: PdfEditableBookmark | undefined = candidate;
      const visited = new Set<string>();
      while (current) {
        const key = objectKey(current.selector.outlineObject);
        if (!visited.add(key)) break;
        const parentKey = objectKey(current.selector.parentObject);
        if (parentKey === selectedKey) {
          result.add(objectKey(candidate.selector.outlineObject));
          break;
        }
        current = byObject.get(parentKey);
      }
    }
    return result;
  }, [bookmarks, byObject, selectedKey]);
  const parentOptions = [
    { value: "ROOT", label: "Top level", description: "Place this bookmark directly in the document outline." },
    ...bookmarks.map((candidate) => {
      const key = objectKey(candidate.selector.outlineObject);
      return {
        value: key,
        label: `${"— ".repeat(Math.min(candidate.depth, 4))}${candidate.title}`,
        description: `Page ${candidate.target.kind === "INTERNAL_PAGE" ? candidate.target.pageNumber : "external"}`,
        disabled: forbiddenParents.has(key),
      };
    }),
  ];
  const selectedParent = parent === "ROOT" ? null : byObject.get(parent)?.selector ?? null;
  const parsedIndex = Number(siblingIndex);
  const indexValid = Number.isInteger(parsedIndex) && parsedIndex >= 0 && parsedIndex <= bookmarks.length;
  const titleValid = title.trim() === title && title.length > 0 && title.length <= 512
    && new TextEncoder().encode(title).byteLength <= 2_048
    && !/[\u0000-\u001f\u007f]/u.test(title);
  const target: PdfLinkTarget | null = targetKind === "EXTERNAL_URL"
    ? validExternalUrl(url) ? { kind: "EXTERNAL_URL", url } : null
    : Number.isInteger(Number(pageNumber)) && Number(pageNumber) >= 1 && Number(pageNumber) <= pageCount
      ? { kind: "INTERNAL_PAGE", pageNumber: Number(pageNumber) }
      : null;
  const signatureBlocked = requiresSignatureConfirmation && !signatureConfirmed;
  const updateChanged = Boolean(bookmark && target && (bookmark.title !== title || JSON.stringify(bookmark.target) !== JSON.stringify(target)));
  const moveChanged = Boolean(bookmark && (parent !== parentValue(bookmark, tree) || parsedIndex !== bookmark.siblingIndex));
  const canSubmit = !saving && !disabled && !signatureBlocked && indexValid
    && (action === "MOVE" ? Boolean(bookmark && moveChanged) : Boolean(target && titleValid && (action === "CREATE" || updateChanged)));

  return <div className="grid gap-4 rounded-[var(--wf-control-radius)] border-2 border-[var(--border-default)] bg-[var(--bg-elevated)] p-4">
    <div className="flex flex-wrap items-start justify-between gap-3">
      <div>
        <p className="text-label">Bookmark</p>
        <p className="mt-1 text-xs font-semibold text-[var(--text-secondary)]">Add, rename, move or delete a bookmark. The pages are not changed.</p>
      </div>
      <div className="flex flex-wrap gap-2" role="group" aria-label="Bookmark edit action">
        <Button type="button" size="sm" variant={action === "CREATE" ? "documentPrimary" : "secondary"} onClick={() => { setAction("CREATE"); setTitle(""); setParent("ROOT"); setSiblingIndex("0"); }} disabled={saving || disabled}>Create</Button>
        <Button type="button" size="sm" variant={action === "UPDATE" ? "documentPrimary" : "secondary"} onClick={() => setAction("UPDATE")} disabled={!bookmark || saving || disabled}>Edit</Button>
        <Button type="button" size="sm" variant={action === "MOVE" ? "documentPrimary" : "secondary"} onClick={() => setAction("MOVE")} disabled={!bookmark || saving || disabled}>Move</Button>
      </div>
    </div>

    <p className="rounded-[var(--wf-control-radius)] border border-[var(--border-default)] bg-[var(--bg-page)] p-3 font-mono text-[11px] font-bold">
      {action === "CREATE" ? "New bookmark" : bookmark ? bookmark.title : "Select a bookmark"}
    </p>

    {action !== "MOVE" ? <>
      <label className="grid gap-1.5"><span className="text-label">Title</span><Input value={title} maxLength={512} onChange={(event) => setTitle(event.target.value)} disabled={saving || disabled} /></label>
      {!titleValid ? <p role="alert" className="text-xs font-bold text-[var(--text-danger)]">Use 1 to 512 characters.</p> : null}
      <fieldset className="grid gap-3">
        <legend className="text-label">Destination</legend>
        <div className="flex flex-wrap gap-2">
          <Button type="button" size="sm" variant={targetKind === "INTERNAL_PAGE" ? "documentPrimary" : "secondary"} onClick={() => setTargetKind("INTERNAL_PAGE")} disabled={saving || disabled}>Page in this PDF</Button>
          <Button type="button" size="sm" variant={targetKind === "EXTERNAL_URL" ? "documentPrimary" : "secondary"} onClick={() => setTargetKind("EXTERNAL_URL")} disabled={saving || disabled}>Web address</Button>
        </div>
        {targetKind === "INTERNAL_PAGE" ? <label className="grid gap-1.5"><span className="text-label">Page</span><Input type="number" min={1} max={pageCount} step={1} value={pageNumber} onChange={(event) => setPageNumber(event.target.value)} disabled={saving || disabled} /></label> : <label className="grid gap-1.5"><span className="text-label">URL</span><Input type="url" maxLength={2_048} value={url} onChange={(event) => setUrl(event.target.value)} disabled={saving || disabled} /><span className="text-xs font-semibold text-[var(--text-secondary)]">Use an http, https or mailto address, without a user name or password in it.</span></label>}
      </fieldset>
    </> : null}

    {action === "CREATE" || action === "MOVE" ? <div className="grid gap-3 sm:grid-cols-2">
      <PremiumSelect label="Parent" value={parent} onChange={setParent} options={parentOptions} searchable="auto" disabled={saving || disabled} />
      <label className="grid content-start gap-1.5"><span className="text-label">Position</span><Input type="number" min={0} max={bookmarks.length} step={1} value={siblingIndex} onChange={(event) => setSiblingIndex(event.target.value)} disabled={saving || disabled} /><span className="text-xs font-semibold text-[var(--text-secondary)]">0 puts it first under the selected parent.</span></label>
    </div> : null}

    {requiresSignatureConfirmation ? <label className="flex min-h-11 items-start gap-2 rounded-[var(--wf-control-radius)] border-2 border-[var(--status-danger-border)] bg-[var(--status-danger-bg)] p-3 font-ui text-[12px] font-bold"><Checkbox checked={signatureConfirmed} onCheckedChange={(checked) => onSignatureConfirmed(checked === true)} className="mt-0.5" /><span>I understand that this creates a new version, on which the existing signature is no longer valid.</span></label> : null}

    <div className="flex flex-wrap gap-2 border-t border-[var(--border-default)] pt-4">
      {action === "CREATE" ? <Button type="button" variant="documentPrimary" disabled={!canSubmit} onClick={() => target && onSubmit({ kind: "CREATE", tree: tree.selector, parent: selectedParent, siblingIndex: parsedIndex, title, target })}>{saving ? "Saving…" : "Add bookmark"}</Button> : null}
      {action === "UPDATE" && bookmark ? <Button type="button" variant="documentPrimary" disabled={!canSubmit} onClick={() => target && onSubmit({ kind: "UPDATE", selector: bookmark.selector, title, target })}>{saving ? "Saving…" : "Save bookmark"}</Button> : null}
      {action === "MOVE" && bookmark ? <Button type="button" variant="documentPrimary" disabled={!canSubmit} onClick={() => onSubmit({ kind: "MOVE", selector: bookmark.selector, destinationParent: selectedParent, destinationSiblingIndex: parsedIndex })}>{saving ? "Saving…" : "Move bookmark"}</Button> : null}
      {action !== "CREATE" && bookmark ? <Button type="button" variant="danger" disabled={saving || disabled || signatureBlocked} onClick={() => onSubmit({ kind: "DELETE", selector: bookmark.selector })}>{saving ? "Saving…" : "Delete bookmark and the bookmarks under it"}</Button> : null}
    </div>
  </div>;
}
