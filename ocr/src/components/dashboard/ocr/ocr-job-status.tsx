import { Badge } from "@/components/ui/badge";
import { ocrStatusLabel } from "@/lib/ocr/formats";

const VARIANT: Record<string, "success" | "warning" | "danger" | "info" | "neutral"> = {
  queued: "neutral",
  running: "info",
  completed: "success",
  partially_completed: "warning",
  failed: "danger",
  canceled: "neutral",
};

/** A job's status as a labelled badge (text, not colour alone). */
export function OcrJobStatusBadge({ status }: { status: string }) {
  return <Badge variant={VARIANT[status] ?? "neutral"}>{ocrStatusLabel(status)}</Badge>;
}
