"use client";

import * as React from "react";
import Link from "next/link";

import { Facts, SafeTable } from "@/components/platform-admin/facts";
import styles from "@/components/customer-360-admin/workspace.module.css";
import { PageHeader } from "@/components/ui/page-header";
import { PageDataFailure, PageDataSkeleton, usePageData } from "@/components/ui/page-data";
import { OcrSwitchedOff } from "@/components/ocr-admin/ocr-switched-off";
import { ocrMicroUsd, ocrMonitoringPage, ocrRate, type OcrMonitoringGroup } from "@/lib/page-data/ocr-admin";

import { OcrAdminTabs } from "./ocr-admin-tabs";

const WINDOWS = [1, 7, 30, 90] as const;

/** The six §17.4 figures, then the volume and latency behind them. */
const FIGURES = ["Check pass", "Repair", "Fallback", "Refusal", "Failure", "Avg confidence", "Cost / page", "Calls", "Documents", "Pages", "Cost", "Avg latency"];

function figures(group: OcrMonitoringGroup): unknown[] {
  return [
    ocrRate(group.check_pass_rate),
    ocrRate(group.repair_rate),
    ocrRate(group.fallback_rate),
    ocrRate(group.refusal_rate),
    ocrRate(group.failure_rate),
    group.average_confidence === null ? "—" : group.average_confidence.toFixed(3),
    ocrMicroUsd(group.cost_per_page_micro_usd, true),
    group.calls,
    group.documents,
    group.pages,
    ocrMicroUsd(group.cost_micro_usd),
    group.average_latency_ms === null ? "—" : `${Math.round(group.average_latency_ms)} ms`,
  ];
}

/**
 * `/admin/operations/ocr`: Wellfriend OCR live monitoring (architecture
 * §17.4) per model and per document type over 1, 7, 30 or 90 days, with the
 * workers' engine status (§15.4) and the check-pass pages of the window.
 * Read-only; routes are edited on `/admin/operations/ocr/routes`.
 */
export function OcrMonitoringView({ days, refreshKey }: { days: number; refreshKey: string }) {
  const result = usePageData((signal) => ocrMonitoringPage(days, { signal }), `ocr-monitoring:${days}`, refreshKey, "admin");
  if (result.status === "loading") return <PageDataSkeleton metrics={3} rows={6} label="Loading OCR monitoring" />;
  if (result.status === "error") return <PageDataFailure error={result.error} retry={result.retry} what="OCR monitoring" />;
  const data = result.data;
  if (data === null) return <OcrSwitchedOff what="OCR monitoring" />;
  return (
    <>
      <PageHeader title="Wellfriend OCR monitoring" description="Every model call the OCR workers made, per model and per document type. Check pass, repair and confidence are per extracted document; fallback, refusal and failure are per call." className={styles.header} />
      <OcrAdminTabs current="/admin/operations/ocr" />
      <nav aria-label="Period" className={styles.panel}>
        {WINDOWS.map((window) => (
          <Link key={window} href={`/admin/operations/ocr?days=${window}`} aria-current={window === data.days ? "page" : undefined}>
            {window === 1 ? "Last day" : `Last ${window} days`}{window === data.days ? " (shown)" : ""}
          </Link>
        ))}
      </nav>
      <section className={styles.panel} aria-label="Engine status">
        <h2>Engine status</h2>
        <Facts source={{ "Engine": data.degraded ? "Degraded: customers see the slower-service banner" : "Normal", "Workers reporting": data.workers.length, "Window begins": data.since }} />
        <SafeTable columns={["Worker", "Status", "Open circuits", "Queue paused", "Reported"]} rows={data.workers.map((worker) => [worker.worker_id, worker.degraded ? "Degraded" : "Normal", worker.open_circuits, worker.paused ? "Paused" : "Leasing", worker.reported_at])} />
      </section>
      <section className={styles.panel} aria-label="Per model">
        <h2>Per model</h2>
        <SafeTable columns={["Model", ...FIGURES]} rows={data.models.map((model) => [<code key="model">{model.model}</code>, ...figures(model)])} />
      </section>
      <section className={styles.panel} aria-label="Per document type">
        <h2>Per document type</h2>
        <SafeTable columns={["Document type", ...FIGURES]} rows={data.document_types.map((type) => [type.document_type, ...figures(type)])} />
        <p>Document types come from Extract jobs; Read pages have none.</p>
      </section>
      <section className={styles.panel} aria-label="Check-pass pages">
        <h2>Check-pass pages</h2>
        <p>You are alerted once a day when a model's pass rate today is 2 points or more below its previous 7 days (with at least 50 documents today and 200 before).</p>
        <SafeTable columns={["Model", "Day", "Check pass", "Previous 7 days", "Documents", "Paged"]} rows={(data.quality_alerts ?? []).map((alert) => [<code key="model">{alert.model}</code>, alert.window_start.slice(0, 10), ocrRate(alert.check_pass_rate), ocrRate(alert.baseline_rate), `${alert.documents} / ${alert.baseline_documents}`, alert.paged_at])} />
      </section>
    </>
  );
}
