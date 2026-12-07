/**
 * The private Admin Wellfriend OCR pages, in tab order (QF-7100). One list: the page tabs
 * (`OcrAdminTabs`), the private Admin host's admission (`isRetiredPortalFrontend`) and the Admin page
 * search read it, so a new OCR page is admitted and found the moment it gets its tab. QF-6400 added the AI
 * models page to the tabs but not to the hand-written admission list, and Admin answered it 410 Gone.
 */
export const OCR_ADMIN_SECTION_LABEL = "Wellfriend OCR";

export const OCR_ADMIN_PAGES = [
  { href: "/admin/operations/ocr", label: "Monitoring" },
  { href: "/admin/operations/ocr/models", label: "AI models" },
  { href: "/admin/operations/ocr/routes", label: "Model routes" },
  { href: "/admin/operations/ocr/spend-reviews", label: "Spend reviews" },
] as const;

export type OcrAdminHref = (typeof OCR_ADMIN_PAGES)[number]["href"];

/** Whether `pathname` is one of the Wellfriend OCR Admin pages. */
export function isOcrAdminPage(pathname: string): boolean {
  return OCR_ADMIN_PAGES.some((page) => page.href === pathname);
}
