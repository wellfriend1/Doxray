import { OcrMonitoringView } from "@/components/ocr-admin/monitoring-view";
import { pageRenderKey } from "@/lib/page-data/render-key";

export const dynamic = "force-dynamic";

const WINDOWS = new Set(["1", "7", "30", "90"]);

/**
 * Wellfriend OCR live monitoring (docs/ocr/architecture.md §17.4): the static
 * shell; the figures are read in the browser from the Rust core behind the
 * private Admin owner gate (`/api/admin/page-data/admin/pages/ocr/monitoring`).
 */
export default async function OcrMonitoringPage({ searchParams }: { searchParams: Promise<{ days?: string | string[] }> }) {
  const { days } = await searchParams;
  const window = typeof days === "string" && WINDOWS.has(days) ? Number(days) : 7;
  return <OcrMonitoringView days={window} refreshKey={pageRenderKey()} />;
}
