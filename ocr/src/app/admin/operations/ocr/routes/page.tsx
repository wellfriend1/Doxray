import { OcrRoutesView } from "@/components/ocr-admin/routes-view";
import { pageRenderKey } from "@/lib/page-data/render-key";

export const dynamic = "force-dynamic";

/**
 * The Wellfriend OCR model-route editor (docs/ocr/architecture.md §7.1): the
 * static shell; the table is read in the browser from the Rust core behind
 * the private Admin owner gate (`/api/admin/page-data/admin/pages/ocr/routes`)
 * and saved through `POST /api/admin/ocr/routes`.
 */
export default function OcrRoutesPage() {
  return <OcrRoutesView refreshKey={pageRenderKey()} />;
}
