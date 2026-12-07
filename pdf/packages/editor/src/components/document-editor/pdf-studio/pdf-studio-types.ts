/**
 * Types of the in-browser PDF editor ("PDF Studio"). The operation shapes
 * mirror the WellPDF SDK's `wellfriendpdf_editor::ops::EditorOperation`
 * exactly: the browser previews each operation with the SDK compiled to
 * WebAssembly and the server replays the same list natively on save.
 */

/** Device RGB (0–1). */
export type RgbPaint = { r: number; g: number; b: number };
/** Device CMYK (0–1). */
export type CmykPaint = { c: number; m: number; y: number; k: number };
/** A named spot colour (Separation) with its CMYK alternate and a tint. */
export type SpotPaint = { spot: string; tint: number; c: number; m: number; y: number; k: number };
/** A paint as the SDK's untagged `Paint` reads it: RGB, CMYK or spot. */
export type Rgb = RgbPaint | CmykPaint | SpotPaint;
export type PdfRect = { x: number; y: number; width: number; height: number };
export type PdfMatrix = { a: number; b: number; c: number; d: number; e: number; f: number };
export type PdfObjectId = { number: number; generation: number };
export type ImageData64 = { mimeType: "image/jpeg" | "image/png"; base64: string };

export type ImagePlacementSelector = {
  pageNumber: number;
  contentStreamObject: PdfObjectId;
  matrixOperationIndex: number;
  drawOperationIndex: number;
  expectedResourceName: string;
  expectedImageObject: PdfObjectId;
  expectedMatrix: PdfMatrix;
  expectedCrop?: unknown;
  expectedOpacity?: unknown;
};

export type ImageSelector = {
  imageObject: PdfObjectId;
  expectedStreamSha256: string;
  expectedWidth: number;
  expectedHeight: number;
};

export type PdfRgbColor = { red: number; green: number; blue: number };

export type VectorPathSelector = {
  pageNumber: number;
  contentStreamObject: PdfObjectId;
  startOperationIndex: number;
  endOperationIndex: number;
  expectedOperationsSha256: string;
  expectedTransform: PdfMatrix | null;
  expectedFillColor: PdfRgbColor | null;
  expectedStrokeColor: PdfRgbColor | null;
  expectedPaintOperator: string;
};

export type VectorMutation =
  | { kind: "TRANSFORM"; destination_matrix: PdfMatrix }
  | { kind: "RECOLOR"; destination_fill_color: PdfRgbColor | null; destination_stroke_color: PdfRgbColor | null }
  | { kind: "DELETE" };

/**
 * Any image placement, inline image, path group, shading, text run (one line
 * of a text object, in any font kind including Type 3), group (`q … Q`
 * drawing two or more objects) or layer span of a page, also inside Form
 * XObjects (`wellfriendpdf_editor::content_objects`): its container (the page
 * content or a chain of form invocations) and operator range, checked by the
 * digest of those operators (QF-5211).
 */
export type ContentObjectKind = "image" | "inlineImage" | "path" | "shading" | "text" | "group";

export type ContentObjectSelector = {
  pageNumber: number;
  forms: { invocation: number; name: string; object: PdfObjectId }[];
  kind: ContentObjectKind;
  start: number;
  end: number;
  expectedSha256: string;
};

/**
 * `transform` applies a page-space matrix to the object (move, resize);
 * `delete` removes its operators and the resources nothing else draws
 * (QF-5212); `bringToFront`/`sendToBack` move it to the end or start of its
 * container.
 */
export type ObjectEdit =
  | { kind: "transform"; matrix: PdfMatrix }
  | { kind: "delete" }
  | { kind: "recolor"; fill?: Rgb | null; stroke?: Rgb | null }
  | { kind: "bringToFront" }
  | { kind: "sendToBack" };

