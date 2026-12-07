"use client";

import * as React from "react";
import { createPortal } from "react-dom";
import { Info } from "lucide-react";

import { floatingTriggerVisible } from "@/components/ui/floating-layer";
import { cn } from "@/lib/utils";
import { infoHintPosition } from "./info-hint-position";

type InfoHintProps = {
  label: string;
  title?: React.ReactNode;
  children: React.ReactNode;
  className?: string;
  contentClassName?: string;
  /**
   * `glyph` (default): the 20px information mark beside a label. `floating`
   * (QF-2812): a 44px round button of its own, such as the dashboard's
   * page help; round, so its shadow is a soft round one, never a hard offset.
   */
  appearance?: "glyph" | "floating";
};

const INFO_HINT_FLOATING_CLASS = "h-11 w-11 border-2 border-[var(--border-strong)] bg-[var(--bg-elevated)] text-[var(--text-primary)] shadow-[var(--shadow-md)]";

export function InfoHint({
  label,
  title,
  children,
  className,
  contentClassName,
  appearance = "glyph",
}: InfoHintProps) {
  const floating = appearance === "floating";
  const id = React.useId();
  const triggerRef = React.useRef<HTMLButtonElement | null>(null);
  const contentRef = React.useRef<HTMLDivElement | null>(null);
  const closeTimerRef = React.useRef<ReturnType<typeof setTimeout> | null>(null);
  const [open, setOpen] = React.useState(false);
  const [pinned, setPinned] = React.useState(false);
  const [style, setStyle] = React.useState<React.CSSProperties>();

  const cancelClose = React.useCallback(() => {
    if (closeTimerRef.current) {
      clearTimeout(closeTimerRef.current);
      closeTimerRef.current = null;
    }
  }, []);

  const openHint = React.useCallback(() => {
    cancelClose();
    setOpen(true);
  }, [cancelClose]);

  const scheduleClose = React.useCallback(() => {
    cancelClose();
    if (pinned) return;
    closeTimerRef.current = setTimeout(() => setOpen(false), 120);
  }, [cancelClose, pinned]);

  const position = React.useCallback(() => {
    const trigger = triggerRef.current;
    if (!trigger) return;
    const rect = trigger.getBoundingClientRect();
    const viewport = window.visualViewport;
    const viewportLeft = viewport?.offsetLeft ?? 0;
    const viewportTop = viewport?.offsetTop ?? 0;
    const viewportWidth = viewport?.width ?? window.innerWidth;
    const viewportHeight = viewport?.height ?? window.innerHeight;
    // QF-7171: help whose button scrolled off the screen closes, instead of hanging detached at the edge (the
    // placement keeps the open help wholly inside the viewport).
    if (!floatingTriggerVisible(rect, { left: viewportLeft, top: viewportTop, width: viewportWidth, height: viewportHeight })) {
      setPinned(false);
      setOpen(false);
      return;
    }
    const content = contentRef.current;
    const contentRect = content?.getBoundingClientRect();
    const contentHeight = content && contentRect
      ? Math.max(contentRect.height, content.scrollHeight + contentRect.height - content.clientHeight) : undefined;
    const next = infoHintPosition({ trigger: rect,
      viewport: { left: viewportLeft, top: viewportTop, width: viewportWidth, height: viewportHeight }, contentHeight });
    setStyle(previous => previous?.left === next.left && previous?.top === next.top && previous?.width === next.width && previous?.maxHeight === next.maxHeight
      ? previous : next);
  }, []);

  const attachContent = React.useCallback((content: HTMLDivElement | null) => {
    contentRef.current = content;
    if (content) position();
  }, [position]);
  const positioned = style !== undefined;
  React.useEffect(() => {
    if (!open || !positioned || !contentRef.current || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(position);
    observer.observe(contentRef.current);
    return () => observer.disconnect();
  }, [open, positioned, position]);

  React.useEffect(() => {
    if (!open) return;
    position();

    const closeOutside = (event: PointerEvent) => {
      const target = event.target as Node;
      if (
        !triggerRef.current?.contains(target) &&
        !contentRef.current?.contains(target)
      ) {
        setPinned(false);
        setOpen(false);
      }
    };
    const closeOnEscape = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      setPinned(false);
      setOpen(false);
      triggerRef.current?.focus();
    };
    const reposition = () => position();

    document.addEventListener("pointerdown", closeOutside);
    document.addEventListener("keydown", closeOnEscape);
    window.addEventListener("resize", reposition);
    window.addEventListener("scroll", reposition, true);
    window.visualViewport?.addEventListener("resize", reposition);
    window.visualViewport?.addEventListener("scroll", reposition);
    return () => {
      document.removeEventListener("pointerdown", closeOutside);
      document.removeEventListener("keydown", closeOnEscape);
      window.removeEventListener("resize", reposition);
      window.removeEventListener("scroll", reposition, true);
      window.visualViewport?.removeEventListener("resize", reposition);
      window.visualViewport?.removeEventListener("scroll", reposition);
    };
  }, [open, position]);

  React.useEffect(() => () => cancelClose(), [cancelClose]);

  return (
    <>
      <button
        ref={triggerRef}
        type="button"
        data-ui="info-hint-trigger"
        data-state={open ? "open" : "closed"}
        aria-label={label}
        aria-expanded={open}
        aria-controls={open ? id : undefined}
        onPointerEnter={(event) => {
          if (event.pointerType !== "touch") openHint();
        }}
        onPointerLeave={scheduleClose}
        onFocus={openHint}
        onBlur={scheduleClose}
        onClick={() => {
          const nextPinned = !pinned;
          setPinned(nextPinned);
          setOpen(nextPinned);
        }}
        data-appearance={appearance}
        style={floating ? undefined : {
          width: 20,
          height: 20,
          minWidth: 20,
          minHeight: 20,
          padding: 0,
          border: 0,
        }}
        className={cn(
          "inline-flex shrink-0 appearance-none items-center justify-center rounded-full bg-transparent text-[var(--text-secondary)] shadow-none transition-colors hover:text-[var(--text-brand)] data-[state=open]:text-[var(--text-brand)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--focus-ring)] focus-visible:ring-offset-2 focus-visible:ring-offset-[var(--bg-elevated)]",
          floating && INFO_HINT_FLOATING_CLASS,
          className,
        )}
      >
        {floating ? <Info size={20} strokeWidth={2.2} aria-hidden="true" /> : <Info size={16} strokeWidth={2.2} aria-hidden="true" />}
      </button>
      {open && style
        ? createPortal(
            <div
              ref={attachContent}
              id={id}
              role="dialog"
              aria-label={label}
              data-ui="info-hint-content"
              style={style}
              onPointerEnter={cancelClose}
              onPointerLeave={scheduleClose}
              onFocusCapture={cancelClose}
              onBlurCapture={scheduleClose}
              className={cn(
                "pointer-events-auto fixed z-[var(--z-overlay)] max-h-[min(20rem,calc(100dvh-1.5rem))] overflow-y-auto rounded-[var(--wf-control-radius)] border border-[var(--border-strong)] bg-[var(--bg-elevated)] p-2.5 text-left",
                contentClassName,
              )}
            >
              {title ? (
                <p className="font-display text-[12px] font-bold leading-4 text-[var(--text-primary)]">
                  {title}
                </p>
              ) : null}
              <div
                className={cn(
                  "text-[11px] font-semibold leading-[1.5] text-[var(--text-secondary)]",
                  title && "mt-2 border-t border-[var(--border-default)] pt-2",
                )}
              >
                {children}
              </div>
            </div>,
            document.fullscreenElement ?? document.body,
          )
        : null}
    </>
  );
}
