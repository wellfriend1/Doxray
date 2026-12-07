"use client";

import * as React from "react";

import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import type { PdfEditableMetadata, PdfMetadataSpec } from "@/components/document-editor/native-pdf-editor-contracts";

export type NativePdfMetadataMutation = Readonly<{
  selector: PdfEditableMetadata["selector"];
  values: PdfMetadataSpec;
  xmpMode: "PRESERVE" | "SYNC_BASIC_FIELDS";
}>;

function nullable(value: string) {
  return value === "" ? null : value;
}

export function NativePdfMetadataEditor({
  metadata,
  saving,
  disabled,
  requiresSignatureConfirmation,
  signatureConfirmed,
  onSignatureConfirmed,
  onSubmit,
}: {
  metadata: PdfEditableMetadata;
  saving: boolean;
  disabled: boolean;
  requiresSignatureConfirmation: boolean;
  signatureConfirmed: boolean;
  onSignatureConfirmed: (value: boolean) => void;
  onSubmit: (mutation: NativePdfMetadataMutation) => void;
}) {
  const [title, setTitle] = React.useState(metadata.values.title ?? "");
  const [author, setAuthor] = React.useState(metadata.values.author ?? "");
  const [subject, setSubject] = React.useState(metadata.values.subject ?? "");
  const [keywords, setKeywords] = React.useState(metadata.values.keywords.join("\n"));
  const [xmpMode, setXmpMode] = React.useState<"PRESERVE" | "SYNC_BASIC_FIELDS">(
    metadata.canSyncXmp ? "SYNC_BASIC_FIELDS" : "PRESERVE",
  );
  const keywordValues = keywords.split(/\r?\n/u).map((value) => value.trim()).filter(Boolean);
  const keywordSet = new Set(keywordValues);
  const keywordsValid = keywordValues.length <= 128
    && keywordSet.size === keywordValues.length
    && keywordValues.every((value) => value.length <= 256 && !value.includes(","));
  const values: PdfMetadataSpec = {
    title: nullable(title),
    author: nullable(author),
    subject: nullable(subject),
    keywords: keywordValues,
  };
  const changed = JSON.stringify(values) !== JSON.stringify(metadata.values)
    || (xmpMode === "SYNC_BASIC_FIELDS" && metadata.selector.xmpState !== "WELLFRIEND_OWNED");
  const blocked = disabled || saving || !keywordsValid || !changed
    || (requiresSignatureConfirmation && !signatureConfirmed)
    || (xmpMode === "SYNC_BASIC_FIELDS" && !metadata.canSyncXmp);

  return <div className="grid gap-4 rounded-[var(--wf-control-radius)] border-2 border-[var(--border-default)] bg-[var(--bg-elevated)] p-4">
    <div>
      <p className="text-label">Document metadata</p>
      <h3 className="mt-1 font-display text-[18px] font-bold">Title, author, subject and keywords</h3>
      <p className="mt-2 text-body-sm text-[var(--text-secondary)]">Saving creates a new version. Metadata written by other apps is kept.</p>
    </div>
    <div className="grid gap-3 sm:grid-cols-2">
      <label className="grid gap-1.5"><span className="text-label">Title</span><Input value={title} maxLength={2_048} disabled={disabled || saving} onChange={(event) => setTitle(event.target.value)} /></label>
      <label className="grid gap-1.5"><span className="text-label">Author</span><Input value={author} maxLength={2_048} disabled={disabled || saving} onChange={(event) => setAuthor(event.target.value)} /></label>
      <label className="grid gap-1.5 sm:col-span-2"><span className="text-label">Subject</span><Textarea value={subject} maxLength={2_048} disabled={disabled || saving} onChange={(event) => setSubject(event.target.value)} /></label>
      <label className="grid gap-1.5 sm:col-span-2"><span className="text-label">Keywords · one per line</span><Textarea value={keywords} maxLength={32_768} disabled={disabled || saving} aria-describedby="native-pdf-metadata-keywords-help" onChange={(event) => setKeywords(event.target.value)} /></label>
      <p id="native-pdf-metadata-keywords-help" className={`text-xs font-semibold sm:col-span-2 ${keywordsValid ? "text-[var(--text-secondary)]" : "text-[var(--text-danger)]"}`}>{keywordsValid ? `${keywordValues.length} of 128 keywords. Keywords can't contain commas.` : "Use up to 128 different keywords, one per line, without commas, each up to 256 characters."}</p>
    </div>
    <fieldset className="grid gap-2">
      <legend className="text-label">Extended metadata</legend>
      <div className="grid gap-2 sm:grid-cols-2">
        <Button type="button" variant={xmpMode === "SYNC_BASIC_FIELDS" ? "documentPrimary" : "secondary"} disabled={disabled || saving || !metadata.canSyncXmp} aria-pressed={xmpMode === "SYNC_BASIC_FIELDS"} onClick={() => setXmpMode("SYNC_BASIC_FIELDS")}>Update it too</Button>
        <Button type="button" variant={xmpMode === "PRESERVE" ? "documentPrimary" : "secondary"} disabled={disabled || saving} aria-pressed={xmpMode === "PRESERVE"} onClick={() => setXmpMode("PRESERVE")}>Keep it as it is</Button>
      </div>
      <p className="text-xs font-semibold text-[var(--text-secondary)]">Extended metadata: {metadata.selector.xmpState === "ABSENT" ? "none" : metadata.selector.xmpState === "WELLFRIEND_OWNED" ? "written by Wellfriend, can be updated" : "written by another app, kept as it is"}.</p>
      {!metadata.canSyncXmp ? <p className="rounded-[var(--wf-control-radius)] border border-[var(--status-warning-border)] bg-[var(--status-warning-bg)] p-3 text-xs font-bold text-[var(--status-warning-text)]">This PDF's extended metadata was written by another app and is kept as it is. Only the basic properties change.</p> : null}
    </fieldset>
    {requiresSignatureConfirmation ? <label className="flex min-h-11 items-start gap-2 rounded-[var(--wf-control-radius)] border-2 border-[var(--status-danger-border)] bg-[var(--status-danger-bg)] p-3 font-ui text-[12px] font-bold"><Checkbox checked={signatureConfirmed} onCheckedChange={(checked) => onSignatureConfirmed(checked === true)} className="mt-0.5" /><span>I understand that this creates a new version, on which the existing signature is no longer valid.</span></label> : null}
    <div className="flex flex-wrap items-center gap-2">
      <Button type="button" variant="documentPrimary" disabled={blocked} onClick={() => onSubmit({ selector: metadata.selector, values, xmpMode })}>{saving ? "Saving…" : "Save properties"}</Button>
      <span className="font-mono text-[10px] text-[var(--text-tertiary)]">Info: {metadata.selector.infoLocation.toLowerCase().replaceAll("_", " ")} · XMP: {metadata.selector.xmpState.toLowerCase().replaceAll("_", " ")}</span>
    </div>
  </div>;
}
