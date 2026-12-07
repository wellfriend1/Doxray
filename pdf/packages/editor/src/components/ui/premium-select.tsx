"use client";

import * as React from "react";
import { Check, ChevronDown, Search } from "lucide-react";
import { createPortal } from "react-dom";

import { controlGeometry, type ControlDensity } from "@/components/ui/control-geometry";
import { floatingTriggerVisible, floatingViewport, placeFloating, useFloatingScrollLock } from "@/components/ui/floating-layer";
import { cn } from "@/lib/utils";

export type PremiumSelectOption = {
  value: string;
  label: string;
  description?: string;
  disabled?: boolean;
  /** Optional heading: consecutive options with the same group are listed under it (QF-4381). Searched too. */
  group?: string;
};

export type PremiumSelectProps = {
  value: string;
  onChange: (value: string) => void;
  options: PremiumSelectOption[];
  label?: string;
  placeholder?: string;
  disabled?: boolean;
  error?: string;
  helperText?: string;
  className?: string;
  /** `default` 44px for forms and list toolbars; `compact` 36px inside a toolbar or record row. */
  density?: ControlDensity;
  triggerClassName?: string;
  contentClassName?: string;
  /**
   * Minimum menu width in px for a compact trigger whose options carry
   * descriptions. The menu still fits the viewport.
   */
  contentMinWidth?: number;
  id?: string;
  name?: string;
  required?: boolean;
  ariaLabel?: string;
  searchable?: boolean | "auto";
  searchThreshold?: number;
  searchPlaceholder?: string;
  emptyMessage?: string;
  onSearchChange?: (query: string) => void;
};

function firstEnabledIndex(options: PremiumSelectOption[], value?: string) {
  const selected = options.findIndex(
    (option) => option.value === value && !option.disabled,
  );
  if (selected >= 0) return selected;
  return Math.max(
    0,
    options.findIndex((option) => !option.disabled),
  );
}

