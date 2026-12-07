"use client";

import * as React from "react";
import { AlertTriangle, ArrowDown, ArrowUp, Crosshair, Pencil } from "lucide-react";

import { OCR_REMAP_TEMPLATE_NOTE, OcrColumnRemapButton, ocrUndoRemap, type OcrRemapDone } from "@/components/dashboard/ocr/ocr-column-remap";
import { OcrReviewPage, type OcrPageHighlight } from "@/components/dashboard/ocr/ocr-review-page";
import { EmptyState, WorkPanel } from "@/components/dashboard/primitives";
import { Alert } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { PendingAction } from "@/components/ui/pending-action";
import { ResponsiveDataSurface } from "@/components/ui/responsive-data-surface";
import { ocrIdempotencyKey, OcrRequestError, saveOcrFieldEdits, type OcrExtractedDocument, type OcrFieldEdit, type OcrFieldEditsResult, type OcrResultPage } from "@/lib/ocr/api";
import { ocrErrorMessage, ocrRefusedEditMessage } from "@/lib/ocr/errors";
import {
  ocrApplyToAllTargets,
  ocrConfidencePercent,
  ocrConfidenceTone,
  ocrFailedChecks,
  ocrFieldFlagged,
  ocrFieldLabel,
  ocrLineItems,
  ocrNextFlagged,
  ocrReviewFields,
  ocrReviewSlots,
  ocrSlotId,
  type OcrConfidenceTone,
  type OcrReviewField,
} from "@/lib/ocr/document";
import { cn } from "@/lib/utils";

/** Review colours (§14.2) from the status tokens: under 0.8 yellow, under 0.5 red. */
const TONE_CELL: Record<OcrConfidenceTone, string> = {
  danger: "rounded-[var(--wf-control-radius)] bg-[var(--status-danger-bg)] px-1.5 py-0.5 text-[var(--text-danger)]",
  warning: "rounded-[var(--wf-control-radius)] bg-[var(--status-warning-bg)] px-1.5 py-0.5 text-[var(--text-warning)]",
  ok: "",
  none: "",
};

const TONE_BADGE: Record<OcrConfidenceTone, "danger" | "warning" | "success" | "neutral"> = {
  danger: "danger",
  warning: "warning",
  ok: "success",
  none: "neutral",
};

const TONE_TEXT: Record<OcrConfidenceTone, string> = {
  danger: "Check this value",
  warning: "Review suggested",
  ok: "Confident",
  none: "No score",
};

function FieldValue({ field }: { field: OcrReviewField }) {
  const tone = ocrConfidenceTone(field.confidence);
  return (
    <span className={cn("inline-block max-w-full break-words font-ui text-[13px] font-bold", TONE_CELL[tone])}>
      {field.value || <span className="font-semibold text-[var(--text-tertiary)]">Empty</span>}
      {field.edited ? <span className="ml-1 font-semibold text-[var(--text-secondary)]">(edited)</span> : null}
    </span>
  );
}

/** The value as it was read, kept next to a correction (saved or not yet saved). */
function ReadAs({ field }: { field: OcrReviewField }) {
  return (
    <span className="w-full break-words font-ui text-[12px] font-semibold text-[var(--text-secondary)]">
      Read as: {field.original ? <q>{field.original}</q> : <span className="text-[var(--text-tertiary)]">empty</span>}
    </span>
  );
}

/** Where one correctable value sits: its document, its line item (if any) and its key. */
type ValueSlot = { document: number; lineItem: number | null; key: string; name: string; documentLabel: string };

/** A correction not saved yet: the edit the bulk request sends, and where it belongs. */
type Draft = ValueSlot & { id: string; value: string | null };

