import { OcrTemplatesView } from "@/components/dashboard/ocr/ocr-templates-view";
import { pageRenderKey } from "@/lib/page-data/render-key";

export const metadata = { title: "OCR templates" };
export const dynamic = "force-dynamic";

/** Saved Extract templates: described in plain English or as questions, built, viewed and deleted (/api/ocr/v1/templates). */
export default function OcrTemplatesPage() {
  return <OcrTemplatesView refreshKey={pageRenderKey()} />;
}