export type EditorOperation =
  | { op: "replaceText"; page: number; start: number; end: number; expected: string; text: string; fallbackFont?: string | null; overflow?: TextOverflowPolicy }
  | { op: "editObject"; selector: ContentObjectSelector; edit: ObjectEdit }
  /** QF-5213: the text a text run shows, at its matrix, size, colour, render mode and spacing; `font` sets it in that library face. */
  | { op: "editObjectText"; selector: ContentObjectSelector; text: string; expected?: string | null; font?: string | null; fallbackFont?: string | null }
  /** QF-5213: any object (Type 3 or outlined text, an image, a group) replaced with editable text at its place and size. */
  | { op: "replaceObjectWithText"; selector: ContentObjectSelector; text: string; font: string; size?: number | null; color?: Rgb | null }
  | { op: "transformImage"; selector: ImagePlacementSelector; matrix: PdfMatrix }
  | { op: "deleteImage"; selector: ImagePlacementSelector }
  | { op: "replaceImage"; selector: ImageSelector; image: ImageData64 }
  | { op: "editVector"; selector: VectorPathSelector; mutation: VectorMutation }
  | { op: "addText"; page: number; rect: PdfRect; text: string; font: string; size: number; color: Rgb; align?: "left" | "center" | "right"; lineHeight?: number; overflow?: TextOverflowPolicy }
  | { op: "addImage"; page: number; rect: PdfRect; image: ImageData64 }
  | { op: "addShape"; page: number; shape: "rectangle" | "ellipse"; rect: PdfRect; stroke?: Rgb | null; fill?: Rgb | null; lineWidth?: number }
  | { op: "addLine"; page: number; from: [number, number]; to: [number, number]; color: Rgb; lineWidth?: number }
  | { op: "addWhiteout"; page: number; rect: PdfRect; color?: Rgb }
  | { op: "addLink"; page: number; rect: PdfRect; url?: string | null; targetPage?: number | null }
  | { op: "redact"; page: number; rect: PdfRect; fill?: RgbPaint }
  | {
      op: "restyleText";
      page: number;
      start: number;
      end: number;
      expected: string;
      font: string;
      size?: number | null;
      color?: Rgb | null;
      align?: "left" | "center" | "right" | null;
      lineHeight?: number | null;
      overflow?: TextOverflowPolicy;
    }
  | { op: "cropImage"; selector: ImagePlacementSelector; crop: ImageCropRect }
  | { op: "setImageOpacity"; selector: ImagePlacementSelector; opacity: number }
  | { op: "rotatePage"; page: number; rotation: 0 | 90 | 180 | 270 }
  | { op: "deletePage"; page: number }
  | { op: "movePage"; page: number; to: number }
  | { op: "insertBlankPage"; after: number; width: number; height: number }
  | { op: "insertPages"; after: number; pdf: string; pages: number[] }
  | {
      op: "addAnnotation";
      page: number;
      kind: AnnotationKind;
      rect: PdfRect;
      quads?: [number, number, number, number][];
      ink?: [number, number][][];
      contents?: string | null;
      label?: string | null;
      color: RgbPaint;
      author?: string | null;
      /** QF-9041: constant opacity (0 to 1), stroke width (pt) and blend of the appearance. */
      opacity?: number | null;
      lineWidth?: number | null;
      blend?: "multiply" | null;
    }
  | { op: "setFormField"; name: string; value: string; kind?: "text" | "choice" | "checkbox"; page?: number }
  | { op: "addTextLayer"; page: number; lines: OcrTextLine[]; font?: string | null }
  | { op: "convertOcrText"; page: number; lines: OcrTextLine[]; font?: string | null }
  /**
   * QF-9081: the raster pixels under `rect` become their own image object at the same spot (the area under it is
   * painted with the measured paper colour), and `edit` is applied to that object in the same operation (one undo
   * step). The report names the new object's selector (`selector`, null when the edit deleted it).
   */
  | { op: "liftRegion"; page: number; rect: PdfRect; fill?: RgbPaint | "auto" | null; edit?: ObjectEdit | null }
  /** QF-9042: move, resize, restyle, retype, delete or partly erase one annotation (its appearance is regenerated). */
  | { op: "editAnnotation"; page: number; annotation: PdfObjectId; edit: AnnotationEdit }
  /** QF-9044: several operations as one (one history step, one delta); every selector is resolved before the batch. */
  | { op: "batch"; operations: EditorOperation[] }
  /** QF-9045: style only characters `[start, end)` of the page's layout text (the range may span paragraphs). */
  | {
      op: "restyleTextRange";
      page: number;
      start: number;
      end: number;
      expected: string;
      font?: string | null;
      size?: number | null;
      color?: Rgb | null;
      bold?: boolean | null;
      italic?: boolean | null;
      underline?: boolean | null;
    };

