"use client";

import { Crop, RotateCw } from "lucide-react";

import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";

export type NativePdfBoxValue = Readonly<{ left: number; bottom: number; right: number; top: number }>;

export type NativePdfEditablePage = Readonly<{
  selector: {
    pageNumber: number;
    pageObject: { number: number; generation: number };
    expectedMediaBox: NativePdfBoxValue;
    expectedCropBox: NativePdfBoxValue;
    expectedRotation: 0 | 90 | 180 | 270;
  };
  mediaBox: NativePdfBoxValue;
  cropBox: NativePdfBoxValue;
  rotation: 0 | 90 | 180 | 270;
}>;

type BoxPrefix = "media" | "crop";
type Coordinate = "Left" | "Bottom" | "Right" | "Top";
export type PageGeometryDraft = Record<`${BoxPrefix}${Coordinate}`, string> & { rotation: 0 | 90 | 180 | 270 };

export function pageGeometryDraft(page: NativePdfEditablePage): PageGeometryDraft {
  return {
    mediaLeft: String(page.mediaBox.left),
    mediaBottom: String(page.mediaBox.bottom),
    mediaRight: String(page.mediaBox.right),
    mediaTop: String(page.mediaBox.top),
    cropLeft: String(page.cropBox.left),
    cropBottom: String(page.cropBox.bottom),
    cropRight: String(page.cropBox.right),
    cropTop: String(page.cropBox.top),
    rotation: page.rotation,
  };
}

export function parsePageGeometryDraft(draft: PageGeometryDraft) {
  const number = (value: string) => value.trim() === "" ? Number.NaN : Number(value);
  const mediaBox = { left: number(draft.mediaLeft), bottom: number(draft.mediaBottom), right: number(draft.mediaRight), top: number(draft.mediaTop) };
  const cropBox = { left: number(draft.cropLeft), bottom: number(draft.cropBottom), right: number(draft.cropRight), top: number(draft.cropTop) };
  const coordinates = [...Object.values(mediaBox), ...Object.values(cropBox)];
  const validBox = (box: NativePdfBoxValue) => box.right - box.left >= 1
    && box.right - box.left <= 20_000
    && box.top - box.bottom >= 1
    && box.top - box.bottom <= 20_000;
  if (
    coordinates.some((value) => !Number.isFinite(value) || Math.abs(value) > 100_000)
    || !validBox(mediaBox)
    || !validBox(cropBox)
    || cropBox.left < mediaBox.left
    || cropBox.bottom < mediaBox.bottom
    || cropBox.right > mediaBox.right
    || cropBox.top > mediaBox.top
  ) return null;
  return { mediaBox, cropBox, rotation: draft.rotation };
}

function boxesEqual(left: NativePdfBoxValue, right: NativePdfBoxValue) {
  return left.left === right.left && left.bottom === right.bottom && left.right === right.right && left.top === right.top;
}

export function pageGeometryChanged(page: NativePdfEditablePage, draft: PageGeometryDraft) {
  const parsed = parsePageGeometryDraft(draft);
  return Boolean(parsed && (
    parsed.rotation !== page.rotation
    || !boxesEqual(parsed.mediaBox, page.mediaBox)
    || !boxesEqual(parsed.cropBox, page.cropBox)
  ));
}

export function NativePdfPageGeometryList({
  pages,
  selected,
  onSelect,
}: {
  pages: readonly NativePdfEditablePage[];
  selected: NativePdfEditablePage | null;
  onSelect: (page: NativePdfEditablePage) => void;
}) {
  return <>
    <div className="mt-4 flex items-start justify-between gap-3">
      <div><p className="text-label">Pages</p><h2 className="mt-1 font-display text-[18px] font-bold">Select a page</h2></div>
      <span className="rounded-full border border-[var(--border-default)] px-2 py-1 font-ui text-[10px] font-bold">{pages.length}</span>
    </div>
    <p className="mt-2 text-body-sm text-[var(--text-secondary)]">Change the rotation, visible area and size of a page. Its content is not changed.</p>
    <div className="mt-4 grid max-h-[500px] gap-2 overflow-y-auto pr-1" role="listbox" aria-label="Pages">
      {pages.map((page) => {
        const active = selected === page;
        return <Button key={`${page.selector.pageObject.number}:${page.selector.pageObject.generation}`} type="button" variant="ghost" role="option" aria-selected={active} onClick={() => onSelect(page)} className={`h-auto min-h-12 w-full flex-col items-start justify-start rounded-[var(--wf-control-radius)] border-2 p-3 text-left ${active ? "border-[var(--border-brand)] bg-[var(--brand-subtle)]" : "border-[var(--border-default)] bg-[var(--bg-page)] hover:bg-[var(--bg-hover)]"}`}>
          <span className="font-ui text-[12px] font-bold text-[var(--text-primary)]">Page {page.selector.pageNumber}</span>
          <span className="mt-1 font-ui text-[10px] font-semibold text-[var(--text-tertiary)]">{page.mediaBox.right - page.mediaBox.left} × {page.mediaBox.top - page.mediaBox.bottom} pt · {page.rotation}°</span>
        </Button>;
      })}
    </div>
  </>;
}

