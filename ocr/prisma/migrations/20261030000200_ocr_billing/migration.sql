-- Wellfriend OCR page purchases (docs/ocr/architecture.md §2.2, §3.1, §3.6,
-- §3.7, §19.5): top-ups, the browser plan, the top-up tier table and the
-- inbound payment events, in a migration of their own. Additive and
-- idempotent. No foreign key leaves the OCR tables and no other table is
-- touched: the only outside reference is the plain "userId" column
-- (architecture §2.4.2), so the whole set can be dropped on its own.
--
-- The page ledger gains one entry type, REVERSAL (a refund or chargeback of a
-- top-up takes its pages back). A reversal may leave a top-up bucket with
-- fewer pages than it has already used; the account is then restricted until
-- the deficit is repaid by the next top-up (architecture §3.7).

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrTopUpTier" (
    "id" TEXT NOT NULL,
    "minUsd" INTEGER NOT NULL,
    "pages" INTEGER NOT NULL,
    "active" BOOLEAN NOT NULL DEFAULT true,
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" TIMESTAMP(3) NOT NULL,

    CONSTRAINT "OcrTopUpTier_pkey" PRIMARY KEY ("id")
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrTopUp" (
    "id" TEXT NOT NULL,
    "userId" TEXT NOT NULL,
    "status" TEXT NOT NULL DEFAULT 'pending',
    "mode" TEXT NOT NULL,
    "tierMinUsd" INTEGER NOT NULL,
    "tierPages" INTEGER NOT NULL,
    "usdAmount" INTEGER NOT NULL,
    "amountMinor" INTEGER NOT NULL,
    "currency" TEXT NOT NULL,
    "basePages" INTEGER NOT NULL,
    "bonusPages" INTEGER NOT NULL,
    "idempotencyKey" TEXT NOT NULL,
    "providerCheckoutId" TEXT,
    "providerPaymentId" TEXT,
    "refundedMinor" INTEGER NOT NULL DEFAULT 0,
    "basePagesReversed" INTEGER NOT NULL DEFAULT 0,
    "bonusPagesReversed" INTEGER NOT NULL DEFAULT 0,
    "providerRefundIds" TEXT[] DEFAULT ARRAY[]::TEXT[],
    "statusBeforeDispute" TEXT,
    "failureCode" TEXT,
    "paidAt" TIMESTAMP(3),
    "failedAt" TIMESTAMP(3),
    "refundedAt" TIMESTAMP(3),
    "disputedAt" TIMESTAMP(3),
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" TIMESTAMP(3) NOT NULL,

    CONSTRAINT "OcrTopUp_pkey" PRIMARY KEY ("id")
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrPlanSubscription" (
    "id" TEXT NOT NULL,
    "userId" TEXT NOT NULL,
    "status" TEXT NOT NULL DEFAULT 'pending',
    "mode" TEXT NOT NULL,
    "idempotencyKey" TEXT NOT NULL,
    "providerCheckoutId" TEXT,
    "providerSubscriptionId" TEXT,
    "pagesPerPeriod" INTEGER NOT NULL DEFAULT 5000,
    "amountMinor" INTEGER,
    "currency" TEXT,
    "currentPeriodStart" TIMESTAMP(3),
    "currentPeriodEnd" TIMESTAMP(3),
    "nextRenewalAt" TIMESTAMP(3),
    "cancelAtPeriodEnd" BOOLEAN NOT NULL DEFAULT false,
    "cancelledAt" TIMESTAMP(3),
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" TIMESTAMP(3) NOT NULL,

    CONSTRAINT "OcrPlanSubscription_pkey" PRIMARY KEY ("id")
);

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrBillingEvent" (
    "id" TEXT NOT NULL,
    "provider" TEXT NOT NULL DEFAULT 'dodo',
    "providerEventId" TEXT NOT NULL,
    "type" TEXT NOT NULL,
    "userId" TEXT,
    "topUpId" TEXT,
    "planId" TEXT,
    "outcome" TEXT NOT NULL DEFAULT 'received',
    "reason" TEXT,
    "payloadSha256" TEXT NOT NULL,
    "receivedAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "processedAt" TIMESTAMP(3),

    CONSTRAINT "OcrBillingEvent_pkey" PRIMARY KEY ("id")
);

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrTopUpTier_minUsd_key" ON "OcrTopUpTier"("minUsd");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrTopUp_providerCheckoutId_key" ON "OcrTopUp"("providerCheckoutId");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrTopUp_providerPaymentId_key" ON "OcrTopUp"("providerPaymentId");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrTopUp_userId_idempotencyKey_key" ON "OcrTopUp"("userId", "idempotencyKey");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrTopUp_userId_createdAt_idx" ON "OcrTopUp"("userId", "createdAt");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrTopUp_status_createdAt_idx" ON "OcrTopUp"("status", "createdAt");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrPlanSubscription_providerCheckoutId_key" ON "OcrPlanSubscription"("providerCheckoutId");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrPlanSubscription_providerSubscriptionId_key" ON "OcrPlanSubscription"("providerSubscriptionId");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrPlanSubscription_userId_idempotencyKey_key" ON "OcrPlanSubscription"("userId", "idempotencyKey");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrPlanSubscription_userId_createdAt_idx" ON "OcrPlanSubscription"("userId", "createdAt");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrBillingEvent_providerEventId_key" ON "OcrBillingEvent"("providerEventId");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrBillingEvent_userId_receivedAt_idx" ON "OcrBillingEvent"("userId", "receivedAt");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrBillingEvent_outcome_receivedAt_idx" ON "OcrBillingEvent"("outcome", "receivedAt");