/** QF-9080: one region the engine found on the rendered page (`session.pageRegions`). */
export type PageRegion = {
  id: string;
  kind: "textLine" | "textBlock" | "picture" | "rule";
  box: PdfRect;
  ink: RgbPaint | null;
  image: PdfObjectId | null;
};

/** QF-9080: `scanned` is true when raster images cover most of the page and it has (almost) no real text. */
export type PageRegions = { page: number; scanned: boolean; background: RgbPaint; regions: PageRegion[] };


/** One edit of an annotation (`editAnnotation`). `erase` removes what lies within `radius` of the path (user space). */
export type AnnotationEdit =
  | { kind: "move"; dx: number; dy: number }
  | { kind: "resize"; rect: PdfRect }
  | { kind: "style"; color?: RgbPaint | null; opacity?: number | null; lineWidth?: number | null }
  | { kind: "contents"; text: string }
  | { kind: "delete" }
  | { kind: "erase"; path: [number, number][]; radius: number };

/** What `pageAnnotations` reports for one annotation of a page. */
export type AnnotationObjectKind = "highlight" | "underline" | "strikeout" | "note" | "ink" | "highlightInk" | "stamp" | "signature" | "link" | "widget" | "other";

export type PageAnnotation = {
  /** Null for an annotation written inline in the page's /Annots (it cannot be edited). */
  ref: PdfObjectId | null;
  /** The PDF subtype (`Highlight`, `Ink`, `Text`…). */
  subtype: string;
  kind: AnnotationObjectKind;
  rect: PdfRect;
  color: RgbPaint | null;
  opacity: number;
  blend: "normal" | "multiply";
  lineWidth: number | null;
  /** Quad points, eight numbers per quad. */
  quads: number[][] | null;
  ink: [number, number][][] | null;
  contents: string | null;
  author: string | null;
  name: string | null;
  /** Made by the editor. */
  wellfriend: boolean;
  /** A signed signature: editing it invalidates the signature. */
  locked: boolean;
  signature: { field: string; signed: boolean } | null;
};

export type PageAnnotations = { page: number; annotations: PageAnnotation[] };

/** An annotation the editor can address (it has its own object). */
export type EditableAnnotation = PageAnnotation & { ref: PdfObjectId };

export function isEditableAnnotation(annotation: PageAnnotation): annotation is EditableAnnotation {
  return Boolean(annotation.ref);
}

/**
 * One OCR line in PDF user space (`wellfriendpdf_editor::text_layer::OcrLine`):
 * its words are placed at their own boxes; `color`/`background` replace the
 * ink and paper colours the SDK measures on the rendered scan.
 */
export type OcrTextLine = {
  text: string;
  rect: PdfRect;
  words?: { text: string; rect: PdfRect }[];
  color?: RgbPaint | null;
  background?: RgbPaint | null;
  /** QF-9260: convertOcrText of an edited line: the text the scan shows (the new text keeps its letters' width). */
  replaces?: string | null;
};

/**
 * The part of an image that stays visible, in image space (0 to 1 from the
 * lower-left corner of the image): right > left and top > bottom. Not insets.
 */
export type ImageCropRect = { left: number; bottom: number; right: number; top: number };

/** Insets trimmed from each side (fractions) as the kept rectangle the SDK takes (QF-2569). */
export function cropInsetsToRect(insets: { left: number; bottom: number; right: number; top: number }): ImageCropRect {
  const clamp = (value: number) => Math.min(0.45, Math.max(0, value));
  return { left: clamp(insets.left), bottom: clamp(insets.bottom), right: 1 - clamp(insets.right), top: 1 - clamp(insets.top) };
}

/** `highlightInk` (QF-9041): a freehand highlighter, an Ink annotation stroked with round caps in Multiply blend. */
export type AnnotationKind = "highlight" | "underline" | "strikeout" | "note" | "ink" | "stamp" | "highlightInk";

/** Operations that add, remove or reorder pages (whole-document sessions only). */
export const PAGE_STRUCTURE_OPERATIONS = new Set<EditorOperation["op"]>(["deletePage", "movePage", "insertBlankPage", "insertPages"]);

export type OperationList = { version: 1; operations: EditorOperation[] };

