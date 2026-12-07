"use client";

import * as React from "react";

import { Checkbox } from "@/components/ui/checkbox";
import { InfoHint } from "@/components/ui/info-hint";
import { cn } from "@/lib/utils";

type ConsentFieldProps = {
  id: string;
  checked: boolean;
  onCheckedChange: (checked: boolean) => void;
  children: React.ReactNode;
  name?: string;
  required?: boolean;
  disabled?: boolean;
  error?: string;
  detailsLabel?: string;
  detailsTitle?: React.ReactNode;
  details?: React.ReactNode;
  className?: string;
};

export function ConsentField({
  id,
  checked,
  onCheckedChange,
  children,
  name,
  required,
  disabled,
  error,
  detailsLabel = "Agreement details",
  detailsTitle,
  details,
  className,
}: ConsentFieldProps) {
  const describedBy = error ? `${id}-error` : undefined;

  return (
    <div className="font-ui">
      <div
        data-ui="consent-field"
        className={cn(
          "flex min-h-11 min-w-0 items-start gap-2.5 rounded-[var(--wf-control-radius)] border bg-[var(--bg-elevated)] px-3 py-2.5",
          error
            ? "border-[var(--status-danger-border)]"
            : "border-[var(--border-strong)]",
          disabled && "opacity-60",
          className,
        )}
      >
        <Checkbox
          id={id}
          name={name}
          required={required}
          disabled={disabled}
          checked={checked}
          onCheckedChange={(value) => onCheckedChange(value === true)}
          aria-invalid={error ? "true" : undefined}
          aria-describedby={describedBy}
          className="-ml-2 -mt-2"
        />
        <label
          htmlFor={id}
          className="min-w-0 flex-1 cursor-pointer pt-0.5 text-[13px] font-semibold leading-[1.55] text-[var(--text-primary)]"
        >
          {children}
        </label>
        {details ? (
          <InfoHint label={detailsLabel} title={detailsTitle}>
            {details}
          </InfoHint>
        ) : null}
      </div>
      {error ? (
        <p
          id={`${id}-error`}
          className="mt-2 text-[12px] font-bold text-[var(--text-danger)]"
        >
          {error}
        </p>
      ) : null}
    </div>
  );
}