type ReviewEditing = {
  drafts: ReadonlyMap<string, Draft>;
  refused: { id: string | null; message: string } | null;
  saving: boolean;
  /** The value shown on the page, and the one whose editor is open (one at a time). */
  selectedId: string | null;
  editingId: string | null;
  stage: (slot: ValueSlot, value: string | null, current: OcrReviewField) => void;
  unstage: (id: string) => void;
  select: (slot: ValueSlot, field: OcrReviewField) => void;
  openEditor: (slot: ValueSlot, field: OcrReviewField) => void;
  closeEditor: (id: string) => void;
  /** Tab / Shift+Tab in an editor: keep the change and open the next (or previous) flagged value. */
  advance: (fromId: string, direction: 1 | -1) => void;
  /** "Apply to all": how many other documents would take this correction, and staging it there. */
  applyCount: (slot: ValueSlot, value: string) => number;
  applyToAll: (slot: ValueSlot, value: string) => void;
  /** The column remap on each line-item column's header (§14.2). */
  remap: { jobId: string; documents: readonly OcrExtractedDocument[]; blocked: string | null; onDone: (done: OcrRemapDone) => void };
};

function plural(count: number, one: string, many: string) {
  return `${count.toLocaleString("en-US")} ${count === 1 ? one : many}`;
}

/**
 * The open editor of one value: the shared input in place. Enter keeps the
 * change, Escape cancels, Tab keeps it and opens the next flagged value
 * (Shift+Tab the previous one), so a reviewer can work through a batch from
 * the keyboard; Tab from the Keep or Cancel button moves on as usual. Kept
 * changes wait, marked Unsaved, for Save.
 */
function ValueEditor({ field, slot, initial, editing }: { field: OcrReviewField; slot: ValueSlot; initial: string; editing: ReviewEditing }) {
  const [text, setText] = React.useState(initial);
  const inputId = React.useId();
  const id = ocrSlotId(slot);
  return (
    <form
      data-ocr-editor={id}
      className="grid min-w-0 gap-1.5"
      onSubmit={(event) => { event.preventDefault(); editing.stage(slot, text, field); editing.closeEditor(id); }}
      onKeyDown={(event) => {
        if (event.key === "Escape") { event.preventDefault(); editing.closeEditor(id); return; }
        if (event.key === "Tab" && event.target instanceof HTMLInputElement) {
          event.preventDefault();
          editing.stage(slot, text, field);
          editing.advance(id, event.shiftKey ? -1 : 1);
        }
      }}
    >
      <label htmlFor={inputId} className="sr-only">{slot.name}</label>
      <Input id={inputId} value={text} onChange={(event) => setText(event.target.value)} maxLength={4000} autoFocus aria-describedby={`${inputId}-help`} />
      <span id={`${inputId}-help`} className="font-ui text-[12px] font-semibold text-[var(--text-secondary)]">Enter keeps it, Tab keeps it and opens the next flagged value, Escape cancels. Saved with the other changes when you select Save.</span>
      <span className="flex flex-wrap gap-1">
        <Button type="submit" size="sm">Keep</Button>
        <Button type="button" size="sm" variant="secondary" onClick={() => editing.closeEditor(id)}>Cancel</Button>
      </span>
      <ReadAs field={field} />
    </form>
  );
}

/**
 * A value with its page marker and inline editing (architecture §14.2): the
 * marker shows where it was read; Edit opens the editor in place. A
 * corrected value can be undone back to what was read, and the value read
 * stays visible next to any correction. A field correction can be applied
 * to the same field of every other document ("Apply to all"). Values that
 * cannot be corrected (nested groups) stay read-only.
 */
