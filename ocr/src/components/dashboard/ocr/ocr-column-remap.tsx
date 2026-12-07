"use client";

import * as React from "react";
import { ArrowRightLeft } from "lucide-react";

import { Alert } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { PendingAction } from "@/components/ui/pending-action";
import { PremiumSelect } from "@/components/ui/premium-select";
import { ocrIdempotencyKey, OcrRequestError, remapOcrColumn, type OcrExtractedDocument, type OcrFieldEditsResult } from "@/lib/ocr/api";
import { ocrFieldLabel, ocrLineItemColumns, ocrRemapReach } from "@/lib/ocr/document";
import { ocrErrorMessage } from "@/lib/ocr/errors";

/** The template is not changed by a remap: said in the dialog and after it. */
export const OCR_REMAP_TEMPLATE_NOTE = "Your template is not changed: later jobs map their columns as before.";

function plural(count: number, one: string, many: string) {
  return `${count.toLocaleString("en-US")} ${count === 1 ? one : many}`;
}

export type OcrRemapDone = { from: string; to: string; undo: boolean; result: OcrFieldEditsResult };

/**
 * "Fix a column mapping once" (architecture §14.2): moves every value of one
 * line-item column to another, in every document of the job, in one
 * all-or-none request (`{ "remap": { from, to }, "scope": "line_items" }`).
 * The values read stay next to the moved ones, so the move can be undone,
 * and the job's template is not changed. The control sits on each column's
 * header; it waits while other corrections are unsaved, so a remap never
 * mixes with them.
 */
export function OcrColumnRemapButton({
  jobId,
  documents,
  column,
  blocked,
  onDone,
}: {
  jobId: string;
  documents: readonly OcrExtractedDocument[];
  column: string;
  /** Why it can't run now (unsaved corrections, a save running), or null. */
  blocked: string | null;
  onDone: (done: OcrRemapDone) => void;
}) {
  const [open, setOpen] = React.useState(false);
  const columns = ocrLineItemColumns(documents).filter((candidate) => candidate !== column);
  const [to, setTo] = React.useState(columns[0] ?? "");
  const [pending, setPending] = React.useState(false);
  const [failure, setFailure] = React.useState<string | null>(null);
  const intent = React.useRef<{ to: string; key: string } | null>(null);
  const reach = ocrRemapReach(documents, column);
  const name = ocrFieldLabel(column);

  async function move() {
    if (!to || pending) return;
    if (!intent.current || intent.current.to !== to) intent.current = { to, key: ocrIdempotencyKey() };
    setPending(true);
    setFailure(null);
    try {
      const result = await remapOcrColumn(jobId, { remap: { from: column, to }, scope: "line_items" }, intent.current.key);
      intent.current = null;
      setOpen(false);
      onDone({ from: column, to, undo: false, result });
    } catch (error) {
      if (error instanceof OcrRequestError) intent.current = null;
      setFailure(ocrErrorMessage(error));
    } finally {
      setPending(false);
    }
  }

  return (
    <Dialog open={open} onOpenChange={(next) => { if (!pending) setOpen(next); }}>
      <span className="inline-flex items-center gap-1">
        <span>{name}</span>
        <Button
          type="button"
          size="icon"
          variant="ghost"
          aria-label={`Move the ${name} column's values to another column, in every document`}
          title="Move this column's values"
          disabled={Boolean(blocked) || columns.length === 0 || reach.rows === 0}
          onClick={() => { setFailure(null); setOpen(true); }}
          data-ocr-remap={column}
        >
          <ArrowRightLeft size={13} aria-hidden="true" />
        </Button>
      </span>
      <DialogContent>
        <div className="grid min-w-0 gap-4">
          <div className="grid gap-1.5 pr-8">
            <DialogTitle className="font-display text-[18px] font-bold text-[var(--text-primary)]">Move the {name} column</DialogTitle>
            <DialogDescription className="font-ui text-[13px] font-semibold leading-5 text-[var(--text-secondary)]">
              Moves the values shown in {name} to the column you choose, in {plural(reach.rows, "line item", "line items")} across {plural(reach.documents, "document", "documents")} of this job, and leaves {name} empty. The values that were read are kept next to the moved ones, so you can undo it. {OCR_REMAP_TEMPLATE_NOTE}
            </DialogDescription>
          </div>
          <PremiumSelect
            label="Move the values to"
            value={to}
            onChange={setTo}
            disabled={pending}
            options={columns.map((candidate) => ({ value: candidate, label: ocrFieldLabel(candidate), description: candidate }))}
          />
          {failure ? <Alert tone="danger">Nothing was moved. {failure}</Alert> : null}
          <div className="flex flex-wrap justify-end gap-2">
            <Button type="button" variant="secondary" disabled={pending} onClick={() => setOpen(false)}>Cancel</Button>
            <PendingAction pending={pending} pendingLabel="Moving the column">
              <Button type="button" disabled={pending || !to} onClick={() => void move()}>
                {pending ? "Moving…" : `Move to ${to ? ocrFieldLabel(to) : "…"}`}
              </Button>
            </PendingAction>
          </div>
        </div>
      </DialogContent>
    </Dialog>
  );
}

/** Undo a remap made on this screen: both columns go back to the values read, in every document. */
export async function ocrUndoRemap(jobId: string, done: { from: string; to: string }, idempotencyKey: string) {
  return remapOcrColumn(jobId, { remap: { from: done.from, to: done.to }, scope: "line_items", undo: true }, idempotencyKey);
}
