-- Wellfriend OCR payment events that arrive out of order or concurrently
-- (docs/ocr/architecture.md §3.7, §19.5), and the free grant's remembered
-- refusal (§16). Additive and idempotent, OCR tables
-- only, no foreign key out of OCR (§2.4.2), like `*_ocr_engine`.

-- ---------------------------------------------------------------------------
-- Each provider dispute's latest step and the time of the event that set it
-- (`wf_ocr::billing::disputes`), so `dispute.won` delivered before
-- `dispute.opened` leaves the dispute closed. Like every OCR person table it
-- carries `userId` (pseudonymized at erasure).

-- CreateTable
CREATE TABLE IF NOT EXISTS "OcrPaymentDispute" (
    "id" TEXT NOT NULL,
    "userId" TEXT NOT NULL,
    "providerDisputeId" TEXT NOT NULL,
    "providerPaymentId" TEXT NOT NULL,
    "status" TEXT NOT NULL,
    "providerStatus" TEXT NOT NULL,
    "statusAt" TIMESTAMP(3) NOT NULL,
    "createdAt" TIMESTAMP(3) NOT NULL DEFAULT CURRENT_TIMESTAMP,
    "updatedAt" TIMESTAMP(3) NOT NULL,

    CONSTRAINT "OcrPaymentDispute_pkey" PRIMARY KEY ("id")
);

-- CreateIndex
CREATE UNIQUE INDEX IF NOT EXISTS "OcrPaymentDispute_providerDisputeId_key" ON "OcrPaymentDispute"("providerDisputeId");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrPaymentDispute_providerPaymentId_idx" ON "OcrPaymentDispute"("providerPaymentId");

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrPaymentDispute_userId_idx" ON "OcrPaymentDispute"("userId");

ALTER TABLE "OcrPaymentDispute" DROP CONSTRAINT IF EXISTS "OcrPaymentDispute_values_check";
ALTER TABLE "OcrPaymentDispute" ADD CONSTRAINT "OcrPaymentDispute_values_check"
  CHECK ("status" IN ('open','closed','lost'));

-- ---------------------------------------------------------------------------
-- One open browser-plan checkout per person: `POST /billing/plan` answers a
-- second request with the open checkout's URL instead of opening another
-- (two paid checkouts were two subscriptions).

ALTER TABLE "OcrPlanSubscription" ADD COLUMN IF NOT EXISTS "providerCheckoutUrl" TEXT;

-- ---------------------------------------------------------------------------
-- The free grant's refusal, remembered briefly for the address it was made
-- for (`wf_ocr::free_grant`): a refused person's requests cost one read, not
-- the whole check each time. Cleared at erasure.

ALTER TABLE "OcrPageAccount" ADD COLUMN IF NOT EXISTS "freeGrantRefusedAt" TIMESTAMP(3);
ALTER TABLE "OcrPageAccount" ADD COLUMN IF NOT EXISTS "freeGrantRefusedFor" TEXT;
