import { OcrSpendReviewsView } from "@/components/ocr-admin/spend-reviews-view";
import { pageRenderKey } from "@/lib/page-data/render-key";

export const dynamic = "force-dynamic";

/**
 * Wellfriend OCR spend reviews (docs/ocr/architecture.md §16): the static
 * shell; the list is read in the browser from the Rust core behind the
 * private Admin owner gate (`/api/admin/page-data/admin/pages/ocr/spend-reviews`)
 * and a review is cleared through `POST /api/admin/ocr/spend-reviews/{userId}/clear`.
 */
export default function OcrSpendReviewsPage() {
  return <OcrSpendReviewsView refreshKey={pageRenderKey()} />;
}
