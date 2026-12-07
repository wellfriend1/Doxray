import { RouteTabs } from "@/components/ui/route-tabs";
import { OCR_ADMIN_PAGES, OCR_ADMIN_SECTION_LABEL, type OcrAdminHref } from "@/lib/ocr/admin-pages";

/** The private Admin Wellfriend OCR pages, one tab each (QF-7100: the list the proxy admits). */
export function OcrAdminTabs({ current }: { current: OcrAdminHref }) {
  return <RouteTabs label={OCR_ADMIN_SECTION_LABEL} tabs={OCR_ADMIN_PAGES.map((tab) => ({ ...tab, active: tab.href === current }))} />;
}
