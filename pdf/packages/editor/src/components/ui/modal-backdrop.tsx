"use client";

import * as React from "react";

import { cn } from "@/lib/utils";

// QF-5526: a plain scrim; the page behind stays sharp (no blur).
export const modalBackdropSurfaceClassName = "bg-black/45 dark:bg-black/60";

export function ModalBackdrop({
  className,
  ...props
}: React.HTMLAttributes<HTMLDivElement>) {
  return (
    <div
      data-ui="modal-backdrop"
      aria-hidden="true"
      className={cn(modalBackdropSurfaceClassName, className)}
      {...props}
    />
  );
}
