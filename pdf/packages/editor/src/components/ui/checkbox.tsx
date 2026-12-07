"use client";

import * as React from "react";
import * as CheckboxPrimitive from "@radix-ui/react-checkbox";
import { Check } from "lucide-react";
import { cn } from "@/lib/utils";

export const Checkbox = React.forwardRef<
  React.ElementRef<typeof CheckboxPrimitive.Root>,
  React.ComponentPropsWithoutRef<typeof CheckboxPrimitive.Root>
>(({ className, ...props }, ref) => (
  <CheckboxPrimitive.Root
    ref={ref}
    className={cn(
      "relative flex h-9 min-h-9 w-9 min-w-9 shrink-0 [@media(pointer:coarse)]:h-10 [@media(pointer:coarse)]:min-h-10 [@media(pointer:coarse)]:w-10 [@media(pointer:coarse)]:min-w-10 items-center justify-center rounded-[var(--wf-control-radius)] border-0 bg-transparent transition-colors after:absolute after:h-4 after:w-4 after:rounded after:border after:border-[var(--border-strong)] after:bg-[var(--bg-elevated)] after:content-[''] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--brand)] disabled:opacity-50 data-[state=checked]:after:border-[var(--brand)] data-[state=checked]:after:bg-[var(--button-primary-bg)] data-[state=checked]:text-[var(--text-on-brand)]",
      className
    )}
    {...props}
  >
    <CheckboxPrimitive.Indicator className="relative z-10 flex h-4 w-4 items-center justify-center">
      <Check size={12} strokeWidth={3} />
    </CheckboxPrimitive.Indicator>
  </CheckboxPrimitive.Root>
));
Checkbox.displayName = "Checkbox";