/**
 * What a text operation does when its text does not fit (the SDK's
 * `TextOverflow`): `refuse` (the default) fails with `EDITOR_TEXT_OVERFLOW`
 * and changes nothing; the others place every word. The chosen policy is
 * recorded in the operation, so the server replays what the user saw.
 */
export type TextOverflowPolicy = "refuse" | "shrink" | "continue" | "nextPage";

/** Text operations that take an overflow policy. */
export const OVERFLOW_OPERATIONS = new Set<EditorOperation["op"]>(["replaceText", "addText", "restyleText"]);

/** `EDITOR_TEXT_OVERFLOW` details: what does not fit and which policies can place it. */
export type TextOverflowDetails = {
  policy?: TextOverflowPolicy;
  page?: number;
  words?: number;
  characters?: number;
  totalWords?: number;
  /** Whether `continue` places the text (unknown when absent). */
  continue?: boolean;
  /** Whether `nextPage` places the text (unknown when absent). */
  nextPage?: boolean;
};

export type OperationReport = {
  index: number;
  op: string;
  page: number;
  changedRegion?: [number, number, number, number];
  caret?: number;
  fontsAdded?: string[];
  notes?: string[];
  redactedGlyphs?: number;
  /** How text that did not fit was placed. */
  overflow?: { policy: TextOverflowPolicy; size?: number; nextPage?: number; movedWords?: number };
  /** `liftRegion`: the lifted object's selector (null when its edit deleted it). */
  object?: ContentObjectSelector | null;
  /** `editAnnotation`: the annotation after the edit (null when it was deleted, or erased away). */
  annotation?: PdfObjectId | null;
  /** `batch`: one report per operation. */
  reports?: OperationReport[];
};

export type EditorGlyph = {
  text: string;
  range: [number, number];
  quad: [number, number][];
  bbox: [number, number, number, number];
  baseline: [[number, number], [number, number]];
  font_resource: string;
  font_size: number;
  vertical: boolean;
  invisible: boolean;
  line: number;
};

export type EditorLine = {
  glyphs: [number, number];
  range: [number, number];
  bbox: [number, number, number, number];
  baseline: [[number, number], [number, number]];
  paragraph: number;
};

export type EditorParagraph = {
  lines: [number, number];
  range: [number, number];
  bbox: [number, number, number, number];
};

export type PageTextLayout = {
  page: number;
  text: string;
  editable: boolean;
  glyphs: EditorGlyph[];
  lines: EditorLine[];
  paragraphs: EditorParagraph[];
  page_box: [number, number, number, number];
  rotation: number;
  user_unit: number;
  /** User space to 72-dpi device pixels. */
  transform72: [number, number, number, number, number, number];
  /** The page's font resources and their library matches. */
  fonts: SourceFont[];
};

export type SourceFont = {
  resource: string;
  baseFont: string;
  family: string;
  subtype: string;
  embedded: boolean;
  subset: boolean;
  bold: boolean;
  italic: boolean;
  libraryMatch: { font: string; kind: "exact" | "metric" | "similar" } | null;
};

export type PageImage = {
  selector: ImagePlacementSelector;
  matrix: PdfMatrix;
  crop: unknown;
  opacity: number;
  bounds: [number, number, number, number];
  image: { selector: ImageSelector; width: number; height: number } | null;
};

export type PageVector = {
  selector: VectorPathSelector;
  transform: PdfMatrix;
  bounds: { left: number; bottom: number; right: number; top: number };
  fillColor: PdfRgbColor | null;
  strokeColor: PdfRgbColor | null;
  paintOperator: string;
  supportsFill: boolean;
  supportsStroke: boolean;
};

export type FormFieldKind = "TEXT" | "CHECKBOX" | "RADIO" | "DROPDOWN" | "SIGNATURE";

export type PdfBox = { left: number; bottom: number; right: number; top: number };

export type PageFormField = {
  name: string;
  label: string | null;
  kind: FormFieldKind;
  value: string | null;
  options: string[];
  required: boolean;
  readOnly: boolean;
  valueEditable: boolean;
  pageNumber: number;
  rectangle: PdfBox;
  widgets: { rectangle: PdfBox }[];
};

/** QF-9121: a signature field drawn on a page (`session.signatureFields()`). */
export type SignatureFieldWidget = { name: string; page: number; rect: [number, number, number, number]; signed: boolean };

