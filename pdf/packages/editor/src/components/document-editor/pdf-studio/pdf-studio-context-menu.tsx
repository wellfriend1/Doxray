"use client";

import {
  ArrowDown,
  ArrowUp,
  ChevronsDown,
  ChevronsUp,
  Copy,
  FileDown,
  FilePlus2,
  FileUp,
  FlipHorizontal2,
  Group,
  Highlighter,
  ImageIcon,
  ListOrdered,
  PanelRight,
  PenLine,
  Replace,
  RotateCcw,
  RotateCw,
  ShieldAlert,
  StickyNote,
  Strikethrough,
  Trash2,
  Type,
  Underline,
} from "lucide-react";

import { ContextMenu, ContextMenuItem, ContextMenuLabel, ContextMenuSeparator, type ContextMenuPoint } from "@/components/ui/context-menu";
import { moveChoices } from "@/components/document-editor/pdf-studio/pdf-studio-page-menu";
import type { StudioSelection } from "@/components/document-editor/pdf-studio/pdf-studio-geometry";

/** What a menu acts on: a paragraph, a selected object, or a page (canvas or thumbnail). */
export type StudioMenuTarget =
  | { kind: "paragraph"; page: number; index: number; preview: string }
  | { kind: "object"; page: number; selection: StudioSelection; label: string }
  | { kind: "page"; page: number; at: { x: number; y: number } | null; thumbnail: boolean };

export type StudioMenu = { point: ContextMenuPoint; target: StudioMenuTarget };

export type StudioMenuCommands = {
  editParagraph: (page: number, index: number) => void;
  copyParagraph: (page: number, index: number) => void;
  markParagraph: (page: number, index: number, kind: "highlight" | "underline" | "strikeout") => void;
  redactParagraph: (page: number, index: number) => void;
  showProperties: () => void;
  replaceImage: () => void;
  rotateSelection: (degrees: number) => void;
  flipSelection: () => void;
  deleteSelection: () => void;
  /** QF-9044: select the PDF's own group around the selected object. */
  selectGroup?: () => void;
  addTextAt: (page: number, at: { x: number; y: number }) => void;
  addImageAt: (page: number) => void;
  addNoteAt: (page: number) => void;
  rotatePage: (page: number, delta: 90 | -90) => void;
  movePage: (page: number, to: number) => void;
  /** QF-9401: asks for the position, then moves the page there. */
  movePageTo: (page: number) => void;
  /** QF-9401: a copy of the page right after it. */
  duplicatePage: (page: number) => void;
  insertBlank: (after: number) => void;
  insertPdf: (after: number) => void;
  extractPage: (page: number) => void;
  deletePage: (page: number) => void;
};

