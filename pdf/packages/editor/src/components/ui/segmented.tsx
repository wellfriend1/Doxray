"use client";

import * as React from "react";

import { cn } from "@/lib/utils";

export type SegmentedOption<T extends string> = {
  value: T;
  label: React.ReactNode;
  /** An unavailable option stays visible but cannot be chosen; say why next to the control. */
  disabled?: boolean;
};

/**
 * Compact segmented control (iOS-style) for switching between 2–3 mutually
 * exclusive modes. Replaces stacks of large bordered toggle buttons.
 *
 * `semantics="tabs"` (default) switches panels; `semantics="radio"` is a
 * choice that a form submits (a radiogroup with `aria-checked`).
 */
export function Segmented<T extends string>({
  options,
  value,
  onChange,
  ariaLabel,
  ariaDescribedBy,
  getPanelId,
  idBase,
  semantics = "tabs",
  className,
  style,
  density = "default",
  layout = "segments",
}: {
  options: SegmentedOption<T>[];
  value: T;
  onChange: (value: T) => void;
  ariaLabel?: string;
  ariaDescribedBy?: string;
  getPanelId?: (value: T) => string;
  idBase?: string;
  semantics?: "tabs" | "radio";
  className?: string;
  style?: React.CSSProperties;
  /**
   * `default` 44px; `toolbar` 28px, for a dense editor inspector (PDF Studio's properties panel);
   * `comfortable` 48px with 15px labels, for a workspace's main choice (OCR's source and mode, QF-2830).
   */
  density?: "default" | "toolbar" | "comfortable";
  /**
   * `cards` (QF-2830): a wrapping grid of selectable cards whose labels are
   * several lines (a title, a description); the text wraps inside each card
   * and never runs into the next. Set the columns with `className`.
   */
  layout?: "segments" | "cards";
}) {
  const buttonRefs = React.useRef<Array<HTMLButtonElement | null>>([]);
  const activeIndex = Math.max(0, options.findIndex((option) => option.value === value));
  const radio = semantics === "radio";

  function focusOption(index: number) {
    const option = options[index];
    if (!option) return;
    onChange(option.value);
    window.requestAnimationFrame(() => {
      buttonRefs.current[index]?.focus();
    });
  }

  /** The next enabled option from `index` in `step` direction (wrapping). */
  function enabledFrom(index: number, step: 1 | -1) {
    for (let offset = 1; offset <= options.length; offset += 1) {
      const candidate = (index + step * offset + options.length * offset) % options.length;
      if (!options[candidate]?.disabled) return candidate;
    }
    return index;
  }

  function handleKeyDown(event: React.KeyboardEvent<HTMLButtonElement>, index: number) {
    if (event.key === "ArrowRight" || event.key === "ArrowDown") {
      event.preventDefault();
      focusOption(enabledFrom(index, 1));
      return;
    }
    if (event.key === "ArrowLeft" || event.key === "ArrowUp") {
      event.preventDefault();
      focusOption(enabledFrom(index, -1));
      return;
    }
    if (event.key === "Home") {
      event.preventDefault();
      focusOption(enabledFrom(options.length - 1, 1));
      return;
    }
    if (event.key === "End") {
      event.preventDefault();
      focusOption(enabledFrom(0, -1));
    }
  }

  return (
    <div
      role={radio ? "radiogroup" : "tablist"}
      aria-label={ariaLabel}
      aria-describedby={ariaDescribedBy}
      style={style}
      data-layout={layout}
      className={cn(
        layout === "cards"
          ? "grid w-full min-w-0 items-stretch gap-3"
          : "inline-flex w-full items-center gap-0.5 rounded-lg border border-[var(--border-default)] bg-[var(--bg-surface)] p-0.5",
        className
      )}
    >
      {options.map((option, index) => {
        const active = option.value === value;
        return (
          <button
            aria-controls={getPanelId ? getPanelId(option.value) : undefined}
            key={option.value}
            id={idBase ? `${idBase}-${option.value}-tab` : undefined}
            type="button"
            role={radio ? "radio" : "tab"}
            aria-selected={radio ? undefined : active}
            aria-checked={radio ? active : undefined}
            aria-disabled={option.disabled || undefined}
            disabled={option.disabled}
            onKeyDown={(event) => handleKeyDown(event, index)}
            onClick={() => { if (!option.disabled) onChange(option.value); }}
            ref={(button) => {
              buttonRefs.current[index] = button;
            }}
            tabIndex={index === activeIndex ? 0 : -1}
            className={cn(
              layout === "cards"
                ? "relative flex h-full min-w-0 items-start justify-start whitespace-normal rounded-[var(--wf-control-radius)] border-2 px-4 py-3.5 text-left text-[14px] font-semibold [overflow-wrap:anywhere]"
                : density === "toolbar"
                  ? "inline-flex h-6 flex-1 items-center justify-center gap-1.5 whitespace-nowrap rounded-[var(--wf-control-radius)] px-2 text-center text-[12px] font-semibold"
                  : density === "comfortable"
                    ? "inline-flex min-h-12 flex-1 items-center justify-center gap-2 whitespace-nowrap rounded-md px-4 py-2 text-center text-[15px] font-semibold"
                    : "inline-flex min-h-11 flex-1 items-center justify-center gap-2 whitespace-normal sm:whitespace-nowrap rounded-md px-2.5 py-2 text-center sm:px-3 text-[13px] font-semibold min-w-10",
              "transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--brand)]/40 disabled:cursor-not-allowed disabled:text-[var(--text-disabled)] disabled:hover:text-[var(--text-disabled)]",
              layout === "cards"
                ? active
                  ? "border-[var(--border-brand)] bg-[var(--brand-subtle)] text-[var(--text-primary)]"
                  : "border-[var(--border-default)] bg-[var(--bg-elevated)] text-[var(--text-secondary)] hover:border-[var(--border-strong)] hover:bg-[var(--bg-hover)]"
                : active
                  ? "bg-[var(--bg-elevated)] text-[var(--text-primary)] shadow-[var(--shadow-xs)]"
                  : "text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
            )}
          >
            {option.label}
          </button>
        );
      })}
    </div>
  );
}
