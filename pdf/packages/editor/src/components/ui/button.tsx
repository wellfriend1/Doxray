import * as React from "react";
import { cva, type VariantProps } from "class-variance-authority";
import { cn } from "@/lib/utils";

// Buttons never change size or position on press or state change: only colours
// transition. (A press scale plus an all-property transition made every
// clicked button shrink and spring back, and animated size changes.)
const buttonVariants = cva(
  // QF-2818: below a desktop window every button is at least 40px by 40px, even where a caller sets a denser
  // size (min-height and min-width win over height and width).
  "wf-button-safe inline-flex cursor-pointer items-center justify-center gap-2 rounded-[var(--wf-control-radius)] max-xl:min-h-10 max-xl:min-w-10 wf-button-text font-ui text-center transition-colors disabled:pointer-events-none disabled:cursor-not-allowed disabled:text-[var(--text-disabled)] disabled:opacity-70 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-brand)] focus-visible:ring-offset-1 focus-visible:ring-offset-[var(--bg-page)]",
  {
    variants: {
      variant: {
        primary:
          "bg-[var(--button-primary-bg)] text-[var(--button-primary-fg)] shadow-[var(--shadow-xs)] hover:bg-[var(--button-primary-hover)]",
        secondary:
          "bg-[var(--bg-elevated)] text-[var(--text-primary)] border border-[var(--border-default)] hover:bg-[var(--bg-hover)]",
        ghost:
          "bg-transparent text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]",
        danger:
          "bg-[var(--text-danger)] text-[var(--text-inverse)] shadow-[var(--shadow-xs)] hover:brightness-95",
        outline:
          "bg-transparent border border-[var(--border-brand)] text-[var(--text-brand)] hover:bg-[var(--brand-subtle)]",
        documentPrimary: "wf-doc-action wf-doc-action--primary",
        documentStamp: "wf-doc-action wf-doc-action--stamp",
        documentStampAction: "wf-doc-action wf-doc-action--stamp",
        documentDangerStampAction:
          "wf-doc-action wf-doc-action--stamp wf-doc-action--danger-stamp",
        documentTabAction: "wf-doc-action wf-doc-action--tab",
        documentIndexAction: "wf-doc-action wf-doc-action--index",
        documentTextAction: "wf-doc-action wf-doc-action--text",
        documentCompactAction: "wf-doc-action wf-doc-action--compact",
        documentDanger: "wf-doc-action wf-doc-action--danger",
      },
      size: {
        // QF-2814: 40px below a desktop window, where the page is often touched; 36px on desktop.
        sm: "h-10 px-3 wf-button-text-sm xl:h-9",
        md: "h-10 px-4",
        lg: "h-12 px-5 wf-button-text-lg",
        /** A button in a row of fields (Apply, Add): the 44px default control height. */
        field: "h-11 px-4",
        icon: "h-10 w-10 p-0 xl:h-9 xl:w-9",
        /** QF-4320: a toolbar or inline row action (file stack, page picks, copy): 32px on desktop, 40px below xl (min-h-10). */
        toolbar: "h-8 px-2.5 wf-button-text-sm",
        toolbarIcon: "h-8 w-8 p-0",
      },
    },
    defaultVariants: { variant: "primary", size: "md" },
  }
);

export interface ButtonProps
  extends React.ButtonHTMLAttributes<HTMLButtonElement>,
    VariantProps<typeof buttonVariants> {}

export const Button = React.forwardRef<HTMLButtonElement, ButtonProps>(
  ({ className, variant, size, ...props }, ref) => (
    <button
      ref={ref}
      className={cn(buttonVariants({ variant, size }), className)}
      data-size={size ?? "md"}
      {...props}
    />
  )
);
Button.displayName = "Button";

export { buttonVariants };
