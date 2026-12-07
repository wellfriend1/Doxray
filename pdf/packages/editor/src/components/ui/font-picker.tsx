"use client";

import * as React from "react";
import { createPortal } from "react-dom";
import { Check, ChevronDown } from "lucide-react";

import { controlGeometry } from "@/components/ui/control-geometry";
import { SearchField } from "@/components/ui/search-field";
import { Segmented } from "@/components/ui/segmented";
import {
  describeFontValue,
  filterFonts,
  loadCatalogFonts,
  loadPreview,
  MAX_EMBED_BYTES,
  previewFamily,
  previewSample,
  SCRIPT_FILTERS,
  STANDARD_FONTS,
  type FontChoice,
} from "@/lib/fonts/font-catalog";
import { cssFamily, loadCssFont, loadStoredFonts, storedFontEntry } from "@/components/document-editor/pdf-studio/pdf-font-library";
import { floatingTriggerVisible, floatingViewport, placeFloating, useFloatingScrollLock } from "@/components/ui/floating-layer";
import { cn } from "@/lib/utils";

const PAGE = 60;
/** QF-4402: the open list is an overlay of one fixed size (never part of the layout around the trigger). */
export const FONT_PICKER_PANEL = { width: 340, height: 460, gap: 6, margin: 8 } as const;

type Floating = { left: number; top: number; width: number; height: number };

/**
 * QF-4402: where the open list goes. Outside a modal it is portalled to the page and placed under the trigger
 * (above it when there is no room below), one fixed size; inside a dialog (whose focus trap must keep the search
 * field) it is an absolutely placed overlay under the trigger. Either way the panel around the trigger never grows.
 */
export function fontPickerPlacement(trigger: { left: number; top: number; bottom: number; width: number }, viewport: { width: number; height: number; left?: number; top?: number }): Floating {
  const { width: preferred, height: tallest, gap, margin } = FONT_PICKER_PANEL;
  // QF-7171: the shared placement flips, shifts and shrinks the panel so it is always wholly on screen.
  const place = placeFloating({
    anchor: { ...trigger, right: trigger.left + trigger.width },
    viewport: { left: viewport.left ?? 0, top: viewport.top ?? 0, width: viewport.width, height: viewport.height },
    contentHeight: tallest,
    maxHeight: tallest,
    width: Math.max(trigger.width, preferred),
    gap,
    padding: margin,
  });
  return { left: place.left, top: place.top, width: place.width, height: Math.min(tallest, place.maxHeight) };
}

/**
 * A row a surface supplies itself (r54, QF-4268: the PDF editor's families, with its library and your uploaded
 * fonts): the picker keeps one search, list, keyboard model and look for every font list.
 */
export type FontPickerItem = { value: string; name: string; detail?: string; disabled?: boolean; /** The detail line's data-ui hook. */ detailUi?: string };

export type FontPickerProps = {
  id: string;
  value: string;
  onChange: (value: string) => void;
  /** Rows supplied by the surface instead of the catalog (`source` is then only a label for the data attribute). */
  items?: readonly FontPickerItem[];
  /** Draws a row's name (the editor draws each family in its own loaded face). */
  renderName?: (item: FontPickerItem) => React.ReactNode;
  /** An action beside a row (the editor's delete for a stored font). */
  rowAction?: (item: FontPickerItem) => React.ReactNode;
  /** Below the list (the editor's upload button and its notes). */
  footer?: React.ReactNode;
  /** The trigger's content when the surface draws the chosen font itself. */
  triggerContent?: React.ReactNode;
  ariaLabel?: string;
  /** `toolbar` is the editor's 32 px properties row. */
  density?: "default" | "toolbar";
  /** Called when the list opens or closes (the editor loads the chosen face). */
  onOpenChange?: (open: boolean) => void;
  /** `catalog`: the standard 14 and every catalog family. `standard`: only `choices` among the standard fonts. */
  source: "catalog" | "standard";
  /** The values an engine accepts (an enum option's choices); every listed font when omitted. */
  choices?: readonly string[];
  /** The value meaning "the tool's default font" (blank), shown as its own row. */
  defaultLabel?: string;
  disabled?: boolean;
  invalid?: boolean;
  describedBy?: string;
};

