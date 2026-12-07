import {
  BrushCleaning,
  EraserIcon,
  FileSignature,
  FormInput,
  Hand,
  Highlighter,
  ImageIcon,
  Link2,
  MousePointer2,
  PenLine,
  ShieldAlert,
  ShieldCheck,
  Square,
  Stamp,
  StickyNote,
  Strikethrough,
  TextCursorInput,
  Type,
  Underline,
  type LucideIcon,
  FileScan,
  Files,
} from "lucide-react";

import type { EditorTool } from "@/components/document-editor/pdf-studio/pdf-studio-types";

export type StudioToolDefinition = { id: EditorTool; label: string; icon: LucideIcon; hint: string; shortcut?: string };

/** Every PDF Studio tool, as the ribbon, the context menus and the properties panel name it. */
export const STUDIO_TOOLS: Record<EditorTool, StudioToolDefinition> = {
  editText: { id: "editText", label: "Edit Text", icon: TextCursorInput, hint: "Click a paragraph to edit it in place, in its own font." },
  hand: { id: "hand", label: "Hand", icon: Hand, hint: "Drag to move around the pages (also: right or middle mouse button, or hold Space and drag).", shortcut: "H" },
  editObject: { id: "editObject", label: "Edit Object", icon: MousePointer2, hint: "Select text, images, shapes and groups (logos too) to move, resize, rotate, recolour, reorder or delete them. Double-click text to retype it." },
  addText: { id: "addText", label: "Add Text", icon: Type, hint: "Click or drag on the page to add a text box." },
  image: { id: "image", label: "Image", icon: ImageIcon, hint: "Click or drag on the page, then choose an image." },
  shape: { id: "shape", label: "Shape", icon: Square, hint: "Drag on the page to draw a rectangle, ellipse or line." },
  link: { id: "link", label: "Link", icon: Link2, hint: "Drag over the area that should open a web address or page." },
  whiteout: { id: "whiteout", label: "Whiteout", icon: EraserIcon, hint: "Drag to paint an opaque box over content (covers only)." },
  redact: { id: "redact", label: "Redact", icon: ShieldAlert, hint: "Drag over content to remove it permanently from the PDF." },
  highlight: { id: "highlight", label: "Highlight", icon: Highlighter, hint: "Drag over text to highlight it, or choose Brush and paint any area." },
  underline: { id: "underline", label: "Underline", icon: Underline, hint: "Drag over text to underline it." },
  strikeout: { id: "strikeout", label: "Strike Out", icon: Strikethrough, hint: "Drag over text to strike it out." },
  note: { id: "note", label: "Note", icon: StickyNote, hint: "Click where a sticky-note comment goes." },
  ink: { id: "ink", label: "Draw", icon: PenLine, hint: "Draw freehand, then choose Add ink." },
  stamp: { id: "stamp", label: "Stamp", icon: Stamp, hint: "Click or drag to place the stamp chosen in the properties panel." },
  form: { id: "form", label: "Fill Form", icon: FormInput, hint: "Type into the PDF's form fields; checkboxes toggle on click." },
  sign: { id: "sign", label: "Sign", icon: FileSignature, hint: "Place your saved signature: click or drag on the page. Drag a placed signature to move it, its corners to resize it." },
  signDigital: { id: "signDigital", label: "Sign digitally", icon: ShieldCheck, hint: "Sign with a certificate: drag the box where the signature goes, or click an empty signature field." },
  eraser: { id: "eraser", label: "Eraser", icon: BrushCleaning, hint: "Drag over a highlight, drawing or underline to erase that part of it." },
};

/** Shown with the Redact tool on a large (windowed) document. */
export const REDACT_REWRITE_NOTE = "On this large document, saving a redaction rewrites the whole file (earlier revisions included) so the removed content exists nowhere in the new version; that save takes longer than other edits.";

export const MARKUP_TOOLS = new Set<EditorTool>(["highlight", "underline", "strikeout"]);
export const COMMENT_TOOLS = new Set<EditorTool>(["highlight", "underline", "strikeout", "note", "ink", "stamp"]);

export const STAMPS = ["Approved", "Reviewed", "Draft", "Confidential", "Final", "Rejected", "Not approved", "For comment"];

/** QF-9082: ribbon commands hidden for an image (they add, remove or export pages, or need PDF features). */
/** QF-9223: what a whole-document read does with the text: keep it as read, add it as a searchable layer, or make it editable. */
export type AllPagesMode = "read" | "layer" | "convert";

/** QF-9223: the Convert tab's All pages group (the ribbon adds the state); labels fit a ribbon tile, the hints say "every scanned page". */
export const ALL_PAGES_COMMANDS: { id: string; icon: LucideIcon; label: string; hint: string; mode: AllPagesMode }[] = [
  { id: "readAllPages", icon: Files, label: "Read all", hint: "Read the text of every scanned page at once, so you can select, copy, find and edit it.", mode: "read" },
  { id: "searchableAllPages", icon: FileScan, label: "Searchable", hint: "Make every scanned page searchable: invisible text over each word, the pages look the same.", mode: "layer" },
  { id: "editableAllPages", icon: TextCursorInput, label: "Editable", hint: "Make every scanned page editable: each line becomes real text in the font you choose.", mode: "convert" },
];

/** QF-9223: whole-document reading needs the whole document in the editor; a large one opens page by page. */
export const ALL_PAGES_WINDOWED = "This large document opens page by page, so its scanned pages are read one at a time: open a page and choose Make editable.";

export const PDF_ONLY_COMMANDS = new Set(["blankPage", "insertPdf", "extractPage", "deletePage", "moveUp", "moveDown", "link", "createFields", "form", "structureBookmarks", "structureProperties", "structureLinks"]);

/** QF-9082: an image has one page and no form fields or links, so those commands (and groups left empty) are hidden. */
export function withoutPdfOnly<G extends { commands: { id: string }[] }>(groups: G[], image: boolean | undefined): G[] {
  if (!image) return groups;
  return groups.map((group) => ({ ...group, commands: group.commands.filter((command) => !PDF_ONLY_COMMANDS.has(command.id)) })).filter((group) => group.commands.length);
}
