"use client";

import * as React from "react";

import type { PdfBox, PdfEditableLink, PdfEditableLinkPage, PdfLinkTarget } from "@/components/document-editor/native-pdf-editor-contracts";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";

export type NativePdfLinkMutation =
  | { kind: "CREATE"; page: PdfEditableLinkPage["selector"]; rectangle: PdfBox; target: PdfLinkTarget }
  | { kind: "UPDATE"; selector: PdfEditableLink["selector"]; rectangle: PdfBox; target: PdfLinkTarget }
  | { kind: "DELETE"; selector: PdfEditableLink["selector"] };

function targetLabel(target: PdfLinkTarget) {
  return target.kind === "EXTERNAL_URL" ? target.url : `Page ${target.pageNumber}`;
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

function initialRectangle(link: PdfEditableLink | null): Record<keyof PdfBox, string> {
  const rectangle = link?.rectangle ?? { left: 72, bottom: 72, right: 240, top: 104 };
  return {
    left: String(rectangle.left),
    bottom: String(rectangle.bottom),
    right: String(rectangle.right),
    top: String(rectangle.top),
  };
}

export function NativePdfLinkEditor({
  link,
  page,
  pageCount,
  saving,
  disabled,
  requiresSignatureConfirmation,
  signatureConfirmed,
  onSignatureConfirmed,
  onSubmit,
}: {
  link: PdfEditableLink | null;
  page: PdfEditableLinkPage | null;
  pageCount: number;
  saving: boolean;
  disabled: boolean;
  requiresSignatureConfirmation: boolean;
  signatureConfirmed: boolean;
  onSignatureConfirmed: (confirmed: boolean) => void;
  onSubmit: (mutation: NativePdfLinkMutation) => void;
}) {
  const [action, setAction] = React.useState<"CREATE" | "UPDATE">(link ? "UPDATE" : "CREATE");
  const [rectangle, setRectangle] = React.useState(() => initialRectangle(link));
  const [targetKind, setTargetKind] = React.useState<PdfLinkTarget["kind"]>(link?.target.kind ?? "EXTERNAL_URL");
  const [url, setUrl] = React.useState(link?.target.kind === "EXTERNAL_URL" ? link.target.url : "https://");
  const [internalPage, setInternalPage] = React.useState(String(link?.target.kind === "INTERNAL_PAGE" ? link.target.pageNumber : 1));

  const parsed = Object.fromEntries(Object.entries(rectangle).map(([key, value]) => [key, Number(value)])) as PdfBox;
  const rectangleValid = Object.values(parsed).every(Number.isFinite)
    && Math.abs(parsed.left) <= 100_000
    && Math.abs(parsed.bottom) <= 100_000
    && Math.abs(parsed.right) <= 100_000
    && Math.abs(parsed.top) <= 100_000
    && parsed.right - parsed.left >= 1
    && parsed.right - parsed.left <= 20_000
    && parsed.top - parsed.bottom >= 1
    && parsed.top - parsed.bottom <= 20_000;
  const target: PdfLinkTarget | null = targetKind === "EXTERNAL_URL"
    ? validExternalUrl(url) ? { kind: "EXTERNAL_URL", url } : null
    : Number.isInteger(Number(internalPage)) && Number(internalPage) >= 1 && Number(internalPage) <= pageCount
      ? { kind: "INTERNAL_PAGE", pageNumber: Number(internalPage) }
      : null;
  const changed = Boolean(link && target && (
    JSON.stringify(parsed) !== JSON.stringify(link.rectangle)
    || JSON.stringify(target) !== JSON.stringify(link.target)
  ));
  const signatureBlocked = requiresSignatureConfirmation && !signatureConfirmed;
  const canSubmit = rectangleValid && target && !saving && !disabled && !signatureBlocked;

  function setCoordinate(key: keyof PdfBox, value: string) {
    setRectangle((current) => ({ ...current, [key]: value }));
  }

  return <div className="grid gap-4 rounded-[var(--wf-control-radius)] border-2 border-[var(--border-default)] bg-[var(--bg-elevated)] p-4">
    <div className="flex flex-wrap items-start justify-between gap-3">
      <div>
        <p className="text-label">Link</p>
        <p className="mt-1 text-xs font-semibold text-[var(--text-secondary)]">Add, change or remove a clickable area on the page.</p>
      </div>
      <div className="flex gap-2" role="group" aria-label="Link edit action">
        <Button type="button" size="sm" variant={action === "CREATE" ? "documentPrimary" : "secondary"} onClick={() => { setAction("CREATE"); setRectangle(initialRectangle(null)); }} disabled={saving || disabled}>Create</Button>
        <Button type="button" size="sm" variant={action === "UPDATE" ? "documentPrimary" : "secondary"} onClick={() => setAction("UPDATE")} disabled={!link || saving || disabled}>Edit selected</Button>
      </div>
    </div>

    <p className="rounded-[var(--wf-control-radius)] border border-[var(--border-default)] bg-[var(--bg-page)] p-3 font-mono text-[11px] font-bold">
      {action === "CREATE"
        ? page ? `New link on page ${page.selector.pageNumber}` : "Select a supported page"
        : link ? targetLabel(link.target) : "Select an editable link"}
    </p>

    <fieldset className="grid gap-3 sm:grid-cols-2">
      <legend className="text-label sm:col-span-2">Clickable area (points)</legend>
      {(["left", "bottom", "right", "top"] as const).map((key) => <label key={key} className="grid gap-1.5">
        <span className="text-label">{key}</span>
        <Input aria-label={`Link rectangle ${key}`} type="number" min={-100000} max={100000} step="0.1" value={rectangle[key]} onChange={(event) => setCoordinate(key, event.target.value)} disabled={saving || disabled} />
      </label>)}
    </fieldset>
    {!rectangleValid ? <p role="alert" className="text-xs font-bold text-[var(--text-danger)]">Enter a position, and a width and height from 1 to 20,000 points.</p> : null}

    <fieldset className="grid gap-3">
      <legend className="text-label">Destination</legend>
      <div className="flex flex-wrap gap-2">
        <Button type="button" size="sm" variant={targetKind === "EXTERNAL_URL" ? "documentPrimary" : "secondary"} onClick={() => setTargetKind("EXTERNAL_URL")} disabled={saving || disabled}>Web address</Button>
        <Button type="button" size="sm" variant={targetKind === "INTERNAL_PAGE" ? "documentPrimary" : "secondary"} onClick={() => setTargetKind("INTERNAL_PAGE")} disabled={saving || disabled}>Page in this PDF</Button>
      </div>
      {targetKind === "EXTERNAL_URL" ? <label className="grid gap-1.5">
        <span className="text-label">URL</span>
        <Input aria-label="Web address" type="url" maxLength={2_048} value={url} onChange={(event) => setUrl(event.target.value)} disabled={saving || disabled} placeholder="https://example.com" />
        <span className="text-xs font-semibold text-[var(--text-secondary)]">Use an http, https or mailto address, without a user name or password in it.</span>
      </label> : <label className="grid gap-1.5">
        <span className="text-label">Destination page</span>
        <Input aria-label="Page the link opens" type="number" min={1} max={pageCount} step={1} value={internalPage} onChange={(event) => setInternalPage(event.target.value)} disabled={saving || disabled} />
      </label>}
    </fieldset>

    {requiresSignatureConfirmation ? <label className="flex min-h-11 items-start gap-2 rounded-[var(--wf-control-radius)] border-2 border-[var(--status-danger-border)] bg-[var(--status-danger-bg)] p-3 font-ui text-[12px] font-bold"><Checkbox checked={signatureConfirmed} onCheckedChange={(checked) => onSignatureConfirmed(checked === true)} className="mt-0.5" /><span>I understand that this creates a new version, on which the existing signature is no longer valid.</span></label> : null}

    <div className="flex flex-wrap gap-2 border-t border-[var(--border-default)] pt-4">
      {action === "CREATE" ? <Button type="button" variant="documentPrimary" disabled={!canSubmit || !page} onClick={() => page && target && onSubmit({ kind: "CREATE", page: page.selector, rectangle: parsed, target })}>{saving ? "Saving…" : "Add link"}</Button> : <Button type="button" variant="documentPrimary" disabled={!canSubmit || !link || !changed} onClick={() => link && target && onSubmit({ kind: "UPDATE", selector: link.selector, rectangle: parsed, target })}>{saving ? "Saving…" : "Save link"}</Button>}
      {action === "UPDATE" && link ? <Button type="button" variant="danger" disabled={saving || disabled || signatureBlocked} onClick={() => onSubmit({ kind: "DELETE", selector: link.selector })}>{saving ? "Saving…" : "Delete link"}</Button> : null}
    </div>
  </div>;
}
