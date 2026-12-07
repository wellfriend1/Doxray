import { OcrWebhooksView } from "@/components/dashboard/ocr/ocr-webhooks-view";
import { pageRenderKey } from "@/lib/page-data/render-key";

export const metadata = { title: "OCR webhooks" };
export const dynamic = "force-dynamic";

/** OCR webhook endpoints: create (secret shown once), list and delete (/api/ocr/v1/webhooks). */
export default function OcrWebhooksPage() {
  return <OcrWebhooksView refreshKey={pageRenderKey()} />;
}
