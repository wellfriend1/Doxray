"use client";

import { dropDestination, edgeScrollDelta } from "@/components/document-editor/pdf-studio/pdf-studio-page-menu";
import * as React from "react";
import { Bookmark, FileSignature, Files, Highlighter, ImageIcon, Layers, MessageSquareText, PenLine, Shapes, Stamp, StickyNote, Strikethrough, Type, Underline } from "lucide-react";

import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { Skeleton } from "@/components/ui/skeleton";
import { Button } from "@/components/ui/button";
import { studioRequest as browserRequest } from "@/components/document-editor/pdf-studio/host";
import { nativePdfClientKey } from "@/components/document-editor/native-pdf-editor-contracts";
import type { PdfEngineClient } from "@/components/document-editor/pdf-studio/pdf-engine-client";
import { contentObjectLabel, paragraphLogical } from "@/components/document-editor/pdf-studio/pdf-studio-overlay";
import { PdfStudioThumbnail, type ThumbnailDrop } from "@/components/document-editor/pdf-studio/pdf-studio-page";
import { STUDIO_LAYOUT, STUDIO_OVERLAY_PANEL } from "@/components/document-editor/pdf-studio/pdf-studio-skeleton";
import type { StudioSelection } from "@/components/document-editor/pdf-studio/pdf-studio-geometry";
import type { EditorOperation, PageObjects, PageTextLayout } from "@/components/document-editor/pdf-studio/pdf-studio-types";
import { cn } from "@/lib/utils";

export type RailTab = "pages" | "bookmarks" | "comments" | "layers" | "signatures";

type Outline = { title: string; depth: number; page: number | null; url: string | null };
type ExistingComment = { kind: string; page: number; contents: string };
type Inspection =
  | { state: "idle" | "loading" }
  | { state: "ready"; outline: Outline[]; outlineTruncated: boolean; comments: ExistingComment[]; otherComments: number }
  | { state: "failed"; message: string }
  | { state: "windowed" };

/**
 * The opened version's outline and Wellfriend-owned annotations, read once
 * from the server's PDF inspection (`POST …/pdf-session`, the same read the
 * save uses) when the Bookmarks or Comments panel is first opened. The
 * engine's WebAssembly session has no outline reader, and a large
 * (windowed) document is never inspected whole, so it says so.
 */
