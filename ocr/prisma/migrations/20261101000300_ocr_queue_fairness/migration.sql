-- Wellfriend OCR queue fairness, the free tier's cost cap and spend alerts,
-- and the free grant's identity signals (docs/ocr/architecture.md §13.5,
-- §15.2, §16). Additive and idempotent, OCR tables only, no foreign key out of
-- OCR (§2.4.2), like `*_ocr_engine`.

-- ---------------------------------------------------------------------------
-- Pages per minute (§13.5): when each task was first leased. The lease counts
-- the page tasks a person started in the last minute; a task still waiting
-- for its turn has none (the stuck-job sweeper leaves its job alone).

ALTER TABLE "OcrPageTask" ADD COLUMN IF NOT EXISTS "firstLeasedAt" TIMESTAMP(3);

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrPageTask_firstLeasedAt_idx" ON "OcrPageTask"("firstLeasedAt");

-- ---------------------------------------------------------------------------
-- AI cost per person, mode and UTC day (§16): the free tier's daily dollar
-- cap and the spend alert read it. Internal only.

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrSpendDay" (
    "id" TEXT NOT NULL,
    "userId" TEXT NOT NULL,
    "day" DATE NOT NULL,
    "mode" TEXT NOT NULL,
    "free" BOOLEAN NOT NULL,
    "pages" INTEGER NOT NULL DEFAULT 0,
    "costMicroUsd" BIGINT NOT NULL DEFAULT 0,
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" TIMESTAMP(3) NOT NULL,

    CONSTRAINT "OcrSpendDay_pkey" PRIMARY KEY ("id")
);

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrSpendDay_day_userId_mode_free_key" ON "OcrSpendDay"("day", "userId", "mode", "free");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrSpendDay_day_free_idx" ON "OcrSpendDay"("day", "free");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrSpendDay_userId_day_idx" ON "OcrSpendDay"("userId", "day");

ALTER TABLE "OcrSpendDay" DROP CONSTRAINT IF EXISTS "OcrSpendDay_values_check";
ALTER TABLE "OcrSpendDay" ADD CONSTRAINT "OcrSpendDay_values_check"
  CHECK ("mode" IN ('read','extract') AND "pages" >= 0 AND "costMicroUsd" >= 0);

-- ---------------------------------------------------------------------------
-- Spend alerts (§16): an account whose cost per page runs above 3x its mode's
-- average is paused for review; the queue leases none of its tasks until an
-- admin clears it.

ALTER TABLE "OcrPageAccount" ADD COLUMN IF NOT EXISTS "spendReviewAt" TIMESTAMP(3);
ALTER TABLE "OcrPageAccount" ADD COLUMN IF NOT EXISTS "spendReviewNote" TEXT;
ALTER TABLE "OcrPageAccount" ADD COLUMN IF NOT EXISTS "spendReviewClearedAt" TIMESTAMP(3);

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrPageAccount_spendReviewAt_idx" ON "OcrPageAccount"("spendReviewAt");

-- ---------------------------------------------------------------------------
-- One free grant per real person (§16): besides the verified e-mail, the
-- Google account (its subject, hashed) and a verified phone number (hashed)
-- each hold at most one grant.

ALTER TABLE "OcrFreeGrant" ADD COLUMN IF NOT EXISTS "googleSubHash" TEXT;
ALTER TABLE "OcrFreeGrant" ADD COLUMN IF NOT EXISTS "phoneHash" TEXT;

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrFreeGrant_googleSubHash_key" ON "OcrFreeGrant"("googleSubHash");

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrFreeGrant_phoneHash_key" ON "OcrFreeGrant"("phoneHash");
