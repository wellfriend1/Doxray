import type { NativePdfEditablePage } from "@/components/document-editor/native-pdf-page-geometry";

export type PdfTextRun = Readonly<{
  selector: {
    pageNumber: number;
    contentStreamObject: { number: number; generation: number };
    operationIndex: number;
    expectedFontResource: string;
    expectedText: string;
  };
  operator: "Tj" | "TJ" | "'" | '"';
  fontSize: number | null;
  textMatrix: PdfMatrix | null;
  boundingBox: PdfBox | null;
  fontMetricsSource: "PDF_WIDTHS_FONT_DESCRIPTOR" | null;
  reflowEligible: boolean;
  styleEligible?: boolean;
  encodedByteLength: number;
}>;

export type PdfEditableImage = Readonly<{
  selector: {
    imageObject: { number: number; generation: number };
    expectedStreamSha256: string;
    expectedWidth: number;
    expectedHeight: number;
  };
  width: number;
  height: number;
  colorSpace: string | null;
  bitsPerComponent: number | null;
  filters: string[];
  usages: ReadonlyArray<{ pageNumber: number; resourceName: string }>;
}>;

export type PdfMatrix = Readonly<{ a: number; b: number; c: number; d: number; e: number; f: number }>;
export type PdfNormalizedCrop = Readonly<{ left: number; bottom: number; right: number; top: number }>;
export type PdfImageOpacityState = Readonly<{
  value: number;
  resourceName: string;
  extGStateObject: { number: number; generation: number };
}>;

export type PdfEditableImagePlacement = Readonly<{
  selector: {
    pageNumber: number;
    contentStreamObject: { number: number; generation: number };
    matrixOperationIndex: number;
    drawOperationIndex: number;
    expectedResourceName: string;
    expectedImageObject: { number: number; generation: number };
    expectedMatrix: PdfMatrix;
    expectedCrop: PdfNormalizedCrop | null;
    expectedOpacity: PdfImageOpacityState | null;
  };
  matrix: PdfMatrix;
  crop: PdfNormalizedCrop | null;
  opacity: number;
}>;

export type PdfRgbColor = Readonly<{ red: number; green: number; blue: number }>;
export const DEFAULT_PDF_COLOR_HEX = "#000000" as const;

export type PdfEditableVectorPath = Readonly<{
  selector: {
    pageNumber: number;
    contentStreamObject: { number: number; generation: number };
    startOperationIndex: number;
    endOperationIndex: number;
    expectedOperationsSha256: string;
    expectedTransform: PdfMatrix | null;
    expectedFillColor: PdfRgbColor | null;
    expectedStrokeColor: PdfRgbColor | null;
    expectedPaintOperator: "f" | "F" | "f*" | "S" | "s" | "B" | "B*" | "b" | "b*";
  };
  transform: PdfMatrix;
  bounds: { left: number; bottom: number; right: number; top: number };
  fillColor: PdfRgbColor | null;
  strokeColor: PdfRgbColor | null;
  paintOperator: string;
  supportsFill: boolean;
  supportsStroke: boolean;
}>;

export type PdfBox = Readonly<{ left: number; bottom: number; right: number; top: number }>;
export type PdfLinkTarget =
  | Readonly<{ kind: "EXTERNAL_URL"; url: string }>
  | Readonly<{ kind: "INTERNAL_PAGE"; pageNumber: number }>;
export type PdfLinkSelector = Readonly<{
  pageNumber: number;
  pageObject: { number: number; generation: number };
  annotationObject: { number: number; generation: number };
  annotationIndex: number;
  expectedAnnotationSha256: string;
  expectedRectangle: PdfBox;
  expectedTarget: PdfLinkTarget;
}>;
export type PdfLinkPageSelector = Readonly<{
  pageNumber: number;
  pageObject: { number: number; generation: number };
  annotationsObject: { number: number; generation: number } | null;
  expectedAnnotationsSha256: string;
}>;
export type PdfEditableLink = Readonly<{
  selector: PdfLinkSelector;
  rectangle: PdfBox;
  target: PdfLinkTarget;
}>;
export type PdfEditableLinkPage = Readonly<{
  selector: PdfLinkPageSelector;
  annotationCount: number;
  linkCount: number;
}>;

