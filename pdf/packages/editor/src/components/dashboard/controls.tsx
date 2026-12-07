"use client";

import * as React from "react";

import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { CONTROL_FRAME } from "@/components/ui/control-geometry";
import { Input } from "@/components/ui/input";
import { PremiumSelect } from "@/components/ui/premium-select";
import { Textarea } from "@/components/ui/textarea";
import { WellfriendDateTimePicker } from "@/components/ui/wellfriend-date-time-picker";
import { cn } from "@/lib/utils";

/*
 * The dashboard field wrappers below add no geometry of their own: height,
 * border, radius and shadow come from the shared primitives through
 * `@/components/ui/control-geometry` (one 44px control, 1px border, 8px
 * radius, no shadow). They only adapt the dashboard's call signatures.
 */
export const dashboardLabelClass =
  "block font-ui text-[12px] font-bold uppercase tracking-wide text-[var(--text-tertiary)]";

type ButtonVariant = "primary" | "secondary" | "ghost" | "danger";
type ButtonSize = "sm" | "md";

/**
 * QF-4434: every variant is the same button: one geometry (2px border, square
 * corners, the size's height and padding) and only colours change. Primary and
 * danger used the public site's `wf-doc-action` look (46px tall, rounded,
 * lifting on hover), so "Sign out other devices" and "Sign out everywhere"
 * stood side by side at two heights in two styles.
 */
const buttonVariantClass: Record<ButtonVariant, string> = {
  primary:
    "border-[var(--document-action-border)] bg-[var(--document-action-bg)] text-[var(--document-action-fg)] hover:border-[var(--document-action-hover)] hover:bg-[var(--document-action-hover)]",
  secondary:
    "border-[var(--border-strong)] bg-[var(--bg-page)] text-[var(--text-primary)] hover:bg-[var(--bg-hover)]",
  // QF-2293: a resting outline. Until QF-2275 the unlayered default border
  // colour drew one over `border-transparent`; the dashboard is designed with it.
  ghost:
    "border-[var(--border-default)] bg-transparent text-[var(--text-secondary)] hover:border-[var(--border-strong)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]",
  danger:
    "border-[color-mix(in_srgb,var(--text-danger)_68%,var(--border-strong))] bg-[color-mix(in_srgb,var(--text-danger)_9%,var(--bg-elevated))] text-[var(--text-danger)] hover:bg-[color-mix(in_srgb,var(--text-danger)_14%,var(--bg-elevated))]",
};

const buttonSizeClass: Record<ButtonSize, string> = {
  sm: "min-h-10 px-3 text-[12px]",
  md: "min-h-11 px-4 text-[13px]",
};

export function DashboardButton({
  variant = "secondary",
  size = "md",
  className,
  children,
  ...props
}: React.ButtonHTMLAttributes<HTMLButtonElement> & {
  variant?: ButtonVariant;
  size?: ButtonSize;
}) {
  return (
    <Button
      type={props.type ?? "button"}
      variant="ghost"
      size="sm"
      className={cn(
        "inline-flex shrink-0 cursor-pointer items-center justify-center gap-1.5 rounded-none border-2 font-ui font-bold transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-brand)] focus-visible:ring-offset-2 focus-visible:ring-offset-[var(--bg-page)] disabled:cursor-not-allowed disabled:opacity-55",
        buttonVariantClass[variant],
        buttonSizeClass[size],
        className,
      )}
      data-size={`dashboard-${size}`}
      {...props}
    >
      {children}
    </Button>
  );
}

export function DashboardIconButton({
  label,
  className,
  children,
  ...props
}: React.ButtonHTMLAttributes<HTMLButtonElement> & {
  label: string;
}) {
  return (
    <DashboardButton
      aria-label={label}
      title={label}
      size="sm"
      className={cn("h-10 w-10 px-0", className)}
      {...props}
    >
      {children}
    </DashboardButton>
  );
}

export function DashboardTextInput({
  className,
  ...props
}: React.InputHTMLAttributes<HTMLInputElement>) {
  return <Input surface="page" className={className} {...props} />;
}

type DashboardDateFieldProps = Omit<
  React.InputHTMLAttributes<HTMLInputElement>,
  "type" | "onChange"
> & {
  onChange?: (value: string) => void;
  onValueChange?: (value: string) => void;
};

export function DashboardDateField({
  className,
  onChange,
  onValueChange,
  ...props
}: DashboardDateFieldProps) {
  return (
    <WellfriendDateTimePicker
      {...props}
      mode="date"
      className={cn("min-w-[144px]", className)}
      onChange={(value) => {
        onChange?.(value);
        onValueChange?.(value);
      }}
    />
  );
}