export function PremiumSelect({
  value,
  onChange,
  options,
  label,
  placeholder = "Select an option",
  disabled = false,
  error,
  helperText,
  className,
  density = "default",
  triggerClassName,
  contentClassName,
  contentMinWidth = 0,
  id,
  name,
  required,
  ariaLabel,
  searchable = "auto",
  searchThreshold = 8,
  searchPlaceholder = "Search options…",
  emptyMessage = "No matching options",
  onSearchChange,
}: PremiumSelectProps) {
  const generatedId = React.useId();
  const selectId = id ?? generatedId;
  const listboxId = `${selectId}-listbox`;
  const rootRef = React.useRef<HTMLDivElement | null>(null);
  const triggerRef = React.useRef<HTMLButtonElement | null>(null);
  const contentRef = React.useRef<HTMLDivElement | null>(null);
  const listboxRef = React.useRef<HTMLDivElement | null>(null);
  const searchRef = React.useRef<HTMLInputElement | null>(null);
  const optionRefs = React.useRef(new Map<string, HTMLButtonElement>());
  const [open, setOpen] = React.useState(false);
  const [activeIndex, setActiveIndex] = React.useState(0);
  const [query, setQuery] = React.useState("");
  const [placement, setPlacement] = React.useState<"top" | "bottom">("bottom");
  const [floatingStyle, setFloatingStyle] =
    React.useState<React.CSSProperties | null>(null);
  // QF-7670: the list first renders hidden at the trigger's width, is measured, and only then shown at its final
  // size, so it never appears with an estimated height and then jumps.
  const [measureWidth, setMeasureWidth] = React.useState(0);
  const selected = options.find((option) => option.value === value);
  const searchEnabled =
    searchable === true ||
    (searchable === "auto" && options.length > searchThreshold);
  const filteredOptions = React.useMemo(() => {
    const normalizedQuery = query.trim().toLocaleLowerCase();
    if (!searchEnabled || !normalizedQuery) return options;
    return options.filter((option) =>
      `${option.label} ${option.description ?? ""} ${option.group ?? ""}`
        .toLocaleLowerCase()
        .includes(normalizedQuery),
    );
  }, [options, query, searchEnabled]);
  const activeOption = filteredOptions[activeIndex];

  const closeMenu = React.useCallback((restoreFocus = false) => {
    setOpen(false);
    setQuery("");
    setFloatingStyle(null);
    if (restoreFocus) triggerRef.current?.focus();
  }, []);

  const openMenu = React.useCallback(() => {
    setQuery("");
    setActiveIndex(firstEnabledIndex(options, value));
    setFloatingStyle(null);
    setMeasureWidth(triggerRef.current?.getBoundingClientRect().width ?? 0);
    setOpen(true);
  }, [options, value]);

  React.useEffect(() => {
    if (!open) return;

    function onPointerDown(event: PointerEvent) {
      const target = event.target as Node;
      if (
        !rootRef.current?.contains(target) &&
        !contentRef.current?.contains(target)
      ) {
        closeMenu();
      }
    }

    document.addEventListener("pointerdown", onPointerDown);
    return () => document.removeEventListener("pointerdown", onPointerDown);
  }, [closeMenu, open]);

  React.useEffect(() => {
    if (!open) return;
    const frame = window.requestAnimationFrame(() => {
      if (searchEnabled) searchRef.current?.focus({ preventScroll: true });
      else listboxRef.current?.focus({ preventScroll: true });
      const option = filteredOptions[activeIndex];
      if (option) {
        optionRefs.current
          .get(option.value)
          ?.scrollIntoView({ block: "nearest" });
      }
    });
    return () => window.cancelAnimationFrame(frame);
  }, [activeIndex, filteredOptions, open, searchEnabled]);

  const positioned = floatingStyle !== null;
  // QF-7171: nothing behind the open list scrolls (the inspector panel, a dialog, the page); the list itself does.
  useFloatingScrollLock(open, [contentRef]);

  React.useLayoutEffect(() => {
    if (!open || !triggerRef.current) return;

    function positionMenu() {
      const trigger = triggerRef.current;
      if (!trigger) return;
      const rect = trigger.getBoundingClientRect();
      const viewport = floatingViewport();
      // QF-7171: a trigger that left the screen (the page was dragged by its scroll bar) closes the list instead of
      // dragging it off the edge.
      if (!floatingTriggerVisible(rect, viewport)) {
        closeMenu();
        return;
      }
      const content = contentRef.current;
      const list = listboxRef.current;
      const measured =
        content && list
          ? content.offsetHeight - list.clientHeight + list.scrollHeight
          : 0;
      const estimatedHeight = Math.min(
        360,
        8 + options.length * 44 + (searchEnabled ? 52 : 0),
      );
      const place = placeFloating({
        anchor: rect,
        viewport,
        contentHeight: measured > 0 ? measured : estimatedHeight,
        minWidth: contentMinWidth,
      });

      setPlacement(place.placement);
      setFloatingStyle((current) =>
        current &&
        current.left === place.left &&
        current.top === place.top &&
        current.width === place.width &&
        current.maxHeight === place.maxHeight
          ? current
          : {
              left: place.left,
              top: place.top,
              width: place.width,
              maxHeight: place.maxHeight,
              zIndex: "var(--z-overlay)",
              pointerEvents: "auto",
            },
      );
    }

    positionMenu();
    const content = contentRef.current;
    const observer =
      typeof ResizeObserver === "undefined" ? null : new ResizeObserver(positionMenu);
    if (content) observer?.observe(content);
    if (listboxRef.current) observer?.observe(listboxRef.current);
    window.addEventListener("resize", positionMenu);
    window.addEventListener("scroll", positionMenu, true);
    window.visualViewport?.addEventListener("resize", positionMenu);
    window.visualViewport?.addEventListener("scroll", positionMenu);
    return () => {
      observer?.disconnect();
      window.removeEventListener("resize", positionMenu);
      window.removeEventListener("scroll", positionMenu, true);
      window.visualViewport?.removeEventListener("resize", positionMenu);
      window.visualViewport?.removeEventListener("scroll", positionMenu);
    };
  }, [closeMenu, contentMinWidth, open, options.length, searchEnabled, positioned, filteredOptions.length]);

  function moveActive(delta: number) {
    if (!filteredOptions.length) return;
    let next = activeIndex;
    for (let attempt = 0; attempt < filteredOptions.length; attempt += 1) {
      next = (next + delta + filteredOptions.length) % filteredOptions.length;
      if (!filteredOptions[next]?.disabled) {
        setActiveIndex(next);
        return;
      }
    }
  }

  function moveToBoundary(boundary: "start" | "end") {
    const indexes = filteredOptions.map((_, index) => index);
    if (boundary === "end") indexes.reverse();
    const next = indexes.find((index) => !filteredOptions[index]?.disabled);
    if (next !== undefined) setActiveIndex(next);
  }

  function selectOption(option: PremiumSelectOption | undefined) {
    if (!option || option.disabled) return;
    onChange(option.value);
    closeMenu(true);
  }

  function onMenuKeyDown(event: React.KeyboardEvent) {
    if (disabled) return;
    if (event.key === "Escape") {
      event.preventDefault();
      closeMenu(true);
      return;
    }
    if (event.key === "Enter") {
      event.preventDefault();
      selectOption(activeOption);
      return;
    }
    if (event.key === " " && event.target !== searchRef.current) {
      event.preventDefault();
      selectOption(activeOption);
      return;
    }
    if (event.key === "ArrowDown") {
      event.preventDefault();
      moveActive(1);
      return;
    }
    if (event.key === "ArrowUp") {
      event.preventDefault();
      moveActive(-1);
      return;
    }
    if (event.key === "Home") {
      event.preventDefault();
      moveToBoundary("start");
      return;
    }
    if (event.key === "End") {
      event.preventDefault();
      moveToBoundary("end");
    }
  }

  function onTriggerKeyDown(event: React.KeyboardEvent<HTMLButtonElement>) {
    if (disabled) return;
    if (event.key === "Escape") {
      closeMenu();
      return;
    }
    if (
      event.key === "Enter" ||
      event.key === " " ||
      event.key === "ArrowDown" ||
      event.key === "ArrowUp" ||
      event.key === "Home" ||
      event.key === "End"
    ) {
      event.preventDefault();
      openMenu();
    }
  }

  return (
    <div
      ref={rootRef}
      className={cn("relative w-full min-w-0 max-w-full", className)}
    >
      {label ? (
        <label
          htmlFor={selectId}
          className="wf-label-safe wf-field-label mb-1.5 block"
        >
          {label}
        </label>
      ) : null}
      {name ? (
        <input type="hidden" name={name} value={value} required={required} />
      ) : null}
      <button
        ref={triggerRef}
        id={selectId}
        type="button"
        disabled={disabled}
        aria-label={label ? undefined : ariaLabel}
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-controls={listboxId}
        onClick={() => {
          if (disabled) return;
          if (open) closeMenu();
          else openMenu();
        }}
        onKeyDown={onTriggerKeyDown}
        className={cn(
          controlGeometry(density),
          "flex w-full min-w-0 items-center justify-between gap-3 bg-[var(--bg-elevated)] text-left text-[var(--text-primary)] outline-none transition hover:border-[var(--border-strong)] focus-visible:border-[var(--border-brand)] focus-visible:ring-2 focus-visible:ring-[var(--border-brand)]/25 disabled:cursor-not-allowed disabled:text-[var(--text-disabled)] disabled:opacity-80",
          density === "compact" ? "px-2.5 font-ui text-[13px] font-semibold" : density === "toolbar" ? "px-2 font-ui text-[12px] font-semibold" : "px-3 text-field",
          error &&
            "border-[var(--text-danger)] focus-visible:border-[var(--text-danger)] focus-visible:ring-[var(--text-danger)]/20",
          triggerClassName,
        )}
      >
        <span
          className={cn(
            "min-w-0 flex-1 truncate",
            !selected && "text-[var(--text-secondary)]",
          )}
        >
          {selected?.label ?? placeholder}
        </span>
        <ChevronDown
          size={17}
          className={cn(
            "shrink-0 text-[var(--text-tertiary)] transition",
            open && "rotate-180",
          )}
          aria-hidden="true"
        />
      </button>

      {open
        ? createPortal(
            <div
              ref={contentRef}
              style={floatingStyle ?? { left: 0, top: 0, width: Math.max(measureWidth, contentMinWidth), visibility: "hidden", pointerEvents: "none" }}
              aria-hidden={floatingStyle ? undefined : true}
              data-placement={placement}
              data-ui="premium-select-content"
              onKeyDown={onMenuKeyDown}
              className={cn(
                "fixed flex min-w-0 flex-col overflow-hidden rounded-[var(--wf-control-radius)] border-2 border-[var(--border-strong)] bg-[var(--bg-elevated)] p-1 shadow-[var(--shadow-lg)]",
                contentClassName,
              )}
            >
              {searchEnabled ? (
                <div className="shrink-0 bg-[var(--bg-elevated)] p-1">
                  <label className="sr-only" htmlFor={`${selectId}-search`}>
                    Search {label ?? ariaLabel ?? "options"}
                  </label>
                  <div
                    data-ui="premium-select-search-shell"
                    data-search-shell="true"
                    className={cn(
                      controlGeometry("default"),
                      "grid min-w-0 grid-cols-[1rem_minmax(0,1fr)] items-center gap-2 bg-[var(--bg-subtle)] px-3 focus-within:border-[var(--border-brand)] focus-within:ring-2 focus-within:ring-[var(--border-brand)]/20",
                    )}
                  >
                    <Search
                      size={16}
                      className="shrink-0 text-[var(--text-tertiary)]"
                      aria-hidden="true"
                    />
                    <input
                      ref={searchRef}
                      data-ui="premium-select-search-input"
                      data-search-input="true"
                      id={`${selectId}-search`}
                      type="search"
                      value={query}
                      onChange={(event) => {
                        const nextQuery = event.target.value;
                        const normalizedQuery = nextQuery
                          .trim()
                          .toLocaleLowerCase();
                        const nextOptions = normalizedQuery
                          ? options.filter((option) =>
                              `${option.label} ${option.description ?? ""} ${option.group ?? ""}`
                                .toLocaleLowerCase()
                                .includes(normalizedQuery),
                            )
                          : options;
                        setQuery(nextQuery);
                        onSearchChange?.(nextQuery);
                        setActiveIndex(firstEnabledIndex(nextOptions, value));
                      }}
                      placeholder={searchPlaceholder}
                      aria-controls={listboxId}
                      aria-activedescendant={
                        activeOption
                          ? `${listboxId}-${activeOption.value}`
                          : undefined
                      }
                      className="m-0 h-full min-w-0 w-full appearance-none !rounded-none !border-0 !bg-transparent !p-0 text-body-sm text-[var(--text-primary)] !shadow-none !outline-none !ring-0 placeholder:text-[var(--text-placeholder)] focus:!border-0 focus:!shadow-none focus:!outline-none focus:!ring-0"
                    />
                  </div>
                </div>
              ) : null}
              <div
                ref={listboxRef}
                id={listboxId}
                role="listbox"
                aria-label={label ?? ariaLabel ?? placeholder}
                aria-activedescendant={
                  activeOption
                    ? `${listboxId}-${activeOption.value}`
                    : undefined
                }
                tabIndex={searchEnabled ? -1 : 0}
                className="min-h-0 flex-1 overflow-y-auto overscroll-contain"
              >
                {filteredOptions.map((option, index) => {
                  const isSelected = option.value === value;
                  const isActive = index === activeIndex;
                  const heading =
                    option.group &&
                    option.group !== filteredOptions[index - 1]?.group
                      ? option.group
                      : null;
                  return (
                    <React.Fragment key={option.value}>
                    {heading ? (
                      <p
                        role="presentation"
                        data-ui="premium-select-group"
                        className="sticky top-0 z-[1] bg-[var(--bg-elevated)] px-3 pb-1 pt-2.5 text-[12px] font-bold uppercase tracking-wide text-[var(--text-tertiary)]"
                      >
                        {heading}
                      </p>
                    ) : null}
                    <button
                      key={option.value}
                      ref={(node) => {
                        if (node) optionRefs.current.set(option.value, node);
                        else optionRefs.current.delete(option.value);
                      }}
                      id={`${listboxId}-${option.value}`}
                      type="button"
                      role="option"
                      aria-selected={isSelected}
                      disabled={option.disabled}
                      onMouseEnter={() => {
                        if (!option.disabled) setActiveIndex(index);
                      }}
                      onClick={() => selectOption(option)}
                      className={cn(
                        "flex w-full min-w-0 items-start gap-2 rounded-lg px-3 py-2.5 text-left text-body-sm outline-none transition",
                        isSelected &&
                          "bg-[var(--brand-subtle)] text-[var(--text-brand)]",
                        !isSelected &&
                          isActive &&
                          "bg-[var(--bg-subtle)] text-[var(--text-primary)]",
                        !isSelected &&
                          !isActive &&
                          "text-[var(--text-secondary)] hover:bg-[var(--bg-subtle)] hover:text-[var(--text-primary)]",
                        option.disabled &&
                          "cursor-not-allowed text-[var(--text-disabled)] opacity-80",
                      )}
                    >
                      <span className="min-w-0 flex-1">
                        <span className="block min-w-0 break-words font-medium">
                          {option.label}
                        </span>
                        {option.description ? (
                          <span className="mt-0.5 block min-w-0 break-words text-help text-[var(--text-tertiary)]">
                            {option.description}
                          </span>
                        ) : null}
                      </span>
                      {isSelected ? (
                        <Check
                          size={15}
                          className="mt-0.5 shrink-0"
                          aria-hidden="true"
                        />
                      ) : null}
                    </button>
                    </React.Fragment>
                  );
                })}
                {!filteredOptions.length ? (
                  <p className="px-3 py-5 text-center text-body-sm text-[var(--text-tertiary)]">
                    {emptyMessage}
                  </p>
                ) : null}
              </div>
            </div>,
            document.fullscreenElement ?? document.body,
          )
        : null}

      {helperText || error ? (
        <p
          className={cn(
            "mt-2 min-w-0 break-words text-help",
            error ? "text-[var(--text-danger)]" : "text-[var(--text-tertiary)]",
          )}
        >
          {error ?? helperText}
        </p>
      ) : null}
    </div>
  );
}

export function PremiumSelectField({
  value,
  onChange,
  ...props
}: Omit<PremiumSelectProps, "onChange"> & {
  onChange?: (value: string) => void;
}) {
  const [localValue, setLocalValue] = React.useState({
    propValue: value,
    value,
  });
  const currentValue =
    localValue.propValue === value ? localValue.value : value;

  return (
    <PremiumSelect
      {...props}
      value={currentValue}
      onChange={(nextValue) => {
        setLocalValue({ propValue: value, value: nextValue });
        onChange?.(nextValue);
      }}
    />
  );
}
