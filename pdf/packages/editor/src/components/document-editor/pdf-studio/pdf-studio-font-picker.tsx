"use client";

import * as React from "react";
import { Loader2, Trash2, Upload } from "lucide-react";

import type { ControlDensity } from "@/components/ui/control-geometry";
import type { FontCatalogEntry } from "@/components/document-editor/pdf-studio/pdf-studio-types";
import { cssFamily, familyLabel, fontLabel, fontStoreUsage, loadCssFont, type FontStoreState } from "@/components/document-editor/pdf-studio/pdf-font-library";
import { FontPicker } from "@/components/ui/font-picker";
import { cn } from "@/lib/utils";

/**
 * The editor's font picker (QF-3464): a searchable list of every font the editor can embed (your uploaded fonts,
 * the standard PDF fonts, the library, then the whole Google Fonts catalogue). Each row is only the font's name,
 * drawn in that font, loaded when the row scrolls into view. Choosing a family keeps the current weight and slant
 * when the family has them. "Upload a font" takes a TTF or OTF file; signed in, it is kept in the person's fonts
 * (QF-3682), listed first in every later session, each with a delete option.
 */
/** What adding a font answered: an error to show, a note to show (kept, already kept, kept only for this session), or nothing. */
export type FontUploadResult = string | null | { notice: string };

/** The editor's "add an uploaded font" (QF-3464), for every picker inside it. */
export const FontUploadContext = React.createContext<((file: File) => Promise<FontUploadResult>) | null>(null);

/** QF-3682: the person's fonts: deleting one (an error to show, or null), and where the store stands. */
export type FontStoreControls = { remove: (entry: FontCatalogEntry) => Promise<string | null>; state: FontStoreState };
export const FontStoreContext = React.createContext<FontStoreControls | null>(null);

/** The line under "Upload a font": where uploads go in this session. */
function storeNote(state: FontStoreState | undefined): string | null {
  if (!state) return null;
  if (state.status === "ready") return `Your fonts: ${fontStoreUsage(state.limits)}. Uploads are kept for your next sessions.`;
  if (state.status === "signed-out") return "Fonts you upload stay in this browser for this session. Sign in to keep them for later.";
  if (state.status === "unavailable") return state.message;
  return "Loading your fonts…";
}

/** One row per family: the face that matches the current style, else the family's regular face. */
function familyRows(fonts: FontCatalogEntry[]) {
  const rows = new Map<string, FontCatalogEntry>();
  for (const font of fonts) {
    const current = rows.get(font.familyId);
    if (!current || (font.style === "regular" && current.style !== "regular")) rows.set(font.familyId, font);
  }
  const rank = (entry: FontCatalogEntry) => (entry.origin === "upload" ? 0 : entry.origin === "standard" ? 1 : entry.origin === "google" ? 3 : 2);
  return [...rows.values()].sort((a, b) => rank(a) - rank(b) || (rank(a) === 2 || rank(a) === 3 ? a.family.localeCompare(b.family) : 0));
}

function FontName({ entry, className }: { entry: FontCatalogEntry; className?: string }) {
  const ref = React.useRef<HTMLSpanElement | null>(null);
  const [ready, setReady] = React.useState(false);
  React.useEffect(() => {
    const node = ref.current;
    if (!node) return;
    let live = true;
    const observer = new IntersectionObserver(([seen]) => {
      if (!seen?.isIntersecting) return;
      observer.disconnect();
      void loadCssFont(entry).then(() => { if (live) setReady(true); });
    }, { rootMargin: "120px" });
    observer.observe(node);
    return () => { live = false; observer.disconnect(); };
  }, [entry]);
  return (
    <span ref={ref} className={cn("block min-w-0 truncate", className)} style={ready ? { fontFamily: `"${cssFamily(entry.id)}", var(--font-ui)`, fontWeight: entry.weight, fontStyle: entry.italic ? "italic" : "normal" } : undefined} data-font-ready={ready ? "true" : undefined}>
      {familyLabel(entry)}
    </span>
  );
}

