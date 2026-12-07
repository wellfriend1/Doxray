"use client";

import { cn } from "@/lib/utils";

export type ChoiceListOption<T extends string> = {
  value: T;
  label: string;
  /** One line under the label: what this choice does. */
  summary?: string;
  disabled?: boolean;
};

/**
 * A numbered list of radio rows, each with a label and a one-line summary:
 * the choice that decides what a public tool does (Compress PDF's modes,
 * OCR's Read or Extract). The rows are a native radio group, so arrow keys,
 * Tab and screen readers behave as a form expects; the chosen row carries
 * the brand tint and a 3 px rail, never colour alone (the radio is checked).
 */
export function ChoiceList<T extends string>({
  name,
  legend,
  value,
  options,
  onChange,
  disabled = false,
  className,
}: {
  name: string;
  /** The group's accessible name; visually hidden, because the step heading names it. */
  legend: string;
  value: T;
  options: readonly ChoiceListOption<T>[];
  onChange: (value: T) => void;
  disabled?: boolean;
  className?: string;
}) {
  return (
    <fieldset className={cn("grid border-t-2 border-[var(--border-strong)]", className)} data-ui="choice-list" disabled={disabled}>
      <legend className="sr-only">{legend}</legend>
      {options.map((option, index) => {
        const checked = value === option.value;
        return (
          <label
            key={option.value}
            className={cn(
              "group grid min-h-14 cursor-pointer grid-cols-[2.25rem_minmax(0,1fr)_1.25rem] items-start gap-3 border-b border-[var(--border-default)] py-3.5 transition-colors focus-within:bg-hover hover:bg-hover sm:px-2",
              checked && "bg-[var(--brand-subtle)] shadow-[inset_3px_0_0_var(--border-brand)] hover:bg-[var(--brand-subtle)]",
              option.disabled && "cursor-not-allowed opacity-60",
            )}
          >
            <span className="pt-0.5 font-mono text-[11px] font-bold text-[var(--text-brand)]">{String(index + 1).padStart(2, "0")}</span>
            <span className="min-w-0">
              <span className="block font-ui text-[15px] font-bold text-primary">{option.label}</span>
              {option.summary ? <span className="mt-0.5 block font-ui text-[13px] leading-5 text-secondary">{option.summary}</span> : null}
            </span>
            <input
              type="radio"
              name={name}
              value={option.value}
              checked={checked}
              disabled={option.disabled}
              onChange={() => onChange(option.value)}
              className="mt-1 h-4 w-4 accent-[var(--button-primary-bg)]"
            />
          </label>
        );
      })}
    </fieldset>
  );
}