export type PageObjects = {
  page: number;
  mediaBox: [number, number, number, number];
  images: PageImage[];
  vectors: PageVector[];
  forms?: PageFormField[];
  fonts: SourceFont[];
  /** Every other image placement, inline image, path group and shading. */
  objects?: PageContentObject[];
  objectsTruncated?: boolean;
  contentUnreadable?: boolean;
  unsupportedImages: number;
  unsupportedVectors: number;
  signatures: number;
};

/** The font a text run is shown in (`wellfriendpdf_editor::content_objects::ObjectFont`). */
export type ObjectFont = {
  resource: string;
  baseFont: string;
  subtype: string;
  subset: boolean;
  embedded: boolean;
  /** Font size times the text matrix scale (points). */
  size: number;
  bold: boolean;
  italic: boolean;
  /** The library face edited text uses when the embedded font lacks a typed letter. */
  libraryMatch: { font: string; kind: "exact" | "metric" | "similar" } | null;
};

export type PageContentObject = {
  selector: ContentObjectSelector;
  /** Page-space bounds `[x0, y0, x1, y1]`. */
  bounds: [number, number, number, number];
  matrix?: [number, number, number, number, number, number];
  paint?: string;
  fill: [number, number, number] | null;
  stroke: [number, number, number] | null;
  /**
   * inForm, inlineImage, softMask, stencilMask, clipped, clipAndPaint, nestedState, graphicsState, pattern, shading;
   * for text type3, subsetFont, stroked, rotated, undecodable, colouredGlyphs, textClip; group, optionalContent.
   */
  traits: string[];
  imageObject?: PdfObjectId;
  canRecolor: boolean;
  /** Whether the object can move to the front or back of its container. */
  canReorder?: boolean;
  /** The text a run shows (absent when its glyphs have no known Unicode, as in most Type 3 fonts). */
  text?: string;
  /** Page-space boxes of what is drawn (glyphs, subpaths, group members): the object is hit by these, not its bounds. */
  parts?: [number, number, number, number][];
  font?: ObjectFont;
  /** Text rendering mode (0 fill, 1 stroke, 2 fill and stroke, …). */
  renderMode?: number;
  /** The optional content (layer) the object is drawn in. */
  layer?: string;
};

export type Transform = [number, number, number, number, number, number];

export type PageInfo = {
  width: number;
  height: number;
  /** User space to 72-dpi device pixels: `[a, b, c, d, e, f]`. */
  transform72: Transform;
};

export type EngineError = { code: string; message: string; operation?: number; details?: Record<string, unknown> };

export type FontCatalogEntry = {
  id: string;
  family: string;
  familyId: string;
  style: "regular" | "bold" | "italic" | "bold-italic";
  weight: number;
  italic: boolean;
  category: "sans" | "serif" | "mono" | "display" | "script";
  file: string;
  format: "truetype" | "opentype";
  bytes: number;
  licence: string;
  source: string;
  metricCompatibleWith: string[];
  /** QF-3464: where the face comes from (absent: the library). */
  origin?: "standard" | "library" | "google" | "upload";
  /** A standard font: the library face it is embedded as. */
  aliasOf?: string;
  /** Where the face's file is (Google Fonts, an uploaded file), instead of `file` in the library. */
  url?: string;
  /** A lighter file for drawing the name in the picker (Google Fonts WOFF2). */
  previewUrl?: string;
  /** QF-3682: the id of the person's stored copy (an uploaded font kept for later sessions). */
  storedId?: string;
  /** QF-3682: deleted from the person's fonts during this session; this session keeps using it. */
  removed?: boolean;
};

export type EditorTool =
  | "editText"
  /** QF-4400: moves the pages with the main button or one finger; edits nothing. */
  | "hand"
  | "editObject"
  | "addText"
  | "image"
  | "shape"
  | "link"
  | "redact"
  | "whiteout"
  | "highlight"
  | "underline"
  | "strikeout"
  | "note"
  | "ink"
  | "stamp"
  | "form"
  | "sign"
  /** QF-9122: draw the box of a certificate (digital) signature. */
  | "signDigital"
  /** QF-9042: erases part of a highlight, brush highlight, ink or underline. */
  | "eraser";
