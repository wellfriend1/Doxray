"use client";

import * as React from "react";
import { ChevronDown, ChevronLeft, ChevronRight, CloudCheck, CloudOff, FileStack, Loader2, Minus, Plus, ScrollText, File as PageIcon } from "lucide-react";

import { Button } from "@/components/ui/button";
import { Dropdown, DropdownContent, DropdownItem, DropdownSeparator, DropdownTrigger } from "@/components/ui/dropdown";
import { Input } from "@/components/ui/input";
import { Slider } from "@/components/ui/slider";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { STUDIO_LAYOUT } from "@/components/document-editor/pdf-studio/pdf-studio-skeleton";
import { ZOOM_MAX, ZOOM_MIN, ZOOM_PRESETS, type ZoomMode } from "@/components/document-editor/pdf-studio/pdf-studio-zoom";
import { cn } from "@/lib/utils";

export type SaveState = {
  unsaved: number;
  saving: boolean;
  autosave: "idle" | "server" | "saved" | "unavailable";
  versionNumber: number;
  savedVersion: number | null;
};

/** The page box: the current page while you scroll, a page number to jump to while you type. */
function PageJump({ page, pageCount, onJump }: { page: number; pageCount: number; onJump: (page: number) => void }) {
  const [draft, setDraft] = React.useState<string | null>(null);
  return (
    <Input
      density="toolbar"
      aria-label="Page number"
      inputMode="numeric"
      className="w-12 text-center tabular-nums"
      value={draft ?? String(page)}
      onFocus={(event) => {
        setDraft(String(page));
        event.currentTarget.select();
      }}
      onChange={(event) => setDraft(event.target.value.replace(/[^0-9]/g, ""))}
      onBlur={() => setDraft(null)}
      onKeyDown={(event) => {
        if (event.key === "Enter") {
          if ((event.nativeEvent.isComposing || event.keyCode === 229)) return;
          const target = Number(draft);
          if (Number.isInteger(target) && target >= 1 && target <= pageCount) onJump(target);
          setDraft(null);
          event.currentTarget.blur();
        } else if (event.key === "Escape") {
          setDraft(null);
          event.currentTarget.blur();
        }
      }}
    />
  );
}

function IconButton({ label, onClick, disabled, pressed, children }: { label: string; onClick: () => void; disabled?: boolean; pressed?: boolean; children: React.ReactNode }) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <Button
          type="button"
          variant="ghost"
          size="icon"
          aria-label={label}
          aria-pressed={pressed}
          onClick={onClick}
          disabled={disabled}
          className={cn("size-7", pressed && "bg-[color-mix(in_srgb,var(--brand)_14%,transparent)] text-[var(--text-brand)]")}
        >
          {children}
        </Button>
      </TooltipTrigger>
      <TooltipContent>{label}</TooltipContent>
    </Tooltip>
  );
}

/**
 * The editor's status bar: page position and jump, zoom (presets, slider,
 * steps), single-page or continuous view, and the save state (unsaved
 * edits, the draft autosave, saving, the saved version).
 */