export type PdfPoint = Readonly<{ x: number; y: number }>;
export type PdfQuadPoints = Readonly<{
  x1: number; y1: number; x2: number; y2: number;
  x3: number; y3: number; x4: number; y4: number;
}>;
export type PdfAnnotationKind = "TEXT" | "HIGHLIGHT" | "UNDERLINE" | "STRIKEOUT" | "INK" | "RECTANGLE" | "ARROW" | "STAMP";
export type PdfAnnotationSpec = Readonly<{
  kind: PdfAnnotationKind;
  rectangle: PdfBox;
  contents: string;
  color: PdfRgbColor;
  opacity: number;
  quadPoints: PdfQuadPoints[];
  inkPaths: PdfPoint[][];
  lineStart: PdfPoint | null;
  lineEnd: PdfPoint | null;
  stampName: "APPROVED" | "DRAFT" | "FINAL" | "CONFIDENTIAL" | null;
}>;
export type PdfAnnotationPageSelector = Readonly<{
  pageNumber: number;
  pageObject: { number: number; generation: number };
  annotationsObject: { number: number; generation: number } | null;
  expectedAnnotationsSha256: string;
}>;
export type PdfAnnotationSelector = Readonly<{
  pageNumber: number;
  pageObject: { number: number; generation: number };
  annotationObject: { number: number; generation: number };
  appearanceObject: { number: number; generation: number };
  annotationIndex: number;
  expectedAnnotationSha256: string;
  expectedAppearanceSha256: string;
  expectedSpec: PdfAnnotationSpec;
}>;
export type PdfEditableAnnotation = Readonly<{
  selector: PdfAnnotationSelector;
  spec: PdfAnnotationSpec;
}>;
export type PdfEditableAnnotationPage = Readonly<{
  selector: PdfAnnotationPageSelector;
  annotationCount: number;
  editableAnnotationCount: number;
}>;

export type PdfMetadataSpec = Readonly<{
  title: string | null;
  author: string | null;
  subject: string | null;
  keywords: string[];
}>;
export type PdfMetadataSelector = Readonly<{
  catalogObject: { number: number; generation: number };
  infoLocation: "ABSENT" | "TRAILER_DICTIONARY" | "INDIRECT_OBJECT";
  infoObject: { number: number; generation: number } | null;
  expectedInfoSha256: string | null;
  xmpState: "ABSENT" | "WELLFRIEND_OWNED" | "FOREIGN_READ_ONLY";
  xmpObject: { number: number; generation: number } | null;
  expectedXmpSha256: string | null;
}>;
export type PdfEditableMetadata = Readonly<{
  selector: PdfMetadataSelector;
  values: PdfMetadataSpec;
  canSyncXmp: boolean;
}>;

export type PdfBookmarkTreeSelector = Readonly<{
  catalogObject: { number: number; generation: number };
  outlinesObject: { number: number; generation: number } | null;
  expectedTreeSha256: string;
}>;
export type PdfBookmarkSelector = Readonly<{
  tree: PdfBookmarkTreeSelector;
  outlineObject: { number: number; generation: number };
  parentObject: { number: number; generation: number };
  siblingIndex: number;
  expectedItemSha256: string;
  expectedTitle: string;
  expectedTarget: PdfLinkTarget;
}>;
export type PdfEditableBookmark = Readonly<{
  selector: PdfBookmarkSelector;
  title: string;
  target: PdfLinkTarget;
  depth: number;
  siblingIndex: number;
  childCount: number;
}>;
export type PdfEditableBookmarkTree = Readonly<{
  selector: PdfBookmarkTreeSelector;
  bookmarkCount: number;
}>;