-- ---------------------------------------------------------------------------
-- Value sets. Money is integer minor units; pages are integers.

ALTER TABLE "OcrTopUpTier" DROP CONSTRAINT IF EXISTS "OcrTopUpTier_values_check";
ALTER TABLE "OcrTopUpTier" ADD CONSTRAINT "OcrTopUpTier_values_check"
  CHECK ("minUsd" >= 3 AND "minUsd" <= 500 AND "pages" >= "minUsd" * 1000);

ALTER TABLE "OcrTopUp" DROP CONSTRAINT IF EXISTS "OcrTopUp_status_check";
ALTER TABLE "OcrTopUp" ADD CONSTRAINT "OcrTopUp_status_check"
  CHECK ("status" IN ('pending','paid','failed','refunded','disputed','charged_back') AND "mode" IN ('test','live'));
ALTER TABLE "OcrTopUp" DROP CONSTRAINT IF EXISTS "OcrTopUp_amounts_check";
ALTER TABLE "OcrTopUp" ADD CONSTRAINT "OcrTopUp_amounts_check"
  CHECK ("usdAmount" >= 3 AND "usdAmount" <= 500 AND "amountMinor" > 0 AND "basePages" = "usdAmount" * 1000 AND "bonusPages" >= 0
         AND "refundedMinor" >= 0 AND "refundedMinor" <= "amountMinor"
         AND "basePagesReversed" >= 0 AND "basePagesReversed" <= "basePages"
         AND "bonusPagesReversed" >= 0 AND "bonusPagesReversed" <= "bonusPages");

ALTER TABLE "OcrPlanSubscription" DROP CONSTRAINT IF EXISTS "OcrPlanSubscription_status_check";
ALTER TABLE "OcrPlanSubscription" ADD CONSTRAINT "OcrPlanSubscription_status_check"
  CHECK ("status" IN ('pending','active','on_hold','cancelled','expired','failed') AND "mode" IN ('test','live') AND "pagesPerPeriod" > 0);

ALTER TABLE "OcrBillingEvent" DROP CONSTRAINT IF EXISTS "OcrBillingEvent_outcome_check";
ALTER TABLE "OcrBillingEvent" ADD CONSTRAINT "OcrBillingEvent_outcome_check"
  CHECK ("outcome" IN ('received','processed','ignored','failed','review'));

-- ---------------------------------------------------------------------------
-- The page ledger: REVERSAL (stored negative, like EXPIRE) and the one
-- exception to used + reserved <= total, a reversed top-up bucket. A bucket
-- counts the pages reversals took from it, and may be over-spent by at most
-- that many: a raw update can still never invent a balance.

ALTER TABLE "OcrPageBucket" ADD COLUMN IF NOT EXISTS "pagesReversed" INTEGER NOT NULL DEFAULT 0;

ALTER TABLE "OcrLedgerEntry" DROP CONSTRAINT IF EXISTS "OcrLedgerEntry_type_check";
ALTER TABLE "OcrLedgerEntry" ADD CONSTRAINT "OcrLedgerEntry_type_check"
  CHECK ("type" IN ('GRANT','RESERVE','COMMIT','RELEASE','TOPUP','TOPUP_BONUS','REFUND','EXPIRE','ADJUST','REVERSAL'));
ALTER TABLE "OcrLedgerEntry" DROP CONSTRAINT IF EXISTS "OcrLedgerEntry_pages_check";
ALTER TABLE "OcrLedgerEntry" ADD CONSTRAINT "OcrLedgerEntry_pages_check" CHECK (
  ("type" IN ('GRANT','TOPUP','TOPUP_BONUS','RESERVE','COMMIT','RELEASE','REFUND') AND "pages" > 0)
  OR ("type" IN ('EXPIRE','REVERSAL') AND "pages" < 0)
  OR ("type" = 'ADJUST' AND "pages" <> 0));

ALTER TABLE "OcrPageBucket" DROP CONSTRAINT IF EXISTS "OcrPageBucket_pages_check";
ALTER TABLE "OcrPageBucket" ADD CONSTRAINT "OcrPageBucket_pages_check"
  CHECK ("pagesTotal" >= 0 AND "pagesUsed" >= 0 AND "pagesReserved" >= 0 AND "pagesReversed" >= 0
         AND "pagesUsed" + "pagesReserved" <= "pagesTotal" + "pagesReversed"
         AND ("pagesReversed" = 0 OR "source" IN ('topup','topup_bonus')));

-- ---------------------------------------------------------------------------
-- The default top-up tiers (architecture §3.1). A tier row is configuration:
-- it changes without a deploy, and every OcrTopUp keeps the tier it was
-- bought at.

INSERT INTO "OcrTopUpTier" ("id", "minUsd", "pages", "active", "createdAt", "updatedAt") VALUES
  ('ocrtier_usd3', 3, 3000, true, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP),
  ('ocrtier_usd10', 10, 11000, true, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP),
  ('ocrtier_usd30', 30, 35000, true, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP),
  ('ocrtier_usd50', 50, 75000, true, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)
ON CONFLICT ("minUsd") DO NOTHING;