function useInspection(documentId: string, versionId: string, windowed: boolean, wanted: boolean) {
  const [inspection, setInspection] = React.useState<Inspection>({ state: "idle" });
  const [requested, setRequested] = React.useState(false);
  if (wanted && !requested && !windowed) {
    setRequested(true);
    setInspection({ state: "loading" });
  }
  React.useEffect(() => {
    if (!requested || windowed) return;
    let cancelled = false;
    void (async () => {
      try {
        const response = await browserRequest(`/api/document-platform/editor/documents/${encodeURIComponent(documentId)}/pdf-session`, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ sourceVersionId: versionId, idempotencyKey: nativePdfClientKey("pdf_outline") }),
        });
        const body = (await response.json().catch(() => ({}))) as {
          inspection?: {
            editableBookmarks?: { title: string; depth: number; target: { kind: string; pageNumber?: number; url?: string } }[];
            editableBookmarksTruncated?: boolean;
            editableAnnotations?: { selector: { pageNumber: number }; spec: { kind: string; contents: string } }[];
            unsupportedAnnotations?: number;
          };
          message?: string;
        };
        if (cancelled) return;
        if (!response.ok || !body.inspection) throw new Error(body.message ?? "The document could not be read. Try again in a moment.");
        const found = body.inspection;
        setInspection({
          state: "ready",
          outline: (found.editableBookmarks ?? []).map((item) => ({ title: item.title, depth: item.depth, page: item.target.kind === "INTERNAL_PAGE" ? item.target.pageNumber ?? null : null, url: item.target.kind === "EXTERNAL_URL" ? item.target.url ?? null : null })),
          outlineTruncated: Boolean(found.editableBookmarksTruncated),
          comments: (found.editableAnnotations ?? []).map((item) => ({ kind: item.spec.kind.toLowerCase(), page: item.selector.pageNumber, contents: item.spec.contents })),
          otherComments: Number(found.unsupportedAnnotations ?? 0),
        });
      } catch (error) {
        if (!cancelled) setInspection({ state: "failed", message: (error as Error).message });
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [requested, windowed, documentId, versionId]);
  return windowed ? ({ state: "windowed" } as Inspection) : inspection;
}

const COMMENT_ICONS: Record<string, React.ComponentType<{ className?: string }>> = {
  highlight: Highlighter,
  underline: Underline,
  strikeout: Strikethrough,
  note: StickyNote,
  text: StickyNote,
  ink: PenLine,
  stamp: Stamp,
};
const COMMENT_NAMES: Record<string, string> = { highlight: "Highlight", underline: "Underline", strikeout: "Strike-out", note: "Note", text: "Note", ink: "Drawing", stamp: "Stamp", rectangle: "Rectangle", arrow: "Arrow" };

function PanelHeading({ children, count }: { children: React.ReactNode; count?: number }) {
  return (
    <div className="flex h-9 shrink-0 items-center justify-between border-b border-[var(--border-subtle)] px-3">
      <h2 className="font-ui text-[12px] font-semibold text-[var(--text-primary)]">{children}</h2>
      {count !== undefined ? <span className="font-ui text-[11px] tabular-nums text-[var(--text-tertiary)]">{count}</span> : null}
    </div>
  );
}

function Empty({ children }: { children: React.ReactNode }) {
  return <p className="px-3 py-4 font-ui text-[12px] leading-5 text-[var(--text-secondary)]">{children}</p>;
}

function RowButton({ onClick, active, children, depth = 0, label }: { onClick: () => void; active?: boolean; children: React.ReactNode; depth?: number; label?: string }) {
  return (
    <button
      type="button"
      onClick={onClick}
      aria-label={label}
      aria-current={active ? "true" : undefined}
      className={cn(
        "flex w-full min-w-0 items-start gap-2 rounded-md px-2 py-1.5 text-left font-ui text-[12px] leading-[18px] text-[var(--text-primary)] outline-none hover:bg-[var(--bg-hover)] focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[var(--border-brand)]",
        active && "bg-[color-mix(in_srgb,var(--brand)_12%,transparent)] text-[var(--text-brand)]",
      )}
      style={depth ? { paddingInlineStart: 8 + Math.min(depth, 6) * 12 } : undefined}
    >
      {children}
    </button>
  );
}

/**
 * The left rail: Pages (thumbnails, drag to reorder, context menu),
 * Bookmarks (the document outline), Comments (this session's and the
 * document's) and Layers (the current page's text blocks, images and
 * shapes). Clicking the open tab collapses the panel.
 */
export function PdfStudioRail({
  tab,
  open,
  onTab,
  onToggle,
  engine,
  ready,
  documentId,
  versionId,
  windowed,
  sizes,
  revisionOf,
  currentPage,
  onGoTo,
  onMovePage,
  onPageContextMenu,
  operations,
  layout,
  objects,
  selection,
  onSelectLayer,
  signaturesPanel = null,
  onEditBookmarks,
}: {
  tab: RailTab;
  open: boolean;
  onTab: (tab: RailTab) => void;
  onToggle: () => void;
  engine: PdfEngineClient | null;
  ready: boolean;
  documentId: string;
  versionId: string;
  windowed: boolean;
  sizes: [number, number][];
  revisionOf: (page: number) => number;
  currentPage: number;
  onGoTo: (page: number) => void;
  onMovePage: (page: number, to: number) => void;
  onPageContextMenu: (page: number, point: { x: number; y: number }) => void;
  /** The edits applied in this session (for the Comments list). */
  operations: EditorOperation[];
  /** The current page's text layout and objects (for Layers). */
  layout: PageTextLayout | null;
  objects: PageObjects | null;
  selection: StudioSelection | null;
  onSelectLayer: (selection: StudioSelection) => void;
  /** QF-9126: the Signatures panel (signer, time, reason, location and status of each signature). */
  signaturesPanel?: React.ReactNode;
  /** QF-9330: opens the document-structure editor on its bookmarks (add, rename, move, delete). */
  onEditBookmarks?: () => void;
}) {
  const [dragging, setDragging] = React.useState<number | null>(null);
  const [drop, setDrop] = React.useState<{ page: number; position: "before" | "after" } | null>(null);
  const inspection = useInspection(documentId, versionId, windowed, open && (tab === "bookmarks" || tab === "comments"));

  function finishDrop(target: number) {
    if (dragging === null || !drop) return;
    const from = dragging;
    // The place the page takes once it is out of the list (QF-9401).
    const to = dropDestination(from, target, drop.position, sizes.length);
    setDragging(null);
    setDrop(null);
    if (to !== from) onMovePage(from, to);
  }

  const sessionComments = operations.flatMap((operation) =>
    operation.op === "addAnnotation" ? [{ kind: operation.kind, page: operation.page, contents: operation.contents ?? operation.label ?? "", author: operation.author ?? null }] : [],
  );

  const tabs: { id: RailTab; label: string; icon: React.ComponentType<{ className?: string }> }[] = [
    { id: "pages", label: "Pages", icon: Files },
    { id: "bookmarks", label: "Bookmarks", icon: Bookmark },
    { id: "comments", label: "Comments", icon: MessageSquareText },
    { id: "layers", label: "Layers", icon: Layers },
    ...(signaturesPanel ? [{ id: "signatures" as const, label: "Signatures", icon: FileSignature }] : []),
  ];

  return (
    <Tabs value={tab} onValueChange={(value) => onTab(value as RailTab)} orientation="vertical" className="flex min-h-0 shrink-0">
      <TabsList aria-label="Side panels" className={cn("flex h-full shrink-0 flex-col items-center justify-start gap-1 border-r border-[var(--border-default)] bg-[var(--bg-elevated)] py-1.5", STUDIO_LAYOUT.railTabs)}>
        {tabs.map(({ id, label, icon: Icon }) => (
          <Tooltip key={id}>
            <TooltipTrigger asChild>
              <TabsTrigger
                value={id}
                variant="rail"
                aria-label={label}
                // Radix selects a tab on mouse down, so the toggle decides
                // there, before the tab changes: the open tab collapses the
                // panel, any tab opens a collapsed one.
                onMouseDown={(event) => {
                  if (event.button !== 0) return;
                  if ((tab === id && open) || !open) onToggle();
                }}
                onKeyDown={(event) => {
                  if ((event.key === "Enter" || event.key === " ") && tab === id) {
                    event.preventDefault();
                    onToggle();
                  }
                }}
                className={cn(!open && "data-[state=active]:bg-transparent data-[state=active]:text-[var(--text-secondary)]")}
              >
                <Icon className="size-[18px]" />
              </TabsTrigger>
            </TooltipTrigger>
            <TooltipContent side="right">{label}</TooltipContent>
          </Tooltip>
        ))}
      </TabsList>
      {open ? (
        <div className={cn("flex min-h-0 shrink-0 flex-col border-r border-[var(--border-default)] bg-[var(--bg-elevated)]", STUDIO_LAYOUT.railPanel, STUDIO_OVERLAY_PANEL.rail)} data-ui="pdf-studio-rail-panel">
          <TabsContent value="pages" className="flex min-h-0 flex-1 flex-col outline-none">
            <PanelHeading count={ready ? sizes.length : undefined}>Pages</PanelHeading>
            <nav
              aria-label="Page thumbnails"
              className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-2 py-1.5"
              onDragLeave={(event) => {
                if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setDrop(null);
              }}
              onDragOver={(event) => {
                if (dragging === null) return;
                // QF-9401: a long document scrolls under the dragged page near the rail's top and bottom edge.
                const rect = event.currentTarget.getBoundingClientRect();
                const step = edgeScrollDelta(event.clientY, rect.top, rect.bottom);
                if (step) event.currentTarget.scrollTop += step;
              }}
              onDrop={(event) => {
                // Dropped below the last thumbnail: the page goes to the end.
                if (dragging === null || event.defaultPrevented) return;
                event.preventDefault();
                const from = dragging;
                setDragging(null);
                setDrop(null);
                if (from !== sizes.length) onMovePage(from, sizes.length);
              }}
            >
              {engine && ready
                ? sizes.map((size, index) => (
                    <PdfStudioThumbnail
                      key={index}
                      engine={engine}
                      page={index + 1}
                      size={size}
                      revision={revisionOf(index + 1)}
                      active={currentPage === index + 1}
                      onSelect={onGoTo}
                      drop={drop && drop.page === index + 1 && dragging !== index + 1 ? drop.position : (null as ThumbnailDrop)}
                      onDragStart={(page, event) => {
                        event.dataTransfer.effectAllowed = "move";
                        event.dataTransfer.setData("application/x-wellfriend-page", String(page));
                        setDragging(page);
                      }}
                      onDragOver={(page, position, event) => {
                        if (dragging === null) return;
                        event.preventDefault();
                        event.dataTransfer.dropEffect = "move";
                        if (drop?.page !== page || drop.position !== position) setDrop({ page, position });
                      }}
                      onDrop={(page, event) => {
                        event.preventDefault();
                        finishDrop(page);
                      }}
                      onDragEnd={() => {
                        setDragging(null);
                        setDrop(null);
                      }}
                      onContextMenu={(page, event) => onPageContextMenu(page, { x: event.clientX, y: event.clientY })}
                    />
                  ))
                : Array.from({ length: 3 }, (_, index) => <Skeleton key={index} className="mx-auto my-2 h-40 w-[120px]" />)}
            </nav>
            <p className="shrink-0 border-t border-[var(--border-subtle)] px-3 py-1.5 font-ui text-[11px] text-[var(--text-tertiary)]">Drag to reorder; right-click for more</p>
          </TabsContent>

          <TabsContent value="bookmarks" className="flex min-h-0 flex-1 flex-col outline-none">
            <PanelHeading count={inspection.state === "ready" ? inspection.outline.length : undefined}>Bookmarks</PanelHeading>
            <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain p-1.5">
              {onEditBookmarks ? <Button type="button" variant="outline" size="toolbar" onClick={onEditBookmarks} className="mb-1.5 w-full justify-start text-[var(--text-brand)]" data-ui="rail-edit-bookmarks">Edit bookmarks</Button> : null}
              {inspection.state === "windowed" ? <Empty>This large document opens page by page, so its outline is not read here. Open it on the document page to see its bookmarks.</Empty> : null}
              {inspection.state === "loading" || inspection.state === "idle" ? Array.from({ length: 5 }, (_, index) => <Skeleton key={index} className="my-2 h-4 w-full" />) : null}
              {inspection.state === "failed" ? <Empty>The outline could not be read: {inspection.message}</Empty> : null}
              {inspection.state === "ready" && !inspection.outline.length ? <Empty>This PDF has no bookmarks. Choose Edit bookmarks above to add them.</Empty> : null}
              {inspection.state === "ready"
                ? inspection.outline.map((item, index) => (
                    <RowButton key={index} depth={item.depth} onClick={() => (item.page ? onGoTo(item.page) : undefined)} label={item.page ? `${item.title}, page ${item.page}` : item.title}>
                      <Bookmark className="mt-0.5 size-3.5 shrink-0 text-[var(--text-tertiary)]" aria-hidden="true" />
                      <span className="min-w-0 flex-1 break-words">{item.title}</span>
                      <span className="shrink-0 tabular-nums text-[var(--text-tertiary)]">{item.page ?? (item.url ? "web" : "")}</span>
                    </RowButton>
                  ))
                : null}
              {inspection.state === "ready" && inspection.outlineTruncated ? <Empty>The outline is longer than the list shows.</Empty> : null}
            </div>
          </TabsContent>

          <TabsContent value="comments" className="flex min-h-0 flex-1 flex-col outline-none">
            <PanelHeading count={sessionComments.length + (inspection.state === "ready" ? inspection.comments.length : 0)}>Comments</PanelHeading>
            <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain p-1.5">
              {sessionComments.length ? <p className="px-2 pb-1 pt-1 font-ui text-[11px] font-semibold text-[var(--text-tertiary)]">Added in this session</p> : null}
              {sessionComments.map((comment, index) => {
                const Icon = COMMENT_ICONS[comment.kind] ?? StickyNote;
                return (
                  <RowButton key={`s${index}`} onClick={() => onGoTo(comment.page)} label={`${COMMENT_NAMES[comment.kind] ?? comment.kind} on page ${comment.page}`}>
                    <Icon className="mt-0.5 size-3.5 shrink-0 text-[var(--text-brand)]" aria-hidden="true" />
                    <span className="min-w-0 flex-1">
                      <span className="block font-semibold">{COMMENT_NAMES[comment.kind] ?? comment.kind}</span>
                      {comment.contents ? <span className="line-clamp-2 block text-[var(--text-secondary)]">{comment.contents}</span> : null}
                      {comment.author ? <span className="block text-[11px] text-[var(--text-tertiary)]">{comment.author} · unsaved</span> : <span className="block text-[11px] text-[var(--text-tertiary)]">Unsaved</span>}
                    </span>
                    <span className="shrink-0 tabular-nums text-[var(--text-tertiary)]">p{comment.page}</span>
                  </RowButton>
                );
              })}
              {inspection.state === "ready" && inspection.comments.length ? <p className="px-2 pb-1 pt-2 font-ui text-[11px] font-semibold text-[var(--text-tertiary)]">In this version</p> : null}
              {inspection.state === "ready"
                ? inspection.comments.map((comment, index) => {
                    const Icon = COMMENT_ICONS[comment.kind] ?? StickyNote;
                    return (
                      <RowButton key={`d${index}`} onClick={() => onGoTo(comment.page)} label={`${COMMENT_NAMES[comment.kind] ?? comment.kind} on page ${comment.page}`}>
                        <Icon className="mt-0.5 size-3.5 shrink-0 text-[var(--text-tertiary)]" aria-hidden="true" />
                        <span className="min-w-0 flex-1">
                          <span className="block font-semibold">{COMMENT_NAMES[comment.kind] ?? comment.kind}</span>
                          {comment.contents ? <span className="line-clamp-2 block text-[var(--text-secondary)]">{comment.contents}</span> : null}
                        </span>
                        <span className="shrink-0 tabular-nums text-[var(--text-tertiary)]">p{comment.page}</span>
                      </RowButton>
                    );
                  })
                : null}
              {inspection.state === "loading" ? Array.from({ length: 3 }, (_, index) => <Skeleton key={index} className="my-2 h-8 w-full" />) : null}
              {inspection.state === "windowed" && !sessionComments.length ? <Empty>Comments you add appear here. This large document opens page by page, so the comments already in it are listed on the document&apos;s Annotations page.</Empty> : null}
              {inspection.state === "ready" && !inspection.comments.length && !sessionComments.length ? <Empty>No comments yet. Use the Comment tab to highlight, underline, strike out, add notes, draw or stamp.</Empty> : null}
              {inspection.state === "ready" && inspection.otherComments > 0 ? (
                <Empty>{inspection.otherComments} annotation{inspection.otherComments === 1 ? "" : "s"} from other applications {inspection.otherComments === 1 ? "is" : "are"} shown on the page but not listed.</Empty>
              ) : null}
              {inspection.state === "failed" ? <Empty>The document&apos;s comments could not be read: {inspection.message}</Empty> : null}
            </div>
          </TabsContent>

          <TabsContent value="layers" className="flex min-h-0 flex-1 flex-col outline-none">
            <PanelHeading>Layers · page {currentPage}</PanelHeading>
            <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain p-1.5">
              <LayerList page={currentPage} layout={layout} objects={objects} selection={selection} onSelect={onSelectLayer} />
            </div>
          </TabsContent>

          {signaturesPanel ? (
            <TabsContent value="signatures" className="flex min-h-0 flex-1 flex-col outline-none">
              {signaturesPanel}
            </TabsContent>
          ) : null}
        </div>
      ) : null}
    </Tabs>
  );
}

/** The current page's objects: text blocks, images and shapes; choosing one selects it on the page. */
function LayerList({ page, layout, objects, selection, onSelect }: { page: number; layout: PageTextLayout | null; objects: PageObjects | null; selection: StudioSelection | null; onSelect: (selection: StudioSelection) => void }) {
  if (!layout || !objects) return <>{Array.from({ length: 6 }, (_, index) => <Skeleton key={index} className="my-2 h-4 w-full" />)}</>;
  const contentObjects = objects.objects ?? [];
  const section = (title: string, count: number) => (count ? <p className="px-2 pb-1 pt-2 font-ui text-[11px] font-semibold text-[var(--text-tertiary)]">{title} · {count}</p> : null);
  const isSelected = (candidate: StudioSelection) => {
    if (!selection || selection.page !== page || selection.kind !== candidate.kind) return false;
    if (selection.kind === "paragraph" || candidate.kind === "paragraph") return selection.kind === "paragraph" && candidate.kind === "paragraph" && selection.index === candidate.index;
    if (selection.kind === "multi" || candidate.kind === "multi") return false;
    return selection.item === candidate.item;
  };
  const nothing = !layout.paragraphs.length && !objects.images.length && !objects.vectors.length && !contentObjects.length;
  return (
    <>
      {nothing ? <Empty>Nothing on this page can be selected.</Empty> : null}
      {section("Text", layout.paragraphs.length)}
      {layout.paragraphs.map((_, index) => {
        const target: StudioSelection = { kind: "paragraph", page, index };
        return (
          <RowButton key={`t${index}`} active={isSelected(target)} onClick={() => onSelect(target)}>
            <Type className="mt-0.5 size-3.5 shrink-0 text-[var(--text-tertiary)]" aria-hidden="true" />
            <span className="min-w-0 flex-1 truncate">{paragraphLogical(layout, index) || "(empty)"}</span>
          </RowButton>
        );
      })}
      {section("Images", objects.images.length)}
      {objects.images.map((image, index) => {
        const target: StudioSelection = { kind: "image", page, item: image };
        return (
          <RowButton key={`i${index}`} active={isSelected(target)} onClick={() => onSelect(target)}>
            <ImageIcon className="mt-0.5 size-3.5 shrink-0 text-[var(--text-tertiary)]" aria-hidden="true" />
            <span className="min-w-0 flex-1 truncate">Image {index + 1}</span>
            <span className="shrink-0 tabular-nums text-[var(--text-tertiary)]">{image.image ? `${image.image.width}×${image.image.height}` : ""}</span>
          </RowButton>
        );
      })}
      {section("Shapes", objects.vectors.length)}
      {objects.vectors.map((vector, index) => {
        const target: StudioSelection = { kind: "vector", page, item: vector };
        return (
          <RowButton key={`v${index}`} active={isSelected(target)} onClick={() => onSelect(target)}>
            <Shapes className="mt-0.5 size-3.5 shrink-0 text-[var(--text-tertiary)]" aria-hidden="true" />
            <span className="min-w-0 flex-1 truncate">Shape {index + 1}</span>
            <span className="shrink-0 tabular-nums text-[var(--text-tertiary)]">{Math.round(vector.bounds.right - vector.bounds.left)}×{Math.round(vector.bounds.top - vector.bounds.bottom)}</span>
          </RowButton>
        );
      })}
      {section("Other objects", contentObjects.length)}
      {contentObjects.map((object, index) => {
        const target: StudioSelection = { kind: "object", page, item: object };
        return (
          <RowButton key={`o${index}`} active={isSelected(target)} onClick={() => onSelect(target)}>
            <Shapes className="mt-0.5 size-3.5 shrink-0 text-[var(--text-tertiary)]" aria-hidden="true" />
            <span className="min-w-0 flex-1 truncate">{contentObjectLabel(object)} {index + 1}</span>
          </RowButton>
        );
      })}
      {objects.objectsTruncated ? <Empty>This page has more objects than the list shows.</Empty> : null}
    </>
  );
}
