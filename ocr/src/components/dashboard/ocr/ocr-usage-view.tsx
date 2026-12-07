"use client";

import { Coins, FileStack, Receipt } from "lucide-react";
import Link from "next/link";

import { OcrUsageChart } from "@/components/dashboard/ocr/ocr-usage-chart";
import { OcrReadFailure, OcrUnavailable } from "@/components/dashboard/ocr/ocr-states";
import { SummaryMetric, SummaryStrip, WorkPanel } from "@/components/dashboard/primitives";
import { SectionContentSkeleton, SectionPageSection } from "@/components/dashboard/section-page";
import { usePageData } from "@/components/ui/page-data";
import { getOcrUsage, type OcrUsage } from "@/lib/ocr/api";
import { isOcrUnavailable } from "@/lib/ocr/errors";
import { OCR_BILLING_SENTENCE, OCR_CREDITS_HREF, OCR_JOB_PRICE } from "@/lib/ocr/price";

const count = (value: number) => value.toLocaleString("en-US");

async function usageRead(signal: AbortSignal): Promise<{ usage: OcrUsage } | { unavailable: true }> {
  try {
    return { usage: await getOcrUsage({ signal }) };
  } catch (error) {
    if (isOcrUnavailable(error)) return { unavailable: true };
    throw error;
  }
}

function Usage({ usage }: { usage: OcrUsage }) {
  return (
    <>
      <SummaryStrip cols={3}>
        <SummaryMetric icon={FileStack} label="Pages read this month" value={count(usage.pages_used_this_month)} tone="brand" />
        <SummaryMetric icon={Coins} label="Billed in" value="Plan credits" hint="Like every tool" />
        <SummaryMetric icon={Receipt} label="Price per job" value={OCR_JOB_PRICE.value} hint={OCR_JOB_PRICE.hint} />
      </SummaryStrip>
      <OcrUsageChart />
      <WorkPanel title="How OCR is billed" eyebrow="Credits from your plan">
        <p className="font-ui text-[13px] font-semibold leading-5 text-[var(--text-secondary)]">
          {OCR_BILLING_SENTENCE} Blank pages and pages that can&apos;t be read are never charged, and a job that fails on our side is not charged.{" "}
          <Link href={OCR_CREDITS_HREF} className="font-bold underline underline-offset-2">See your credits</Link>
        </p>
      </WorkPanel>
    </>
  );
}

/** `/dashboard/ocr/usage`: pages read, by day, and how OCR is billed (in plan credits, QF-3240). */
export function OcrUsageView({ refreshKey }: { refreshKey: string }) {
  const result = usePageData(usageRead, "ocr-usage", refreshKey);
  return (
    <SectionPageSection title="Usage" description="The pages OCR read for you. OCR is billed in credits from your plan, like every tool.">
      {result.status === "loading" ? (
        <SectionContentSkeleton heading={false} metrics={3} rows={4} label="Loading your OCR usage" />
      ) : result.status === "error" ? (
        <OcrReadFailure error={result.error} retry={result.retry} what="your OCR usage" />
      ) : "unavailable" in result.data ? (
        <OcrUnavailable />
      ) : (
        <Usage usage={result.data.usage} />
      )}
    </SectionPageSection>
  );
}
