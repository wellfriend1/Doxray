import { PageHeader } from "@/components/ui/page-header";
import styles from "@/components/customer-360-admin/workspace.module.css";
import { Alert } from "@/components/ui/alert";

/**
 * QF-3334: the OCR Admin pages while OCR is switched off on this server. The
 * core answers their reads with 404 while `WELLFRIEND_OCR_ENABLED` is off; the
 * Operations navigation still links them, so the owner sees why there is
 * nothing to show instead of a "Page not found".
 */
export function OcrSwitchedOff({ what }: { what: string }) {
  return (
    <>
      {/* Batch 17 (QF-3728): the page keeps its title when there is nothing to show. */}
      <PageHeader title={`${what[0].toUpperCase()}${what.slice(1)}`} description="OCR on this server." className={styles.header} />
      <div className="space-y-3" data-ui="ocr-switched-off">
        <Alert tone="warning">OCR is switched off on this server, so there is no {what} to show. It appears here once OCR is switched on.</Alert>
      </div>
    </>
  );
}
