import * as React from "react";

import { controlGeometry, type ControlDensity } from "@/components/ui/control-geometry";
import { cn } from "@/lib/utils";

export const Input = React.forwardRef<
  HTMLInputElement,
  React.InputHTMLAttributes<HTMLInputElement> & {
    surface?: "page" | "elevated" | "surface";
    /** `default` 44px for forms; `compact` 36px inside a toolbar or record row; `toolbar` 28px inside an editor command or status bar. */
    density?: ControlDensity;
  }
>(({ className, type, surface = "page", density = "default", ...props }, ref) => {
  const visuallyHidden = className?.split(/\s+/).includes("sr-only") ?? false;

  return (
    <input
      type={type}
      ref={ref}
      className={cn(
        visuallyHidden
          ? "sr-only"
          : cn(
              controlGeometry(density),
              density === "toolbar" ? "w-full px-2 font-ui text-[12px]" : "w-full px-3.5 text-field",
              "text-[var(--text-primary)] placeholder:text-[var(--text-placeholder)] transition-[border-color,box-shadow] duration-150 focus:border-[var(--border-brand)] focus:outline-none focus:ring-2 focus:ring-[var(--border-brand)]/25 focus:ring-offset-0 focus-visible:outline-none disabled:cursor-not-allowed disabled:text-[var(--text-disabled)] disabled:opacity-80",
            ),
        !visuallyHidden && surface === "page" && "bg-[var(--bg-page)]",
        !visuallyHidden && surface === "elevated" && "bg-[var(--bg-elevated)]",
        !visuallyHidden && surface === "surface" && "bg-[var(--bg-surface)]",
        className,
      )}
      {...props}
    />
  );
});
Input.displayName = "Input";