const boxFields: ReadonlyArray<{ prefix: BoxPrefix; title: string }> = [
  { prefix: "media", title: "Page size" },
  { prefix: "crop", title: "Visible area" },
];
const coordinates: ReadonlyArray<Coordinate> = ["Left", "Bottom", "Right", "Top"];

export function NativePdfPageGeometryEditor({
  page,
  draft,
  onDraftChange,
  requiresSignatureConfirmation,
  signatureConfirmed,
  onSignatureConfirmed,
  saving,
  disabled,
  onSubmit,
}: {
  page: NativePdfEditablePage | null;
  draft: PageGeometryDraft | null;
  onDraftChange: (draft: PageGeometryDraft) => void;
  requiresSignatureConfirmation: boolean;
  signatureConfirmed: boolean;
  onSignatureConfirmed: (confirmed: boolean) => void;
  saving: boolean;
  disabled: boolean;
  onSubmit: () => void;
}) {
  if (!page || !draft) return <div className="rounded-[var(--wf-control-radius)] border-2 border-dashed border-[var(--border-default)] p-6 text-center"><p className="font-ui text-[13px] font-bold">No page can be resized</p><p className="mt-1 text-body-sm text-[var(--text-secondary)]">This PDF's page sizes can't be changed here.</p></div>;
  const parsed = parsePageGeometryDraft(draft);
  const changed = pageGeometryChanged(page, draft);
  return <div className="grid gap-4 rounded-[var(--wf-control-radius)] border-2 border-[var(--border-default)] bg-[var(--bg-elevated)] p-4">
    <div><p className="text-label">Page {page.selector.pageNumber}</p><p className="mt-2 font-mono text-[12px] font-bold">Rotated {page.rotation}°</p></div>
    <fieldset className="grid gap-3">
      <legend className="sr-only">Page rotation</legend>
      <div className="flex items-center gap-2"><RotateCw size={15} aria-hidden="true" /><span className="text-label">Rotation</span></div>
      <div className="grid grid-cols-4 gap-2">
        {([0, 90, 180, 270] as const).map((rotation) => <Button key={rotation} type="button" size="sm" variant={draft.rotation === rotation ? "documentPrimary" : "secondary"} onClick={() => onDraftChange({ ...draft, rotation })} disabled={saving || disabled}>{rotation}°</Button>)}
      </div>
    </fieldset>
    {boxFields.map(({ prefix, title }) => <fieldset key={prefix} className="grid gap-2">
      <legend className="flex items-center gap-2 text-label"><Crop size={14} aria-hidden="true" />{title}</legend>
      <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
        {coordinates.map((coordinate) => {
          const key = `${prefix}${coordinate}` as keyof PageGeometryDraft;
          return <label key={key} className="grid gap-1"><span className="font-ui text-[10px] font-bold text-[var(--text-secondary)]">{coordinate}</span><Input value={String(draft[key])} inputMode="decimal" disabled={saving || disabled} onChange={(event) => onDraftChange({ ...draft, [key]: event.target.value })} /></label>;
        })}
      </div>
    </fieldset>)}
    <p className={`text-xs font-semibold ${parsed ? "text-[var(--text-secondary)]" : "text-[var(--status-danger-text)]"}`}>{parsed ? "The visible area must fit inside the page. Sizes go up to 20,000 points." : "Enter valid sizes, and keep the visible area inside the page."}</p>
    {requiresSignatureConfirmation ? <label className="flex min-h-11 items-start gap-2 rounded-[var(--wf-control-radius)] border-2 border-[var(--status-danger-border)] bg-[var(--status-danger-bg)] p-3 font-ui text-[12px] font-bold"><Checkbox checked={signatureConfirmed} onCheckedChange={(checked) => onSignatureConfirmed(checked === true)} className="mt-0.5" /><span>I understand that this creates a new version, on which the existing signature is no longer valid.</span></label> : null}
    <Button type="button" variant="documentPrimary" disabled={saving || disabled || !parsed || !changed || (requiresSignatureConfirmation && !signatureConfirmed)} onClick={onSubmit}>{saving ? "Saving…" : "Save page"}</Button>
  </div>;
}
