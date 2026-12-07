import { OcrUploadView } from "@/components/dashboard/ocr/ocr-upload-view";
import { pageRenderKey } from "@/lib/page-data/render-key";

export const metadata = { title: "OCR" };
export const dynamic = "force-dynamic";

/**
 * Wellfriend OCR in the dashboard (docs/ocr/architecture.md §14). The pages
 * live under `/dashboard/ocr` rather than `/ocr` so they share the signed-in
 * dashboard shell, sidebar and loading frames; the browser view calls the
 * Rust OCR API (/api/ocr/v1) with the session.
 */
export default async function OcrPage({ searchParams }: { searchParams: Promise<{ template?: string | string[] }> }) {
  // `?template=` (from the templates page) opens the form in Extract with that template chosen.
  const { template } = await searchParams;
  const templateId = typeof template === "string" && /^[A-Za-z0-9_-]{1,128}$/.test(template) ? template : null;
  return <OcrUploadView refreshKey={pageRenderKey()} templateId={templateId} />;
}
