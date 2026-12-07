"use client";

import * as React from "react";
import * as ProgressPrimitive from "@radix-ui/react-progress";
import { cn } from "@/lib/utils";

/**
 * The bar behind every progress display. QF-5400: the value reaches the
 * progressbar itself (`aria-valuenow`, `aria-valuemin`, `aria-valuemax`); a
 * `null` value is indeterminate (no `aria-valuenow`, a pulse that stops under
 * reduced motion).
 */
export const Progress = React.forwardRef<
  React.ElementRef<typeof ProgressPrimitive.Root>,
  Omit<React.ComponentPropsWithoutRef<typeof ProgressPrimitive.Root>, "value" | "max"> & {
    value?: number | null;
  }
>(({ className, value = 0, ...props }, ref) => {
  const known = typeof value === "number" && Number.isFinite(value);
  const clamped = known ? Math.min(100, Math.max(0, value)) : null;
  return (
    <ProgressPrimitive.Root
      ref={ref}
      value={clamped}
      max={100}
      className={cn(
        "relative h-1 w-full overflow-hidden rounded-full bg-[var(--bg-hover)]",
        className
      )}
      {...props}
    >
      <ProgressPrimitive.Indicator
        className={cn(
          "h-full bg-[var(--button-primary-bg)] transition-[width] duration-300 ease-out motion-reduce:transition-none",
          clamped === null && "motion-safe:animate-pulse"
        )}
        style={{ width: `${clamped ?? 100}%` }}
      />
    </ProgressPrimitive.Root>
  );
});
Progress.displayName = "Progress";
