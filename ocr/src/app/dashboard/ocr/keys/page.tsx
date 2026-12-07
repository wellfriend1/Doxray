import { OcrKeysView } from "@/components/dashboard/ocr/ocr-keys-view";
import { pageRenderKey } from "@/lib/page-data/render-key";

export const metadata = { title: "OCR API keys" };
export const dynamic = "force-dynamic";

/** OCR API keys: create (shown once), list and revoke (/api/ocr/v1/keys). */
export default function OcrKeysPage() {
  return <OcrKeysView refreshKey={pageRenderKey()} />;
}