/**
 * r54 (QF-4262): the one font picker for every tool and feature that sets text. A searchable list (family name,
 * category or script: "hindi", "arabic", "japanese"…), a script filter, and each row drawn in its own face from a
 * small subset loaded when the row scrolls into view. The standard PDF fonts come first; catalog families follow,
 * a page at a time. A family too large to embed is shown but cannot be chosen, with the reason.
 */
export function FontPicker({ id, value, onChange, source, choices, defaultLabel, disabled, invalid, describedBy, items, renderName, rowAction, footer, triggerContent, ariaLabel, density = "default", onOpenChange }: FontPickerProps) {
  const [open, setOpenState] = React.useState(false);
  const setOpen = React.useCallback((next: boolean | ((current: boolean) => boolean)) => {
    setOpenState((current) => {
      const value = typeof next === "function" ? next(current) : next;
      if (value !== current) onOpenChange?.(value);
      return value;
    });
  }, [onOpenChange]);
  const [query, setQuery] = React.useState("");
  const [script, setScript] = React.useState<string>("all");
  const [catalog, setCatalog] = React.useState<FontChoice[]>([]);
  const [status, setStatus] = React.useState<"idle" | "loading" | "ready" | "error">(source === "catalog" ? "idle" : "ready");
  const [shown, setShown] = React.useState(PAGE);
  const [active, setActive] = React.useState(0);
  const listRef = React.useRef<HTMLDivElement>(null);
  const triggerRef = React.useRef<HTMLButtonElement>(null);
  const panelRef = React.useRef<HTMLDivElement>(null);
  /** Inside a dialog the list stays in the dialog's tree (its focus trap); elsewhere it is portalled. */
  const [inModal, setInModal] = React.useState(false);
  const [floating, setFloating] = React.useState<Floating | null>(null);

  React.useLayoutEffect(() => {
    if (!open) {
      setFloating(null);
      return;
    }
    const trigger = triggerRef.current;
    if (!trigger) return;
    const modal = Boolean(trigger.closest('[role="dialog"], [role="alertdialog"], [aria-modal="true"]'));
    setInModal(modal);
    if (modal) return;
    const place = () => {
      const rect = trigger.getBoundingClientRect();
      const viewport = floatingViewport();
      // QF-7171: a trigger that left the screen closes the list instead of dragging it off the edge.
      if (!floatingTriggerVisible(rect, viewport)) {
        setOpen(false);
        return;
      }
      setFloating(fontPickerPlacement(rect, viewport));
    };
    place();
    window.addEventListener("resize", place);
    window.addEventListener("scroll", place, true);
    window.visualViewport?.addEventListener("resize", place);
    window.visualViewport?.addEventListener("scroll", place);
    return () => {
      window.removeEventListener("resize", place);
      window.removeEventListener("scroll", place, true);
      window.visualViewport?.removeEventListener("resize", place);
      window.visualViewport?.removeEventListener("scroll", place);
    };
  }, [open, setOpen]);

  // QF-7171: nothing behind the open list scrolls (the editor's panel, a dialog body, the page); the list does.
  useFloatingScrollLock(open, [panelRef]);

  // A press anywhere outside the trigger and the list closes it (the list is not inside the trigger's box).
  React.useEffect(() => {
    if (!open) return;
    const press = (event: PointerEvent) => {
      const target = event.target as Node | null;
      if (!target || triggerRef.current?.contains(target) || panelRef.current?.contains(target)) return;
      setOpen(false);
    };
    document.addEventListener("pointerdown", press, true);
    return () => document.removeEventListener("pointerdown", press, true);
  }, [open, setOpen]);

  React.useEffect(() => {
    if (items || source !== "catalog" || status !== "idle" || (!open && !value.startsWith("gf:"))) return;
    setStatus("loading");
    loadCatalogFonts().then(
      (fonts) => {
        setCatalog(fonts);
        setStatus("ready");
      },
      () => setStatus("error"),
    );
  }, [open, source, status, value]);

  // r54 (QF-4269): "My fonts" first for a signed-in person: their uploaded fonts (the editor's store), as u:<id>.
  const [mine, setMine] = React.useState<FontChoice[]>([]);
  const [mineLoaded, setMineLoaded] = React.useState(false);
  React.useEffect(() => {
    if (items || source !== "catalog" || mineLoaded || (!open && !value.startsWith("u:"))) return;
    setMineLoaded(true);
    void loadStoredFonts().then((answer) => {
      if (answer.status !== "ready") return;
      setMine(answer.fonts.map((font) => {
        const entry = storedFontEntry(font);
        return {
          value: `u:${font.id}`,
          name: font.family,
          kind: "upload" as const,
          category: "sans" as const,
          subsets: [],
          weights: [font.weight],
          italic: font.italic,
          variable: false,
          bytes: font.sizeBytes,
          previewCss: `"${cssFamily(entry.id)}"`,
          load: () => loadCssFont(entry).then(() => true, () => false),
        };
      }));
    });
  }, [items, source, mineLoaded, open, value]);
  const standard = React.useMemo(() => STANDARD_FONTS.filter((font) => !choices || choices.includes(font.value)), [choices]);
  const scriptId = script === "all" ? null : script;
  const rows = React.useMemo(() => {
    const listed = filterFonts(standard, query, scriptId);
    const families = source === "catalog" ? filterFonts(catalog, query, scriptId).filter((font) => !choices || choices.includes(font.value)) : [];
    const uploads = source === "catalog" && !choices ? filterFonts(mine, query, null) : [];
    return [...uploads, ...listed, ...families];
  }, [mine, standard, catalog, query, scriptId, source, choices]);
  const supplied = React.useMemo(() => {
    if (!items) return null;
    const words = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
    return words.length ? items.filter((item) => words.every((word) => `${item.name} ${item.detail ?? ""}`.toLowerCase().includes(word))) : [...items];
  }, [items, query]);
  const visible = supplied ? supplied.slice(0, shown) : rows.slice(0, shown);
  const total = supplied ? supplied.length : rows.length;
  const selected = describeFontValue(value, catalog) ?? mine.find((font) => font.value === value) ?? null;
  const selectedItem = items?.find((item) => item.value === value) ?? null;
  React.useEffect(() => {
    setShown(PAGE);
    setActive(0);
  }, [query, script]);

  function choose(font: FontChoice | FontPickerItem | null) {
    if (font && "bytes" in font && font.bytes > MAX_EMBED_BYTES) return;
    if (font && "disabled" in font && font.disabled) return;
    onChange(font ? font.value : "");
    setOpen(false);
    setQuery("");
  }

  function onKey(event: React.KeyboardEvent) {
    if (event.key === "Escape") {
      event.stopPropagation();
      setOpen(false);
      triggerRef.current?.focus();
      return;
    }
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      const next = Math.max(0, Math.min(visible.length - 1, active + (event.key === "ArrowDown" ? 1 : -1)));
      setActive(next);
      listRef.current?.querySelector<HTMLElement>(`[data-index="${next}"]`)?.scrollIntoView({ block: "nearest" });
    }
    if (event.key === "Enter" && visible[active]) {
      event.preventDefault();
      choose(visible[active] as FontChoice | FontPickerItem);
    }
  }

  const label = selectedItem ? selectedItem.name : selected ? selected.name : value ? value : (defaultLabel ?? "Choose a font");
  const panel = open && (inModal || floating) ? (
    <div
      ref={panelRef}
      className={cn(
        "flex min-w-0 flex-col gap-2 overflow-hidden rounded-lg border border-[var(--border-default)] bg-[var(--bg-elevated)] p-2 shadow-[var(--shadow-lg)]",
        inModal ? "absolute inset-x-0 top-full z-[var(--z-overlay)] mt-1.5" : "fixed z-[var(--z-overlay)]",
      )}
      style={inModal ? { height: FONT_PICKER_PANEL.height } : floating ?? undefined}
      data-ui="font-picker-panel"
      data-placement={inModal ? "in-dialog" : "portal"}
      onKeyDown={onKey}
    >
      <div className="shrink-0">
        <SearchField label="Search fonts" hideLabel density="compact" value={query} onChange={(event) => setQuery(event.target.value)} placeholder={items ? `Search ${items.length.toLocaleString("en-US")} fonts` : source === "catalog" ? "Search by name or script (Hindi, Arabic, Japanese…)" : "Search fonts"} autoFocus data-ui="font-picker-search" />
      </div>
      {source === "catalog" && !items ? (
        <div className="min-w-0 shrink-0 overflow-x-auto" data-ui="font-picker-scripts">
          <Segmented<string> density="toolbar" ariaLabel="Script" options={[{ value: "all", label: "All" }, ...SCRIPT_FILTERS.map((filter) => ({ value: filter.id, label: filter.label }))]} value={script} onChange={setScript} />
        </div>
      ) : null}
      <div ref={listRef} role="listbox" aria-label="Fonts" className="min-h-0 min-w-0 flex-1 overflow-y-auto overscroll-contain" data-ui="font-picker-list">
        {defaultLabel ? (
          <FontRow font={null} label={defaultLabel} selected={!value} active={false} index={-1} onChoose={() => choose(null)} />
        ) : null}
        {supplied
          ? (visible as FontPickerItem[]).map((item, index) => (
              <div key={item.value} className={cn("flex min-w-0 items-center rounded-md", index === active && "bg-[var(--bg-hover)]", item.value === value && "bg-[var(--brand-subtle)]")}>
                <div
                  role="option"
                  aria-selected={item.value === value}
                  aria-disabled={item.disabled || undefined}
                  data-index={index}
                  data-ui="font-picker-option"
                  data-font={item.value}
                  tabIndex={-1}
                  onClick={() => choose(item)}
                  className={cn("flex min-h-11 min-w-0 flex-1 cursor-pointer items-center gap-2 px-2 py-1.5", item.disabled && "cursor-not-allowed opacity-60")}
                >
                  <span className="grid min-w-0 flex-1">
                    <span className="truncate text-[17px] leading-6 text-[var(--text-primary)]">{renderName ? renderName(item) : item.name}</span>
                    {item.detail ? <span className="truncate font-ui text-[12px] text-[var(--text-tertiary)]" data-ui={item.detailUi}>{item.detail}</span> : null}
                  </span>
                  {item.value === value ? <Check size={15} aria-hidden="true" className="shrink-0 text-[var(--text-brand)]" /> : null}
                </div>
                {rowAction ? rowAction(item) : null}
              </div>
            ))
          : (visible as FontChoice[]).map((font, index) => (
              <FontRow key={font.value} font={font} label={font.name} selected={font.value === value} active={index === active} index={index} onChoose={() => choose(font)} />
            ))}
        {status === "loading" ? <p className="px-2 py-2 font-ui text-[13px] text-[var(--text-secondary)]" role="status">Loading the font catalog…</p> : null}
        {status === "error" ? <p className="px-2 py-2 font-ui text-[13px] font-semibold text-[var(--text-danger)]" role="alert">The font catalog could not be loaded. The standard PDF fonts still work; try again later for the others.</p> : null}
        {(supplied ? !supplied.length : status === "ready" && !rows.length) ? <p className="px-2 py-2 font-ui text-[13px] text-[var(--text-secondary)]" role="status">No font matches. Try another name or script.</p> : null}
        {total > shown ? (
          <button type="button" className="mt-1 min-h-9 w-full rounded-md font-ui text-[13px] font-semibold text-[var(--text-brand)] hover:bg-[var(--bg-hover)]" onClick={() => setShown((count) => count + PAGE)} data-ui="font-picker-more">
            Show more ({total - shown} more)
          </button>
        ) : null}
      </div>
      {footer ? <div className="max-h-[45%] shrink-0 overflow-y-auto">{footer}</div> : null}
    </div>
  ) : null;
  return (
    <div className="relative grid min-w-0 gap-2" data-ui="font-picker" data-source={source}>
      <button
        ref={triggerRef}
        type="button"
        id={id}
        className={cn(density === "toolbar" ? "h-8 rounded-lg border border-[var(--border-default)] bg-[var(--bg-elevated)]" : controlGeometry("default"), "flex w-full min-w-0 items-center justify-between gap-2 px-3 text-left font-ui text-[14px] text-[var(--text-primary)] disabled:opacity-60", invalid && "border-[var(--status-danger-border)]")}
        aria-label={ariaLabel}
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-describedby={describedBy}
        aria-invalid={invalid || undefined}
        disabled={disabled}
        onClick={() => setOpen((current) => !current)}
        data-ui="font-picker-trigger"
      >
        {/* QF-4402: the chosen font's name is shown in the interface face at the field's size; previews are only in the list. */}
        {triggerContent ?? <span className="min-w-0 flex-1 truncate" data-ui="font-picker-value">{label}</span>}
        <ChevronDown size={16} aria-hidden="true" className={cn("shrink-0 transition-transform", open && "rotate-180")} />
      </button>
      {panel && !inModal ? createPortal(panel, document.body) : panel}
    </div>
  );
}

