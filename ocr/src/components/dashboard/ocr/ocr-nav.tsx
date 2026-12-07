"use client";

import * as React from "react";
import { usePathname } from "next/navigation";

import { ToolIcon } from "@/components/tool-icons/tool-icon";
import { SectionPage } from "@/components/dashboard/section-page";
import { Alert } from "@/components/ui/alert";
import { getOcrHealth } from "@/lib/ocr/api";
import { availabilityBadge, productAvailability, withAvailabilityLabel } from "@/lib/product-availability";

/** The eyebrow of every OCR page header; the availability label comes from the shared source. */
export const OCR_EYEBROW = withAvailabilityLabel("Wellfriend OCR", "ocr");

export const OCR_BREADCRUMB = { label: "OCR", href: "/dashboard/ocr" } as const;

const SECTIONS = [
  { id: "upload", label: "Upload", href: "/dashboard/ocr" },
  { id: "history", label: "History", href: "/dashboard/ocr/history" },
  { id: "templates", label: "Templates", href: "/dashboard/ocr/templates" },
  { id: "usage", label: "Usage", href: "/dashboard/ocr/usage" },
  { id: "keys", label: "API keys", href: "/dashboard/ocr/keys" },
  { id: "webhooks", label: "Webhooks", href: "/dashboard/ocr/webhooks" },
] as const;

export type OcrSection = (typeof SECTIONS)[number]["id"];

/**
 * The status banner (architecture §15.4): shown on every OCR page while
 * `GET /health` says the engine is degraded, which the workers report while
 * a model's circuit breaker is open or the queue is paused after a provider
 * outage. Read once when the page opens.
 */
export function OcrDegradedBanner() {
  const [degraded, setDegraded] = React.useState(false);
  React.useEffect(() => {
    const controller = new AbortController();
    getOcrHealth({ signal: controller.signal }).then(
      (health) => setDegraded(health.degraded),
      () => undefined,
    );
    return () => controller.abort();
  }, []);
  if (!degraded) return null;
  return (
    <Alert tone="warning" role="status">
      Wellfriend OCR is running slower than usual. New jobs are still accepted and keep their pages; they finish once it recovers, and pages that can&apos;t be read are never charged.
    </Alert>
  );
}

/** The section a pathname belongs to: a job page belongs to History. */
export function ocrSectionOf(pathname: string): OcrSection {
  if (pathname.startsWith("/dashboard/ocr/jobs/")) return "history";
  return SECTIONS.find((section) => section.id !== "upload" && (pathname === section.href || pathname.startsWith(`${section.href}/`)))?.id ?? "upload";
}

/**
 * Every OCR page (QF-2830): the shared section page in `app/dashboard/ocr/layout.tsx`, so Upload, History,
 * Templates, Pages, API keys and Webhooks keep one header, one tab bar and one width; only the content under
 * the tabs changes. The status banner sits under the tabs of every page.
 */
export function OcrSectionFrame({ children }: { children: React.ReactNode }) {
  const pathname = usePathname() ?? "/dashboard/ocr";
  const current = ocrSectionOf(pathname);
  const badge = availabilityBadge(productAvailability("ocr"));
  return (
    <SectionPage
      section="ocr"
      // QF-2820: the OCR tool's own registry icon is the section's identity mark.
      leading={<ToolIcon tool="ocr" size={64} className="h-12 w-12 sm:h-16 sm:w-16" />}
      title="OCR"
      description="Turn scans, photos and PDFs into searchable text and checked data."
      chips={badge ? [badge] : undefined}
      breadcrumbs={[{ label: "Dashboard", href: "/dashboard" }, { label: OCR_BREADCRUMB.label }]}
      tabs={SECTIONS.map((section) => ({ href: section.href, label: section.label, active: section.id === current }))}
      tabsLabel="OCR sections"
      notice={<OcrDegradedBanner />}
    >
      {children}
    </SectionPage>
  );
}
