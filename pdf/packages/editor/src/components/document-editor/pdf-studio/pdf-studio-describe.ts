import type { AnnotationEdit, EditorOperation, PageContentObject } from "@/components/document-editor/pdf-studio/pdf-studio-types";

const OBJECT_WORDS: Record<string, string> = {
  inlineImage: "an inline image",
  image: "an image",
  shading: "a gradient",
  path: "a shape",
  text: "a text object",
  group: "a group",
};

/** One edit in words (edit history, feedback). */
export function describe(operation: EditorOperation): string {
  switch (operation.op) {
    case "replaceText":
      return operation.text ? `Text “${operation.expected || "…"}” → “${operation.text}”` : `Deleted “${operation.expected}”`;
    case "transformImage":
      return "Moved, resized or rotated an image";
    case "deleteImage":
      return "Deleted an image";
    case "replaceImage":
      return "Replaced an image";
    case "editVector":
      return operation.mutation.kind === "DELETE" ? "Deleted a shape" : operation.mutation.kind === "RECOLOR" ? "Recoloured a shape" : "Moved, resized or rotated a shape";
    case "editObject": {
      const what = OBJECT_WORDS[operation.selector.kind] ?? "a shape";
      switch (operation.edit.kind) {
        case "delete":
          return `Deleted ${what}`;
        case "recolor":
          return `Recoloured ${what}`;
        case "bringToFront":
          return `Brought ${what} to the front`;
        case "sendToBack":
          return `Sent ${what} to the back`;
        default:
          return `Moved, resized or rotated ${what}`;
      }
    }
    case "editObjectText":
      return operation.expected ? `Text “${operation.expected.slice(0, 32)}” → “${operation.text.slice(0, 32)}”` : `Set text “${operation.text.slice(0, 40)}”`;
    case "replaceObjectWithText":
      return `Replaced ${OBJECT_WORDS[operation.selector.kind] ?? "an object"} with editable text “${operation.text.slice(0, 32)}”`;
    case "addText":
      return `Added text “${operation.text.slice(0, 40)}”`;
    case "addImage":
      return "Added an image";
    case "addShape":
      return `Added a ${operation.shape}`;
    case "addLine":
      return "Added a line";
    case "addWhiteout":
      return "Added a whiteout";
    case "addLink":
      return operation.url ? `Added a link to ${operation.url}` : `Added a link to page ${operation.targetPage}`;
    case "redact":
      return "Redacted an area";
    case "restyleText":
      return `Restyled “${operation.expected.slice(0, 32)}${operation.expected.length > 32 ? "…" : ""}”`;
    case "cropImage":
      return "Cropped an image";
    case "setImageOpacity":
      return `Set image opacity to ${Math.round(operation.opacity * 100)}%`;
    case "rotatePage":
      return `Rotated page ${operation.page} to ${operation.rotation}°`;
    case "deletePage":
      return `Deleted page ${operation.page}`;
    case "movePage":
      return `Moved page ${operation.page} to ${operation.to}`;
    case "insertBlankPage":
      return `Inserted a blank page after page ${operation.after}`;
    case "insertPages":
      return `Inserted pages after page ${operation.after}`;
    case "addAnnotation":
      return operation.kind === "note" ? "Added a note" : operation.kind === "stamp" ? `Stamped “${operation.label ?? ""}”` : operation.kind === "ink" ? "Drew ink" : operation.kind === "highlightInk" ? "Painted a highlight" : `Added ${operation.kind === "strikeout" ? "a strike-out" : `a ${operation.kind}`}`;
    case "setFormField":
      return `Filled “${operation.name}”`;
    case "addTextLayer":
      return `Made page ${operation.page} searchable (${operation.lines.length} OCR lines)`;
    case "convertOcrText":
      // QF-9080: a scanned line becomes real text when it is edited, one line at a time.
      return operation.lines.length === 1 ? `Edited a line on page ${operation.page}` : `Converted page ${operation.page} to editable text (${operation.lines.length} lines)`;
    case "liftRegion":
      return operation.edit?.kind === "delete" ? `Deleted a picture on page ${operation.page}` : `Moved a picture on page ${operation.page}`;
    case "editAnnotation":
      return describeAnnotationEdit(operation.edit);
    case "batch":
      return describeBatch(operation.operations);
    case "restyleTextRange":
      return `Styled “${operation.expected.slice(0, 32)}${operation.expected.length > 32 ? "…" : ""}”`;
  }
}

