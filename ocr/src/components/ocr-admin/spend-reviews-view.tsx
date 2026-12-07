"use client";

import * as React from "react";
import { useRouter } from "next/navigation";

import { SafeTable } from "@/components/platform-admin/facts";
import styles from "@/components/customer-360-admin/workspace.module.css";
import employees from "@/components/admin-console/employees/employees.module.css";
import { Button } from "@/components/ui/button";
import { FormField } from "@/components/ui/form-field";
import { OperationFeedback, type OperationFeedbackState } from "@/components/ui/operation-feedback";
import { PageDataFailure, PageDataSkeleton, usePageData } from "@/components/ui/page-data";
import { OcrSwitchedOff } from "@/components/ocr-admin/ocr-switched-off";
import { PageHeader } from "@/components/ui/page-header";
import { PendingAction } from "@/components/ui/pending-action";
import { Textarea } from "@/components/ui/textarea";
import { ocrSpendReviewsPage, type OcrSpendReview } from "@/lib/page-data/ocr-admin";

import { clearOcrSpendReview } from "./admin-writes";
import { OcrAdminTabs } from "./ocr-admin-tabs";

/**
 * `/admin/operations/ocr/spend-reviews`: the accounts the Wellfriend OCR
 * spend alert paused (architecture §16: AI cost per page above 3× the
 * mode's average), each held until the owner clears its review, and the
 * reviews cleared in the last 30 days. Clearing is the owner's governed
 * command (receipt and admin audit log); the account's jobs then run again.
 */
export function OcrSpendReviewsView({ refreshKey }: { refreshKey: string }) {
  const result = usePageData((signal) => ocrSpendReviewsPage({ signal }), "ocr-spend-reviews", refreshKey, "admin");
  const [selected, setSelected] = React.useState<OcrSpendReview | null>(null);
  if (result.status === "loading") return <PageDataSkeleton metrics={3} rows={6} label="Loading OCR spend reviews" />;
  if (result.status === "error") return <PageDataFailure error={result.error} retry={result.retry} what="OCR spend reviews" />;
  const data = result.data;
  if (data === null) return <OcrSwitchedOff what="OCR spend review" />;
  const account = (review: OcrSpendReview) => review.email ?? review.user_id;
  return (
    <>
      <PageHeader title="Wellfriend OCR spend reviews" description="Accounts whose AI cost per page ran above three times their mode's average. Their jobs wait, never fail, until the review is cleared." className={styles.header} />
      <OcrAdminTabs current="/admin/operations/ocr/spend-reviews" />
      <section className={styles.panel} aria-label="Paused accounts">
        <h2>Paused for review ({data.open.length})</h2>
        <SafeTable
          columns={["Account", "Paused", "Why", "Action"]}
          rows={data.open.map((review) => [
            account(review),
            review.paused_at ?? "—",
            review.note ?? "—",
            <Button key="clear" type="button" size="sm" variant="secondary" aria-pressed={selected?.user_id === review.user_id} onClick={() => setSelected(review)}>
              Clear review
            </Button>,
          ])}
        />
      </section>
      {selected && data.open.some((review) => review.user_id === selected.user_id) && (
        <ClearReviewForm key={selected.user_id} review={selected} label={account(selected)} onClose={() => setSelected(null)} />
      )}
      <section className={styles.panel} aria-label="Cleared reviews">
        <h2>Cleared in the last {data.cleared_days} days</h2>
        <SafeTable columns={["Account", "Cleared"]} rows={data.cleared.map((review) => [account(review), review.cleared_at ?? "—"])} />
      </section>
    </>
  );
}

function ClearReviewForm({ review, label, onClose }: { review: OcrSpendReview; label: string; onClose: () => void }) {
  const router = useRouter(), id = React.useId();
  const [reason, setReason] = React.useState("");
  const [pending, setPending] = React.useState(false);
  const [feedback, setFeedback] = React.useState<OperationFeedbackState | null>(null);
  // One request key per reason: a retry after an uncertain outcome replays it.
  const intent = React.useRef<{ reason: string; key: string } | null>(null);

  async function submit(event: React.FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const trimmed = reason.trim();
    if (trimmed.length < 10 || trimmed.length > 2000) { setFeedback({ tone: "error", title: "Not cleared", message: "Say why in 10 to 2,000 characters; the reason is kept in the audit log." }); return; }
    if (intent.current?.reason !== trimmed) intent.current = { reason: trimmed, key: crypto.randomUUID() };
    setPending(true); setFeedback(null);
    const outcome = await clearOcrSpendReview(review.user_id, { reason: trimmed, idempotencyKey: intent.current.key });
    setPending(false);
    if (outcome.ok) {
      setFeedback({ tone: "success", title: "Review cleared", message: `${label} runs OCR jobs again.` });
      router.refresh();
      return;
    }
    const uncertain = outcome.status === 0 || outcome.status >= 500;
    setFeedback({ tone: "error", title: uncertain ? "Outcome unknown" : "Not cleared", message: uncertain ? "Retry to send the same decision, or reload to see whether it was recorded." : outcome.message });
  }

  return (
    <form className={`${employees.form} ${styles.panel}`} aria-labelledby={`${id}-title`} onSubmit={submit}>
      <h2 id={`${id}-title`}>Clear the review of {label}</h2>
      <p>{review.note ?? "Paused by the spend alert."} The alert then measures this account only from tomorrow.</p>
      <fieldset disabled={pending} className={employees.form}>
        <FormField id={`${id}-reason`} label="Reason" helper="10 to 2,000 characters, kept in the admin audit log.">
          <Textarea id={`${id}-reason`} name="reason" value={reason} onChange={(event) => setReason(event.target.value)} minLength={10} maxLength={2000} required />
        </FormField>
      </fieldset>
      <div className={employees.decisions}>
        <PendingAction pending={pending} pendingLabel="Clearing the review">
          <Button type="submit" disabled={pending}>Clear review</Button>
        </PendingAction>
        <Button type="button" variant="ghost" disabled={pending} onClick={onClose}>Cancel</Button>
      </div>
      <OperationFeedback state={feedback} />
    </form>
  );
}
