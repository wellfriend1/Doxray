import * as React from "react";
import { Search, X } from "lucide-react";

import { controlGeometry, type ControlDensity } from "@/components/ui/control-geometry";
import { cn } from "@/lib/utils";

type SearchFieldProps = Omit<React.InputHTMLAttributes<HTMLInputElement>, "size"> & {
  label: string;
  hideLabel?: boolean;
  /** `default` 44px for forms and list toolbars; `compact` 36px inside a toolbar or row. */
  density?: ControlDensity;
  labelClassName?: string;
  containerClassName?: string;
  shellClassName?: string;
  shellDataUi?: string;
  inputClassName?: string;
  iconClassName?: string;
  clearable?: boolean;
  clearLabel?: string;
  onClear?: () => void;
  endAdornment?: React.ReactNode;
};

export const SearchField = React.forwardRef<HTMLInputElement, SearchFieldProps>(
  (
    {
      label,
      hideLabel = false,
      density = "default",
      labelClassName,
      containerClassName,
      shellClassName,
      shellDataUi,
      inputClassName,
      iconClassName,
      clearable = false,
      clearLabel = "Clear search",
      onClear,
      endAdornment,
      className,
      id,
      type = "search",
      value,
      defaultValue,
      "aria-label": ariaLabel,
      ...props
    },
    ref
  ) => {
    const hasValue =
      typeof value === "string"
        ? value.length > 0
        : typeof defaultValue === "string"
          ? defaultValue.length > 0
          : false;

    return (
      <div className={cn("block min-w-0", containerClassName)}>
        <label
          htmlFor={id}
          className={cn(
            "wf-label-safe wf-field-label mb-1.5 block",
            labelClassName,
            hideLabel && "sr-only"
          )}
        >
          {label}
        </label>
        <div
          data-search-shell="true"
          data-ui={shellDataUi}
          className={cn(
            controlGeometry(density),
            "flex min-w-0 items-center gap-2 bg-[var(--bg-elevated)] px-3 transition-[border-color,box-shadow] focus-within:border-[var(--border-brand)] focus-within:ring-2 focus-within:ring-[var(--border-brand)]/25",
            shellClassName
          )}
        >
          <Search size={17} className={cn("shrink-0 text-[var(--text-tertiary)]", iconClassName)} aria-hidden="true" />
          <input
            autoCorrect="off"
            autoCapitalize="none"
            spellCheck={false}
            enterKeyHint="search"
            {...props}
            ref={ref}
            id={id}
            type={type}
            value={value}
            defaultValue={defaultValue}
            aria-label={ariaLabel ?? (id ? undefined : label)}
            data-search-input="true"
            className={cn(
              "min-h-0 min-w-0 flex-1 border-0 bg-transparent p-0 text-field text-[var(--text-primary)] outline-none ring-0 placeholder:text-[var(--text-placeholder)] focus:border-0 focus:outline-none focus:ring-0 focus-visible:outline-none focus-visible:ring-0 focus-visible:ring-offset-0 [&::-webkit-search-cancel-button]:appearance-none [&::-webkit-search-decoration]:appearance-none",
              className,
              inputClassName
            )}
          />
          {clearable && onClear && hasValue ? (
            <button
              type="button"
              aria-label={clearLabel}
              onClick={onClear}
              className={cn(
                "-mr-2 flex shrink-0 items-center justify-center rounded-full text-[var(--text-tertiary)] transition-colors hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-brand)]/40",
                density === "toolbar" ? "size-5" : density === "compact" ? "size-7" : "size-9",
              )}
            >
              <X size={17} aria-hidden="true" />
            </button>
          ) : null}
          {endAdornment}
        </div>
      </div>
    );
  }
);
SearchField.displayName = "SearchField";