export type PdfFormFieldKind = "TEXT" | "CHECKBOX" | "RADIO" | "DROPDOWN" | "SIGNATURE";
export type PdfFormCreationSelector = Readonly<{
  catalogObject: { number: number; generation: number };
  acroFormObject: { number: number; generation: number } | null;
  expectedFormSha256: string | null;
}>;
export type PdfFormFieldSelector = Readonly<{
  form: {
    catalogObject: { number: number; generation: number };
    acroFormObject: { number: number; generation: number };
    expectedFormSha256: string;
  };
  fieldObject: { number: number; generation: number };
  expectedFieldSha256: string;
  expectedName: string;
  expectedKind: PdfFormFieldKind;
  expectedValue: string | null;
}>;
export type PdfFormWidgetSelector = Readonly<{
  widgetObject: { number: number; generation: number };
  expectedPageNumber: number;
  expectedPageObject: { number: number; generation: number };
  expectedRectangle: PdfBox;
}>;
export type PdfEditableFormWidget = Readonly<{
  selector: PdfFormWidgetSelector;
  rectangle: PdfBox;
}>;
export type PdfEditableFormField = Readonly<{
  selector: PdfFormFieldSelector;
  name: string;
  label: string | null;
  kind: PdfFormFieldKind;
  value: string | null;
  options: string[];
  optionsEditable: boolean;
  appearanceValid: boolean;
  appearanceRepairable: boolean;
  required: boolean;
  readOnly: boolean;
  valueEditable: boolean;
  pageNumber: number;
  rectangle: PdfBox;
  widgetObjects: ReadonlyArray<{ number: number; generation: number }>;
  widgets: ReadonlyArray<PdfEditableFormWidget>;
}>;

export type NativePdfSessionResponse = Readonly<{
  session?: {
    id: string;
    status: string;
    expiresAt: string;
    allowedOperations: unknown;
    signatureState: unknown;
  };
  inspection?: {
    pageCount: number;
    objectCount: number;
    editableTextRuns: PdfTextRun[];
    editableTextRunsTruncated: boolean;
    unsupportedTextShowOperations: number;
    editableImages: PdfEditableImage[];
    editableImagesTruncated: boolean;
    unsupportedImages: number;
    editableImagePlacements: PdfEditableImagePlacement[];
    editableImagePlacementsTruncated: boolean;
    unsupportedImagePlacements: number;
    editableVectorPaths: PdfEditableVectorPath[];
    editableVectorPathsTruncated: boolean;
    unsupportedVectorPathGroups: number;
    editableLinks: PdfEditableLink[];
    editableLinksTruncated: boolean;
    editableLinkPages: PdfEditableLinkPage[];
    unsupportedLinks: number;
    unsupportedLinkPages: number;
    editableAnnotations: PdfEditableAnnotation[];
    editableAnnotationsTruncated: boolean;
    editableAnnotationPages: PdfEditableAnnotationPage[];
    unsupportedAnnotations: number;
    unsupportedAnnotationPages: number;
    editableMetadata: PdfEditableMetadata | null;
    unsupportedMetadata: number;
    editableBookmarkTree: PdfEditableBookmarkTree | null;
    editableBookmarks: PdfEditableBookmark[];
    editableBookmarksTruncated: boolean;
    unsupportedBookmarks: number;
    editableFormFields: PdfEditableFormField[];
    editableFormFieldsTruncated: boolean;
    unsupportedFormFields: number;
    formCreation: PdfFormCreationSelector | null;
    editablePages: NativePdfEditablePage[];
    unsupportedPageGeometries: number;
    signatures: { count: number; hasByteRangeCount: number; requiresInvalidationConfirmation: boolean };
  };
  domainCode?: string;
}>;

export type ReplacementResponse = Readonly<{
  version?: { id: string; versionNumber: number; sha256: string; sizeBytes: string; pageCount: number | null };
  validation?: Record<string, boolean>;
  signatureEffect?: string;
  domainCode?: string;
}>;

export function nativePdfClientKey(prefix: string) {
  return `${prefix}_${crypto.randomUUID().replaceAll("-", "")}`;
}

export function nativePdfTextRunKey(run: PdfTextRun) {
  const object = run.selector.contentStreamObject;
  return `${run.selector.pageNumber}:${object.number}:${object.generation}:${run.selector.operationIndex}`;
}

export function formatPdfRunLabel(run: PdfTextRun) {
  const text = run.selector.expectedText.trim().replaceAll(/\s+/g, " ");
  return text || "Empty text run";
}
