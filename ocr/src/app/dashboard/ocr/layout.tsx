import type { ReactNode } from "react";

import { OcrSectionFrame } from "@/components/dashboard/ocr/ocr-nav";

/**
 * Every OCR page in one section page (QF-2830): the header and the Upload,
 * History, Templates, Pages, API keys and Webhooks tabs stay mounted while a
 * tab's page loads below them, so switching tabs never moves or resizes them.
 */
export default function OcrLayout({ children }: { children: ReactNode }) {
  return <OcrSectionFrame>{children}</OcrSectionFrame>;
}