function FontRow({ font, label, selected, active, index, onChoose }: { font: FontChoice | null; label: string; selected: boolean; active: boolean; index: number; onChoose: () => void }) {
  const ref = React.useRef<HTMLDivElement>(null);
  const [preview, setPreview] = React.useState<"pending" | "ready" | "failed">(font && font.kind !== "standard" ? "pending" : "ready");
  React.useEffect(() => {
    if (!font || font.kind === "standard" || !ref.current) return;
    const node = ref.current;
    const observer = new IntersectionObserver((entries) => {
      if (!entries.some((entry) => entry.isIntersecting)) return;
      observer.disconnect();
      void loadPreview(font).then((ok) => setPreview(ok ? "ready" : "failed"));
    });
    observer.observe(node);
    return () => observer.disconnect();
  }, [font]);
  const tooLarge = Boolean(font && font.bytes > MAX_EMBED_BYTES);
  const scripts = font ? SCRIPT_FILTERS.filter((filter) => filter.subsets.some((subset) => font.subsets.includes(subset))).map((filter) => filter.label.replace(/ \(.+\)$/, "")) : [];
  const detail = font
    ? tooLarge
      ? `Too large to embed (${Math.round(font.bytes / 1048576)} MB)`
      : [font.kind === "standard" ? "Standard PDF font" : font.kind === "upload" ? "My fonts" : font.category, scripts.slice(0, 3).join(", "), font.variable ? "variable" : "", preview === "failed" ? "preview unavailable" : ""].filter(Boolean).join(" · ")
    : "The tool's default font";
  return (
    <div
      ref={ref}
      role="option"
      aria-selected={selected}
      aria-disabled={tooLarge || undefined}
      data-index={index}
      data-ui="font-picker-option"
      data-font={font?.value ?? ""}
      tabIndex={-1}
      onClick={tooLarge ? undefined : onChoose}
      className={cn("flex min-h-11 min-w-0 cursor-pointer items-center gap-2 rounded-md px-2 py-1.5", active && "bg-[var(--bg-hover)]", selected && "bg-[var(--brand-subtle)]", tooLarge && "cursor-not-allowed opacity-60")}
    >
      <span className="grid min-w-0 flex-1">
        <span className="truncate text-[17px] leading-6 text-[var(--text-primary)]" style={font ? { fontFamily: `${previewFamily(font)}, var(--font-ui)` } : undefined}>
          {font && font.kind === "catalog" && !font.subsets.includes("latin") ? `${label} ${previewSample(font)}` : label}
        </span>
        <span className="truncate font-ui text-[12px] text-[var(--text-tertiary)]">{detail}</span>
      </span>
      {selected ? <Check size={15} aria-hidden="true" className="shrink-0 text-[var(--text-brand)]" /> : null}
    </div>
  );
}
