import { Skeleton } from "@/components/ui/skeleton";

/**
 * The PDF Studio frame's fixed geometry, shared by the loaded editor and its
 * skeleton so nothing moves when the editor arrives: a 44px command bar, a
 * 64px tool row of 56px tiles, a 44px rail of panel tabs with a 208px panel, a 288px
 * properties panel and a 32px status bar. The canvas gets every other pixel.
 */
export const STUDIO_LAYOUT = {
  // QF-2816/QF-3021: at least 44px; below lg the ribbon tabs wrap onto a second row (pdf-studio-ribbon.tsx).
  commandBar: "min-h-11",
  ribbon: "h-16",
  railTabs: "w-11",
  railPanel: "w-52",
  properties: "w-72",
  // QF-2818: tall enough for 40px controls below a desktop window.
  statusBar: "h-11 xl:h-8",
} as const;

/**
 * QF-3466: below a tablet (768 px) an open side panel lies over the page instead of taking width from it: the
 * rail's panel beside its tab column, the properties at the right, each at most the window less the rail's tabs.
 */
export const STUDIO_OVERLAY_PANEL = {
  rail: "max-md:absolute max-md:inset-y-0 max-md:left-11 max-md:z-30 max-md:w-[min(13rem,calc(100%-2.75rem))] max-md:shadow-[var(--shadow-lg)]",
  properties: "max-md:absolute max-md:inset-y-0 max-md:right-0 max-md:z-30 max-md:w-[min(20rem,calc(100%-2.75rem))] max-md:shadow-[var(--shadow-lg)]",
} as const;

/** The editor frame while the document page data or the engine loads. */
export function PdfStudioSkeleton({ label = "Opening the editor" }: { label?: string }) {
  return (
    <div data-ui="pdf-studio-skeleton" className="flex h-full min-h-0 flex-col bg-[var(--bg-elevated)]" aria-busy="true">
      <span className="sr-only" role="status">{label}</span>
      <div className={`flex ${STUDIO_LAYOUT.commandBar} shrink-0 items-center gap-3 border-b border-[var(--border-default)] px-2`}>
        <div className="flex flex-1 basis-0 items-center gap-3">
          <Skeleton className="size-8" />
          <Skeleton className="h-3.5 w-44" />
        </div>
        <div className="hidden gap-5 lg:flex">
          {Array.from({ length: 8 }, (_, index) => <Skeleton key={index} className="h-3 w-12" />)}
        </div>
        <div className="flex flex-1 basis-0 justify-end gap-2">
          <Skeleton className="size-8" />
          <Skeleton className="size-8" />
          <Skeleton className="h-8 w-20" />
        </div>
      </div>
      {/* The tool row spreads its tiles over the whole width, as the loaded ribbon does (QF-3021). */}
      <div className={`flex ${STUDIO_LAYOUT.ribbon} shrink-0 items-center justify-between gap-2 overflow-hidden border-b border-[var(--border-default)] px-3`}>
        {Array.from({ length: 14 }, (_, index) => <Skeleton key={index} className="h-12 w-14 shrink-0" />)}
      </div>
      <div className="flex min-h-0 flex-1">
        <div className={`${STUDIO_LAYOUT.railTabs} shrink-0 space-y-2 border-r border-[var(--border-default)] p-1.5`}>
          {Array.from({ length: 4 }, (_, index) => <Skeleton key={index} className="size-8" />)}
        </div>
        <div className={`${STUDIO_LAYOUT.railPanel} hidden shrink-0 space-y-4 border-r border-[var(--border-default)] p-4 md:block`}>
          {Array.from({ length: 3 }, (_, index) => <Skeleton key={index} className="mx-auto h-40 w-28" />)}
        </div>
        <div className="flex min-w-0 flex-1 justify-center bg-[var(--bg-subtle)] p-6">
          <Skeleton className="aspect-[17/22] h-full max-h-[1100px] rounded-none bg-[var(--bg-elevated)] shadow-[var(--shadow-pdf-preview)]" />
        </div>
        <div className={`${STUDIO_LAYOUT.properties} hidden shrink-0 space-y-3 border-l border-[var(--border-default)] p-4 lg:block`}>
          <Skeleton className="h-4 w-24" />
          {Array.from({ length: 6 }, (_, index) => <Skeleton key={index} className="h-7 w-full" />)}
        </div>
      </div>
      <div className={`flex ${STUDIO_LAYOUT.statusBar} shrink-0 items-center gap-3 border-t border-[var(--border-default)] px-3`}>
        <Skeleton className="h-3 w-24" />
        <Skeleton className="h-3 w-40" />
        <Skeleton className="ml-auto h-3 w-32" />
      </div>
    </div>
  );
}