export const DashboardTextarea = React.forwardRef<
  HTMLTextAreaElement,
  React.TextareaHTMLAttributes<HTMLTextAreaElement>
>(function DashboardTextarea({ className, ...props }, ref) {
  return (
    <Textarea
      ref={ref}
      surface="page"
      size="md"
      className={cn("py-3", className)}
      {...props}
    />
  );
});

export function DashboardCheckbox({
  checked,
  onCheckedChange,
  children,
  className,
}: {
  checked: boolean;
  onCheckedChange: (checked: boolean) => void;
  children: React.ReactNode;
  className?: string;
}) {
  return (
    <label
      className={cn(
        "flex cursor-pointer items-start gap-2 font-ui text-[13px] font-bold text-[var(--text-primary)]",
        className,
      )}
    >
      <Checkbox
        checked={checked}
        onCheckedChange={(next) => onCheckedChange(next === true)}
        className="mt-0.5 h-5 w-5 rounded-[var(--wf-control-radius)] border-2 border-[var(--border-strong)] bg-[var(--bg-page)]"
      />
      <span>{children}</span>
    </label>
  );
}

export function DashboardSegmentedControl<T extends string>({
  value,
  onChange,
  options,
  label,
  className,
}: {
  value: T;
  onChange: (value: T) => void;
  options: Array<{ value: T; label: string }>;
  label: string;
  className?: string;
}) {
  return (
    <div
      className={cn(
        CONTROL_FRAME,
        "flex max-w-full overflow-x-auto bg-[var(--bg-page)] touch-pan-x [-webkit-overflow-scrolling:touch]",
        className,
      )}
      role="tablist"
      aria-label={label}
    >
      {options.map((option, index) => (
        <Button
          key={option.value}
          type="button"
          variant="ghost"
          size="sm"
          role="tab"
          aria-selected={value === option.value}
          onClick={() => onChange(option.value)}
          className={cn(
            // 42px inside the 1px frame: the control is one 44px default control high.
            "h-[42px] min-w-max flex-1 cursor-pointer rounded-none px-3 py-2 font-ui text-[12px] font-bold transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[var(--border-brand)]",
            index > 0 && "border-l border-[var(--border-default)]",
            value === option.value
              ? "bg-[var(--button-primary-bg)] text-[var(--button-primary-fg)]"
              : "text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]",
          )}
        >
          {option.label}
        </Button>
      ))}
    </div>
  );
}

export function DashboardSelect<T extends string>({
  value,
  onChange,
  options,
  label,
  placeholder = "Select",
  className,
  disabled,
}: {
  value: T;
  onChange: (value: T) => void;
  options: Array<{ value: T; label: string; disabled?: boolean }>;
  label: string;
  placeholder?: string;
  className?: string;
  disabled?: boolean;
}) {
  return (
    <PremiumSelect
      value={value}
      onChange={(nextValue) => onChange(nextValue as T)}
      options={options}
      placeholder={placeholder}
      disabled={disabled}
      ariaLabel={label}
      className={cn("min-w-0 sm:min-w-[170px]", className)}
    />
  );
}

type DashboardNumberDraft =
  | { kind: "empty"; value: null }
  | { kind: "invalid"; value: null }
  | { kind: "below-min"; value: number }
  | { kind: "above-max"; value: number }
  | { kind: "off-step"; value: number }
  | { kind: "valid"; value: number };

export function parseDashboardNumberDraft(
  draft: string,
  min: number,
  max: number,
  step = 1,
): DashboardNumberDraft {
  const safeStep = Number.isSafeInteger(step) && step > 0 ? step : 1;
  const trimmed = draft.trim();
  if (!trimmed) return { kind: "empty", value: null };
  if (!/^\d+$/.test(trimmed)) return { kind: "invalid", value: null };
  const parsed = Number(trimmed);
  if (!Number.isSafeInteger(parsed)) return { kind: "invalid", value: null };
  if (parsed < min) return { kind: "below-min", value: parsed };
  if (parsed > max) return { kind: "above-max", value: parsed };
  if ((parsed - min) % safeStep !== 0) return { kind: "off-step", value: parsed };
  return { kind: "valid", value: parsed };
}

/**
 * Whether a keystroke may produce `draft` (QF-2279): digits only, and never a
 * number above `max`, so nobody can type more than is available.
 */
export function acceptsDashboardNumberDraft(draft: string, max: number): boolean {
  if (!/^\d*$/.test(draft)) return false;
  return draft === "" || Number(draft) <= max;
}

function clampDashboardNumber(value: number, min: number, max: number, step: number) {
  const safeStep = Number.isSafeInteger(step) && step > 0 ? step : 1;
  const finite = Number.isFinite(value) ? value : min;
  const stepped = min + Math.round((finite - min) / safeStep) * safeStep;
  return Math.max(min, Math.min(max, Math.trunc(stepped)));
}

