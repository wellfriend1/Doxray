import * as React from "react";
import { cva, type VariantProps } from "class-variance-authority";

import { CONTROL_FRAME } from "@/components/ui/control-geometry";
import { cn } from "@/lib/utils";

const textareaVariants = cva(
  "w-full bg-[var(--bg-page)] px-3 py-2 font-ui text-field leading-6 text-[var(--text-primary)] placeholder:text-[var(--text-placeholder)] transition-[border-color,box-shadow] duration-150 focus:border-[var(--border-brand)] focus:outline-none focus:ring-2 focus:ring-[var(--border-brand)]/20 focus:ring-offset-0 focus-visible:outline-none disabled:cursor-not-allowed disabled:text-[var(--text-disabled)] disabled:opacity-80",
  {
    variants: {
      size: {
        compact: "min-h-[56px]",
        md: "min-h-[76px]",
        lg: "min-h-[104px]",
        composer: "min-h-[44px] max-h-[200px]",
      },
      resize: {
        none: "resize-none",
        y: "resize-y",
        both: "resize",
      },
      /**
       * `field` is the shared control frame. `embedded` is for a composer
       * whose surrounding panel owns the frame and focus treatment.
       */
      frame: {
        field: CONTROL_FRAME,
        embedded: "rounded-none border-0 shadow-none focus:border-0 focus:ring-0 focus-visible:ring-0",
      },
      surface: {
        page: "bg-[var(--bg-page)]",
        elevated: "bg-[var(--bg-elevated)]",
        surface: "bg-[var(--bg-surface)]",
        transparent: "bg-transparent",
      },
    },
    defaultVariants: {
      size: "md",
      resize: "y",
      surface: "page",
      frame: "field",
    },
  }
);

export interface TextareaProps
  extends React.TextareaHTMLAttributes<HTMLTextAreaElement>,
    VariantProps<typeof textareaVariants> {}

export const Textarea = React.forwardRef<HTMLTextAreaElement, TextareaProps>(
  ({ className, size, resize, surface, frame, ...props }, ref) => (
    <textarea
      ref={ref}
      className={cn(textareaVariants({ size, resize, surface, frame }), className)}
      {...props}
    />
  )
);
Textarea.displayName = "Textarea";

export { textareaVariants };