export function PdfStudioStatusBar({
  page,
  pageCount,
  onJump,
  zoom,
  zoomMode,
  onZoom,
  onZoomStep,
  viewMode,
  onViewMode,
  save,
  windowedNote,
  ready,
}: {
  page: number;
  pageCount: number;
  onJump: (page: number) => void;
  zoom: number;
  zoomMode: ZoomMode;
  onZoom: (mode: ZoomMode) => void;
  onZoomStep: (direction: 1 | -1) => void;
  viewMode: "continuous" | "single";
  onViewMode: (mode: "continuous" | "single") => void;
  save: SaveState;
  windowedNote: string | null;
  ready: boolean;
}) {
  const percent = Math.round(zoom * 100);
  const saveText = save.saving
    ? "Saving a new version…"
    : save.unsaved
      ? `${save.unsaved} unsaved edit${save.unsaved === 1 ? "" : "s"}`
      : save.savedVersion
        ? `Saved as version ${save.savedVersion}`
        : `Version ${save.versionNumber}, no changes`;
  const draftText =
    save.autosave === "server" ? "Draft saved to your account" : save.autosave === "saved" ? "Draft saved in this browser" : save.autosave === "unavailable" ? "Draft autosave unavailable" : null;
  return (
    <footer
      aria-label="Status"
      // QF-2818: on a phone the 40px controls scroll sideways inside the bar rather than being cut off.
      className={cn("flex shrink-0 items-center gap-1 overflow-x-auto border-t border-[var(--border-default)] bg-[var(--bg-elevated)] px-2 font-ui text-[12px] text-[var(--text-secondary)] [scrollbar-width:none] xl:overflow-visible", STUDIO_LAYOUT.statusBar)}
    >
      {/* QF-2816: a phone drops the group dividers so page, view, zoom and save state fit one row. */}
      <div className="flex items-center gap-1" role="group" aria-label="Page">
        <IconButton label="Previous page (Page Up)" onClick={() => onJump(page - 1)} disabled={!ready || page <= 1}>
          <ChevronLeft className="size-4" />
        </IconButton>
        <PageJump key={pageCount} page={page} pageCount={pageCount} onJump={onJump} />
        <span className="whitespace-nowrap px-1 tabular-nums">/ {pageCount || "…"}</span>
        <IconButton label="Next page (Page Down)" onClick={() => onJump(page + 1)} disabled={!ready || page >= pageCount}>
          <ChevronRight className="size-4" />
        </IconButton>
      </div>
      <span className="mx-1.5 hidden h-4 w-px bg-[var(--border-default)] sm:block" aria-hidden="true" />
      <div className="flex items-center gap-1" role="group" aria-label="View">
        <IconButton label="Single page" pressed={viewMode === "single"} onClick={() => onViewMode("single")} disabled={!ready}>
          <PageIcon className="size-4" />
        </IconButton>
        <IconButton label="Continuous" pressed={viewMode === "continuous"} onClick={() => onViewMode("continuous")} disabled={!ready}>
          <ScrollText className="size-4" />
        </IconButton>
      </div>
      <span className="mx-1.5 hidden h-4 w-px bg-[var(--border-default)] sm:block" aria-hidden="true" />
      <div className="flex items-center gap-1" role="group" aria-label="Zoom">
        <IconButton label="Zoom out (Ctrl+-)" onClick={() => onZoomStep(-1)} disabled={!ready || zoom <= ZOOM_MIN}>
          <Minus className="size-4" />
        </IconButton>
        <Slider
          aria-label="Zoom"
          className="hidden w-24 sm:flex"
          min={Math.round(ZOOM_MIN * 100)}
          max={Math.round(ZOOM_MAX * 100)}
          step={5}
          value={[percent]}
          onValueChange={([value]) => onZoom(value / 100)}
          disabled={!ready}
        />
        <IconButton label="Zoom in (Ctrl+=)" onClick={() => onZoomStep(1)} disabled={!ready || zoom >= ZOOM_MAX}>
          <Plus className="size-4" />
        </IconButton>
        <Dropdown>
          <DropdownTrigger asChild>
            <Button type="button" variant="ghost" size="sm" className="h-7 w-auto justify-between gap-1 px-2 font-ui text-[12px] font-semibold tabular-nums text-[var(--text-primary)] sm:w-[86px]" aria-label={`Zoom presets, ${percent}%`} disabled={!ready}>
              {zoomMode === "fitWidth" ? "Fit width" : zoomMode === "fitPage" ? "Fit page" : `${percent}%`}
              <ChevronDown className="size-3.5 text-[var(--text-tertiary)]" />
            </Button>
          </DropdownTrigger>
          <DropdownContent align="start" side="top" className="min-w-[180px] p-1">
            <DropdownItem className="py-1.5 text-[13px]" onSelect={() => onZoom("fitWidth")}>
              Fit width <span className="ml-auto text-[11px] text-[var(--text-tertiary)]">Ctrl+2</span>
            </DropdownItem>
            <DropdownItem className="py-1.5 text-[13px]" onSelect={() => onZoom("fitPage")}>
              Fit page <span className="ml-auto text-[11px] text-[var(--text-tertiary)]">Ctrl+0</span>
            </DropdownItem>
            <DropdownItem className="py-1.5 text-[13px]" onSelect={() => onZoom(1)}>
              Actual size <span className="ml-auto text-[11px] text-[var(--text-tertiary)]">Ctrl+1</span>
            </DropdownItem>
            <DropdownSeparator />
            {ZOOM_PRESETS.map((value) => (
              <DropdownItem key={value} className="py-1.5 text-[13px] tabular-nums" onSelect={() => onZoom(value)}>
                {Math.round(value * 100)}%
              </DropdownItem>
            ))}
          </DropdownContent>
        </Dropdown>
      </div>
      {windowedNote ? (
        <>
          <span className="mx-1.5 hidden h-4 w-px bg-[var(--border-default)] lg:block" aria-hidden="true" />
          <span className="hidden min-w-0 items-center gap-1.5 truncate lg:flex" data-testid="windowed-status">
            <FileStack className="size-3.5 shrink-0 text-[var(--text-tertiary)]" aria-hidden="true" />
            <span className="truncate">{windowedNote}</span>
          </span>
        </>
      ) : null}
      <div className="ml-auto flex min-w-0 items-center gap-3" aria-live="polite">
        {draftText ? (
          <span className="hidden items-center gap-1.5 whitespace-nowrap md:flex">
            {save.autosave === "unavailable" ? <CloudOff className="size-3.5 text-[var(--text-warning)]" aria-hidden="true" /> : <CloudCheck className="size-3.5 text-[var(--text-tertiary)]" aria-hidden="true" />}
            {draftText}
          </span>
        ) : null}
        {/* QF-2816: on a phone the save state shortens with an ellipsis instead of being cut off. */}
        <span className={cn("flex min-w-0 items-center gap-1.5 font-semibold", save.unsaved ? "text-[var(--text-primary)]" : "text-[var(--text-secondary)]")} data-testid="save-state">
          {save.saving ? <Loader2 className="size-3.5 shrink-0 animate-spin motion-reduce:animate-none" aria-hidden="true" /> : save.unsaved ? <span aria-hidden="true" className="size-1.5 shrink-0 rounded-full bg-[var(--text-warning)]" /> : null}
          <span className="truncate">{saveText}</span>
        </span>
      </div>
    </footer>
  );
}
