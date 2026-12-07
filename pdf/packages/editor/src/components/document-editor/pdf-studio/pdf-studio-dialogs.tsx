"use client";

import * as React from "react";
import { TriangleAlert } from "lucide-react";

import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Segmented } from "@/components/ui/segmented";
import { Textarea } from "@/components/ui/textarea";
import { DashboardNumberInput } from "@/components/dashboard/controls";
import { parsePagePosition } from "@/components/document-editor/pdf-studio/pdf-studio-page-menu";
import type { TextOverflowDetails, TextOverflowPolicy } from "@/components/document-editor/pdf-studio/pdf-studio-types";

/** The ways to place text that did not fit (QF-2576). */
export type OverflowChoice = Exclude<TextOverflowPolicy, "refuse">;

/** A request the editor is waiting on; `resolve` settles the opener's promise. */
export type StudioDialog =
  | { kind: "link"; pageCount: number; resolve: (value: { url?: string; targetPage?: number } | null) => void }
  | { kind: "note"; resolve: (value: string | null) => void }
  | { kind: "signature"; resolve: (value: { base64: string; width: number; height: number; label: string } | null) => void }
  | { kind: "signed"; resolve: (value: boolean) => void }
  | { kind: "movePage"; page: number; pageCount: number; resolve: (value: number | null) => void }
  | {
      kind: "overflow";
      /** The page the edit is on, as the user numbers it. */
      page: number;
      /** The policy that was refused (`refuse` for a first attempt). */
      tried: TextOverflowPolicy;
      details: TextOverflowDetails;
      resolve: (value: OverflowChoice | null) => void;
    };

function Footer({ onCancel, confirm, disabled }: { onCancel: () => void; confirm: string; disabled?: boolean }) {
  return (
    <div className="mt-4 flex justify-end gap-2">
      <Button type="button" variant="ghost" size="sm" onClick={onCancel}>Cancel</Button>
      <Button type="submit" size="sm" disabled={disabled}>{confirm}</Button>
    </div>
  );
}

/** QF-9401: "Move to position…" from the page menu: the page number the page takes (1 to the page count). */
function MovePageForm({ page, pageCount, onDone }: { page: number; pageCount: number; onDone: (value: number | null) => void }) {
  const [text, setText] = React.useState(String(page));
  const target = parsePagePosition(text, pageCount);
  return (
    <form
      onSubmit={(event) => {
        event.preventDefault();
        if (target === null) return;
        onDone(target === page ? null : target);
      }}
      className="space-y-3"
    >
      <label className="block space-y-1 font-ui text-xs text-[var(--text-secondary)]">
        Move page {page} to position (1 to {pageCount})
        <Input autoFocus value={text} onChange={(event) => setText(event.target.value)} inputMode="numeric" aria-invalid={target === null} data-ui="move-page-position" />
      </label>
      <Footer onCancel={() => onDone(null)} confirm="Move page" disabled={target === null || target === page} />
    </form>
  );
}

