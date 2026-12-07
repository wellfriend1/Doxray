-- Wellfriend OCR service gaps (docs/ocr/architecture.md §3.6, §3.7, §9.4,
-- §19.5): templates built from plain English, the hourly pending top-up
-- reconciliation, and plan payments that a refund or chargeback reverses.
-- Additive and idempotent, OCR tables only, no foreign key out of OCR
-- (§2.4.2), like `*_ocr_engine`.

-- ---------------------------------------------------------------------------
-- Templates from plain English (§9.4): a template made from a description is
-- `building` until the OCR worker's `build_schema` call and the schema rules
-- turn it `ready` (with its schema) or `failed` (with a public error code).
-- The worker leases builds like page tasks: one at a time per template, a
-- lease that expires, a bounded number of attempts.

ALTER TABLE "OcrTemplate" ADD COLUMN IF NOT EXISTS "status" TEXT NOT NULL DEFAULT 'ready';
ALTER TABLE "OcrTemplate" ADD COLUMN IF NOT EXISTS "description" TEXT;
ALTER TABLE "OcrTemplate" ADD COLUMN IF NOT EXISTS "errorCode" TEXT;
ALTER TABLE "OcrTemplate" ADD COLUMN IF NOT EXISTS "errorReason" TEXT;
ALTER TABLE "OcrTemplate" ADD COLUMN IF NOT EXISTS "buildAttempts" INTEGER NOT NULL DEFAULT 0;
ALTER TABLE "OcrTemplate" ADD COLUMN IF NOT EXISTS "buildAvailableAt" TIMESTAMP(3);
ALTER TABLE "OcrTemplate" ADD COLUMN IF NOT EXISTS "leaseOwner" TEXT;
ALTER TABLE "OcrTemplate" ADD COLUMN IF NOT EXISTS "leaseExpiresAt" TIMESTAMP(3);

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrTemplate_status_buildAvailableAt_idx" ON "OcrTemplate"("status", "buildAvailableAt");

-- A ready template holds a schema or questions; a building one holds its
-- description; a failed one its error code.
ALTER TABLE "OcrTemplate" DROP CONSTRAINT IF EXISTS "OcrTemplate_content_check";
ALTER TABLE "OcrTemplate" ADD CONSTRAINT "OcrTemplate_content_check"
  CHECK (("status" = 'ready' AND ("schema" IS NOT NULL OR cardinality("queries") > 0))
         OR ("status" = 'building' AND "description" IS NOT NULL)
         OR ("status" = 'failed' AND "errorCode" IS NOT NULL));
ALTER TABLE "OcrTemplate" DROP CONSTRAINT IF EXISTS "OcrTemplate_status_check";
ALTER TABLE "OcrTemplate" ADD CONSTRAINT "OcrTemplate_status_check"
  CHECK ("status" IN ('ready','building','failed') AND "buildAttempts" >= 0);

-- ---------------------------------------------------------------------------
-- The hourly reconciliation of pending top-ups (§19.5): when the provider was
-- last asked about a top-up whose webhook has not arrived.

ALTER TABLE "OcrTopUp" ADD COLUMN IF NOT EXISTS "reconciledAt" TIMESTAMP(3);

-- ---------------------------------------------------------------------------
-- Plan payments (§3.7): each confirmed browser-plan payment, so a refund or
-- chargeback of it reverses the period pages it paid for, exactly once.

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrPlanPayment" (
    "id" TEXT NOT NULL,
    "userId" TEXT NOT NULL,
    "planId" TEXT NOT NULL,
    "providerPaymentId" TEXT NOT NULL,
    "providerSubscriptionId" TEXT,
    "status" TEXT NOT NULL DEFAULT 'paid',
    "amountMinor" INTEGER NOT NULL,
    "currency" TEXT NOT NULL,
    "paidAt" TIMESTAMP(3) NOT NULL,
    "periodRef" TEXT,
    "refundedMinor" INTEGER NOT NULL DEFAULT 0,
    "pagesReversed" INTEGER NOT NULL DEFAULT 0,
    "providerRefundIds" TEXT[] DEFAULT ARRAY[]::TEXT[],
    "statusBeforeDispute" TEXT,
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" TIMESTAMP(3) NOT NULL,

    CONSTRAINT "OcrPlanPayment_pkey" PRIMARY KEY ("id")
);

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrPlanPayment_providerPaymentId_key" ON "OcrPlanPayment"("providerPaymentId");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrPlanPayment_userId_paidAt_idx" ON "OcrPlanPayment"("userId", "paidAt");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrPlanPayment_planId_paidAt_idx" ON "OcrPlanPayment"("planId", "paidAt");

ALTER TABLE "OcrPlanPayment" DROP CONSTRAINT IF EXISTS "OcrPlanPayment_values_check";
ALTER TABLE "OcrPlanPayment" ADD CONSTRAINT "OcrPlanPayment_values_check"
  CHECK ("status" IN ('paid','refunded','disputed','charged_back') AND "amountMinor" > 0
         AND "refundedMinor" >= 0 AND "refundedMinor" <= "amountMinor" AND "pagesReversed" >= 0);

-- ---------------------------------------------------------------------------
-- The page ledger: a refunded or charged-back plan payment reverses its
-- period's browser bucket like a top-up (REVERSAL), so a plan bucket may now
-- be over-spent by the pages reversed too.

ALTER TABLE "OcrPageBucket" DROP CONSTRAINT IF EXISTS "OcrPageBucket_pages_check";
ALTER TABLE "OcrPageBucket" ADD CONSTRAINT "OcrPageBucket_pages_check"
  CHECK ("pagesTotal" >= 0 AND "pagesUsed" >= 0 AND "pagesReserved" >= 0 AND "pagesReversed" >= 0
         AND "pagesUsed" + "pagesReserved" <= "pagesTotal" + "pagesReversed"
         AND ("pagesReversed" = 0 OR "source" IN ('topup','topup_bonus','plan')));
