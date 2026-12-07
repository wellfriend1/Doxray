"use client";

import * as React from "react";
import * as TabsPrimitive from "@radix-ui/react-tabs";
import { cn } from "@/lib/utils";

export const Tabs = TabsPrimitive.Root;

export const TabsList = React.forwardRef<
  React.ElementRef<typeof TabsPrimitive.List>,
  React.ComponentPropsWithoutRef<typeof TabsPrimitive.List>
>(({ className, ...props }, ref) => (
  <TabsPrimitive.List
    ref={ref}
    className={cn("inline-flex items-center gap-1.5", className)}
    {...props}
  />
));
TabsList.displayName = "TabsList";

/**
 * `pill` (default) fills the current tab with the primary colour, for a few
 * panel switches on a page. `underline` is the dense workspace variant (an
 * editor ribbon, an inspector's sections): plain labels, the current tab in
 * brand text over a 2px brand underline, so a row of eight tabs stays quiet.
 * `rail` is an icon tab in a vertical side rail: the current tab takes the
 * sidebar's brand tint.
 */
const TRIGGER_VARIANTS = {
  pill: "wf-chip-safe min-h-10 rounded-lg px-4 py-2 text-button xl:min-h-9 text-[var(--text-secondary)] transition-colors hover:text-[var(--text-primary)] data-[state=active]:bg-[var(--button-primary-bg)] data-[state=active]:text-[var(--text-on-brand)]",
  underline:
    "relative inline-flex h-full items-center whitespace-nowrap px-2.5 font-ui text-[13px] max-xl:min-h-10 font-semibold text-[var(--text-secondary)] outline-none transition-colors hover:text-[var(--text-primary)] focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[var(--border-brand)] data-[state=active]:text-[var(--text-brand)] after:absolute after:inset-x-2 after:bottom-0 after:h-0.5 after:rounded-full after:bg-transparent data-[state=active]:after:bg-[var(--brand)] disabled:pointer-events-none disabled:text-[var(--text-disabled)]",
  rail: "inline-flex size-9 max-xl:size-10 items-center justify-center rounded-lg text-[var(--text-secondary)] outline-none transition-colors hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)] focus-visible:ring-2 focus-visible:ring-[var(--border-brand)] data-[state=active]:bg-[color-mix(in_srgb,var(--brand)_12%,transparent)] data-[state=active]:text-[var(--text-brand)]",
} as const;

export const TabsTrigger = React.forwardRef<
  React.ElementRef<typeof TabsPrimitive.Trigger>,
  React.ComponentPropsWithoutRef<typeof TabsPrimitive.Trigger> & { variant?: keyof typeof TRIGGER_VARIANTS }
>(({ className, variant = "pill", ...props }, ref) => (
  <TabsPrimitive.Trigger
    ref={ref}
    className={cn(TRIGGER_VARIANTS[variant], className)}
    {...props}
  />
));
TabsTrigger.displayName = "TabsTrigger";

export const TabsContent = TabsPrimitive.Content;
