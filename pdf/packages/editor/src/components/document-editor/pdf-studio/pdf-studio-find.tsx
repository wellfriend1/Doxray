"use client";

import * as React from "react";
import { CaseSensitive, ChevronDown, ChevronUp, Replace, ReplaceAll, WholeWord, X } from "lucide-react";

import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { SearchField } from "@/components/ui/search-field";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import type { PdfEngineClient } from "@/components/document-editor/pdf-studio/pdf-engine-client";
import type { EditorOperation, PageTextLayout } from "@/components/document-editor/pdf-studio/pdf-studio-types";

/**
 * Find and Replace over the engine's text model (docs/pdf-editor/README.md,
 * Find). Each page's text layout comes from the worker (`textLayout`, one
 * page at a time; a windowed document fetches each page's window), so the
 * search reads the same text the editor edits, including OCR text layers.
 * A match is a scalar range of the page text with the glyph boxes that draw
 * it; Replace sends `replaceText` for that range through the editor's normal
 * apply path, so text that no longer fits gets the overflow choice.
 */

export type FindMatch = {
  page: number;
  start: number;
  end: number;
  expected: string;
  /** Glyph boxes `[x0, y0, x1, y1]` in user space, one per text line. */
  rects: [number, number, number, number][];
  fallbackFont: string | null;
  /** QF-9080: a match in a line read from a scanned page (not yet in the document): its line on the page. */
  virtual?: { line: number };
};

/**
 * QF-9080: text that is on screen but not yet in the document (lines read from a scanned page): Find searches it
 * too, and Replace edits its line, which turns that line into real text.
 */
export type FindExtraSource = {
  matches: (page: number, query: string, options: FindOptions) => FindMatch[];
  replace: (match: FindMatch, text: string) => Promise<boolean>;
  /** Replaces every match in the read lines; resolves to the number replaced. */
  replaceAll: (query: string, options: FindOptions, text: string) => Promise<number>;
};

export type FindOptions = { matchCase: boolean; wholeWord: boolean };

/** At most this many matches are kept (a search for "e" in a book). */
const MAX_MATCHES = 5000;
const WORD = /[\p{L}\p{N}_]/u;

const chars = (value: string) => Array.from(value);

/** Every occurrence of `query` in a page's text, with the boxes of its glyphs. */
export function findInLayout(layout: PageTextLayout, query: string, options: FindOptions): FindMatch[] {
  const text = chars(layout.text);
  const fold = (value: string) => (options.matchCase ? value : value.toLocaleLowerCase());
  const needle = chars(query).map(fold);
  if (!needle.length) return [];
  const hay = text.map(fold);
  const found: FindMatch[] = [];
  for (let index = 0; index + needle.length <= hay.length; index += 1) {
    let hit = true;
    for (let offset = 0; offset < needle.length; offset += 1) {
      if (hay[index + offset] !== needle[offset]) {
        hit = false;
        break;
      }
    }
    if (!hit) continue;
    const end = index + needle.length;
    if (options.wholeWord && ((index > 0 && WORD.test(text[index - 1])) || (end < text.length && WORD.test(text[end])))) continue;
    const lines = new Map<number, [number, number, number, number]>();
    let resource: string | null = null;
    for (const glyph of layout.glyphs) {
      if (glyph.range[0] < index || glyph.range[1] > end) continue;
      resource ??= glyph.font_resource;
      const [x0, y0, x1, y1] = glyph.bbox;
      const current = lines.get(glyph.line);
      lines.set(glyph.line, current ? [Math.min(current[0], x0), Math.min(current[1], y0), Math.max(current[2], x1), Math.max(current[3], y1)] : [x0, y0, x1, y1]);
    }
    const fallbackFont = resource ? layout.fonts.find((font) => font.resource === resource)?.libraryMatch?.font ?? null : null;
    found.push({ page: layout.page, start: index, end, expected: text.slice(index, end).join(""), rects: [...lines.values()], fallbackFont });
    index = end - 1;
  }
  return found;
}

type Progress = { kind: "idle" } | { kind: "searching"; page: number; total: number } | { kind: "done"; cancelled: boolean; truncated: boolean } | { kind: "replacing"; done: number };

