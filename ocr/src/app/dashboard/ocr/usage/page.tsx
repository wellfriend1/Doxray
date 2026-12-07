import { OcrUsageView } from "@/components/dashboard/ocr/ocr-usage-view";
import { pageRenderKey } from "@/lib/page-data/render-key";

export const metadata = { title: "OCR usage" };
export const dynamic = "force-dynamic";

/** Pages OCR read, and how OCR is billed: in plan credits (GET /api/ocr/v1/usage). */
export default function OcrUsagePage() {
  return <OcrUsageView refreshKey={pageRenderKey()} />;
}