function EditableValue({ field, slot, editing: review }: { field: OcrReviewField; slot: ValueSlot | null; editing: ReviewEditing }) {
  if (!slot) return <FieldValue field={field} />;
  const id = ocrSlotId(slot);
  const draft = review.drafts.get(id);
  const refused = review.refused && review.refused.id === id ? review.refused.message : null;
  const flagged = ocrFieldFlagged(field);
  const selected = review.selectedId === id;

  if (review.editingId === id) {
    return <ValueEditor field={field} slot={slot} editing={review} initial={draft ? (draft.value ?? field.original) : field.value} />;
  }
  const corrected = draft && draft.value !== null && slot.lineItem === null ? draft.value : null;
  const others = corrected === null ? 0 : review.applyCount(slot, corrected);
  return (
    <span data-ocr-slot={id} className="inline-flex max-w-full flex-wrap items-center gap-1">
      <Button
        type="button"
        size="icon"
        variant={selected ? "outline" : "ghost"}
        aria-pressed={selected}
        aria-label={`Show ${slot.name} on the page${flagged ? " (flagged for review)" : ""}`}
        title="Show on the page"
        data-ocr-locate={id}
        data-ocr-flagged={flagged ? "true" : undefined}
        onClick={() => review.select(slot, field)}
        onFocus={() => review.select(slot, field)}
      >
        <Crosshair size={14} aria-hidden="true" />
      </Button>
      {draft ? (
        <>
          <span className="inline-block max-w-full break-words font-ui text-[13px] font-bold text-[var(--text-primary)]">
            {draft.value === null ? (field.original || <span className="font-semibold text-[var(--text-tertiary)]">Empty</span>) : (draft.value || <span className="font-semibold text-[var(--text-tertiary)]">Empty</span>)}
          </span>
          <Badge variant="warning">{draft.value === null ? "Unsaved · back to the value read" : "Unsaved"}</Badge>
        </>
      ) : (
        <FieldValue field={field} />
      )}
      <Button type="button" size="sm" variant="ghost" aria-label={`Edit ${slot.name}`} disabled={review.saving} onClick={() => review.openEditor(slot, field)}>
        <Pencil size={13} aria-hidden="true" /> Edit
      </Button>
      {draft ? (
        <Button type="button" size="sm" variant="ghost" aria-label={`Discard the change to ${slot.name}`} disabled={review.saving} onClick={() => review.unstage(id)}>Discard</Button>
      ) : field.edited ? (
        <Button type="button" size="sm" variant="ghost" aria-label={`Undo the correction of ${slot.name}`} disabled={review.saving} onClick={() => review.stage(slot, null, field)}>Undo</Button>
      ) : null}
      {corrected !== null && others > 0 ? (
        <Button
          type="button"
          size="sm"
          variant="secondary"
          aria-label={`Apply this correction to ${field.name} in ${plural(others, "other document", "other documents")}`}
          disabled={review.saving}
          onClick={() => review.applyToAll(slot, corrected)}
        >
          Apply to all · {others}
        </Button>
      ) : null}
      {draft || field.edited ? <ReadAs field={field} /> : null}
      {field.source ? <q className="w-full break-words font-ui text-[12px] font-semibold text-[var(--text-secondary)]">{field.source}</q> : null}
      {refused ? <span role="alert" className="w-full font-ui text-[12px] font-semibold text-[var(--text-danger)]">Not saved: {refused}</span> : null}
    </span>
  );
}

/** A value's confidence with its review colour and words (also used by the template test). */
export function OcrConfidenceBadge({ value }: { value: number | null }) {
  const tone = ocrConfidenceTone(value);
  return <Badge variant={TONE_BADGE[tone]}>{ocrConfidencePercent(value)} · {TONE_TEXT[tone]}</Badge>;
}

