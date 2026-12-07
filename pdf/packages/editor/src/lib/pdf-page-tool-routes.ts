/**
 * Canonical route mapping for public PDF workspace tools.
 *
 * The shared workspace uses internal tool IDs (add-page-numbers, add-watermark,
 * edit-metadata) that differ from their public-facing route slugs (page-numbers,
 * watermark-pdf, metadata). Groups 1-5 use matching slugs, but still live under
 * the public /products/pdf-tools/ route family.
 */

export const PDF_PAGE_TOOL_ROUTES: Record<string, string> = {
  "split-pdf": "/products/pdf-tools/split-pdf",
  "rotate-pdf": "/products/pdf-tools/rotate-pdf",
  "add-page-numbers": "/products/pdf-tools/page-numbers",
  "add-watermark": "/products/pdf-tools/watermark-pdf",
  "sign-pdf": "/products/pdf-tools/sign-pdf",
  "flatten-pdf": "/products/pdf-tools/flatten-pdf",
  "edit-metadata": "/products/pdf-tools/metadata",
};

export const PDF_GROUP_TOOL_ROUTES: Record<string, string> = {
  "compress-pdf": "/tools/compress",
  "repair-pdf": "/products/pdf-tools/repair-pdf",
  "linearize-pdf": "/products/pdf-tools/linearize-pdf",
  "protect-pdf": "/products/pdf-tools/protect-pdf",
  "unlock-pdf": "/products/pdf-tools/unlock-pdf",
  "merge-pdf": "/products/pdf-tools/merge-pdf",
  "organize-pdf": "/products/pdf-tools/organize-pdf",
  "image-to-pdf": "/products/pdf-tools/image-to-pdf",
  "word-to-pdf": "/products/pdf-tools/word-to-pdf",
  "excel-to-pdf": "/products/pdf-tools/excel-to-pdf",
  "powerpoint-to-pdf": "/products/pdf-tools/powerpoint-to-pdf",
  "text-to-pdf": "/products/pdf-tools/text-to-pdf",
  "markdown-to-pdf": "/products/pdf-tools/markdown-to-pdf",
  "csv-to-pdf": "/products/pdf-tools/csv-to-pdf",
  "json-to-pdf": "/products/pdf-tools/json-to-pdf",
  "svg-to-pdf": "/products/pdf-tools/svg-to-pdf",
  "html-to-pdf": "/products/pdf-tools/html-to-pdf",
  "url-to-pdf": "/products/pdf-tools/url-to-pdf",
  "pdf-to-images": "/products/pdf-tools/pdf-to-images",
  "pdf-to-text": "/products/pdf-tools/pdf-to-text",
  "pdf-to-markdown": "/products/pdf-tools/pdf-to-markdown",
  "pdf-to-json": "/products/pdf-tools/pdf-to-json",
  "pdf-to-epub": "/products/pdf-tools/pdf-to-epub",
  "pdf-to-word": "/products/pdf-tools/pdf-to-word",
  "ocr-pdf": "/products/pdf-tools/ocr-pdf",
  "pdf-table-extraction": "/products/pdf-tools/pdf-table-extraction",
  "pdf-to-excel": "/products/pdf-tools/pdf-to-excel",
  "pdfa-validation": "/products/pdf-tools/pdfa-validation",
  "pdf-signature-validation": "/products/pdf-tools/pdf-signature-validation",
  "pdf-to-powerpoint": "/products/pdf-tools/pdf-to-powerpoint",
  "pdf-to-html": "/products/pdf-tools/pdf-to-html",
  "pdfua-validation": "/products/pdf-tools/pdfua-validation",
  "pdf-to-chunks": "/products/pdf-tools/pdf-to-chunks",
  "crop-pdf": "/products/pdf-tools/crop-pdf",
  "scale-pdf": "/products/pdf-tools/scale-pdf",
  "n-up-pdf": "/products/pdf-tools/n-up-pdf",
  "sanitize-pdf": "/products/pdf-tools/sanitize-pdf",
  "redact-pdf": "/products/pdf-tools/redact-pdf",
  "pdfa-conversion": "/products/pdf-tools/pdfa-conversion",
};

export const PDF_WORKSPACE_TOOL_ROUTES: Record<string, string> = {
  ...PDF_PAGE_TOOL_ROUTES,
  ...PDF_GROUP_TOOL_ROUTES,
};

/** Route slug -> tool ID (reverse map). */
export const ROUTE_SLUG_TO_TOOL_ID: Record<string, string> = {
  "split-pdf": "split-pdf",
  "rotate-pdf": "rotate-pdf",
  "page-numbers": "add-page-numbers",
  "watermark-pdf": "add-watermark",
  "sign-pdf": "sign-pdf",
  "flatten-pdf": "flatten-pdf",
  "metadata": "edit-metadata",
};

export const GROUP_ROUTE_SLUG_TO_TOOL_ID: Record<string, string> = Object.fromEntries(
  Object.keys(PDF_GROUP_TOOL_ROUTES).map((slug) => [slug, slug]),
);

/** All route slugs that belong to the PDF Page Workspace group. */
export const PDF_PAGE_ROUTE_SLUGS = Object.keys(ROUTE_SLUG_TO_TOOL_ID);

/** All route slugs that belong to PDF workspace groups 1-5. */
export const PDF_GROUP_ROUTE_SLUGS = Object.keys(GROUP_ROUTE_SLUG_TO_TOOL_ID);

/** Check whether a route slug maps to a PDF Page Workspace tool. */
export function isPdfPageRouteSlug(slug: string): slug is keyof typeof ROUTE_SLUG_TO_TOOL_ID {
  return slug in ROUTE_SLUG_TO_TOOL_ID;
}

/** Check whether a route slug maps to one of PDF workspace groups 1-5. */
export function isPdfGroupRouteSlug(slug: string): slug is keyof typeof GROUP_ROUTE_SLUG_TO_TOOL_ID {
  return slug in GROUP_ROUTE_SLUG_TO_TOOL_ID;
}

/** Resolve a route slug to the internal tool ID, or null. */
export function pdfPageRouteToToolId(slug: string): string | null {
  return ROUTE_SLUG_TO_TOOL_ID[slug] ?? null;
}

/** Resolve a groups 1-5 route slug to the internal tool ID, or null. */
export function pdfGroupRouteToToolId(slug: string): string | null {
  return GROUP_ROUTE_SLUG_TO_TOOL_ID[slug] ?? null;
}

/** Get the canonical product route for a tool ID, or null. */
export function pdfToolIdToRoute(toolId: string): string | null {
  return PDF_WORKSPACE_TOOL_ROUTES[toolId] ?? null;
}