function LinkForm({ pageCount, onDone }: { pageCount: number; onDone: (value: { url?: string; targetPage?: number } | null) => void }) {
  const [target, setTarget] = React.useState<"web" | "page">("web");
  const [url, setUrl] = React.useState("https://");
  const [page, setPage] = React.useState(1);
  const valid = target === "page" ? page >= 1 && page <= pageCount : /^(https?:\/\/[^\s/]+\S*|mailto:\S+@\S+)$/i.test(url.trim());
  return (
    <form
      onSubmit={(event) => {
        event.preventDefault();
        if (!valid) return;
        onDone(target === "page" ? { targetPage: page } : { url: url.trim() });
      }}
      className="space-y-3"
    >
      <Segmented ariaLabel="Link target" semantics="radio" value={target} onChange={setTarget} options={[{ value: "web", label: "Web address" }, { value: "page", label: "Page in this PDF" }]} />
      {target === "web" ? (
        <label className="block space-y-1 font-ui text-xs text-[var(--text-secondary)]">
          Address (https:// or mailto:)
          <Input autoFocus value={url} onChange={(event) => setUrl(event.target.value)} inputMode="url" />
        </label>
      ) : (
        <div className="space-y-1">
          <span className="font-ui text-xs text-[var(--text-secondary)]" aria-hidden="true">Page (1–{pageCount})</span>
          <DashboardNumberInput label="Target page" value={page} min={1} max={Math.max(1, pageCount)} onChange={setPage} />
        </div>
      )}
      <Footer onCancel={() => onDone(null)} confirm="Add link" disabled={!valid} />
    </form>
  );
}

function NoteForm({ onDone }: { onDone: (value: string | null) => void }) {
  const [text, setText] = React.useState("");
  return (
    <form
      onSubmit={(event) => {
        event.preventDefault();
        if (text.trim()) onDone(text.trim());
      }}
    >
      <label className="block space-y-1 font-ui text-xs text-[var(--text-secondary)]">
        Comment
        <Textarea autoFocus rows={4} maxLength={2000} value={text} onChange={(event) => setText(event.target.value)} />
      </label>
      <Footer onCancel={() => onDone(null)} confirm="Add note" disabled={!text.trim()} />
    </form>
  );
}

/** Draw or type a signature; it becomes a transparent PNG (also the certificate signature's picture, QF-9125). */
export function SignatureForm({ onDone, confirm = "Use signature" }: { onDone: (value: { base64: string; width: number; height: number; label: string } | null) => void; confirm?: string }) {
  const [mode, setMode] = React.useState<"draw" | "type">("draw");
  const [typed, setTyped] = React.useState("");
  const [label, setLabel] = React.useState("My signature");
  const [strokes, setStrokes] = React.useState<[number, number][][]>([]);
  const canvas = React.useRef<HTMLCanvasElement>(null);
  const drawing = React.useRef(false);
  const W = 480;
  const H = 160;

  React.useEffect(() => {
    const context = canvas.current?.getContext("2d");
    if (!context) return;
    context.clearRect(0, 0, W, H);
    context.lineCap = "round";
    context.lineJoin = "round";
    context.lineWidth = 2.6;
    context.strokeStyle = "#0b1f4d";
    context.fillStyle = "#0b1f4d";
    if (mode === "draw") {
      for (const stroke of strokes) {
        context.beginPath();
        stroke.forEach(([x, y], index) => (index ? context.lineTo(x, y) : context.moveTo(x, y)));
        context.stroke();
      }
    } else if (typed.trim()) {
      context.font = "italic 56px Gelasio, Georgia, serif";
      context.textBaseline = "middle";
      context.fillText(typed.trim(), 16, H / 2, W - 32);
    }
  }, [mode, strokes, typed]);

  const empty = mode === "draw" ? strokes.every((stroke) => stroke.length < 2) : !typed.trim();

  function position(event: React.PointerEvent<HTMLCanvasElement>): [number, number] {
    const rect = event.currentTarget.getBoundingClientRect();
    return [((event.clientX - rect.left) / rect.width) * W, ((event.clientY - rect.top) / rect.height) * H];
  }

  function finish() {
    const source = canvas.current;
    if (!source || empty) return;
    // Trim to the ink so the signature places at its own size.
    const context = source.getContext("2d")!;
    const pixels = context.getImageData(0, 0, W, H).data;
    let x0 = W;
    let y0 = H;
    let x1 = 0;
    let y1 = 0;
    for (let y = 0; y < H; y += 1) {
      for (let x = 0; x < W; x += 1) {
        if (pixels[(y * W + x) * 4 + 3] > 8) {
          x0 = Math.min(x0, x);
          y0 = Math.min(y0, y);
          x1 = Math.max(x1, x);
          y1 = Math.max(y1, y);
        }
      }
    }
    const pad = 6;
    x0 = Math.max(0, x0 - pad);
    y0 = Math.max(0, y0 - pad);
    x1 = Math.min(W, x1 + pad);
    y1 = Math.min(H, y1 + pad);
    const out = document.createElement("canvas");
    out.width = Math.max(1, x1 - x0);
    out.height = Math.max(1, y1 - y0);
    out.getContext("2d")!.drawImage(source, x0, y0, out.width, out.height, 0, 0, out.width, out.height);
    const base64 = out.toDataURL("image/png").split(",")[1] ?? "";
    onDone({ base64, width: out.width, height: out.height, label: label.trim() || "Signature" });
  }

  return (
    <form
      onSubmit={(event) => {
        event.preventDefault();
        finish();
      }}
      className="space-y-3"
    >
      <Segmented ariaLabel="Signature input" semantics="radio" value={mode} onChange={setMode} options={[{ value: "draw", label: "Draw" }, { value: "type", label: "Type" }]} />
      <canvas
        ref={canvas}
        width={W}
        height={H}
        aria-label={mode === "draw" ? "Signature drawing area" : "Typed signature preview"}
        className="w-full touch-none rounded-lg border border-[var(--border-default)] bg-white"
        style={{ aspectRatio: `${W} / ${H}` }}
        onPointerDown={(event) => {
          if (mode !== "draw") return;
          drawing.current = true;
          event.currentTarget.setPointerCapture(event.pointerId);
          // Read the position now: React clears currentTarget after the handler.
          const start = position(event);
          setStrokes((current) => [...current, [start]]);
        }}
        onPointerMove={(event) => {
          if (!drawing.current) return;
          const point = position(event);
          setStrokes((current) => [...current.slice(0, -1), [...(current[current.length - 1] ?? []), point]]);
        }}
        onPointerUp={() => {
          drawing.current = false;
        }}
      />
      {mode === "type" ? (
        <label className="block space-y-1 font-ui text-xs text-[var(--text-secondary)]">
          Your name
          <Input autoFocus value={typed} maxLength={60} onChange={(event) => setTyped(event.target.value)} />
        </label>
      ) : (
        <Button type="button" variant="ghost" size="sm" onClick={() => setStrokes([])} disabled={!strokes.length}>Clear</Button>
      )}
      <label className="block space-y-1 font-ui text-xs text-[var(--text-secondary)]">
        Save as
        <Input density="compact" value={label} maxLength={60} onChange={(event) => setLabel(event.target.value)} />
      </label>
      <Footer onCancel={() => onDone(null)} confirm={confirm} disabled={empty} />
    </form>
  );
}

/**
 * Text that does not fit: nothing was applied, and the user chooses how to
 * place every word, or cancels (their typed text stays in the editor).
 */
function OverflowChoices({ page, tried, details, onDone }: { page: number; tried: TextOverflowPolicy; details: TextOverflowDetails; onDone: (value: OverflowChoice | null) => void }) {
  const words = details.words ?? 0;
  const total = details.totalWords ?? 0;
  const characters = details.characters ?? 0;
  const amount = words && total ? `${words} of ${total} words (${characters} characters)` : "Some of the words";
  const canContinue = tried !== "continue" && details.continue !== false;
  const canMove = tried !== "nextPage" && details.nextPage === true;
  const choices: { value: OverflowChoice; label: string; hint: string; unavailable: string | null }[] = [
    { value: "shrink", label: "Shrink to fit", hint: "Make the text and its line spacing smaller until every word fits.", unavailable: tried === "shrink" ? "Even the smallest size (4 pt) does not fit." : null },
    {
      value: "continue",
      label: "Let text continue past the box",
      hint: "Keep the size; the text runs into the bottom margin, down to the page edge, never over other text.",
      unavailable: canContinue ? null : "Not possible here: even down to the page edge the text would run off the page or over other text.",
    },
    {
      value: "nextPage",
      label: "Move the rest to the next page",
      hint: `The words that fit stay; the rest starts the same column at the top of page ${page + 1}, moving its text down.`,
      unavailable: canMove ? null : "Not possible here: there is no next page, or it has no room in this column.",
    },
  ];
  return (
    <div className="space-y-3">
      <div role="alert" className="flex gap-2 rounded-lg border border-[var(--status-warning-border)] bg-[var(--status-warning-bg)] p-3 font-ui text-sm text-[var(--text-primary)]">
        <TriangleAlert className="mt-0.5 size-4 shrink-0 text-[var(--text-warning)]" aria-hidden="true" />
        <p>
          {amount} would not fit on page {page}. The edit was not applied, so no words were lost.
        </p>
      </div>
      <ul className="divide-y divide-[var(--border-default)] rounded-lg border border-[var(--border-default)]">
        {choices.map((choice) => (
          <li key={choice.value} className="flex items-center gap-3 px-3 py-2">
            <div className="min-w-0 flex-1 font-ui">
              <p className="text-sm font-medium text-[var(--text-primary)]">{choice.label}</p>
              <p className="text-xs text-[var(--text-secondary)]">{choice.unavailable ?? choice.hint}</p>
            </div>
            <Button type="button" size="sm" variant="outline" disabled={Boolean(choice.unavailable)} onClick={() => onDone(choice.value)} aria-label={choice.label}>
              {choice.value === "shrink" ? "Shrink" : choice.value === "continue" ? "Continue" : "Next page"}
            </Button>
          </li>
        ))}
      </ul>
      <div className="flex justify-end">
        <Button type="button" variant="ghost" size="sm" onClick={() => onDone(null)}>Cancel edit</Button>
      </div>
    </div>
  );
}

const TITLES: Record<StudioDialog["kind"], [string, string]> = {
  link: ["Add link", "The area you drew opens a web address or jumps to a page."],
  note: ["Add a note", "A sticky-note comment at the point you clicked."],
  signature: ["Create a signature", "Saved to your account for Fill & Sign and Prefill. Click the page to place it."],
  overflow: ["The text does not fit", "Choose how to place every word, or cancel the edit and keep editing your text."],
  movePage: ["Move page", "Choose the place the page takes in the document. Undo puts it back."],
  signed: ["This PDF is digitally signed", "Saving edits creates a new version whose existing digital signatures no longer validate. The signed version stays unchanged in the history."],
};

/** The editor's dialogs, built on the shared Dialog primitive. */
export function PdfStudioDialogs({ dialog, onClose }: { dialog: StudioDialog | null; onClose: () => void }) {
  const settle = <T,>(resolve: (value: T) => void, value: T) => {
    resolve(value);
    onClose();
  };
  const cancel = () => {
    if (!dialog) return;
    if (dialog.kind === "signed") settle(dialog.resolve, false);
    else settle(dialog.resolve as (value: null) => void, null);
  };
  return (
    <Dialog open={Boolean(dialog)} onOpenChange={(open) => (!open ? cancel() : undefined)}>
      {dialog ? (
        <DialogContent className="max-w-md">
          <DialogTitle className="font-ui text-base font-semibold text-[var(--text-primary)]">{TITLES[dialog.kind][0]}</DialogTitle>
          <DialogDescription className="mb-3 font-ui text-sm text-[var(--text-secondary)]">{TITLES[dialog.kind][1]}</DialogDescription>
          {dialog.kind === "link" ? <LinkForm pageCount={dialog.pageCount} onDone={(value) => settle(dialog.resolve, value)} /> : null}
          {dialog.kind === "note" ? <NoteForm onDone={(value) => settle(dialog.resolve, value)} /> : null}
          {dialog.kind === "signature" ? <SignatureForm onDone={(value) => settle(dialog.resolve, value)} /> : null}
          {dialog.kind === "overflow" ? <OverflowChoices page={dialog.page} tried={dialog.tried} details={dialog.details} onDone={(value) => settle(dialog.resolve, value)} /> : null}
          {dialog.kind === "movePage" ? <MovePageForm page={dialog.page} pageCount={dialog.pageCount} onDone={(value) => settle(dialog.resolve, value)} /> : null}
          {dialog.kind === "signed" ? (
            <form
              onSubmit={(event) => {
                event.preventDefault();
                settle(dialog.resolve, true);
              }}
            >
              <Footer onCancel={() => settle(dialog.resolve, false)} confirm="Save and invalidate signatures" />
            </form>
          ) : null}
        </DialogContent>
      ) : null}
    </Dialog>
  );
}