export function DashboardNumberInput({
  value,
  defaultValue,
  onChange,
  onClear,
  min = 1,
  max = 50,
  step = 1,
  label,
  disabled,
  name,
  required,
  allowEmpty = false,
  placeholder,
}: {
  value?: number | null;
  defaultValue?: number | null;
  onChange?: (value: number) => void;
  onClear?: () => void;
  min?: number;
  max?: number;
  step?: number;
  label: string;
  disabled?: boolean;
  name?: string;
  required?: boolean;
  allowEmpty?: boolean;
  placeholder?: string;
}) {
  const [uncontrolledValue, setUncontrolledValue] = React.useState<number | null>(
    defaultValue == null
      ? (allowEmpty ? null : min)
      : clampDashboardNumber(defaultValue, min, max, step),
  );
  const resolvedValue = value === undefined ? uncontrolledValue : value;
  const currentValue = resolvedValue === null
    ? null
    : clampDashboardNumber(resolvedValue, min, max, step);
  const externalDraft = currentValue === null ? "" : String(currentValue);
  const [draft, setDraft] = React.useState(externalDraft);
  const [touched, setTouched] = React.useState(false);
  const [refusedAboveMax, setRefusedAboveMax] = React.useState(false);
  const focusedRef = React.useRef(false);
  const inputRef = React.useRef<HTMLInputElement>(null);
  const errorId = React.useId();
  const draftState = parseDashboardNumberDraft(draft, min, max, step);
  const emptyAllowed = allowEmpty && draftState.kind === "empty";
  const invalid = draftState.kind !== "valid" && !emptyAllowed;
  const rangeLabel = `${min.toLocaleString("en-IN")}–${max.toLocaleString("en-IN")}`;
  const validationMessage = draftState.kind === "empty"
    ? `${label} is required.`
    : `Enter a whole number from ${rangeLabel}.`;

  React.useEffect(() => {
    if (!focusedRef.current) setDraft(externalDraft);
  }, [externalDraft]);

  React.useEffect(() => {
    inputRef.current?.setCustomValidity(invalid ? validationMessage : "");
  }, [invalid, validationMessage]);

  function update(next: number | null) {
    if (value === undefined) setUncontrolledValue(next);
    if (next === null) onClear?.();
    else onChange?.(next);
  }

  return (
    <div
      data-ui="dashboard-number-input"
      className="grid min-w-0 gap-1"
    >
      <Input
        ref={inputRef}
        type="text"
        inputMode="numeric"
        pattern="[0-9]*"
        name={name}
        required={required}
        value={draft}
        placeholder={placeholder}
        disabled={disabled}
        aria-invalid={invalid && (touched || draft.length > 0) ? true : undefined}
        aria-describedby={invalid && (touched || draft.length > 0) ? errorId : undefined}
        onFocus={() => {
          focusedRef.current = true;
        }}
        onChange={(event) => {
          const nextDraft = event.target.value;
          if (!/^\d*$/.test(nextDraft)) return;
          if (!acceptsDashboardNumberDraft(nextDraft, max)) {
            setRefusedAboveMax(true);
            return;
          }
          setRefusedAboveMax(false);
          setDraft(nextDraft);
          const nextState = parseDashboardNumberDraft(nextDraft, min, max, step);
          if (nextState.kind === "valid") {
            update(nextState.value);
          } else if (nextState.kind === "empty" && allowEmpty) {
            update(null);
          }
        }}
        onBlur={() => {
          focusedRef.current = false;
          setTouched(true);
          setRefusedAboveMax(false);
          const nextState = parseDashboardNumberDraft(draft, min, max, step);
          if (nextState.kind === "valid") {
            setDraft(String(nextState.value));
            update(nextState.value);
            return;
          }
          if (nextState.kind === "empty" && allowEmpty) {
            setDraft("");
            update(null);
            return;
          }
          const corrected = clampDashboardNumber(nextState.value ?? min, min, max, step);
          setDraft(String(corrected));
          setTouched(false);
          update(corrected);
        }}
        surface="page"
        className="min-w-0 px-3 text-left font-display text-[16px] font-bold tabular-nums"
        aria-label={label}
        data-ui="dashboard-number-input-value"
      />
      {invalid && (touched || draft.length > 0) ? (
        <p id={errorId} className="font-ui text-[11px] font-bold text-[var(--text-danger)]" role="alert">
          {validationMessage}
        </p>
      ) : refusedAboveMax ? (
        <p className="font-ui text-[11px] font-bold text-[var(--text-secondary)]" role="status">
          The most you can choose is {max.toLocaleString("en-IN")}.
        </p>
      ) : null}
    </div>
  );
}