/** QF-9042: an annotation edit in words. */
function describeAnnotationEdit(edit: AnnotationEdit): string {
  switch (edit.kind) {
    case "move":
      return "Moved a comment";
    case "resize":
      return "Resized a comment";
    case "style":
      return "Restyled a comment";
    case "contents":
      return "Edited a note";
    case "delete":
      return "Deleted a comment";
    case "erase":
      return "Erased part of a comment";
  }
}

/** QF-9044: a batch (one step) in words: its one kind of edit, or how many edits it made. */
function describeBatch(operations: EditorOperation[]): string {
  if (operations.length === 1) return describe(operations[0]);
  const words = new Set(operations.map((operation) => describe(operation).replace(/^(Moved|Deleted|Recoloured|Erased part of|Restyled).*/, "$1")));
  const [only] = [...words];
  if (words.size === 1 && /^(Moved|Deleted|Recoloured|Erased part of|Restyled)$/.test(only)) return `${only} ${operations.length} ${only === "Erased part of" ? "comments" : "objects"}`;
  return `${operations.length} edits at once`;
}

/** The page an operation is on (0 when it names none). */
export function pageOf(operation: EditorOperation): number {
  if (operation.op === "batch") return operation.operations.length ? pageOf(operation.operations[0]) : 0;
  if ("page" in operation) return operation.page ?? 0;
  if ("after" in operation) return operation.after;
  if ("selector" in operation && "pageNumber" in operation.selector) return operation.selector.pageNumber;
  return 0;
}

/** What the content reader found about how an object is drawn, in words. */
export function objectNotes(object: PageContentObject): string[] {
  const notes: string[] = [];
  if (object.traits.includes("inlineImage")) notes.push("An inline image, stored in the page content itself.");
  if (object.traits.includes("inForm")) notes.push("Drawn by a form XObject. When the form is drawn elsewhere too, only this placement changes (the form is copied).");
  if (object.traits.includes("clipped")) notes.push("Drawn under a clipping path: what lies outside it stays hidden.");
  if (object.traits.includes("clipAndPaint")) notes.push("This shape also clips what follows; moving or deleting it keeps that clip.");
  if (object.traits.includes("pattern")) notes.push("Painted with a pattern; a new colour replaces the pattern.");
  if (object.traits.includes("shading")) notes.push("A gradient; it moves with the area it fills.");
  if (object.traits.includes("softMask")) notes.push("Has a transparency mask, which moves with it.");
  // QF-5211: how a text object or group is drawn.
  if (object.traits.includes("type3")) notes.push("Drawn with a Type 3 font: its letters are small drawings, not typed characters. Recolour, move or delete it as an object, or replace it with editable text.");
  else if (object.traits.includes("undecodable")) notes.push("Its letters do not map to characters, so it cannot be edited as typed text. Replace it with editable text to retype it.");
  if (object.traits.includes("subsetFont")) notes.push("Its embedded font holds only the letters this document uses. Letters it lacks are set in the closest library font, and you are told when that happens.");
  if (object.traits.includes("stroked")) notes.push("Drawn with an outline (stroke); the outline colour can be set separately.");
  if (object.traits.includes("rotated")) notes.push("Rotated text: edits keep the rotation.");
  if (object.traits.includes("colouredGlyphs")) notes.push("Its letters carry their own colours, so it cannot be recoloured.");
  if (object.traits.includes("textClip")) notes.push("This text shows the content drawn after it through its letters (a clipping mask).");
  if (object.layer) notes.push(`In the layer “${object.layer}”.`);
  if (object.selector.kind === "group") notes.push("A group: moving, recolouring or deleting it changes everything in it. Click inside it to select one part.");
  return notes;
}