function DocumentReview({ document, index, editing }: { document: OcrExtractedDocument; index: number; editing: ReviewEditing }) {
  const fields = ocrReviewFields(document);
  const failed = ocrFailedChecks(document);
  const items = ocrLineItems(document);
  const flagged = fields.filter((field) => field.key && ocrFieldFlagged(field)).length
    + items.rows.reduce((count, row) => count + row.filter((cell) => cell.key && ocrFieldFlagged(cell)).length, 0);
  const documentLabel = `document ${index + 1} (${ocrFieldLabel(document.type)})`;
  return (
    <section className="grid min-w-0 gap-3" aria-label={`Document ${index + 1}: ${ocrFieldLabel(document.type)}`}>
      <div className="flex min-w-0 flex-wrap items-center gap-2">
        <h3 className="font-display text-[15px] font-bold text-[var(--text-primary)]">{ocrFieldLabel(document.type)}</h3>
        <OcrConfidenceBadge value={document.type_confidence} />
        <span className="font-ui text-[12px] font-semibold text-[var(--text-secondary)]">
          {document.pages.length === 1 ? `Page ${document.pages[0]}` : `Pages ${document.pages.join(", ")}`} · {flagged === 1 ? "1 value to review" : `${flagged} values to review`}
        </span>
      </div>
      {failed.length || document.document_inconsistent ? (
        <div className="grid min-w-0 gap-1.5">
          <Alert tone="warning" icon={AlertTriangle}>Some checks did not pass. Values are shown as read; nothing was changed to make them add up.</Alert>
          <ul className="list-disc pl-5 font-ui text-[13px] font-semibold leading-5 text-[var(--text-secondary)]">
            {failed.map((check) => <li key={check}>{check}</li>)}
            {document.document_inconsistent && !failed.length ? <li>The document&apos;s numbers don&apos;t agree with each other.</li> : null}
          </ul>
        </div>
      ) : null}
      {fields.length ? (
        <ResponsiveDataSurface
          density="compact"
          columns={["Field", "Value", "Confidence"]}
          columnLayout={[{ width: 130 }, { width: 220, grow: true }, { width: 150 }]}
          rowLabels={fields.map((field) => field.name)}
          rows={fields.map((field) => [
            <span key="name" className="font-bold">{field.name}</span>,
            <EditableValue key="value" field={field} editing={editing} slot={field.key ? { document: index, lineItem: null, key: field.key, name: field.name, documentLabel } : null} />,
            <OcrConfidenceBadge key="confidence" value={field.confidence} />,
          ])}
        />
      ) : (
        <EmptyState>No fields were found in this document.</EmptyState>
      )}
      {items.rows.length ? (
        <div className="grid min-w-0 gap-2">
          <h4 className="font-ui text-[12px] font-bold uppercase tracking-[0.1em] text-[var(--text-tertiary)]">Line items · {items.rows.length}</h4>
          <ResponsiveDataSurface
            density="compact"
            columns={items.columns.map(ocrFieldLabel)}
            headers={items.columns.map((column) => (
              <OcrColumnRemapButton key={column} jobId={editing.remap.jobId} documents={editing.remap.documents} column={column} blocked={editing.remap.blocked} onDone={editing.remap.onDone} />
            ))}
            columnLayout={items.columns.map(() => ({ width: 190 }))}
            rows={items.rows.map((row, rowIndex) => row.map((cell, column) => (
              <EditableValue
                key={items.columns[column]}
                field={cell}
                editing={editing}
                slot={cell.key ? { document: index, lineItem: rowIndex, key: cell.key, name: `Line item ${rowIndex + 1} · ${cell.name}`, documentLabel } : null}
              />
            )))}
          />
        </div>
      ) : null}
    </section>
  );
}

/** The copy of an element that is shown (the record surface draws a card and a table row for each value). */
function visible(root: HTMLElement | null, selector: string): HTMLElement | null {
  if (!root) return null;
  return [...root.querySelectorAll<HTMLElement>(selector)].find((element) => element.getClientRects().length > 0) ?? null;
}

/** Scrolls `element` into view inside `pane` and its table, without moving the page around them. */
function reveal(pane: HTMLElement | null, element: HTMLElement) {
  const table = element.closest<HTMLElement>(".wf-table-scroll");
  if (table) {
    const outer = table.getBoundingClientRect();
    const inner = element.getBoundingClientRect();
    if (inner.left < outer.left || inner.right > outer.right) table.scrollLeft += inner.left - outer.left - 16;
  }
  if (!pane) return;
  const outer = pane.getBoundingClientRect();
  const inner = element.getBoundingClientRect();
  if (inner.top < outer.top + 8 || inner.bottom > outer.bottom - 8) pane.scrollTop += inner.top - outer.top - outer.height / 3;
}

/** Keys typed into a field are text, never review shortcuts. */
function typing(target: EventTarget | null) {
  return target instanceof HTMLElement && (target.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(target.tagName));
}