export function usePdfStudioFind({
  engine,
  pageCount,
  pageRevisions,
  apply,
  onReveal,
  onReport,
  extra = null,
}: {
  engine: PdfEngineClient | null;
  pageCount: number;
  /** The editor's per-page revisions: a page whose revision moves is searched again. */
  pageRevisions: Record<number, number>;
  apply: (operation: EditorOperation) => Promise<boolean>;
  onReveal: (match: FindMatch) => void;
  onReport: (title: string, message: string) => void;
  extra?: FindExtraSource | null;
}) {

  const [open, setOpen] = React.useState(false);
  const [replaceOpen, setReplaceOpen] = React.useState(false);
  const [query, setQuery] = React.useState("");
  const [replacement, setReplacement] = React.useState("");
  const [options, setOptions] = React.useState<FindOptions>({ matchCase: false, wholeWord: false });
  const [matches, setMatches] = React.useState<FindMatch[]>([]);
  const [current, setCurrent] = React.useState(-1);
  const [progress, setProgress] = React.useState<Progress>({ kind: "idle" });
  const [searched, setSearched] = React.useState<{ query: string; options: FindOptions } | null>(null);
  const run = React.useRef(0);
  const seen = React.useRef(pageRevisions);

  const searchPages = React.useCallback(
    async (pages: number[], text: string, opts: FindOptions, token: number, report: boolean) => {
      if (!engine) return [] as FindMatch[];
      const found: FindMatch[] = [];
      for (const [position, page] of pages.entries()) {
        if (run.current !== token) break;
        if (report) setProgress({ kind: "searching", page: position + 1, total: pages.length });
        const layout = await engine.textLayout(page).catch(() => null);
        const virtual = extra?.matches(page, text, opts) ?? [];
        if (!layout && !virtual.length) continue;
        const onPage = [...(layout ? findInLayout({ ...layout, page }, text, opts) : []), ...virtual];
        found.push(...onPage);
        // Matches appear while the rest of the document is searched.
        if (report && onPage.length) setMatches((existing) => [...existing, ...onPage].slice(0, MAX_MATCHES));
        if (found.length >= MAX_MATCHES) break;
      }
      return found.slice(0, MAX_MATCHES);
    },
    [engine, extra],
  );

  const search = React.useCallback(async () => {
    const text = query;
    run.current += 1;
    const token = run.current;
    setMatches([]);
    setCurrent(-1);
    if (!text.trim()) {
      setSearched(null);
      setProgress({ kind: "idle" });
      return;
    }
    setSearched({ query: text, options });
    const pages = Array.from({ length: pageCount }, (_, index) => index + 1);
    const found = await searchPages(pages, text, options, token, true);
    if (run.current !== token) {
      setProgress({ kind: "done", cancelled: true, truncated: false });
      return;
    }
    setMatches(found);
    setProgress({ kind: "done", cancelled: false, truncated: found.length >= MAX_MATCHES });
    if (found.length) {
      setCurrent(0);
      onReveal(found[0]);
    }
  }, [query, options, pageCount, searchPages, onReveal]);

  const cancel = React.useCallback(() => {
    run.current += 1;
  }, []);

  // An edit changes its pages: their matches are read again.
  React.useEffect(() => {
    // Pages edited while a search or Replace all runs are read once it ends.
    if (!searched || progress.kind === "searching" || progress.kind === "replacing") return;
    const before = seen.current;
    seen.current = pageRevisions;
    const pages = Object.keys(pageRevisions).map(Number).filter((page) => before[page] !== pageRevisions[page] && page <= pageCount);
    if (!pages.length) return;
    const token = run.current;
    void searchPages(pages, searched.query, searched.options, token, false).then((found) => {
      if (run.current !== token) return;
      setMatches((existing) => [...existing.filter((match) => !pages.includes(match.page) && match.page <= pageCount), ...found].sort((a, b) => a.page - b.page || a.start - b.start));
    });
  }, [pageRevisions, pageCount, searched, progress.kind, searchPages]);

  const go = React.useCallback(
    (delta: 1 | -1) => {
      if (!matches.length) return;
      const next = ((current < 0 ? (delta > 0 ? -1 : 0) : current) + delta + matches.length) % matches.length;
      setCurrent(next);
      onReveal(matches[next]);
    },
    [matches, current, onReveal],
  );

  const replaceCurrent = React.useCallback(async () => {
    const match = matches[current];
    if (!match) return;
    if (match.virtual) {
      const done = await extra?.replace(match, replacement);
      if (done) onReport("Replaced 1 match", `“${match.expected}” became “${replacement}” on page ${match.page}.`);
      return;
    }
    const ok = await apply({ op: "replaceText", page: match.page, start: match.start, end: match.end, expected: match.expected, text: replacement, fallbackFont: match.fallbackFont });
    if (ok) onReport("Replaced 1 match", `“${match.expected}” became “${replacement}” on page ${match.page}.`);
  }, [matches, current, replacement, apply, onReport, extra]);

  /**
   * Replace every match, page by page and from the end of each page, reading
   * the page again from the engine after each replacement so each range is
   * the engine's current text (an edit reflows the paragraph). Only text
   * before the last replaced range is searched again, so a replacement that
   * contains the query never loops.
   */
  const replaceAll = React.useCallback(async () => {
    if (!engine || !searched) return;
    run.current += 1;
    const token = run.current;
    const pages = [...new Set(matches.filter((match) => !match.virtual).map((match) => match.page))];
    let done = 0;
    let stopped = false;
    setProgress({ kind: "replacing", done });
    // QF-9080: matches in lines read from scanned pages are replaced line by line first.
    if (matches.some((match) => match.virtual) && extra) done += await extra.replaceAll(searched.query, searched.options, replacement);
    for (const page of pages) {
      let limit = Number.POSITIVE_INFINITY;
      while (run.current === token) {
        const layout = await engine.textLayout(page).catch(() => null);
        if (!layout) break;
        const candidates = findInLayout({ ...layout, page }, searched.query, searched.options).filter((match) => match.end <= limit);
        const last = candidates[candidates.length - 1];
        if (!last) break;
        const ok = await apply({ op: "replaceText", page, start: last.start, end: last.end, expected: last.expected, text: replacement, fallbackFont: last.fallbackFont });
        if (!ok) {
          stopped = true;
          break;
        }
        done += 1;
        limit = last.start;
        setProgress({ kind: "replacing", done });
      }
      if (stopped || run.current !== token) break;
    }
    const cancelled = run.current !== token;
    setProgress({ kind: "done", cancelled, truncated: false });
    onReport(`Replaced ${done} match${done === 1 ? "" : "es"}`, stopped ? "Replacing stopped at an edit that was not applied; the matches after it are unchanged." : cancelled ? "Replacing was stopped; the remaining matches are unchanged." : "Each replacement is one edit: Undo goes back one at a time.");
  }, [engine, searched, matches, replacement, apply, onReport, extra]);

  const openBar = React.useCallback((withReplace: boolean) => {
    setOpen(true);
    if (withReplace) setReplaceOpen(true);
  }, []);

  const close = React.useCallback(() => {
    run.current += 1;
    setOpen(false);
    setMatches([]);
    setCurrent(-1);
    setSearched(null);
    setProgress({ kind: "idle" });
  }, []);

  const fresh = Boolean(searched && searched.query === query && searched.options.matchCase === options.matchCase && searched.options.wholeWord === options.wholeWord);

  return {
    fresh,
    open,
    openBar,
    close,
    query,
    setQuery,
    replacement,
    setReplacement,
    replaceOpen,
    setReplaceOpen,
    options,
    setOptions,
    matches,
    current: matches[current] ?? null,
    currentIndex: current,
    progress,
    search,
    cancel,
    next: () => go(1),
    previous: () => go(-1),
    replaceCurrent,
    replaceAll,
  };
}

