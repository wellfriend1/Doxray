import { OcrModelsView } from "@/components/ocr-admin/models-view";
import { pageRenderKey } from "@/lib/page-data/render-key";

export const dynamic = "force-dynamic";

/**
 * QF-6400: the Wellfriend OCR AI model switch: the static shell; the model
 * registry and the switch are read in the browser from the Rust core behind
 * the private Admin owner gate (`/api/admin/page-data/admin/pages/ocr/models`)
 * and changed through `POST /api/admin/ocr/models` (audited).
 */
export default function OcrModelsPage() {
  return <OcrModelsView refreshKey={pageRenderKey()} />;
}