/**
 * The Extract review screen (architecture §14.2): the page on the left with
 * the selected value's source marked, the documents' fields and line items
 * on the right, each document's failed checks first. N / Shift+N move to the
 * next / previous flagged value (under 80% confidence or named by a failed
 * check); in an editor, Tab keeps the change and opens the next one. Every
 * value can be corrected in place, across every document of the job, and a
 * field correction can be applied to every document; Save sends them all in
 * one request (`{ "edits": [...] }`), applied all or none. The save bar sits
 * at the foot of the values pane, which scrolls on its own inside the
 * review frame, so it stays in reach on a long review (the dashboard frame
 * clips horizontal overflow, which disables `position: sticky` against the
 * window). A refused change is named next to its value and in the save bar,
 * and every other unsaved change is kept. A correction is kept next to the
 * value that was read (`edited_value`), and the downloads use it once they
 * are prepared again.
 */
export function OcrReview({
  jobId,
  documents,
  pages,
  pageCount,
  hasMore,
  loadingMore,
  onLoadMore,
  imagesDeleted,
  imagesExpireAt,
}: {
  jobId: string;
  documents: OcrExtractedDocument[];
  pages: readonly OcrResultPage[];
  pageCount: number;
  hasMore: boolean;
  loadingMore: boolean;
  onLoadMore: () => void;
  imagesDeleted: boolean;
  /** When the page images are deleted (ms since the epoch). */
  imagesExpireAt: number;
}) {
  // The server's copy after each save, over the documents as loaded.
  const [corrected, setCorrected] = React.useState<Record<number, OcrExtractedDocument>>({});
  const [drafts, setDrafts] = React.useState<ReadonlyMap<string, Draft>>(new Map());
  const [refused, setRefused] = React.useState<{ id: string | null; message: string; name: string | null } | null>(null);
  const [saving, setSaving] = React.useState(false);
  const [notice, setNotice] = React.useState<string | null>(null);
  // The last column remap made here, which can be undone from the save bar.
  const [remapped, setRemapped] = React.useState<{ from: string; to: string } | null>(null);
  const [undoing, setUndoing] = React.useState(false);
  const undoIntent = React.useRef<string | null>(null);
  const [selected, setSelected] = React.useState<{ id: string; highlight: OcrPageHighlight } | null>(null);
  const [editingId, setEditingId] = React.useState<string | null>(null);
  const [pageNo, setPageNo] = React.useState<number | null>(documents[0]?.pages[0] ?? (pageCount > 0 ? 1 : null));
  const [pageOpen, setPageOpen] = React.useState(true);
  const [announcement, setAnnouncement] = React.useState("");
  const valuesPane = React.useRef<HTMLDivElement>(null);
  // One key per save intent: a retry after a lost response reuses it; any change starts a new one.
  const intent = React.useRef<string | null>(null);
  const shown = documents.map((document, index) => corrected[index] ?? document);
  const slots = ocrReviewSlots(shown);
  const flaggedCount = slots.filter((slot) => ocrFieldFlagged(slot.field)).length;

  // Unsaved corrections are not lost silently when the page is closed.
  const unsaved = drafts.size > 0;
  React.useEffect(() => {
    if (!unsaved) return;
    const warn = (event: BeforeUnloadEvent) => event.preventDefault();
    window.addEventListener("beforeunload", warn);
    return () => window.removeEventListener("beforeunload", warn);
  }, [unsaved]);

  function slotFor(id: string): { slot: ValueSlot; field: OcrReviewField } | null {
    const found = slots.find((candidate) => ocrSlotId(candidate) === id);
    if (!found) return null;
    const document = shown[found.document];
    const name = found.lineItem === null ? found.field.name : `Line item ${found.lineItem + 1} · ${found.field.name}`;
    return {
      slot: { document: found.document, lineItem: found.lineItem, key: found.key, name, documentLabel: `document ${found.document + 1} (${ocrFieldLabel(document.type)})` },
      field: found.field,
    };
  }

  function select(slot: ValueSlot, field: OcrReviewField) {
    const id = ocrSlotId(slot);
    const page = field.page ?? shown[slot.document]?.pages[0] ?? null;
    setSelected((now) => (now?.id === id ? now : { id, highlight: { name: slot.name, page, box: field.box } }));
    if (page !== null) setPageNo(page);
  }

  /** Selects a value and moves focus to its page marker (the shown copy), or opens its editor. */
  function focusSlot(id: string, edit = false) {
    const found = slotFor(id);
    if (!found) return;
    select(found.slot, found.field);
    setEditingId(edit ? id : null);
    window.requestAnimationFrame(() => {
      const target = edit ? visible(valuesPane.current, `[data-ocr-editor="${id}"] input`) : visible(valuesPane.current, `[data-ocr-locate="${id}"]`);
      if (!target) return;
      reveal(valuesPane.current, target);
      target.focus({ preventScroll: true });
    });
  }

  function goFlagged(direction: 1 | -1) {
    const next = ocrNextFlagged(slots, selected?.id ?? null, direction);
    if (!next) {
      setAnnouncement("No values are flagged for review.");
      return;
    }
    focusSlot(ocrSlotId(next));
  }

  /** Takes the server's copy of every document a save or a remap changed. */
  function takeDocuments(result: OcrFieldEditsResult) {
    setCorrected((current) => {
      const next = { ...current };
      for (const item of result.documents) if (item.document) next[item.index] = item.document;
      return next;
    });
  }

  function remapDone(done: OcrRemapDone) {
    takeDocuments(done.result);
    setRefused(null);
    const moved = `The ${ocrFieldLabel(done.from)} values were moved to ${ocrFieldLabel(done.to)} in ${plural(done.result.documents.length, "document", "documents")}.`;
    setRemapped(done.undo ? null : { from: done.from, to: done.to });
    setNotice(done.undo
      ? `Both columns are back to the values read.${done.result.rendering ? " Your downloads are being updated." : ""}`
      : `${moved} ${OCR_REMAP_TEMPLATE_NOTE}${done.result.rendering ? " Your downloads are being updated with the moved values." : ""}`);
    setAnnouncement(done.undo ? "The column move was undone." : moved);
  }

  async function undoRemap() {
    if (!remapped || undoing) return;
    undoIntent.current ??= ocrIdempotencyKey();
    setUndoing(true);
    try {
      const result = await ocrUndoRemap(jobId, remapped, undoIntent.current);
      undoIntent.current = null;
      remapDone({ ...remapped, undo: true, result });
    } catch (error) {
      if (error instanceof OcrRequestError) undoIntent.current = null;
      setNotice(`The move was not undone. ${ocrErrorMessage(error)}`);
    } finally {
      setUndoing(false);
    }
  }

  const editing: ReviewEditing = {
    remap: {
      jobId,
      documents: shown,
      blocked: saving || undoing ? "A change is being saved." : drafts.size > 0 ? "Save or discard your other changes first." : null,
      onDone: remapDone,
    },
    drafts,
    refused,
    saving,
    selectedId: selected?.id ?? null,
    editingId,
    stage(slot, value, current) {
      const id = ocrSlotId(slot);
      intent.current = null;
      setNotice(null);
      setRefused((now) => (now?.id === id ? null : now));
      setDrafts((now) => {
        const next = new Map(now);
        // Keeping the value already shown (or undoing nothing) is no change.
        if ((value !== null && value === current.value) || (value === null && !current.edited)) next.delete(id);
        else next.set(id, { ...slot, id, value });
        return next;
      });
    },
    unstage(id) {
      intent.current = null;
      setRefused((now) => (now?.id === id ? null : now));
      setDrafts((now) => {
        const next = new Map(now);
        next.delete(id);
        return next;
      });
    },
    select,
    openEditor(slot, field) {
      select(slot, field);
      setEditingId(ocrSlotId(slot));
    },
    closeEditor(id) {
      focusSlot(id);
    },
    advance(fromId, direction) {
      // The next flagged value opens in its editor; with no other one, the change is kept and the editor closes.
      const next = ocrNextFlagged(slots, fromId, direction);
      const nextId = next ? ocrSlotId(next) : fromId;
      focusSlot(nextId, nextId !== fromId);
    },
    applyCount(slot, value) {
      return ocrApplyToAllTargets(shown, slot.document, slot.key, value).length;
    },
    applyToAll(slot, value) {
      const targets = ocrApplyToAllTargets(shown, slot.document, slot.key, value);
      if (!targets.length) return;
      intent.current = null;
      setNotice(null);
      setDrafts((now) => {
        const next = new Map(now);
        for (const target of targets) {
          const other: ValueSlot = {
            document: target.document,
            lineItem: null,
            key: slot.key,
            name: target.field.name,
            documentLabel: `document ${target.document + 1} (${ocrFieldLabel(shown[target.document].type)})`,
          };
          const id = ocrSlotId(other);
          next.set(id, { ...other, id, value });
        }
        return next;
      });
      setAnnouncement(`The correction of ${slot.name} was applied to ${plural(targets.length, "other document", "other documents")}. Save to keep it.`);
    },
  };

  async function save() {
    const pending = [...drafts.values()];
    if (!pending.length || saving) return;
    const edits: OcrFieldEdit[] = pending.map((draft) => ({
      document: draft.document,
      ...(draft.lineItem === null ? {} : { line_item: draft.lineItem }),
      field: draft.key,
      value: draft.value,
    }));
    intent.current ??= ocrIdempotencyKey();
    setSaving(true);
    setRefused(null);
    setNotice(null);
    try {
      const result = await saveOcrFieldEdits(jobId, edits, intent.current);
      intent.current = null;
      takeDocuments(result);
      setDrafts(new Map());
      const saved = `Saved ${plural(edits.length, "change", "changes")}.`;
      setNotice(result.rendering ? `${saved} Your downloads are being updated with the corrected values; this takes a few seconds.` : saved);
    } catch (error) {
      // Nothing was saved (all or none). Name the refused change and keep every draft.
      if (error instanceof OcrRequestError) intent.current = null;
      const position = error instanceof OcrRequestError ? error.edit : null;
      const draft = position !== null && position >= 0 && position < pending.length ? pending[position] : null;
      setRefused({ id: draft?.id ?? null, message: ocrRefusedEditMessage(error), name: draft ? `${draft.name} in ${draft.documentLabel}` : null });
    } finally {
      setSaving(false);
    }
  }

  function discardAll() {
    intent.current = null;
    setDrafts(new Map());
    setRefused(null);
  }

  const documentCount = new Set([...drafts.values()].map((draft) => draft.document)).size;
  return (
    <WorkPanel title="Review extracted data" eyebrow="Yellow: under 80% confidence · Red: under 50%">
      {/* N / Shift+N work while focus is anywhere in the review, and never while typing in a field. */}
      <div
        className="grid min-w-0 gap-3"
        onKeyDown={(event) => {
          if (event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey || typing(event.target) || event.key.toLowerCase() !== "n") return;
          event.preventDefault();
          goFlagged(event.shiftKey ? -1 : 1);
        }}
      >
        <p className="font-ui text-[13px] font-semibold leading-5 text-[var(--text-secondary)]">
          Select the marker next to a value to see where it was read on the page. Press N for the next flagged value and Shift+N for the previous one. Correct as many values as you need, in any document, then save them together; the value that was read is kept alongside your correction, and downloads use the corrected value. To fix a column that was read into the wrong place, use the move button on its header: it moves that column&apos;s values in every document at once.
        </p>
        <div className="flex min-w-0 flex-wrap items-center gap-2">
          <span className="mr-auto font-ui text-[13px] font-bold text-[var(--text-primary)]">{flaggedCount ? plural(flaggedCount, "value flagged for review", "values flagged for review") : "No values flagged for review"}</span>
          <Button type="button" size="sm" variant="secondary" disabled={!flaggedCount} aria-keyshortcuts="Shift+N" onClick={() => goFlagged(-1)}>
            <ArrowUp size={14} aria-hidden="true" /> Previous flagged
          </Button>
          <Button type="button" size="sm" variant="secondary" disabled={!flaggedCount} aria-keyshortcuts="N" onClick={() => goFlagged(1)}>
            <ArrowDown size={14} aria-hidden="true" /> Next flagged
          </Button>
        </div>
        <p className="sr-only" role="status" aria-live="polite">
          {announcement} {unsaved ? `${plural(drafts.size, "unsaved change", "unsaved changes")} in ${plural(documentCount, "document", "documents")}.` : ""}
        </p>
        <div
          data-ocr-review-frame
          className={cn(
            "grid h-[calc(100dvh-8rem)] max-h-[60rem] min-h-[32rem] min-w-0 overflow-hidden rounded-none border-2 border-[var(--border-default)] xl:grid-cols-[minmax(0,5fr)_minmax(0,7fr)] xl:grid-rows-1",
            pageOpen ? "grid-rows-[minmax(0,2fr)_minmax(0,3fr)]" : "grid-rows-[auto_minmax(0,1fr)]",
          )}
        >
          <OcrReviewPage
            jobId={jobId}
            pages={pages}
            pageNo={pageNo}
            pageCount={pageCount}
            onPageChange={setPageNo}
            highlight={selected?.highlight ?? null}
            imagesDeleted={imagesDeleted}
            imagesExpireAt={imagesExpireAt}
            hasMore={hasMore}
            loadingMore={loadingMore}
            onLoadMore={onLoadMore}
            open={pageOpen}
            onToggle={() => setPageOpen((value) => !value)}
          />
          <section aria-label="Extracted values" className="flex min-h-0 min-w-0 flex-col border-t-2 border-[var(--border-default)] xl:border-l-2 xl:border-t-0">
            <div ref={valuesPane} className="min-h-0 flex-1 overflow-y-auto overscroll-contain p-3 sm:p-4">
              <div className="grid min-w-0 gap-6">
                {shown.map((document, index) => (
                  <DocumentReview key={`${document.type}-${index}`} document={document} index={index} editing={editing} />
                ))}
              </div>
            </div>
            {unsaved || refused || notice || remapped ? (
              <div data-ocr-save-bar className="grid flex-none gap-2 border-t-2 border-[var(--border-default)] bg-[var(--bg-surface)] p-3">
                {refused ? (
                  <Alert tone="danger">
                    Nothing was saved.{" "}
                    {refused.name && refused.id ? (
                      <>The change to <a href={`#${refused.id}`} className="font-bold underline underline-offset-2" onClick={(event) => { event.preventDefault(); if (refused.id) focusSlot(refused.id); }}>{refused.name}</a> was refused: {refused.message}</>
                    ) : refused.message}{" "}
                    Correct or discard it, then save again; your other changes are still here.
                  </Alert>
                ) : notice ? <Alert tone="success">{notice}</Alert> : null}
                {remapped && !unsaved ? (
                  <div className="flex min-w-0 flex-wrap items-center justify-between gap-2">
                    <p className="min-w-0 font-ui text-[13px] font-semibold leading-5 text-[var(--text-secondary)]">
                      Moved {ocrFieldLabel(remapped.from)} to {ocrFieldLabel(remapped.to)} in every document. Undo puts both columns back to the values read.
                    </p>
                    <PendingAction pending={undoing} pendingLabel="Undoing the column move">
                      <Button type="button" size="sm" variant="secondary" disabled={undoing} onClick={() => void undoRemap()}>{undoing ? "Undoing…" : "Undo the move"}</Button>
                    </PendingAction>
                  </div>
                ) : null}
                {unsaved ? (
                  <div className="flex min-w-0 flex-wrap items-center justify-between gap-2">
                    <p className="min-w-0 font-ui text-[13px] font-semibold leading-5 text-[var(--text-secondary)]">
                      {plural(drafts.size, "change is", "changes are")} not saved yet, in {plural(documentCount, "document", "documents")}. If one can&apos;t be saved, none is, and your changes stay here. Save or discard them before moving a column.
                    </p>
                    <span className="flex flex-wrap items-center gap-2">
                      <PendingAction pending={saving} pendingLabel="Saving your changes">
                        <Button type="button" size="sm" disabled={saving} onClick={() => void save()}>{saving ? "Saving…" : `Save ${plural(drafts.size, "change", "changes")}`}</Button>
                      </PendingAction>
                      <Button type="button" size="sm" variant="secondary" disabled={saving} onClick={discardAll}>Discard all</Button>
                    </span>
                  </div>
                ) : null}
              </div>
            ) : null}
          </section>
        </div>
      </div>
    </WorkPanel>
  );
}
