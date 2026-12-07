import { DashboardSectionContentLoading } from "@/components/dashboard/dashboard-route-frame";

// A tab's content while it loads, under the OCR header and tabs that stay in place (QF-2830).
export default function OcrLoading() {
  return <DashboardSectionContentLoading label="Loading OCR" />;
}