export function PdfStudioFontPicker({
  fonts,
  value,
  onChange,
  onUpload,
  label = "Font",
  disabled,
  specimen = true,
  density = "compact",
  labelVisible = true,
}: {
  fonts: FontCatalogEntry[];
  value: string;
  onChange: (id: string) => void;
  /** Adds an uploaded TTF/OTF; resolves to an error to show, a note, or null when added. */
  onUpload?: (file: File) => Promise<FontUploadResult>;
  label?: string;
  disabled?: boolean;
  /** Draw a sample line under the picker (dialogs); the properties panel previews on the page instead. */
  specimen?: boolean;
  density?: ControlDensity;
  /** The properties panel names the field in its own label column. */
  labelVisible?: boolean;
}) {
  const id = React.useId();
  const uploadFromEditor = React.useContext(FontUploadContext);
  const addFont = onUpload ?? uploadFromEditor;
  const [problem, setProblem] = React.useState<string | null>(null);
  const [notice, setNotice] = React.useState<string | null>(null);
  const [uploading, setUploading] = React.useState(false);
  const store = React.useContext(FontStoreContext);
  /** The stored font whose deletion is being confirmed, and a deletion in flight. */
  const [confirming, setConfirming] = React.useState<string | null>(null);
  const [deleting, setDeleting] = React.useState<string | null>(null);
  const upload = React.useRef<HTMLInputElement | null>(null);
  const selected = fonts.find((font) => font.id === value) ?? null;
  const rows = React.useMemo(() => familyRows(fonts), [fonts]);
  const byFamily = React.useMemo(() => new Map(rows.map((row) => [row.familyId, row])), [rows]);
  // r54 (QF-4268): the editor's families in the shared FontPicker (one search, list and keyboard model for every
  // font list); each row is drawn in its own face (FontName), the editor keeps uploads and your fonts.
  const items = React.useMemo(
    () =>
      rows.map((row) => ({
        value: row.familyId,
        name: familyLabel(row),
        detail: row.removed ? "Removed from your fonts · this session keeps it" : row.origin === "upload" ? (row.storedId ? "Your font" : "This session only") : undefined,
        detailUi: row.removed ? "font-picker-removed" : undefined,
      })),
    [rows],
  );

  React.useEffect(() => {
    if (selected) void loadCssFont(selected);
  }, [selected]);

  /** QF-3682: a confirmed deletion; the editor keeps a face it is using and marks it removed. */
  async function removeStored(row: FontCatalogEntry) {
    if (!store) return;
    setDeleting(row.familyId);
    try {
      const failure = await store.remove(row);
      setProblem(failure);
      setNotice(failure ? null : `${row.family} was deleted from your fonts.`);
      if (!failure) setConfirming(null);
    } finally {
      setDeleting(null);
    }
  }

  /** A family chosen: the face with the current weight and slant, else its regular face. */
  function choose(familyId: string) {
    const row = byFamily.get(familyId);
    if (!row) return;
    const face = fonts.find((font) => font.familyId === row.familyId && font.style === selected?.style) ?? row;
    onChange(face.id);
  }

  const confirmRow = confirming ? byFamily.get(confirming) ?? null : null;
  const footer = (
    <div className="grid gap-1 border-t border-[var(--border-default)] pt-2">
      {confirmRow && store && confirmRow.storedId && !confirmRow.removed ? (
        <div className="grid gap-2 rounded-md bg-[var(--bg-hover)] px-3 py-2" data-ui="font-picker-delete-confirm">
          <p className="font-ui text-[13px] leading-5 text-[var(--text-primary)]">Delete {confirmRow.family} from your fonts? Versions you saved keep it; this session can still use it.</p>
          <div className="flex gap-2">
            <button type="button" disabled={deleting === confirmRow.familyId} onClick={() => void removeStored(confirmRow)} className="inline-flex min-h-9 items-center gap-1 rounded-md bg-[var(--bg-danger,#b42318)] px-3 font-ui text-[13px] font-semibold text-white disabled:opacity-60" data-ui="font-picker-delete-yes">
              {deleting === confirmRow.familyId ? <Loader2 size={13} aria-hidden="true" className="animate-spin" /> : null} Delete
            </button>
            <button type="button" onClick={() => setConfirming(null)} className="inline-flex min-h-9 items-center rounded-md border border-[var(--border-default)] px-3 font-ui text-[13px] font-semibold text-[var(--text-primary)]" data-ui="font-picker-delete-no">Keep</button>
          </div>
        </div>
      ) : null}
      {addFont ? (
        <>
          <button type="button" disabled={uploading} aria-busy={uploading} onClick={() => upload.current?.click()} className="inline-flex min-h-10 items-center justify-center gap-2 rounded-md border border-[var(--border-default)] font-ui text-[13px] font-semibold text-[var(--text-primary)] hover:border-[var(--border-brand)] disabled:opacity-60" data-ui="font-picker-upload">
            {uploading ? <><Loader2 size={14} aria-hidden="true" className="animate-spin" /> Uploading the font…</> : <><Upload size={14} aria-hidden="true" /> Upload a font (TTF or OTF)</>}
          </button>
          {problem ? <p role="alert" className="font-ui text-[12px] text-[var(--text-danger)]" data-ui="font-picker-problem">{problem}</p> : null}
          {notice ? <p role="status" className="font-ui text-[12px] text-[var(--text-secondary)]" data-ui="font-picker-notice">{notice}</p> : null}
          {storeNote(store?.state) ? <p className="font-ui text-[11px] leading-4 text-[var(--text-tertiary)]" data-ui="font-picker-store">{storeNote(store?.state)}</p> : null}
          <input
            ref={upload}
            type="file"
            accept=".ttf,.otf,font/ttf,font/otf,application/font-sfnt"
            className="hidden"
            onChange={async (event) => {
              const file = event.target.files?.[0];
              event.target.value = "";
              if (!file) return;
              setProblem(null);
              setNotice(null);
              setUploading(true);
              try {
                const outcome = await addFont(file);
                if (typeof outcome === "string") setProblem(outcome);
                else if (outcome) setNotice(outcome.notice);
              } finally {
                setUploading(false);
              }
            }}
            data-ui="font-picker-upload-input"
          />
        </>
      ) : null}
    </div>
  );

  return (
    <div className="grid min-w-0 gap-2" data-ui="pdf-studio-font-picker">
      {labelVisible ? <span id={`${id}-label`} className="wf-field-label">{label}</span> : null}
      <FontPicker
        id={id}
        source="catalog"
        items={items}
        value={selected?.familyId ?? ""}
        onChange={choose}
        disabled={disabled || fonts.length === 0}
        ariaLabel={`${label}: ${selected ? fontLabel(selected) : "none"}`}
        density={density === "toolbar" ? "toolbar" : "default"}
        // QF-4402: the field names the chosen font in the interface face at the panel's size (a display face in the
        // field changed its height and the panel's layout); each family is drawn in its own face only in the list.
        triggerContent={selected ? <span className="min-w-0 flex-1 truncate" data-ui="font-picker-value">{familyLabel(selected)}</span> : <span className="flex-1 truncate text-[var(--text-tertiary)]">{fonts.length ? "Choose a font" : "Loading fonts"}</span>}
        renderName={(item) => {
          const row = byFamily.get(item.value);
          return row ? <FontName entry={row} /> : item.name;
        }}
        rowAction={(item) => {
          const row = byFamily.get(item.value);
          if (!row || !store || !row.storedId || row.removed) return null;
          return (
            <button
              type="button"
              onClick={() => { setConfirming(row.familyId); setProblem(null); }}
              aria-label={`Delete ${row.family} from your fonts`}
              title="Delete from your fonts"
              className="mr-1 inline-flex size-9 shrink-0 items-center justify-center rounded-md text-[var(--text-tertiary)] hover:bg-[var(--bg-surface)] hover:text-[var(--text-danger)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-brand)]"
              data-ui="font-picker-delete"
            >
              <Trash2 size={15} aria-hidden="true" />
            </button>
          );
        }}
        footer={footer}
      />
      {selected && specimen ? (
        <p
          className="truncate rounded-lg border border-[var(--border-default)] bg-[var(--bg-surface)] px-3 py-2 text-[17px] leading-6 text-[var(--text-primary)]"
          style={{ fontFamily: `"${cssFamily(selected.id)}", var(--font-ui)`, fontWeight: selected.weight, fontStyle: selected.italic ? "italic" : "normal" }}
          aria-label={`${fontLabel(selected)} sample`}
        >
          The quick brown fox · 0123
        </p>
      ) : null}
    </div>
  );
}
