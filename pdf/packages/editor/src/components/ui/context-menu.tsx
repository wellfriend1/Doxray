"use client";

import * as React from "react";
import * as DropdownPrimitive from "@radix-ui/react-dropdown-menu";

import { cn } from "@/lib/utils";

/** Where a context menu opens: the pointer (or a keyboard anchor) in viewport pixels. */
export type ContextMenuPoint = { x: number; y: number };

/**
 * A right-click (or Shift+F10 / Menu key) menu at a point, built on the same
 * Radix menu as `Dropdown`: roving focus, typeahead, Escape and outside-click
 * close, a portal that escapes clipped panels, and viewport collision
 * handling. The caller owns `point` (null when closed); the menu anchors to a
 * zero-size fixed element there.
 */
export function ContextMenu({
  point,
  onClose,
  label,
  children,
}: {
  point: ContextMenuPoint | null;
  onClose: () => void;
  /** The menu's accessible name (what it acts on). */
  label: string;
  children: React.ReactNode;
}) {
  return (
    <DropdownPrimitive.Root open={Boolean(point)} onOpenChange={(open) => (open ? undefined : onClose())} modal>
      <DropdownPrimitive.Trigger asChild>
        <span
          aria-hidden="true"
          tabIndex={-1}
          className="pointer-events-none fixed size-0"
          style={{ left: point?.x ?? 0, top: point?.y ?? 0 }}
        />
      </DropdownPrimitive.Trigger>
      <DropdownPrimitive.Portal>
        <DropdownPrimitive.Content
          aria-label={label}
          align="start"
          side="bottom"
          sideOffset={2}
          collisionPadding={8}
          onCloseAutoFocus={(event) => event.preventDefault()}
          className="z-50 min-w-[220px] max-w-[calc(100vw-1rem)] overflow-hidden rounded-lg border border-[var(--border-default)] bg-[var(--bg-elevated)] p-1 shadow-[var(--shadow-lg)]"
        >
          {children}
        </DropdownPrimitive.Content>
      </DropdownPrimitive.Portal>
    </DropdownPrimitive.Root>
  );
}

/** One command: an optional 16px icon, the label and its keyboard shortcut. */
export const ContextMenuItem = React.forwardRef<
  React.ElementRef<typeof DropdownPrimitive.Item>,
  React.ComponentPropsWithoutRef<typeof DropdownPrimitive.Item> & { icon?: React.ReactNode; shortcut?: string; tone?: "default" | "danger" }
>(({ className, icon, shortcut, tone = "default", children, ...props }, ref) => (
  <DropdownPrimitive.Item
    ref={ref}
    className={cn(
      "flex h-8 min-w-0 cursor-pointer select-none items-center gap-2.5 rounded-md px-2 font-ui text-[13px] outline-none data-[disabled]:cursor-default data-[disabled]:text-[var(--text-disabled)] data-[highlighted]:bg-[var(--bg-hover)]",
      tone === "danger" ? "text-[var(--text-danger)]" : "text-[var(--text-primary)]",
      className,
    )}
    {...props}
  >
    <span aria-hidden="true" className="flex size-4 shrink-0 items-center justify-center text-[var(--text-secondary)] [&_svg]:size-4">
      {icon}
    </span>
    <span className="min-w-0 flex-1 truncate">{children}</span>
    {shortcut ? <span className="shrink-0 pl-4 font-ui text-[11px] text-[var(--text-tertiary)]">{shortcut}</span> : null}
  </DropdownPrimitive.Item>
));
ContextMenuItem.displayName = "ContextMenuItem";

export function ContextMenuSeparator() {
  return <DropdownPrimitive.Separator className="my-1 h-px bg-[var(--border-default)]" />;
}

/** A non-interactive heading naming what the next items act on. */
export function ContextMenuLabel({ children }: { children: React.ReactNode }) {
  return <DropdownPrimitive.Label className="truncate px-2 pb-1 pt-1.5 font-ui text-[11px] font-semibold text-[var(--text-tertiary)]">{children}</DropdownPrimitive.Label>;
}
