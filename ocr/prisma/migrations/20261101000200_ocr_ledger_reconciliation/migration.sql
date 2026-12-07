-- Wellfriend OCR ledger reconciliation (docs/ocr/architecture.md §3.4,
-- §15.3): when each page account's ledger was last checked against its
-- invariants, so the sweepers check every account once a day and alert on a
-- mismatch (never correcting it). Additive and idempotent, OCR tables only,
-- no foreign key out of OCR (§2.4.2), like `*_ocr_engine`.

ALTER TABLE "OcrPageAccount" ADD COLUMN IF NOT EXISTS "reconciledAt" TIMESTAMP(3);

-- CreateIndex
CREATE INDEX IF NOT EXISTS "OcrPageAccount_reconciledAt_idx" ON "OcrPageAccount"("reconciledAt");
