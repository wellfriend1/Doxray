import { OcrJobView } from "@/components/dashboard/ocr/ocr-job-view";

export const metadata = { title: "OCR job" };
export const dynamic = "force-dynamic";

/** One OCR job: progress, results and (Extract) the review table; the browser view reads the Rust OCR API. */
export default async function OcrJobPage({ params }: { params: Promise<{ jobId: string }> }) {
  const { jobId } = await params;
  return <OcrJobView jobId={jobId} />;
}