/** The canvas and thumbnail context menus (right-click, or Shift+F10 for the selection). */
export function PdfStudioContextMenu({ menu, onClose, commands, pageCount, editable, pageStructure = true }: { menu: StudioMenu | null; onClose: () => void; commands: StudioMenuCommands; pageCount: number; editable: boolean; /** QF-9082: false for an image (one page, nothing to insert, extract or delete). */ pageStructure?: boolean }) {
  const target = menu?.target;
  const moves = moveChoices(target?.kind === "page" ? target.page : 1, pageCount);
  const label = !target ? "Page menu" : target.kind === "paragraph" ? "Text menu" : target.kind === "object" ? `${target.label} menu` : `Page ${target.page} menu`;
  return (
    <ContextMenu point={menu?.point ?? null} onClose={onClose} label={label}>
      {target?.kind === "paragraph" ? (
        <>
          <ContextMenuLabel>Text · “{target.preview}”</ContextMenuLabel>
          <ContextMenuItem icon={<PenLine />} disabled={!editable} onSelect={() => commands.editParagraph(target.page, target.index)}>
            Edit text
          </ContextMenuItem>
          <ContextMenuItem icon={<Copy />} onSelect={() => commands.copyParagraph(target.page, target.index)}>
            Copy text
          </ContextMenuItem>
          <ContextMenuItem icon={<PanelRight />} onSelect={commands.showProperties}>
            Font and paragraph…
          </ContextMenuItem>
          <ContextMenuSeparator />
          <ContextMenuItem icon={<Highlighter />} onSelect={() => commands.markParagraph(target.page, target.index, "highlight")}>
            Highlight
          </ContextMenuItem>
          <ContextMenuItem icon={<Underline />} onSelect={() => commands.markParagraph(target.page, target.index, "underline")}>
            Underline
          </ContextMenuItem>
          <ContextMenuItem icon={<Strikethrough />} onSelect={() => commands.markParagraph(target.page, target.index, "strikeout")}>
            Strike out
          </ContextMenuItem>
          <ContextMenuSeparator />
          <ContextMenuItem icon={<ShieldAlert />} tone="danger" onSelect={() => commands.redactParagraph(target.page, target.index)}>
            Redact paragraph
          </ContextMenuItem>
          {pageStructure ? (
            <>
              <ContextMenuSeparator />
              <ContextMenuItem icon={<ListOrdered />} disabled={pageCount <= 1} onSelect={() => commands.movePageTo(target.page)}>
                Move this page…
              </ContextMenuItem>
            </>
          ) : null}
        </>
      ) : null}
      {target?.kind === "object" ? (
        <>
          <ContextMenuLabel>{target.label}</ContextMenuLabel>
          {target.selection.kind === "image" ? (
            <ContextMenuItem icon={<Replace />} onSelect={commands.replaceImage}>
              Replace image…
            </ContextMenuItem>
          ) : null}
          {target.selection.kind !== "annotation" ? (
            <>
              <ContextMenuItem icon={<RotateCcw />} onSelect={() => commands.rotateSelection(90)}>
                Rotate left
              </ContextMenuItem>
              <ContextMenuItem icon={<RotateCw />} onSelect={() => commands.rotateSelection(-90)}>
                Rotate right
              </ContextMenuItem>
              <ContextMenuItem icon={<FlipHorizontal2 />} onSelect={commands.flipSelection}>
                Flip across
              </ContextMenuItem>
            </>
          ) : null}
          {commands.selectGroup && target.selection.kind !== "annotation" ? (
            <ContextMenuItem icon={<Group />} onSelect={commands.selectGroup}>
              Select group
            </ContextMenuItem>
          ) : null}
          <ContextMenuItem icon={<PanelRight />} onSelect={commands.showProperties}>
            {target.selection.kind === "annotation" ? "Colour and properties…" : "Position and size…"}
          </ContextMenuItem>
          <ContextMenuSeparator />
          <ContextMenuItem icon={<Trash2 />} tone="danger" shortcut="Del" disabled={target.selection.kind === "annotation" && target.selection.item.locked} onSelect={commands.deleteSelection}>
            {target.selection.kind === "multi" ? `Delete all ${target.selection.items.length}` : "Delete"}
          </ContextMenuItem>
          {pageStructure ? (
            <>
              <ContextMenuSeparator />
              <ContextMenuItem icon={<ListOrdered />} disabled={pageCount <= 1} onSelect={() => commands.movePageTo(target.page)}>
                Move this page…
              </ContextMenuItem>
            </>
          ) : null}
        </>
      ) : null}
      {target?.kind === "page" ? (
        <>
          <ContextMenuLabel>Page {target.page}</ContextMenuLabel>
          {target.at ? (
            <>
              <ContextMenuItem icon={<Type />} onSelect={() => target.at && commands.addTextAt(target.page, target.at)}>
                Add text here
              </ContextMenuItem>
              <ContextMenuItem icon={<ImageIcon />} onSelect={() => commands.addImageAt(target.page)}>
                Add image…
              </ContextMenuItem>
              <ContextMenuItem icon={<StickyNote />} onSelect={() => commands.addNoteAt(target.page)}>
                Add note…
              </ContextMenuItem>
              <ContextMenuSeparator />
            </>
          ) : null}
          <ContextMenuItem icon={<RotateCcw />} onSelect={() => commands.rotatePage(target.page, -90)}>
            Rotate page left
          </ContextMenuItem>
          <ContextMenuItem icon={<RotateCw />} onSelect={() => commands.rotatePage(target.page, 90)}>
            Rotate page right
          </ContextMenuItem>
          {pageStructure ? (
            <>
              <ContextMenuSeparator />
              <ContextMenuItem icon={<ChevronsUp />} disabled={moves.first === null} onSelect={() => moves.first !== null && commands.movePage(target.page, moves.first)}>
                Move to first
              </ContextMenuItem>
              <ContextMenuItem icon={<ArrowUp />} disabled={moves.earlier === null} onSelect={() => moves.earlier !== null && commands.movePage(target.page, moves.earlier)}>
                Move earlier
              </ContextMenuItem>
              <ContextMenuItem icon={<ArrowDown />} disabled={moves.later === null} onSelect={() => moves.later !== null && commands.movePage(target.page, moves.later)}>
                Move later
              </ContextMenuItem>
              <ContextMenuItem icon={<ChevronsDown />} disabled={moves.last === null} onSelect={() => moves.last !== null && commands.movePage(target.page, moves.last)}>
                Move to last
              </ContextMenuItem>
              <ContextMenuItem icon={<ListOrdered />} disabled={pageCount <= 1} onSelect={() => commands.movePageTo(target.page)}>
                Move to position…
              </ContextMenuItem>
              <ContextMenuItem icon={<Copy />} onSelect={() => commands.duplicatePage(target.page)}>
                Duplicate page
              </ContextMenuItem>
            </>
          ) : null}
          {pageStructure ? (
            <>
              <ContextMenuSeparator />
              <ContextMenuItem icon={<FilePlus2 />} onSelect={() => commands.insertBlank(target.page)}>
                Insert blank page after
              </ContextMenuItem>
              <ContextMenuItem icon={<FileUp />} onSelect={() => commands.insertPdf(target.page)}>
                Insert PDF after…
              </ContextMenuItem>
              <ContextMenuItem icon={<FileDown />} onSelect={() => commands.extractPage(target.page)}>
                Extract page
              </ContextMenuItem>
              <ContextMenuSeparator />
              <ContextMenuItem icon={<Trash2 />} tone="danger" disabled={pageCount <= 1} onSelect={() => commands.deletePage(target.page)}>
                Delete page
              </ContextMenuItem>
            </>
          ) : null}
        </>
      ) : null}
    </ContextMenu>
  );
}
