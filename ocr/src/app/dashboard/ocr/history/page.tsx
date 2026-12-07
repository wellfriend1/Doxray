import { OcrHistoryView } from "@/components/dashboard/ocr/ocr-history-view";
import { pageRenderKey } from "@/lib/page-data/render-key";

export const metadata = { title: "OCR history" };
export const dynamic = "force-dynamic";

const one = (value: string | string[] | undefined) => (typeof value === "string" ? value : "");

/**
 * Past OCR jobs (architecture §14.1 item 5): `GET /api/ocr/v1/jobs` in keyset
 * pages, searched by file name (`?q=`), with re-download and delete. The
 * search and the cursor live in the URL, so a page can be shared and reloaded.
 */
export default async function OcrHistoryPage({ searchParams }: { searchParams: Promise<{ q?: string | string[]; cursor?: string | string[] }> }) {
  const { q, cursor } = await searchParams;
  const query = one(q).trim().slice(0, 200);
  const after = one(cursor);
  return <OcrHistoryView refreshKey={pageRenderKey()} query={query} cursor={/^[A-Za-z0-9_-]{1,512}$/.test(after) ? after : null} />;
}