export type PdfStudioFindState = ReturnType<typeof usePdfStudioFind>;

function OptionToggle({ pressed, onChange, label, children }: { pressed: boolean; onChange: (value: boolean) => void; label: string; children: React.ReactNode }) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <Button
          type="button"
          variant="ghost"
          size="icon"
          aria-label={label}
          aria-pressed={pressed}
          onClick={() => onChange(!pressed)}
          className={`size-7 ${pressed ? "bg-[color-mix(in_srgb,var(--brand)_14%,transparent)] text-[var(--text-brand)]" : ""}`}
        >
          {children}
        </Button>
      </TooltipTrigger>
      <TooltipContent>{label}</TooltipContent>
    </Tooltip>
  );
}

/** The floating Find and Replace bar at the top right of the canvas (Ctrl+F, Ctrl+H). */
export function PdfStudioFindBar({ find, busy, windowed }: { find: PdfStudioFindState; busy: boolean; windowed: boolean }) {
  const input = React.useRef<HTMLInputElement>(null);
  const { progress, matches, currentIndex } = find;
  const searching = progress.kind === "searching";
  const replacing = progress.kind === "replacing";
  const status = searching
    ? `Searching page ${progress.page} of ${progress.total}…`
    : replacing
      ? `Replacing… ${progress.done} done`
      : progress.kind === "done"
        ? matches.length
          ? `${currentIndex + 1 > 0 ? currentIndex + 1 : "–"} of ${matches.length}${progress.truncated ? "+" : ""}${progress.cancelled ? " (stopped)" : ""}`
          : progress.cancelled
            ? "Stopped"
            : "No matches"
        : windowed
          ? "Searches page by page"
          : "";
  return (
    <div
      role="search"
      aria-label="Find and replace"
      data-ui="pdf-studio-find"
      className="absolute right-4 top-3 z-30 w-[min(380px,calc(100%-2rem))] rounded-lg border border-[var(--border-default)] bg-[var(--bg-elevated)] p-2 shadow-[var(--shadow-lg)]"
      onKeyDown={(event) => {
        if (event.key === "Escape") {
          event.stopPropagation();
          find.close();
        }
      }}
    >
      <form
        className="flex items-center gap-1"
        onSubmit={(event) => {
          event.preventDefault();
          if (searching) return;
          // Enter steps through the results of this query; a changed query searches again.
          if (find.fresh && progress.kind === "done" && find.matches.length) find.next();
          else void find.search();
        }}
      >
        <Button type="button" variant="ghost" size="icon" className="size-7 shrink-0" aria-label={find.replaceOpen ? "Hide replace" : "Show replace"} aria-expanded={find.replaceOpen} onClick={() => find.setReplaceOpen(!find.replaceOpen)}>
          <ChevronDown className={`size-4 transition-transform ${find.replaceOpen ? "" : "-rotate-90"}`} />
        </Button>
        <SearchField
          ref={input}
          autoFocus
          label="Find in document"
          hideLabel
          density="compact"
          containerClassName="min-w-0 flex-1"
          placeholder="Find"
          value={find.query}
          onChange={(event) => find.setQuery(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Enter" && event.shiftKey) {
              event.preventDefault();
              if ((event.nativeEvent.isComposing || event.keyCode === 229)) return;
              find.previous();
            }
          }}
          clearable
          onClear={() => {
            find.setQuery("");
            input.current?.focus();
          }}
        />
        <OptionToggle label="Match case" pressed={find.options.matchCase} onChange={(matchCase) => find.setOptions({ ...find.options, matchCase })}>
          <CaseSensitive className="size-4" />
        </OptionToggle>
        <OptionToggle label="Whole words" pressed={find.options.wholeWord} onChange={(wholeWord) => find.setOptions({ ...find.options, wholeWord })}>
          <WholeWord className="size-4" />
        </OptionToggle>
        <Button type="button" variant="ghost" size="icon" className="size-7" aria-label="Previous match (Shift+Enter)" disabled={!matches.length} onClick={find.previous}>
          <ChevronUp className="size-4" />
        </Button>
        <Button type="button" variant="ghost" size="icon" className="size-7" aria-label="Next match (Enter)" disabled={!matches.length} onClick={find.next}>
          <ChevronDown className="size-4" />
        </Button>
        <Button type="button" variant="ghost" size="icon" className="size-7" aria-label="Close find (Esc)" onClick={find.close}>
          <X className="size-4" />
        </Button>
      </form>
      {find.replaceOpen ? (
        <div className="mt-1.5 flex items-center gap-1 pl-8">
          <Input
            density="compact"
            aria-label="Replace with"
            placeholder="Replace with"
            value={find.replacement}
            onChange={(event) => find.setReplacement(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter") {
                event.preventDefault();
                if ((event.nativeEvent.isComposing || event.keyCode === 229)) return;
                void find.replaceCurrent();
              }
            }}
          />
          <Tooltip>
            <TooltipTrigger asChild>
              <Button type="button" variant="ghost" size="icon" className="size-7 shrink-0" aria-label="Replace" disabled={busy || !find.current || searching || replacing} onClick={() => void find.replaceCurrent()}>
                <Replace className="size-4" />
              </Button>
            </TooltipTrigger>
            <TooltipContent>Replace this match</TooltipContent>
          </Tooltip>
          <Tooltip>
            <TooltipTrigger asChild>
              <Button type="button" variant="ghost" size="icon" className="size-7 shrink-0" aria-label="Replace all" disabled={busy || !matches.length || searching || replacing} onClick={() => void find.replaceAll()}>
                <ReplaceAll className="size-4" />
              </Button>
            </TooltipTrigger>
            <TooltipContent>Replace every match (one edit each)</TooltipContent>
          </Tooltip>
        </div>
      ) : null}
      <div className="mt-1 flex min-h-5 items-center gap-2 px-1 font-ui text-[12px] text-[var(--text-secondary)]" aria-live="polite">
        <span className="min-w-0 flex-1 truncate">{status}</span>
        {searching || replacing ? (
          <Button type="button" variant="ghost" size="sm" className="h-6 px-2 text-[12px]" onClick={find.cancel}>
            Stop
          </Button>
        ) : null}
      </div>
    </div>
  );
}
